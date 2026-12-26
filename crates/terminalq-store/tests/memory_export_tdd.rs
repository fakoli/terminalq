//! Store-level TDD tests for memory inspection, recall exclusion, versioned
//! correction with non-destructive supersession lineage, concurrent correction
//! conflicts and canonical versioned JSON + Markdown companion export
//! (`terminalq-04-memory-services:T409`).

#![forbid(unsafe_code)]

use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::memory::MemoryScope;
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyMode,
    PolicyService, PrincipalRole, ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::memory_lifecycle::{
    ExportMemoriesRequest, MemoryLifecycleStore, PRIVACY_EXPORT_SCHEMA_VERSION,
    PrivacyExportFormat, render_canonical_export_json,
};
use terminalq_store::memory_store::{
    CorrectMemoryRequest, CreateMemoryRequest, DecideSuggestionRequest, ForgetMemoryRequest,
    ListMemoriesFilter, MemoryRecallRequest, MemoryStore, MemoryStoreError,
    MemorySuggestionDecisionKind, ProposeSuggestionRequest,
};
use terminalq_store::service_bindings::PrivacyConflictCode;
use terminalq_store::startup;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

const T0: &str = "2026-01-15T14:00:00Z";
const T0_MS: u64 = 1_768_485_600_000;
const T1: &str = "2026-01-15T14:10:00Z";
const T1_MS: u64 = 1_768_486_200_000;
const T2: &str = "2026-01-15T14:20:00Z";
const T2_MS: u64 = 1_768_486_800_000;
const T_PAST_EXPIRY: &str = "2026-01-15T14:05:00Z";
const T_FUTURE: &str = "2026-06-01T00:00:00Z";

struct TestDb {
    pool: SqlitePool,
    memory_store: MemoryStore,
    lifecycle: MemoryLifecycleStore,
    root: PathBuf,
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn boot_db(label: &str) -> TestDb {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-store-lifecycle-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create temp dir");
    let db_path = root.join("store.sqlite3");
    let pool = startup::open_local(&db_path, false)
        .await
        .expect("store initialization must succeed");

    for (id, kind, name) in [
        ("prn_owner_a", "human", "Owner Alpha"),
        ("prn_owner_b", "human", "Owner Beta"),
        ("bot_desk_wire", "bot", "Desk Wire"),
    ] {
        sqlx::query(
            "INSERT INTO principals (id, kind, display_name, created_at)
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

    // Persistent shared room (`room_desk_shared`) where both owners + bot are active members.
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_desk_shared', 'prn_owner_a', 'Shared Desk', ?)",
    )
    .bind(T0)
    .execute(&pool)
    .await
    .expect("seed shared room");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES ('room_desk_shared', 'prn_owner_a', 'owner'),
                ('room_desk_shared', 'prn_owner_b', 'member'),
                ('room_desk_shared', 'bot_desk_wire', 'member')",
    )
    .execute(&pool)
    .await
    .expect("seed shared room members");
    sqlx::query(
        "UPDATE room_privacy_policies
         SET memory_capture_mode = 'suggest_only',
             memory_recall_enabled = 1
         WHERE room_id = 'room_desk_shared'",
    )
    .execute(&pool)
    .await
    .expect("configure shared room policy");

    // Room owned by Owner Beta where Owner Alpha will later be removed.
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_beta_club', 'prn_owner_b', 'Beta Club', ?)",
    )
    .bind(T0)
    .execute(&pool)
    .await
    .expect("seed beta room");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES ('room_beta_club', 'prn_owner_b', 'owner'),
                ('room_beta_club', 'prn_owner_a', 'member')",
    )
    .execute(&pool)
    .await
    .expect("seed beta room members");

    // Temporary room that expires at T_PAST_EXPIRY (before T1).
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_temp_expiring', 'prn_owner_a', 'Temporary Desk', ?)",
    )
    .bind(T0)
    .execute(&pool)
    .await
    .expect("seed temp room");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES ('room_temp_expiring', 'prn_owner_a', 'owner')",
    )
    .execute(&pool)
    .await
    .expect("seed temp room member");
    sqlx::query(
        "UPDATE room_settings
         SET room_kind = 'temporary',
             room_status = 'active',
             backup_excluded = 1,
             durable_memory_enabled = 0,
             expires_at = ?,
             updated_at = ?
         WHERE room_id = 'room_temp_expiring'",
    )
    .bind(T_PAST_EXPIRY)
    .bind(T0)
    .execute(&pool)
    .await
    .expect("configure temp room settings");

    let memory_store = MemoryStore::new(pool.clone(), PolicyMode::Synthetic);
    let lifecycle = MemoryLifecycleStore::new(memory_store.clone());
    TestDb {
        pool,
        memory_store,
        lifecycle,
        root,
    }
}

fn human_caller(id: &str, name: &str, role: PrincipalRole) -> ResolvedCaller {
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
            operation: OperationKind::Write,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: T0_MS,
        })
        .expect("resolve human caller")
        .0
}

fn bot_caller(
    bot_id: &str,
    owner_id: &str,
    room_id: &str,
    run_id: &str,
    role: PrincipalRole,
) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let bot_principal = Principal::new(
        PrincipalId::parse(bot_id).unwrap(),
        PrincipalKind::Bot,
        "Desk Wire",
    )
    .unwrap();
    let owner_principal = Principal::new(
        PrincipalId::parse(owner_id).unwrap(),
        PrincipalKind::Human,
        "Owner Alpha",
    )
    .unwrap();
    let attr = BotActionAttribution::new(
        bot_principal,
        BotId::parse(bot_id).unwrap(),
        owner_principal,
        format!("sess_{bot_id}"),
        role,
        RoomId::parse(room_id).unwrap(),
        BotRunId::parse(run_id).unwrap(),
    )
    .unwrap();
    policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(CallerIdentity::Bot(attr)),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Memory,
            operation: OperationKind::Read,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: T0_MS,
        })
        .expect("resolve bot caller")
        .0
}

#[tokio::test]
async fn correction_creates_superseding_version_updates_fts5_citations_and_preserves_lineage() {
    let db = boot_db("correction-lineage").await;
    let owner = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);
    let bot = bot_caller(
        "bot_desk_wire",
        "prn_owner_a",
        "room_desk_shared",
        "run_suggest_01",
        PrincipalRole::Member,
    );

    // 1. Bot proposes a suggestion and owner explicitly accepts it -> v1 saved memory.
    let suggestion = db
        .memory_store
        .propose_suggestion(
            &bot,
            ProposeSuggestionRequest {
                suggestion_id: Some("sug_alloc_01".to_owned()),
                owner_principal_id: PrincipalId::parse("prn_owner_a").unwrap(),
                proposing_bot_display_name: "Desk Wire".to_owned(),
                origin_evidence_ref: ResourceId::parse("ev_alloc_origin_01").unwrap(),
                proposed_subject: "Target cash buffer".to_owned(),
                proposed_content: "Maintain baseline treasury buffer of 12 percent liquidity."
                    .to_owned(),
                proposed_scope: MemoryScope::RoomShared,
                proposed_room_id: Some(RoomId::parse("room_desk_shared").unwrap()),
                proposed_bot_id: None,
                confidence: 0.85,
                expires_at: None,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("propose suggestion");

    let accepted = db
        .memory_store
        .decide_suggestion(
            &owner,
            &suggestion.suggestion_id,
            DecideSuggestionRequest {
                decision: MemorySuggestionDecisionKind::Accept,
                expected_revision: Revision::new(1).unwrap(),
                override_scope: None,
                override_subject: None,
                override_content: None,
                expires_at: None,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("accept suggestion");
    let v1 = accepted
        .result
        .created_memory
        .expect("accepted suggestion creates v1 memory");
    assert_eq!(v1.version, 1);
    assert_eq!(v1.capture_method, "accepted_bot_suggestion");
    assert_eq!(
        v1.origin_evidence_ref.as_deref(),
        Some("ev_alloc_origin_01")
    );

    // Recall v1 via FTS5 so v1 has an audit trail before correction.
    let recall_v1 = db
        .memory_store
        .recall_memories(
            &bot,
            MemoryRecallRequest {
                query: "treasury buffer liquidity".to_owned(),
                room_id: Some(RoomId::parse("room_desk_shared").unwrap()),
                scope: None,
                limit: Some(10),
                execution_id: Some(BotRunId::parse("run_recall_v1").unwrap()),
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("recall v1");
    assert_eq!(recall_v1.items.len(), 1);
    assert_eq!(recall_v1.items[0].memory.memory_id, v1.memory_id);
    assert_eq!(recall_v1.items[0].citation.version, 1);

    // 2. Owner corrects v1 -> v2 via MemoryLifecycleStore.
    let c1 = db
        .lifecycle
        .correct_memory(
            &owner,
            &v1.memory_id,
            CorrectMemoryRequest {
                new_memory_id: Some("mem_alloc_v2".to_owned()),
                expected_revision: Revision::new(1).unwrap(),
                corrected_subject: None,
                corrected_content: "Maintain revised treasury buffer of 18 percent liquidity."
                    .to_owned(),
                origin_evidence_ref: None,
                expires_at: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("correct v1 -> v2");
    assert_eq!(c1.result.superseded_memory.status, "superseded");
    assert_eq!(
        c1.result
            .superseded_memory
            .superseded_by_memory_id
            .as_deref(),
        Some("mem_alloc_v2")
    );
    assert_eq!(c1.result.current_memory.version, 2);
    assert_eq!(c1.result.current_memory.status, "active");
    assert_eq!(
        c1.result.current_memory.supersedes_memory_id.as_deref(),
        Some(v1.memory_id.as_str())
    );
    assert_eq!(
        c1.result.current_memory.origin_evidence_ref.as_deref(),
        Some("ev_alloc_origin_01"),
        "correction must preserve original provenance when not overridden"
    );

    // 3. Owner corrects v2 -> v3.
    let c2 = db
        .lifecycle
        .correct_memory(
            &owner,
            "mem_alloc_v2",
            CorrectMemoryRequest {
                new_memory_id: Some("mem_alloc_v3".to_owned()),
                expected_revision: Revision::new(1).unwrap(),
                corrected_subject: Some("Target cash liquidity buffer".to_owned()),
                corrected_content: "Maintain final treasury buffer of 22 percent liquidity."
                    .to_owned(),
                origin_evidence_ref: None,
                expires_at: None,
                now: T2.to_owned(),
                timestamp_epoch_ms: T2_MS,
            },
        )
        .await
        .expect("correct v2 -> v3");
    assert_eq!(c2.result.current_memory.version, 3);
    assert_eq!(
        c2.result.current_memory.supersedes_memory_id.as_deref(),
        Some("mem_alloc_v2")
    );

    // 4. Future FTS5 retrieval & citations return ONLY v3; historical v1/v2 do not surface.
    let recall_v3 = db
        .memory_store
        .recall_memories(
            &bot,
            MemoryRecallRequest {
                query: "treasury buffer liquidity".to_owned(),
                room_id: Some(RoomId::parse("room_desk_shared").unwrap()),
                scope: None,
                limit: Some(10),
                execution_id: Some(BotRunId::parse("run_recall_v3").unwrap()),
                now: T2.to_owned(),
                timestamp_epoch_ms: T2_MS,
            },
        )
        .await
        .expect("recall v3");
    assert_eq!(recall_v3.items.len(), 1);
    assert_eq!(recall_v3.items[0].memory.memory_id, "mem_alloc_v3");
    assert_eq!(recall_v3.items[0].memory.version, 3);
    assert_eq!(recall_v3.items[0].citation.memory_id, "mem_alloc_v3");
    assert_eq!(recall_v3.items[0].citation.version, 3);
    assert_eq!(
        recall_v3.items[0].citation.origin_evidence_ref.as_deref(),
        Some("ev_alloc_origin_01")
    );

    // 5. Historical conclusions remain preserved and inspectable via lineage & owner inspection.
    let chain = db
        .lifecycle
        .inspect_lineage(&owner, "mem_alloc_v3", T2, T2_MS)
        .await
        .expect("inspect lineage from v3");
    assert_eq!(chain.root_memory_id, v1.memory_id);
    assert_eq!(chain.current_memory_id, "mem_alloc_v3");
    assert_eq!(chain.versions.len(), 3);
    assert_eq!(chain.versions[0].version, 1);
    assert_eq!(
        chain.versions[0].content,
        "Maintain baseline treasury buffer of 12 percent liquidity."
    );
    assert_eq!(chain.versions[1].version, 2);
    assert_eq!(
        chain.versions[1].content,
        "Maintain revised treasury buffer of 18 percent liquidity."
    );
    assert_eq!(chain.versions[2].version, 3);
    assert_eq!(
        chain.versions[2].content,
        "Maintain final treasury buffer of 22 percent liquidity."
    );
    assert_eq!(chain.edges.len(), 3);
    assert_eq!(chain.edges[0].supersedes_memory_id, None);
    assert_eq!(
        chain.edges[1].supersedes_memory_id.as_deref(),
        Some(v1.memory_id.as_str())
    );
    assert_eq!(
        chain.edges[2].supersedes_memory_id.as_deref(),
        Some("mem_alloc_v2")
    );

    let inspect_v1 = db
        .lifecycle
        .inspect_memory(&owner, &v1.memory_id, T2, T2_MS)
        .await
        .expect("inspect superseded v1");
    assert_eq!(inspect_v1.memory.status, "superseded");
    assert_eq!(inspect_v1.lineage.len(), 3);
    assert!(
        inspect_v1
            .recall_audit
            .iter()
            .any(|a| a.authorization_outcome == "allowed" && a.memory_version == 1),
        "historical recall audit on v1 must remain inspectable"
    );
}

#[tokio::test]
async fn concurrent_conflicting_corrections_fail_closed_with_stale_revision_conflict() {
    let db = boot_db("concurrent-correct").await;
    let owner = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);
    let other = human_caller("prn_owner_b", "Owner Beta", PrincipalRole::Member);
    let bot = bot_caller(
        "bot_desk_wire",
        "prn_owner_a",
        "room_desk_shared",
        "run_bot_01",
        PrincipalRole::Member,
    );

    let created = db
        .memory_store
        .create_memory(
            &owner,
            CreateMemoryRequest {
                memory_id: Some("mem_race_root".to_owned()),
                subject: "Rebalance threshold".to_owned(),
                content: "Trigger review when sector drift exceeds 5 percent.".to_owned(),
                scope: MemoryScope::UserPrivate,
                room_id: None,
                bot_id: None,
                visibility: None,
                origin_evidence_ref: Some(ResourceId::parse("ev_race_01").unwrap()),
                capture_method: None,
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create root memory");
    assert_eq!(created.memory.revision, 1);

    // Fire two concurrent corrections targeting expected_revision = 1.
    let (res_a, res_b) = tokio::join!(
        db.lifecycle.correct_memory(
            &owner,
            "mem_race_root",
            CorrectMemoryRequest {
                new_memory_id: Some("mem_race_v2_a".to_owned()),
                expected_revision: Revision::new(1).unwrap(),
                corrected_subject: None,
                corrected_content: "Trigger review when sector drift exceeds 7 percent.".to_owned(),
                origin_evidence_ref: None,
                expires_at: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        ),
        db.lifecycle.correct_memory(
            &owner,
            "mem_race_root",
            CorrectMemoryRequest {
                new_memory_id: Some("mem_race_v2_b".to_owned()),
                expected_revision: Revision::new(1).unwrap(),
                corrected_subject: None,
                corrected_content: "Trigger review when sector drift exceeds 9 percent.".to_owned(),
                origin_evidence_ref: None,
                expires_at: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        ),
    );

    let (winner, loser) = match (res_a, res_b) {
        (Ok(win), Err(lose)) | (Err(lose), Ok(win)) => (win, lose),
        (Ok(_), Ok(_)) => panic!("both concurrent corrections must never succeed"),
        (Err(e1), Err(e2)) => panic!("one concurrent correction must win: {e1:?} vs {e2:?}"),
    };
    assert_eq!(winner.result.current_memory.version, 2);
    assert_eq!(winner.result.superseded_memory.status, "superseded");
    assert!(
        matches!(
            loser,
            MemoryStoreError::Conflict {
                code: PrivacyConflictCode::StaleRevision,
                ..
            }
        ),
        "conflicting concurrent correction must fail with StaleRevision conflict, got {loser:?}"
    );

    // Bot and non-owner callers fail closed with Unauthorized.
    for unauthorized_caller in [&bot, &other] {
        let err = db
            .lifecycle
            .correct_memory(
                unauthorized_caller,
                &winner.result.current_memory.memory_id,
                CorrectMemoryRequest {
                    new_memory_id: None,
                    expected_revision: Revision::new(1).unwrap(),
                    corrected_subject: None,
                    corrected_content: "Unauthorized overwrite".to_owned(),
                    origin_evidence_ref: None,
                    expires_at: None,
                    now: T2.to_owned(),
                    timestamp_epoch_ms: T2_MS,
                },
            )
            .await
            .expect_err("non-owner or bot cannot correct memory");
        assert!(matches!(err, MemoryStoreError::Unauthorized(_)));
    }
}

#[tokio::test]
async fn recall_exclusion_omits_from_fts5_immediately_while_preserving_inspectable_audit_until_forgotten()
 {
    let db = boot_db("exclude-audit").await;
    let owner = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);

    let saved = db
        .memory_store
        .create_memory(
            &owner,
            CreateMemoryRequest {
                memory_id: Some("mem_excl_01".to_owned()),
                subject: "Tax loss harvesting preference".to_owned(),
                content: "Prefer long-term capital gain lots over short-term wash sales."
                    .to_owned(),
                scope: MemoryScope::UserPrivate,
                room_id: None,
                bot_id: None,
                visibility: None,
                origin_evidence_ref: Some(ResourceId::parse("ev_tax_01").unwrap()),
                capture_method: None,
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create memory");
    assert_eq!(saved.memory.revision, 1);

    // Recall while active -> allowed audit recorded, recall_count = 1.
    let before = db
        .memory_store
        .recall_memories(
            &owner,
            MemoryRecallRequest {
                query: "capital gain wash sales".to_owned(),
                room_id: None,
                scope: None,
                limit: Some(10),
                execution_id: None,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("recall before exclusion");
    assert_eq!(before.items.len(), 1);
    assert_eq!(before.items[0].memory.recall_count, 1);

    // Exclude from future recall.
    let excluded = db
        .lifecycle
        .exclude_from_recall(
            &owner,
            "mem_excl_01",
            Revision::new(1).unwrap(),
            true,
            T1,
            T1_MS,
        )
        .await
        .expect("exclude from recall");
    assert_eq!(excluded.memory.status, "excluded");
    assert!(excluded.memory.excluded_from_recall);
    assert_eq!(excluded.memory.revision, 2);

    // Recall immediately omits the excluded memory.
    let during = db
        .memory_store
        .recall_memories(
            &owner,
            MemoryRecallRequest {
                query: "capital gain wash sales".to_owned(),
                room_id: None,
                scope: None,
                limit: Some(10),
                execution_id: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("recall after exclusion");
    assert!(during.items.is_empty());
    assert_eq!(during.denied_audit_count, 1);

    // Default listing omits excluded; include_excluded=true and inspect_memory preserve full history.
    let default_list = db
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
                query: Some("capital gain".to_owned()),
                limit: Some(10),
                cursor: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("list default");
    assert!(default_list.items.is_empty());

    let inspect = db
        .lifecycle
        .inspect_memory(&owner, "mem_excl_01", T1, T1_MS)
        .await
        .expect("owner can inspect excluded memory");
    assert_eq!(inspect.memory.status, "excluded");
    assert!(inspect.memory.excluded_from_recall);
    assert_eq!(inspect.memory.recall_count, 1);
    assert_eq!(inspect.recall_audit.len(), 2);
    assert!(
        inspect
            .recall_audit
            .iter()
            .any(|a| a.authorization_outcome == "allowed")
    );
    assert!(
        inspect
            .recall_audit
            .iter()
            .any(|a| a.authorization_outcome == "denied")
    );

    // Once forgotten, inspection fails closed with NotFound.
    db.memory_store
        .forget_memory(
            &owner,
            "mem_excl_01",
            ForgetMemoryRequest {
                expected_revision: Some(Revision::new(2).unwrap()),
                now: T2.to_owned(),
                timestamp_epoch_ms: T2_MS,
            },
        )
        .await
        .expect("forget excluded memory");
    let after_forget = db
        .lifecycle
        .inspect_memory(&owner, "mem_excl_01", T2, T2_MS)
        .await
        .expect_err("forgotten memory cannot be inspected");
    assert!(matches!(after_forget, MemoryStoreError::NotFound));
}

#[tokio::test]
async fn canonical_versioned_json_and_markdown_export_excludes_credentials_other_principals_and_forgotten()
 {
    let db = boot_db("canonical-export").await;
    let owner_a = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);
    let owner_b = human_caller("prn_owner_b", "Owner Beta", PrincipalRole::Member);
    let bot = bot_caller(
        "bot_desk_wire",
        "prn_owner_a",
        "room_desk_shared",
        "run_export_01",
        PrincipalRole::Member,
    );

    // Seed Owner A's personal service binding with opaque vault_ref canary.
    sqlx::query(
        "INSERT INTO service_bindings (
             binding_id, owner_principal_id, provider, account_ref, account_label,
             granted_scopes_json, read_only, status, vault_ref, vault_status,
             processing_policy_json, created_at, updated_at
         ) VALUES (
             'bnd_canary_01', 'prn_owner_a', 'portfolio', 'acct_canary_private_77',
             'Primary Brokerage', '[\"portfolio:read\"]', 1, 'connected',
             'vlt_canary_broker_handle_77', 'available',
             '{\"local_only\":true}', ?, ?
         )",
    )
    .bind(T0)
    .bind(T0)
    .execute(&db.pool)
    .await
    .expect("seed service binding canary");

    // Seed conversation message canary (saved memory export must stay distinct from chat history).
    sqlx::query(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, author_principal_id,
             contribution_kind, body, created_at
         ) VALUES (
             'msg_canary_01', 'room_desk_shared', 1, 1, 'prn_owner_a',
             'message', 'CANARY_CONVO_HISTORY_773 never export raw conversation history', ?
         )",
    )
    .bind(T0)
    .execute(&db.pool)
    .await
    .expect("seed message canary");

    // 1. Owner A user_private memory with v1 -> v2 correction.
    db.memory_store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_a_priv_v1".to_owned()),
                subject: "Duration cap".to_owned(),
                content: "Keep bond duration under 5 years.".to_owned(),
                scope: MemoryScope::UserPrivate,
                room_id: None,
                bot_id: None,
                visibility: None,
                origin_evidence_ref: Some(ResourceId::parse("ev_dur_01").unwrap()),
                capture_method: None,
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create mem_a_priv_v1");
    db.lifecycle
        .correct_memory(
            &owner_a,
            "mem_a_priv_v1",
            CorrectMemoryRequest {
                new_memory_id: Some("mem_a_priv_v2".to_owned()),
                expected_revision: Revision::new(1).unwrap(),
                corrected_subject: None,
                corrected_content: "Keep bond duration under 3 years.".to_owned(),
                origin_evidence_ref: None,
                expires_at: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("correct mem_a_priv_v1 -> v2");

    // 2. Owner A user_bot memory whose v1 ancestor is later forgotten (must scrub link).
    db.memory_store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_a_bot_v1_forgotten".to_owned()),
                subject: "CANARY_FORGOTTEN_ANCESTOR_SUBJECT".to_owned(),
                content: "CANARY_FORGOTTEN_ANCESTOR_BODY".to_owned(),
                scope: MemoryScope::UserBot,
                room_id: None,
                bot_id: Some(BotId::parse("bot_desk_wire").unwrap()),
                visibility: None,
                origin_evidence_ref: Some(ResourceId::parse("ev_bot_01").unwrap()),
                capture_method: None,
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create bot v1");
    db.lifecycle
        .correct_memory(
            &owner_a,
            "mem_a_bot_v1_forgotten",
            CorrectMemoryRequest {
                new_memory_id: Some("mem_a_bot_v2_active".to_owned()),
                expected_revision: Revision::new(1).unwrap(),
                corrected_subject: Some("Desk Wire output cadence".to_owned()),
                corrected_content: "Summarize pre-market catalysts in three bullet points."
                    .to_owned(),
                origin_evidence_ref: None,
                expires_at: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("correct bot v1 -> v2");
    db.memory_store
        .forget_memory(
            &owner_a,
            "mem_a_bot_v1_forgotten",
            ForgetMemoryRequest {
                expected_revision: Some(Revision::new(2).unwrap()),
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("forget bot v1 ancestor");

    // 3. Owner A standalone forgotten memory.
    db.memory_store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_a_forgotten_01".to_owned()),
                subject: "CANARY_FORGOTTEN_SECRET_991".to_owned(),
                content: "CANARY_FORGOTTEN_BODY_991 must never export".to_owned(),
                scope: MemoryScope::UserPrivate,
                room_id: None,
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                capture_method: None,
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create forgotten memory");
    db.memory_store
        .forget_memory(
            &owner_a,
            "mem_a_forgotten_01",
            ForgetMemoryRequest {
                expected_revision: Some(Revision::new(1).unwrap()),
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("forget standalone memory");

    // 4. Owner A excluded memory.
    db.memory_store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_a_excluded_01".to_owned()),
                subject: "Paused sector watch".to_owned(),
                content: "Hold off on semiconductor commentary until next quarter.".to_owned(),
                scope: MemoryScope::UserPrivate,
                room_id: None,
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                capture_method: None,
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create excluded memory");
    db.lifecycle
        .exclude_from_recall(
            &owner_a,
            "mem_a_excluded_01",
            Revision::new(1).unwrap(),
            true,
            T1,
            T1_MS,
        )
        .await
        .expect("exclude memory");

    // 5. Owner A expired memory (expires_at = T_PAST_EXPIRY < T2).
    db.memory_store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_a_expired_01".to_owned()),
                subject: "CANARY_EXPIRED_ITEM_444".to_owned(),
                content: "Expired note should not appear in post-expiry export.".to_owned(),
                scope: MemoryScope::UserPrivate,
                room_id: None,
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                capture_method: None,
                confidence: Some(1.0),
                expires_at: Some(T_PAST_EXPIRY.to_owned()),
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create expiring memory");

    // 6. Owner A room_shared memory in active persistent room.
    db.memory_store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_a_room_active".to_owned()),
                subject: "Shared desk benchmark".to_owned(),
                content: "Compare desk returns against equal-weight benchmark.".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_desk_shared").unwrap()),
                bot_id: None,
                visibility: None,
                origin_evidence_ref: Some(ResourceId::parse("ev_room_01").unwrap()),
                capture_method: None,
                confidence: Some(1.0),
                expires_at: Some(T_FUTURE.to_owned()),
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create active room memory");

    // 7. Owner A room_shared memory in a room from which Owner A is later removed.
    db.memory_store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_a_removed_room".to_owned()),
                subject: "CANARY_REMOVED_MEMBER_555".to_owned(),
                content: "Should fail closed after room membership removal.".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_beta_club").unwrap()),
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                capture_method: None,
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create beta club memory");
    sqlx::query(
        "DELETE FROM room_members WHERE room_id = 'room_beta_club' AND principal_id = 'prn_owner_a'",
    )
    .execute(&db.pool)
    .await
    .expect("remove owner_a from beta club");

    // 8. Owner A room_shared memory inside a temporary room that expires before T2.
    sqlx::query(
        "INSERT INTO memories (
             memory_id, owner_principal_id, subject, content, scope, visibility,
             author_principal_id, origin_evidence_ref, capture_method, confidence,
             confirmation_status, status, excluded_from_recall, version, revision,
             policy_version, supersedes_memory_id, superseded_by_memory_id,
             room_id, bot_id, recall_count, expires_at, created_at, updated_at,
             updated_by_principal_id
         ) VALUES (
             'mem_a_expired_temp', 'prn_owner_a', 'CANARY_EXPIRED_TEMP_ROOM_664',
             'Temporary room memory expires with room', 'room_shared', 'room_shared',
             'prn_owner_a', NULL, 'explicit_user_save', 1.0,
             'confirmed', 'active', 0, 1, 1, 1, NULL, NULL,
             'room_temp_expiring', NULL, 0, NULL, ?, ?, 'prn_owner_a'
         )",
    )
    .bind(T0)
    .bind(T0)
    .execute(&db.pool)
    .await
    .expect("seed expired temp room memory");

    // 9. Owner B private AND shared-room memories (must NEVER leak into Owner A's export).
    db.memory_store
        .create_memory(
            &owner_b,
            CreateMemoryRequest {
                memory_id: Some("mem_b_priv_01".to_owned()),
                subject: "CANARY_OTHER_PRINCIPAL_PRIV_882".to_owned(),
                content: "Owner Beta private note".to_owned(),
                scope: MemoryScope::UserPrivate,
                room_id: None,
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                capture_method: None,
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create owner_b private memory");
    db.memory_store
        .create_memory(
            &owner_b,
            CreateMemoryRequest {
                memory_id: Some("mem_b_room_01".to_owned()),
                subject: "CANARY_OTHER_PRINCIPAL_ROOM_883".to_owned(),
                content: "Owner Beta shared room note".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_desk_shared").unwrap()),
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                capture_method: None,
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create owner_b shared room memory");

    // Export 1: Canonical JSON (default excludes superseded & excluded).
    let export_json = db
        .lifecycle
        .export_memories(
            &owner_a,
            ExportMemoriesRequest {
                format: PrivacyExportFormat::Json,
                scopes: None,
                include_superseded: false,
                include_excluded: false,
                now: T2.to_owned(),
                timestamp_epoch_ms: T2_MS,
            },
        )
        .await
        .expect("export canonical json");
    assert_eq!(export_json.schema_version, PRIVACY_EXPORT_SCHEMA_VERSION);
    assert_eq!(export_json.owner_principal_id, "prn_owner_a");
    assert_eq!(export_json.format, PrivacyExportFormat::Json);
    assert_eq!(export_json.markdown_companion, None);
    assert!(export_json.vault_values_excluded);
    assert_eq!(export_json.excluded_forgotten_count, 2);
    assert_eq!(export_json.memory_count, 3);
    let item_ids: Vec<&str> = export_json
        .items
        .iter()
        .map(|i| i.memory_id.as_str())
        .collect();
    assert_eq!(
        item_ids,
        vec!["mem_a_priv_v2", "mem_a_bot_v2_active", "mem_a_room_active"]
    );

    // Forgotten ancestor link on `mem_a_bot_v2_active` must be scrubbed to None!
    let bot_v2 = export_json
        .items
        .iter()
        .find(|i| i.memory_id == "mem_a_bot_v2_active")
        .unwrap();
    assert_eq!(bot_v2.supersedes_memory_id, None);

    // Non-forgotten supersession lineage for `mem_a_priv_v2` preserves v1 -> v2 edges.
    let lineage_ids: Vec<&str> = export_json
        .lineage
        .iter()
        .map(|e| e.memory_id.as_str())
        .collect();
    assert!(lineage_ids.contains(&"mem_a_priv_v1"));
    assert!(lineage_ids.contains(&"mem_a_priv_v2"));
    assert!(!lineage_ids.contains(&"mem_a_bot_v1_forgotten"));

    // Canonical JSON serialization is deterministic and contains zero sensitive canaries.
    let canonical_a = render_canonical_export_json(&export_json).expect("render canonical json");
    let export_json_repeat = db
        .lifecycle
        .export_memories(
            &owner_a,
            ExportMemoriesRequest {
                format: PrivacyExportFormat::Json,
                scopes: None,
                include_superseded: false,
                include_excluded: false,
                now: T2.to_owned(),
                timestamp_epoch_ms: T2_MS,
            },
        )
        .await
        .expect("repeat export canonical json");
    assert_eq!(export_json.export_id, export_json_repeat.export_id);
    assert_eq!(
        canonical_a,
        render_canonical_export_json(&export_json_repeat).unwrap()
    );

    let forbidden_canaries = [
        "CANARY_FORGOTTEN_SECRET_991",
        "CANARY_FORGOTTEN_BODY_991",
        "CANARY_FORGOTTEN_ANCESTOR_SUBJECT",
        "CANARY_FORGOTTEN_ANCESTOR_BODY",
        "mem_a_bot_v1_forgotten",
        "mem_a_forgotten_01",
        "CANARY_OTHER_PRINCIPAL_PRIV_882",
        "CANARY_OTHER_PRINCIPAL_ROOM_883",
        "mem_b_priv_01",
        "mem_b_room_01",
        "CANARY_CONVO_HISTORY_773",
        "CANARY_EXPIRED_ITEM_444",
        "CANARY_REMOVED_MEMBER_555",
        "CANARY_EXPIRED_TEMP_ROOM_664",
        "vlt_canary_broker_handle_77",
        "acct_canary_private_77",
    ];
    for canary in forbidden_canaries {
        assert!(
            !canonical_a.contains(canary),
            "canonical JSON export leaked forbidden marker: {canary}"
        );
    }

    // Export 2: JSON + Markdown companion including superseded & excluded.
    let export_md = db
        .lifecycle
        .export_memories(
            &owner_a,
            ExportMemoriesRequest {
                format: PrivacyExportFormat::JsonWithMarkdown,
                scopes: None,
                include_superseded: true,
                include_excluded: true,
                now: T2.to_owned(),
                timestamp_epoch_ms: T2_MS,
            },
        )
        .await
        .expect("export json_with_markdown");
    assert_eq!(export_md.memory_count, 5);
    let md = export_md
        .markdown_companion
        .as_deref()
        .expect("markdown_companion must be populated");
    assert!(md.contains("# TerminalQ Memory Export"));
    assert!(md.contains("## Memories"));
    assert!(md.contains("## Supersession Lineage"));
    assert!(md.contains("Keep bond duration under 5 years."));
    assert!(md.contains("Keep bond duration under 3 years."));
    assert!(md.contains("Paused sector watch"));
    for canary in forbidden_canaries {
        assert!(
            !md.contains(canary),
            "markdown companion leaked forbidden marker: {canary}"
        );
    }

    // Export 3: Scoped export (`user_private` only) isolates counts & items to selected scope.
    let export_scoped = db
        .lifecycle
        .export_memories(
            &owner_a,
            ExportMemoriesRequest {
                format: PrivacyExportFormat::Json,
                scopes: Some(vec![MemoryScope::UserPrivate]),
                include_superseded: false,
                include_excluded: false,
                now: T2.to_owned(),
                timestamp_epoch_ms: T2_MS,
            },
        )
        .await
        .expect("export scoped");
    assert_eq!(export_scoped.memory_count, 1);
    assert_eq!(export_scoped.items[0].memory_id, "mem_a_priv_v2");
    assert_eq!(export_scoped.excluded_forgotten_count, 1);

    // Export 4: Empty Markdown export still emits non-empty Markdown (`minLength: 1`).
    let export_empty_md = db
        .lifecycle
        .export_memories(
            &owner_a,
            ExportMemoriesRequest {
                format: PrivacyExportFormat::JsonWithMarkdown,
                scopes: Some(vec![MemoryScope::RoomBot]),
                include_superseded: false,
                include_excluded: false,
                now: T2.to_owned(),
                timestamp_epoch_ms: T2_MS,
            },
        )
        .await
        .expect("export empty markdown");
    assert_eq!(export_empty_md.memory_count, 0);
    assert!(
        !export_empty_md
            .markdown_companion
            .as_deref()
            .unwrap_or("")
            .is_empty()
    );

    // Bot caller fails closed with Unauthorized.
    let bot_err = db
        .lifecycle
        .export_memories(
            &bot,
            ExportMemoriesRequest {
                format: PrivacyExportFormat::Json,
                scopes: None,
                include_superseded: false,
                include_excluded: false,
                now: T2.to_owned(),
                timestamp_epoch_ms: T2_MS,
            },
        )
        .await
        .expect_err("bot cannot export owner memories");
    assert!(matches!(bot_err, MemoryStoreError::Unauthorized(_)));

    // Validation: empty scopes and duplicate scopes fail closed.
    let empty_err = db
        .lifecycle
        .export_memories(
            &owner_a,
            ExportMemoriesRequest {
                format: PrivacyExportFormat::Json,
                scopes: Some(Vec::new()),
                include_superseded: false,
                include_excluded: false,
                now: T2.to_owned(),
                timestamp_epoch_ms: T2_MS,
            },
        )
        .await
        .expect_err("empty scopes must fail validation");
    assert!(matches!(empty_err, MemoryStoreError::Validation(_)));

    let dup_err = db
        .lifecycle
        .export_memories(
            &owner_a,
            ExportMemoriesRequest {
                format: PrivacyExportFormat::Json,
                scopes: Some(vec![MemoryScope::UserPrivate, MemoryScope::UserPrivate]),
                include_superseded: false,
                include_excluded: false,
                now: T2.to_owned(),
                timestamp_epoch_ms: T2_MS,
            },
        )
        .await
        .expect_err("duplicate scopes must fail validation");
    assert!(matches!(dup_err, MemoryStoreError::Validation(_)));
}
