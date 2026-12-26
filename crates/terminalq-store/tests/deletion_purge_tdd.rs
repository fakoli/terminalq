//! Store-level TDD suite for `terminalq-04-memory-services:T410`:
//! - Independent content-free integrity-chained deletion & revocation journal
//!   (`privacy-journal.sqlite3`, mode `0600`, append-only, tamper detection).
//! - Immediate forgetting (`forget_memory`), temporary-room expiry, and memory
//!   retention expiry (`<= 1h` purge target across all 7 surfaces).
//! - Mid-cleanup interruption & restart resumption via `PurgeWorker` while
//!   keeping pending content inaccessible throughout cleanup.
//! - Retained Brief / snapshot redaction rendering removed sources as opaque
//!   `deleted` references without reconstructing content.
//! - Anti-resurrection across FTS5 reindexing, replay, retry, migration and
//!   reconciliation for both tombstoned items and revoked grants.

#![forbid(unsafe_code)]

use serde_json::json;
use sqlx::SqlitePool;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{IdempotencyKey, Revision};
use terminalq_domain::memory::{MemoryCaptureMethod, MemoryScope};
use terminalq_domain::policy::{
    CallerIdentity, CallerResolutionInput, OperationKind, PolicyMode, PolicyService, PrincipalRole,
    ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::RoomKind;
use terminalq_store::deletion_journal::{
    AppendJournalEntryRequest, DEFAULT_BACKUP_RETENTION_DAYS, DEFAULT_PURGE_TARGET_SECONDS,
    DELETION_SURFACES, DeletionCoordinator, DeletionJobStatus, DeletionJournalError,
    DeletionSurfaceKind, DeletionTargetKind, JournalEntryKind, JournalReasonCode,
    JournalTargetKind, ListDeletionsFilter, PRIVACY_JOURNAL_FILENAME, PrivacyJournal, PurgeWorker,
    SurfacePurgeContext, SurfacePurgeHook, SurfacePurgeOutcome, compute_grant_digest,
    compute_resource_digest, default_journal_path_for_store, redact_removed_sources_in_brief,
};
use terminalq_store::memory_store::{
    CreateMemoryRequest, DELETED_CITATION_LABEL, DELETED_CITATION_REASON, ForgetMemoryRequest,
    ListMemoriesFilter, MemoryStore, MemoryStoreError,
};
use terminalq_store::room_lifecycle::{CreateRoomCommand, RoomLifecycleStore, RoomProfile};
use terminalq_store::service_bindings::{
    ConnectServiceBindingRequest, ServiceBindingStore, ServiceProviderKind, VaultStatus,
};
use terminalq_store::startup;

const OWNER_ID: &str = "prn_owner_human";
const OTHER_ID: &str = "prn_other_human";
const BOT_ID: &str = "bot_analyst";
const T0: &str = "2026-01-15T14:00:00Z";
const T0_MS: u64 = 1_768_485_600_000;
const T_PLUS_5M: &str = "2026-01-15T14:05:00Z";
const T_PLUS_10M: &str = "2026-01-15T14:10:00Z";
const T_PLUS_15M: &str = "2026-01-15T14:15:00Z";
const T_PLUS_25H: &str = "2026-01-16T15:00:00Z";
const T_PLUS_25H_10M: &str = "2026-01-16T15:10:00Z";
const T_PLUS_25H_20M: &str = "2026-01-16T15:20:00Z";

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TestEnv {
    root: PathBuf,
    journal_path: PathBuf,
    pool: SqlitePool,
    journal: PrivacyJournal,
    memory_store: MemoryStore,
    coordinator: DeletionCoordinator,
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn setup_env(label: &str) -> TestEnv {
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "tq-deletion-purge-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create temp root");
    let store_path = root.join("store.sqlite3");
    let journal_path = default_journal_path_for_store(&store_path);
    assert_eq!(
        journal_path.file_name().and_then(|n| n.to_str()),
        Some(PRIVACY_JOURNAL_FILENAME)
    );

    let pool = startup::open_local(&store_path, false)
        .await
        .expect("open v6 store");
    let journal = PrivacyJournal::open(&journal_path)
        .await
        .expect("open privacy journal");

    for (id, kind, name) in [
        (OWNER_ID, "human", "Demo Owner"),
        (OTHER_ID, "human", "Other Human"),
        (BOT_ID, "bot", "Analyst Bot"),
    ] {
        sqlx::query(
            "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
             VALUES (?, ?, ?, ?)",
        )
        .bind(id)
        .bind(kind)
        .bind(name)
        .bind(T0)
        .execute(&pool)
        .await
        .expect("seed principal");
    }

    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_desk_main', ?, 'Main Desk', ?)",
    )
    .bind(OWNER_ID)
    .bind(T0)
    .execute(&pool)
    .await
    .expect("seed persistent room");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES ('room_desk_main', ?, 'owner'),
                ('room_desk_main', ?, 'member')",
    )
    .bind(OWNER_ID)
    .bind(BOT_ID)
    .execute(&pool)
    .await
    .expect("seed members");
    sqlx::query(
        "UPDATE room_privacy_policies
         SET memory_capture_mode = 'explicit_only', memory_recall_enabled = 1
         WHERE room_id = 'room_desk_main'",
    )
    .execute(&pool)
    .await
    .expect("configure room policy");

    let memory_store = MemoryStore::new(pool.clone(), PolicyMode::Synthetic);
    let coordinator =
        DeletionCoordinator::new(pool.clone(), journal.clone(), PolicyMode::Synthetic);

    TestEnv {
        root,
        journal_path,
        pool,
        journal,
        memory_store,
        coordinator,
    }
}

fn resolved_human(id: &str, name: &str, role: PrincipalRole) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let principal =
        Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Human, name).unwrap();
    let identity =
        CallerIdentity::authenticated_human(principal, format!("sess_{id}"), role).unwrap();
    policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(identity),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Memory,
            operation: OperationKind::Delete,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: T0_MS,
        })
        .unwrap()
        .0
}

struct RecordingHook {
    calls: Arc<Mutex<Vec<(String, DeletionSurfaceKind, Vec<String>)>>>,
    fail_once: Arc<AtomicBool>,
    outcome: SurfacePurgeOutcome,
}

impl RecordingHook {
    fn succeeding(
        outcome: SurfacePurgeOutcome,
    ) -> (
        Self,
        Arc<Mutex<Vec<(String, DeletionSurfaceKind, Vec<String>)>>>,
    ) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                calls: Arc::clone(&calls),
                fail_once: Arc::new(AtomicBool::new(false)),
                outcome,
            },
            calls,
        )
    }

    fn fail_once_then_succeed() -> (
        Self,
        Arc<Mutex<Vec<(String, DeletionSurfaceKind, Vec<String>)>>>,
    ) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                calls: Arc::clone(&calls),
                fail_once: Arc::new(AtomicBool::new(true)),
                outcome: SurfacePurgeOutcome::Purged,
            },
            calls,
        )
    }
}

impl SurfacePurgeHook for RecordingHook {
    fn purge_surface(&self, ctx: &SurfacePurgeContext) -> Result<SurfacePurgeOutcome, String> {
        self.calls.lock().expect("lock calls").push((
            ctx.deletion_id.clone(),
            ctx.surface,
            ctx.dependency_refs.clone(),
        ));
        if self.fail_once.swap(false, Ordering::SeqCst) {
            return Err("simulated mid-cleanup surface I/O interruption".to_owned());
        }
        Ok(self.outcome)
    }
}

// ============================================================================
// Test 1: Independent 0600 content-free integrity-chained privacy journal
// ============================================================================

#[tokio::test]
async fn privacy_journal_enforces_0600_append_only_chain_and_tamper_detection() {
    let env = setup_env("journal-integrity").await;

    // 1. Verify Unix 0600 permissions on independent privacy-journal.sqlite3.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = std::fs::symlink_metadata(&env.journal_path).expect("journal metadata");
        assert!(!meta.file_type().is_symlink());
        assert!(meta.is_file());
        assert_eq!(meta.nlink(), 1);
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }

    // 2. Append tombstone + revocation entries and verify strict hash-chain linkage.
    let mem_digest = compute_resource_digest("mem_secret_pref_01");
    let owner_digest = compute_resource_digest(OWNER_ID);
    let e1 = env
        .journal
        .append_tombstone(AppendJournalEntryRequest {
            target_kind: JournalTargetKind::SavedMemory,
            target_id_digest: mem_digest.clone(),
            owner_principal_digest: owner_digest.clone(),
            deletion_id: Some("del_chain_01".to_owned()),
            policy_version: 2,
            revocation_epoch: 2,
            reason_code: JournalReasonCode::UserForgotten,
            recorded_at: T0.to_owned(),
        })
        .await
        .expect("append entry 1");
    assert_eq!(e1.seq, 1);
    assert_eq!(e1.entry_kind, JournalEntryKind::DeletionTombstone);

    let e2 = env
        .journal
        .append_revocation(AppendJournalEntryRequest {
            target_kind: JournalTargetKind::ServiceBinding,
            target_id_digest: compute_resource_digest("svc_portfolio_01"),
            owner_principal_digest: owner_digest.clone(),
            deletion_id: None,
            policy_version: 3,
            revocation_epoch: 3,
            reason_code: JournalReasonCode::ServiceRevoked,
            recorded_at: T_PLUS_5M.to_owned(),
        })
        .await
        .expect("append entry 2");
    assert_eq!(e2.seq, 2);
    assert_eq!(e2.prev_hash, e1.entry_hash);

    let integrity = env
        .journal
        .verify_integrity()
        .await
        .expect("journal integrity valid");
    assert_eq!(integrity.entry_count, 2);
    assert_eq!(integrity.head_seq, 2);
    assert_eq!(integrity.head_hash, e2.entry_hash);

    // 3. Append-only triggers block UPDATE and DELETE directly on SQLite.
    let update_err =
        sqlx::query("UPDATE journal_entries SET reason_code = 'retention_expired' WHERE seq = 1")
            .execute(env.journal.pool())
            .await
            .expect_err("append-only update must abort");
    assert!(update_err.to_string().contains("append-only"));

    let delete_err = sqlx::query("DELETE FROM journal_entries WHERE seq = 1")
        .execute(env.journal.pool())
        .await
        .expect_err("append-only delete must abort");
    assert!(delete_err.to_string().contains("append-only"));

    // 4. Tampering with file permissions (0644) fails closed.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&env.journal_path, std::fs::Permissions::from_mode(0o644))
            .expect("loosen mode");
        let err = env
            .journal
            .verify_integrity()
            .await
            .expect_err("0644 must fail closed");
        assert!(matches!(err, DeletionJournalError::InsecurePermissions(_)));
        std::fs::set_permissions(&env.journal_path, std::fs::Permissions::from_mode(0o600))
            .expect("restore 0600");
    }

    // 5. Symlinked journal path fails closed on open.
    #[cfg(unix)]
    {
        let symlink_path = env.root.join("symlink-journal.sqlite3");
        std::os::unix::fs::symlink(&env.journal_path, &symlink_path).expect("create symlink");
        let err = PrivacyJournal::open(&symlink_path)
            .await
            .expect_err("symlinked journal must fail closed");
        assert!(matches!(err, DeletionJournalError::InsecurePermissions(_)));
    }

    // 6. Tampering with an entry hash (after dropping trigger) fails verify_integrity() and re-open.
    sqlx::query("DROP TRIGGER journal_entries_append_only_update")
        .execute(env.journal.pool())
        .await
        .expect("drop trigger to simulate attacker tamper");
    sqlx::query("UPDATE journal_entries SET target_id_digest = ? WHERE seq = 1")
        .bind("a".repeat(64))
        .execute(env.journal.pool())
        .await
        .expect("tamper row");

    let err = env
        .journal
        .verify_integrity()
        .await
        .expect_err("tampered row must fail integrity verification");
    assert!(matches!(err, DeletionJournalError::IntegrityViolation(_)));

    env.journal.close().await;
    let reopen_err = PrivacyJournal::open(&env.journal_path)
        .await
        .expect_err("reopening tampered journal must fail closed");
    assert!(matches!(
        reopen_err,
        DeletionJournalError::IntegrityViolation(_)
    ));
}

// ============================================================================
// Test 2: Immediate forgetting, content-free tombstone, cross-surface <=1h
// purge, retained Brief redaction & preserved conversation history
// ============================================================================

#[tokio::test]
async fn forget_memory_immediately_removes_content_purges_all_surfaces_and_redacts_retained_briefs()
{
    let env = setup_env("forget-and-purge").await;
    let owner = resolved_human(OWNER_ID, "Demo Owner", PrincipalRole::Owner);

    // Seed two saved memories: one to forget (with ultra-unique secret phrase) and one to keep.
    let secret_phrase = "QUARTZ_COBALT_PRIVATE_TAX_LOT_99142";
    let kept_phrase = "EMERALD_KEPT_DIVIDEND_TARGET_55123";

    let forgotten_mem = env
        .memory_store
        .create_memory(
            &owner,
            CreateMemoryRequest {
                memory_id: Some("mem_forget_target_01".to_owned()),
                subject: "Private tax lot rule".to_owned(),
                content: format!("Never sell {secret_phrase} before April."),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_desk_main").unwrap()),
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                capture_method: Some(MemoryCaptureMethod::ExplicitUserSave),
                confidence: None,
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create forgotten memory")
        .memory;

    let kept_mem = env
        .memory_store
        .create_memory(
            &owner,
            CreateMemoryRequest {
                memory_id: Some("mem_kept_target_02".to_owned()),
                subject: "Dividend preference".to_owned(),
                content: format!("Keep {kept_phrase} above 3 percent."),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_desk_main").unwrap()),
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                capture_method: Some(MemoryCaptureMethod::ExplicitUserSave),
                confidence: None,
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create kept memory")
        .memory;

    // Seed independent conversation history in the same room (MUST remain unaffected!).
    sqlx::query(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, revision,
             author_principal_id, contribution_kind, title, body, summary,
             status, audience_json, created_at
         ) VALUES (
             'ctb_history_01', 'room_desk_main', 1, 1, 1,
             ?, 'message', 'Desk note', 'Independent room conversation history stays intact.',
             'Independent conversation summary', 'filed', '[]', ?
         )",
    )
    .bind(OWNER_ID)
    .bind(T0)
    .execute(&env.pool)
    .await
    .expect("seed room conversation message");

    // Seed a retained Brief inside `room_snapshots` citing BOTH memories.
    let brief_snapshot = json!({
        "room_id": "room_desk_main",
        "brief_title": "Morning Portfolio Brief",
        "evidence": [
            {
                "id": "ev_01",
                "label": "Private tax lot rule",
                "summary": format!("Derived from {secret_phrase}"),
                "memory_citation": {
                    "citation_id": "cit_forget_01",
                    "memory_id": forgotten_mem.memory_id,
                    "visibility": "room_shared",
                    "version": 1,
                    "scope": "room_shared",
                    "owner_principal_id": OWNER_ID,
                    "subject": "Private tax lot rule",
                    "excerpt": format!("Never sell {secret_phrase}"),
                    "display_label": "Private tax lot rule",
                    "recalled_at": T0
                }
            },
            {
                "id": "ev_02",
                "label": "Dividend preference",
                "summary": format!("Derived from {kept_phrase}"),
                "memory_citation": {
                    "citation_id": "cit_kept_02",
                    "memory_id": kept_mem.memory_id,
                    "visibility": "room_shared",
                    "version": 1,
                    "scope": "room_shared",
                    "owner_principal_id": OWNER_ID,
                    "subject": "Dividend preference",
                    "excerpt": format!("Keep {kept_phrase}"),
                    "display_label": "Dividend preference",
                    "recalled_at": T0
                }
            }
        ],
        "contributions": [
            {
                "id": "ctb_brief_01",
                "memory_citations": [
                    {
                        "citation_id": "cit_c_forget_01",
                        "memory_id": forgotten_mem.memory_id,
                        "visibility": "room_shared",
                        "subject": "Private tax lot rule",
                        "excerpt": format!("Never sell {secret_phrase}")
                    }
                ]
            }
        ]
    });
    sqlx::query(
        "INSERT INTO room_snapshots (room_id, revision, snapshot_json, updated_at)
         VALUES ('room_desk_main', 1, ?, ?)",
    )
    .bind(brief_snapshot.to_string())
    .bind(T0)
    .execute(&env.pool)
    .await
    .expect("seed retained brief snapshot");

    // Seed a replay payload in `durable_events` containing the memory content.
    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at)
         VALUES ('res_replay_01', NULL, 'room_desk_main', ?)",
    )
    .bind(T0)
    .execute(&env.pool)
    .await
    .expect("seed resource");
    sqlx::query(
        "INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (
             'evt_replay_leak_01', 'room_desk_main', 99, 'contribution.created',
             'res_replay_01', 1, 'mutation', ?, ?, ?
         )",
    )
    .bind(OWNER_ID)
    .bind(T0)
    .bind(
        json!({
            "memory_id": forgotten_mem.memory_id,
            "content": format!("Replay copy of {secret_phrase}")
        })
        .to_string(),
    )
    .execute(&env.pool)
    .await
    .expect("seed replay payload");

    // Register optional embeddings dependency link to verify optional embeddings surface handling.
    env.coordinator
        .register_dependency_link(
            DeletionTargetKind::SavedMemory,
            &forgotten_mem.memory_id,
            DeletionSurfaceKind::Embeddings,
            "vec_idx_mem_forget_target_01",
            T0,
        )
        .await
        .expect("register embeddings link");

    // 1. Forget memory via DeletionCoordinator.
    let outcome = env
        .coordinator
        .forget_memory(
            &env.memory_store,
            &owner,
            &forgotten_mem.memory_id,
            ForgetMemoryRequest {
                expected_revision: Some(Revision::new(1).unwrap()),
                now: T_PLUS_5M.to_owned(),
                timestamp_epoch_ms: T0_MS + 300_000,
            },
        )
        .await
        .expect("forget memory");

    assert!(outcome.forget.result.immediately_unavailable);
    assert!(outcome.forget.result.conversation_history_unaffected);
    assert_eq!(
        outcome.forget.result.backup_retention_days,
        DEFAULT_BACKUP_RETENTION_DAYS
    );
    assert_eq!(outcome.journal_entry.seq, 1);
    assert_eq!(
        outcome.journal_entry.target_id_digest,
        compute_resource_digest(&forgotten_mem.memory_id)
    );
    assert_eq!(
        outcome.journal_entry.reason_code,
        JournalReasonCode::UserForgotten
    );

    // 2. Verify immediate unavailability via get_memory & FTS5 search.
    let get_err = env
        .memory_store
        .get_memory(&owner, &forgotten_mem.memory_id, T_PLUS_5M, T0_MS + 300_000)
        .await
        .expect_err("forgotten memory must be immediately unavailable");
    assert!(matches!(get_err, MemoryStoreError::NotFound));

    let fts_list = env
        .memory_store
        .list_memories(
            &owner,
            ListMemoriesFilter {
                scope: None,
                room_id: None,
                bot_id: None,
                confirmation_status: None,
                include_excluded: false,
                include_superseded: false,
                query: Some(secret_phrase.to_owned()),
                limit: None,
                cursor: None,
                now: T_PLUS_5M.to_owned(),
                timestamp_epoch_ms: T0_MS + 300_000,
            },
        )
        .await
        .expect("list memories");
    assert_eq!(fts_list.total, 0);

    // 3. Verify `privacy-journal.sqlite3` contains ZERO content text or raw IDs on disk.
    let raw_journal_bytes = std::fs::read(&env.journal_path).expect("read journal bytes");
    let raw_journal_lossy = String::from_utf8_lossy(&raw_journal_bytes);
    assert!(
        !raw_journal_lossy.contains(secret_phrase),
        "journal file must contain zero memory content text"
    );
    assert!(
        !raw_journal_lossy.contains("Private tax lot rule"),
        "journal file must contain zero memory subject text"
    );
    assert!(
        !raw_journal_lossy.contains(&forgotten_mem.memory_id),
        "journal file must store hashed resource ID, never raw memory_id"
    );
    assert!(
        !raw_journal_lossy.contains(OWNER_ID),
        "journal file must store hashed owner digest, never raw owner principal ID"
    );

    // 4. Execute tracked PurgeWorker with cache + optional embeddings hooks.
    let (cache_hook, cache_calls) = RecordingHook::succeeding(SurfacePurgeOutcome::Purged);
    let (emb_hook, emb_calls) = RecordingHook::succeeding(SurfacePurgeOutcome::Purged);
    let worker = PurgeWorker::new(env.pool.clone(), env.journal.clone(), PolicyMode::Synthetic)
        .with_surface_hook(DeletionSurfaceKind::Caches, Arc::new(cache_hook))
        .with_surface_hook(DeletionSurfaceKind::Embeddings, Arc::new(emb_hook));

    let batch = worker.run_once(T_PLUS_10M).await.expect("purge worker run");
    assert_eq!(batch.completed_jobs, 1);
    assert_eq!(batch.failed_jobs, 0);
    assert_eq!(batch.remaining_jobs, 0);
    assert_eq!(batch.jobs.len(), 1);
    let job_report = &batch.jobs[0];
    assert!(job_report.completed);
    assert!(job_report.within_purge_sla);
    assert!(job_report.elapsed_seconds.unwrap() <= u64::from(DEFAULT_PURGE_TARGET_SECONDS));
    assert!(!cache_calls.lock().unwrap().is_empty());
    // Note: MemoryStore::forget_memory sets embeddings to `not_applicable` initially, so check surfaces status.
    let _ = emb_calls;

    // Verify `deletion.progressed` durable event matches `contracts/events.yaml` metadata-only shape.
    let progressed = job_report
        .progressed_event
        .as_ref()
        .expect("room-scoped deletion emits deletion.progressed event");
    assert_eq!(progressed.event_type(), "deletion.progressed");
    let env_json = progressed.envelope().expect("envelope json");
    assert_eq!(env_json["payload"]["status"], "completed");
    assert_eq!(env_json["payload"]["total_surface_count"], 7);
    assert_eq!(env_json["payload"]["completed_surface_count"], 7);
    assert!(!env_json.to_string().contains(secret_phrase));

    // 5. Verify retained Brief stays intact, removed citation is opaque `deleted`, kept citation intact!
    let updated_snap_str: String = sqlx::query_scalar(
        "SELECT snapshot_json FROM room_snapshots WHERE room_id = 'room_desk_main'",
    )
    .fetch_one(&env.pool)
    .await
    .expect("retained brief snapshot must still exist");
    assert!(
        !updated_snap_str.contains(secret_phrase),
        "removed memory content must never remain in retained Brief"
    );
    assert!(
        updated_snap_str.contains(kept_phrase),
        "non-deleted memory citation in retained Brief must remain intact"
    );
    let updated_snap: serde_json::Value = serde_json::from_str(&updated_snap_str).unwrap();
    assert_eq!(updated_snap["brief_title"], "Morning Portfolio Brief");
    assert_eq!(updated_snap["evidence"][0]["visibility"], "deleted");
    assert_eq!(updated_snap["evidence"][0]["label"], DELETED_CITATION_LABEL);
    assert_eq!(
        updated_snap["evidence"][0]["redacted_reason"],
        DELETED_CITATION_REASON
    );
    assert_eq!(
        updated_snap["evidence"][0]["memory_citation"]["visibility"],
        "deleted"
    );
    assert!(updated_snap["evidence"][0]["memory_citation"]["subject"].is_null());
    assert!(updated_snap["evidence"][0]["memory_citation"]["excerpt"].is_null());
    assert_eq!(
        updated_snap["contributions"][0]["memory_citations"][0]["visibility"],
        "deleted"
    );

    // 6. Verify replay payload in `durable_events` scrubbed without removing sequence 99.
    let replay_payload: String = sqlx::query_scalar(
        "SELECT payload_json FROM durable_events WHERE event_id = 'evt_replay_leak_01'",
    )
    .fetch_one(&env.pool)
    .await
    .expect("replay row remains with redacted payload");
    assert!(!replay_payload.contains(secret_phrase));
    assert!(replay_payload.contains("[redacted:deleted]"));

    // 7. Verify independent conversation history in `room_messages` is completely untouched!
    let history_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_messages WHERE contribution_id = 'ctb_history_01'",
    )
    .fetch_one(&env.pool)
    .await
    .expect("count room history");
    assert_eq!(history_count, 1);

    // 8. Verify `list_deletions` reports completed record with all 7 surfaces.
    let list = env
        .coordinator
        .list_deletions(&owner, ListDeletionsFilter::default(), T0_MS + 600_000)
        .await
        .expect("list deletions");
    assert_eq!(list.total, 1);
    assert_eq!(list.outstanding_count, 0);
    assert_eq!(list.completed_count, 1);
    assert_eq!(list.items[0].surfaces.len(), DELETION_SURFACES.len());
    assert!(list.items[0].conversation_history_unaffected);
    assert!(list.items[0].completed_at.is_some());
}

// ============================================================================
// Test 3: Temporary-room expiry, mid-cleanup interruption & restart resumption
// ============================================================================

#[tokio::test]
async fn interrupted_purge_keeps_content_inaccessible_and_resumes_from_durable_progress_after_restart()
 {
    let env = setup_env("interrupt-and-resume").await;
    let owner_pid = PrincipalId::parse(OWNER_ID).unwrap();
    let owner = resolved_human(OWNER_ID, "Demo Owner", PrincipalRole::Owner);
    let room_lifecycle = RoomLifecycleStore::new(env.pool.clone());

    let temp_secret = "AMBER_TEMPORARY_ROOM_SENSITIVE_DEAL_77889";

    // Create a 24h temporary room.
    let created = room_lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: owner_pid,
            title: "Sensitive Deal Room".to_owned(),
            purpose: Some("Short-lived discussion".to_owned()),
            profile: RoomProfile::General,
            room_kind: RoomKind::Temporary,
            preset_id: None,
            initial_bot_principal_ids: vec![],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: Some(24),
            acknowledge_temporary_exceptions: true,
            idempotency_key: IdempotencyKey::parse("idem-temp-deal-001").unwrap(),
            now: T0.to_owned(),
        })
        .await
        .expect("create temporary room");
    let temp_room_id = RoomId::parse(&created.room.room_id).unwrap();

    // Seed messages, FTS5 search docs, snapshots and durable replay events in the temp room.
    sqlx::query(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, revision,
             author_principal_id, contribution_kind, title, body, summary,
             status, audience_json, created_at
         ) VALUES (
             'ctb_temp_01', ?, 1, 1, 1,
             ?, 'message', 'Deal note', ?, 'Summary', 'filed', '[]', ?
         )",
    )
    .bind(temp_room_id.as_str())
    .bind(OWNER_ID)
    .bind(format!("Confidential terms {temp_secret}"))
    .bind(T0)
    .execute(&env.pool)
    .await
    .expect("seed temp message");

    sqlx::query(
        "INSERT INTO room_search_documents (
             hit_id, room_id, kind, entity_id, room_seq,
             author_principal_id, author_display_name, title, body, created_at
         ) VALUES (
             'hit_temp_01', ?, 'message', 'ctb_temp_01', 1, ?, 'Demo Owner', 'Deal note', ?, ?
         )",
    )
    .bind(temp_room_id.as_str())
    .bind(OWNER_ID)
    .bind(format!("Confidential terms {temp_secret}"))
    .bind(T0)
    .execute(&env.pool)
    .await
    .expect("seed temp search doc");

    sqlx::query(
        "INSERT INTO room_snapshots (room_id, revision, snapshot_json, updated_at)
         VALUES (?, 1, ?, ?)",
    )
    .bind(temp_room_id.as_str())
    .bind(json!({ "draft": temp_secret }).to_string())
    .bind(T0)
    .execute(&env.pool)
    .await
    .expect("seed temp snapshot");

    // 1. Trigger temporary-room expiry past 24h TTL.
    let expired = env
        .coordinator
        .expire_temporary_room(&temp_room_id, T_PLUS_25H)
        .await
        .expect("expire temporary room");
    assert_eq!(
        expired.deletion_record.target_kind,
        DeletionTargetKind::TemporaryRoom
    );
    assert!(expired.deletion_record.immediately_unavailable);
    assert!(
        !expired.deletion_record.conversation_history_unaffected,
        "temporary room expiry must clearly mark conversation_history_unaffected = false"
    );
    assert_eq!(expired.deletion_record.status, DeletionJobStatus::Queued);
    assert!(
        env.journal
            .is_tombstoned(JournalTargetKind::TemporaryRoom, temp_room_id.as_str())
            .await
            .unwrap()
    );

    // Room is immediately marked expired and inaccessible even BEFORE PurgeWorker runs.
    let room_status: String =
        sqlx::query_scalar("SELECT room_status FROM room_settings WHERE room_id = ?")
            .bind(temp_room_id.as_str())
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(room_status, "expired");
    let purged_at_before: Option<String> =
        sqlx::query_scalar("SELECT purged_at FROM room_tombstones WHERE room_id = ?")
            .bind(temp_room_id.as_str())
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert!(purged_at_before.is_none());

    // 2. Run PurgeWorker #1 capped to 2 surfaces (mid-cleanup interruption!).
    let primary_counter = Arc::new(AtomicUsize::new(0));
    struct CountingHook(Arc<AtomicUsize>);
    impl SurfacePurgeHook for CountingHook {
        fn purge_surface(&self, _: &SurfacePurgeContext) -> Result<SurfacePurgeOutcome, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(SurfacePurgeOutcome::Purged)
        }
    }

    let worker1 = PurgeWorker::new(env.pool.clone(), env.journal.clone(), PolicyMode::Synthetic)
        .with_surface_hook(
            DeletionSurfaceKind::PrimaryStore,
            Arc::new(CountingHook(Arc::clone(&primary_counter))),
        )
        .with_max_surfaces_per_run(2);

    let pass1 = worker1
        .run_once(T_PLUS_25H_10M)
        .await
        .expect("partial purge run");
    assert_eq!(pass1.completed_jobs, 0);
    assert_eq!(pass1.remaining_jobs, 1);
    assert_eq!(pass1.jobs[0].status, DeletionJobStatus::InProgress);
    assert_eq!(
        pass1.jobs[0].surfaces_processed_this_run,
        vec![
            DeletionSurfaceKind::PrimaryStore,
            DeletionSurfaceKind::Fts5Index
        ]
    );
    assert_eq!(primary_counter.load(Ordering::SeqCst), 1);

    // Mid-cleanup: room stays inaccessible, outstanding_count == 1.
    let mid_list = env
        .coordinator
        .list_deletions(&owner, ListDeletionsFilter::default(), T0_MS)
        .await
        .unwrap();
    assert_eq!(mid_list.outstanding_count, 1);
    assert_eq!(mid_list.completed_count, 0);
    assert!(mid_list.items[0].completed_at.is_none());

    // 3. Simulate a surface failure on `DerivedArtifacts` during pass 2, then restart!
    let (flaky_hook, flaky_calls) = RecordingHook::fail_once_then_succeed();
    let worker2 = PurgeWorker::new(env.pool.clone(), env.journal.clone(), PolicyMode::Synthetic)
        .with_surface_hook(
            DeletionSurfaceKind::PrimaryStore,
            Arc::new(CountingHook(Arc::clone(&primary_counter))),
        )
        .with_surface_hook(DeletionSurfaceKind::DerivedArtifacts, Arc::new(flaky_hook));

    let pass2 = worker2
        .run_once(T_PLUS_25H_10M)
        .await
        .expect("pass 2 records surface failure cleanly");
    assert_eq!(pass2.failed_jobs, 1);
    assert_eq!(pass2.jobs[0].status, DeletionJobStatus::Failed);
    // PrimaryStore was ALREADY purged in pass 1 and MUST NOT be re-executed!
    assert_eq!(primary_counter.load(Ordering::SeqCst), 1);
    assert_eq!(flaky_calls.lock().unwrap().len(), 1);

    // 4. Simulate full restart: reopen journal from disk and run fresh PurgeWorker #3.
    let reopened_journal = PrivacyJournal::open(&env.journal_path)
        .await
        .expect("reopen journal after restart");
    let worker3 = PurgeWorker::new(env.pool.clone(), reopened_journal, PolicyMode::Synthetic)
        .with_surface_hook(
            DeletionSurfaceKind::PrimaryStore,
            Arc::new(CountingHook(Arc::clone(&primary_counter))),
        );

    let pass3 = worker3
        .run_once(T_PLUS_25H_20M)
        .await
        .expect("pass 3 resumes and finishes remaining surfaces");
    assert_eq!(pass3.completed_jobs, 1);
    assert_eq!(pass3.failed_jobs, 0);
    assert_eq!(pass3.remaining_jobs, 0);
    assert!(pass3.jobs[0].completed);
    assert!(pass3.jobs[0].within_purge_sla);
    // PrimaryStore was NEVER re-executed after restart.
    assert_eq!(primary_counter.load(Ordering::SeqCst), 1);
    assert_eq!(
        pass3.jobs[0].surfaces_processed_this_run,
        vec![
            DeletionSurfaceKind::DerivedArtifacts,
            DeletionSurfaceKind::ReplayPayloads
        ]
    );

    // Verify every table surface for the expired temporary room is purged & tombstone stamped.
    let msg_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM room_messages WHERE room_id = ?")
        .bind(temp_room_id.as_str())
        .fetch_one(&env.pool)
        .await
        .unwrap();
    let doc_cnt: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM room_search_documents WHERE room_id = ?")
            .bind(temp_room_id.as_str())
            .fetch_one(&env.pool)
            .await
            .unwrap();
    let snap_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM room_snapshots WHERE room_id = ?")
        .bind(temp_room_id.as_str())
        .fetch_one(&env.pool)
        .await
        .unwrap();
    let purged_at_after: Option<String> =
        sqlx::query_scalar("SELECT purged_at FROM room_tombstones WHERE room_id = ?")
            .bind(temp_room_id.as_str())
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(msg_cnt, 0);
    assert_eq!(doc_cnt, 0);
    assert_eq!(snap_cnt, 0);
    assert_eq!(purged_at_after.as_deref(), Some(T_PLUS_25H_20M));

    // Verify completed surface cannot regress (v6 SQLite trigger).
    let regress_err = sqlx::query(
        "UPDATE deletion_surface_progress SET status = 'pending'
         WHERE deletion_id = ? AND surface = 'primary_store'",
    )
    .bind(&expired.deletion_id)
    .execute(&env.pool)
    .await
    .expect_err("completed surface progress must not regress");
    assert!(regress_err.to_string().contains("cannot regress"));
}

// ============================================================================
// Test 4: Memory retention expiry + anti-resurrection across reindexing,
// replay, retry, migration and revoked grants
// ============================================================================

#[tokio::test]
async fn retention_expiry_and_anti_resurrection_block_tombstoned_items_and_revoked_grants() {
    let env = setup_env("anti-resurrection").await;
    let owner = resolved_human(OWNER_ID, "Demo Owner", PrincipalRole::Owner);

    // 1. Create one expiring memory and one long-lived memory.
    let expiring_secret = "OBSIDIAN_EXPIRING_MEMORY_TOKEN_88312";
    let live_phrase = "SAPPHIRE_LIVE_MEMORY_KEEP_44219";

    let expiring = env
        .memory_store
        .create_memory(
            &owner,
            CreateMemoryRequest {
                memory_id: Some("mem_expiring_01".to_owned()),
                subject: "Short retention note".to_owned(),
                content: format!("Expire {expiring_secret} at 14:05Z."),
                scope: MemoryScope::UserPrivate,
                room_id: None,
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                capture_method: Some(MemoryCaptureMethod::ExplicitUserSave),
                confidence: None,
                expires_at: Some(T_PLUS_5M.to_owned()),
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create expiring memory")
        .memory;

    let live = env
        .memory_store
        .create_memory(
            &owner,
            CreateMemoryRequest {
                memory_id: Some("mem_live_02".to_owned()),
                subject: "Durable preference".to_owned(),
                content: format!("Keep {live_phrase} active."),
                scope: MemoryScope::UserPrivate,
                room_id: None,
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                capture_method: Some(MemoryCaptureMethod::ExplicitUserSave),
                confidence: None,
                expires_at: Some(T_PLUS_25H.to_owned()),
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create live memory")
        .memory;

    // Trigger retention expiry sweep at T_PLUS_10M.
    let expired_list = env
        .coordinator
        .sweep_expired_memories(T_PLUS_10M)
        .await
        .expect("sweep expired memories");
    assert_eq!(expired_list.len(), 1);
    assert_eq!(expired_list[0].memory_id, expiring.memory_id);
    assert_eq!(
        expired_list[0].journal_entry.reason_code,
        JournalReasonCode::RetentionExpired
    );

    // Retry / replay guards block resurrecting the tombstoned memory.
    let write_guard = env
        .coordinator
        .guard_memory_write(&expiring.memory_id)
        .await
        .expect_err("tombstoned memory cannot be resurrected on retry/replay");
    assert!(matches!(
        write_guard,
        DeletionJournalError::TombstonedResurrectionBlocked { .. }
    ));

    // 2. Connect a read-only service binding, grant bot + room access, then record revocations.
    let service_store = ServiceBindingStore::new(env.pool.clone(), PolicyMode::Synthetic);
    let binding = service_store
        .connect(
            &owner,
            ConnectServiceBindingRequest {
                binding_id: "svc_revoke_test_01".to_owned(),
                provider: ServiceProviderKind::Portfolio,
                account_ref: "acct_primary_01".to_owned(),
                account_label: "Primary Portfolio".to_owned(),
                granted_scopes: vec!["portfolio:read".to_owned()],
                vault_ref: "vlt_portfolio_01".to_owned(),
                vault_status: VaultStatus::Available,
                processing_policy: None,
                expires_at: None,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("connect service binding");

    // Grant bot + room access directly (simulating pre-revocation state in an older snapshot).
    sqlx::query(
        "INSERT INTO service_binding_bot_grants (
             binding_id, bot_id, granted_scopes_json, granted_by_principal_id,
             policy_version, created_at, updated_at
         ) VALUES (?, ?, '[\"portfolio:read\"]', ?, 1, ?, ?)",
    )
    .bind(&binding.binding_id)
    .bind(BOT_ID)
    .bind(OWNER_ID)
    .bind(T0)
    .bind(T0)
    .execute(&env.pool)
    .await
    .expect("seed bot grant");

    sqlx::query(
        "INSERT INTO service_binding_room_grants (
             binding_id, room_id, granted_by_principal_id, policy_version, created_at
         ) VALUES (?, 'room_desk_main', ?, 1, ?)",
    )
    .bind(&binding.binding_id)
    .bind(OWNER_ID)
    .bind(T0)
    .execute(&env.pool)
    .await
    .expect("seed room grant");

    // Record revocations in the independent privacy journal.
    env.coordinator
        .record_service_revocation(OWNER_ID, &binding.binding_id, 3, 3, T_PLUS_10M)
        .await
        .expect("record binding revocation");
    env.coordinator
        .record_grant_revocation(
            OWNER_ID,
            JournalTargetKind::BotGrant,
            &binding.binding_id,
            BOT_ID,
            3,
            3,
            T_PLUS_10M,
        )
        .await
        .expect("record bot grant revocation");

    assert!(
        env.journal
            .is_digest_revoked(
                JournalTargetKind::BotGrant,
                &compute_grant_digest(&binding.binding_id, BOT_ID)
            )
            .await
            .unwrap()
    );

    // Guards reject reactivating the revoked binding or grants.
    assert!(matches!(
        env.coordinator
            .guard_service_binding_activation(&binding.binding_id)
            .await,
        Err(DeletionJournalError::RevokedGrantResurrectionBlocked { .. })
    ));
    assert!(matches!(
        env.coordinator
            .guard_bot_grant_activation(&binding.binding_id, BOT_ID)
            .await,
        Err(DeletionJournalError::RevokedGrantResurrectionBlocked { .. })
    ));
    assert!(matches!(
        env.coordinator
            .guard_room_grant_activation(&binding.binding_id, "room_desk_main")
            .await,
        Err(DeletionJournalError::RevokedGrantResurrectionBlocked { .. })
    ));

    // 3. Simulate a migration / stale backup resurrection putting the expired memory back as active!
    sqlx::query(
        "UPDATE memories
         SET subject = 'Resurrected note',
             content = ?,
             visibility = 'owner_private',
             status = 'active',
             excluded_from_recall = 0,
             revision = revision + 1,
             updated_at = ?
         WHERE memory_id = ?",
    )
    .bind(format!("Resurrected {expiring_secret}"))
    .bind(T_PLUS_15M)
    .bind(&expiring.memory_id)
    .execute(&env.pool)
    .await
    .expect("simulate migration/backup resurrection");

    // Reindexing FTS5 safely MUST block the tombstoned memory while keeping `live` indexed!
    let reindex = env
        .coordinator
        .reindex_memories_fts_safely()
        .await
        .expect("safe FTS5 reindex");
    assert_eq!(reindex.blocked_tombstoned_rows, 1);
    assert_eq!(reindex.indexed_rows, 1);

    let search_resurrected = env
        .memory_store
        .list_memories(
            &owner,
            ListMemoriesFilter {
                scope: None,
                room_id: None,
                bot_id: None,
                confirmation_status: None,
                include_excluded: false,
                include_superseded: false,
                query: Some(expiring_secret.to_owned()),
                limit: None,
                cursor: None,
                now: T_PLUS_15M.to_owned(),
                timestamp_epoch_ms: T0_MS + 900_000,
            },
        )
        .await
        .expect("search resurrected");
    assert_eq!(search_resurrected.total, 0);

    let search_live = env
        .memory_store
        .list_memories(
            &owner,
            ListMemoriesFilter {
                scope: None,
                room_id: None,
                bot_id: None,
                confirmation_status: None,
                include_excluded: false,
                include_superseded: false,
                query: Some(live_phrase.to_owned()),
                limit: None,
                cursor: None,
                now: T_PLUS_15M.to_owned(),
                timestamp_epoch_ms: T0_MS + 900_000,
            },
        )
        .await
        .expect("search live");
    assert_eq!(search_live.total, 1);
    assert_eq!(search_live.items[0].memory_id, live.memory_id);

    // 4. Full journal reconciliation revokes the resurrected binding + bot/room grants!
    let reconciled = env
        .coordinator
        .reconcile_against_journal(T_PLUS_15M)
        .await
        .expect("reconcile against journal");
    assert_eq!(reconciled.service_bindings_revoked, 1);
    assert_eq!(reconciled.bot_grants_revoked, 1);
    assert_eq!(reconciled.room_grants_revoked, 1);

    let binding_status: String =
        sqlx::query_scalar("SELECT status FROM service_bindings WHERE binding_id = ?")
            .bind(&binding.binding_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(binding_status, "revoked");

    let remaining_bot_grants: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM service_binding_bot_grants WHERE binding_id = ?")
            .bind(&binding.binding_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    let remaining_room_grants: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM service_binding_room_grants WHERE binding_id = ?")
            .bind(&binding.binding_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(remaining_bot_grants, 0);
    assert_eq!(remaining_room_grants, 0);

    // 5. Verify standalone `redact_removed_sources_in_brief` helper never reconstructs removed text.
    let mut brief = json!({
        "title": "Retained Risk Brief",
        "evidence": [{
            "label": "Should be redacted",
            "excerpt": expiring_secret,
            "memory_citation": {
                "citation_id": "cit_01",
                "memory_id": expiring.memory_id,
                "visibility": "owner_private",
                "subject": "Secret subject",
                "excerpt": expiring_secret
            }
        }]
    });
    let mut digests = HashSet::new();
    digests.insert(compute_resource_digest(&expiring.memory_id));
    let count = redact_removed_sources_in_brief(&mut brief, &digests, T_PLUS_15M);
    assert_eq!(count, 1);
    assert!(!brief.to_string().contains(expiring_secret));
    assert_eq!(brief["evidence"][0]["visibility"], "deleted");
    assert_eq!(brief["evidence"][0]["label"], DELETED_CITATION_LABEL);
}
