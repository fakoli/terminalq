//! Store-level TDD tests for four-scope memory persistence, v6 SQLite triggers,
//! bot `"Remember this?"` suggestions, SQLite FTS5 authorized-before-ranking
//! retrieval, atomic recall auditing and visibility-safe citation projection
//! (`terminalq-04-memory-services:T408`).

#![forbid(unsafe_code)]

use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::memory::{
    MemoryCaptureMethod, MemoryConfirmationStatus, MemoryScope, MemorySuggestionStatus,
    RESTRICTED_CITATION_LABEL, RESTRICTED_CITATION_REASON,
};
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyMode,
    PolicyService, PrincipalRole, ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::memory_store::{
    CorrectMemoryRequest, CreateMemoryRequest, DELETED_CITATION_LABEL, DELETED_CITATION_REASON,
    DecideSuggestionRequest, ForgetMemoryRequest, ListMemoriesFilter, ListSuggestionsFilter,
    MemoryRecallRequest, MemoryStore, MemoryStoreError, MemorySuggestionDecisionKind,
    ProposeSuggestionRequest, UpdateMemoryRequest,
};
use terminalq_store::service_bindings::PrivacyConflictCode;
use terminalq_store::startup;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

const T0: &str = "2026-01-15T14:00:00Z";
const T0_MS: u64 = 1_768_485_600_000;
const T1: &str = "2026-01-15T14:10:00Z";
const T1_MS: u64 = 1_768_486_200_000;
const T_FUTURE: &str = "2026-06-01T00:00:00Z";
const T_PAST_EXPIRY: &str = "2026-01-15T14:05:00Z";

struct TestDb {
    pool: SqlitePool,
    store: MemoryStore,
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
        "terminalq-store-memory-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create temp dir");
    let db_path = root.join("store.sqlite3");
    let pool = startup::open_local(&db_path, false)
        .await
        .expect("store initialization must succeed");

    // Seed human and bot principals plus persistent and temporary rooms.
    for (id, kind, name) in [
        ("prn_owner_a", "human", "Owner Alpha"),
        ("prn_owner_b", "human", "Owner Beta"),
        ("prn_peer_c", "human", "Peer Gamma"),
        ("bot_desk_wire", "bot", "Desk Wire"),
        ("bot_risk_desk", "bot", "Risk Desk"),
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

    // Persistent room with suggest_only capture and recall enabled.
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_night_wire', 'prn_owner_a', 'Night Wire', ?)",
    )
    .bind(T0)
    .execute(&pool)
    .await
    .expect("seed persistent room");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES ('room_night_wire', 'prn_owner_a', 'owner'),
                ('room_night_wire', 'prn_owner_b', 'member'),
                ('room_night_wire', 'bot_desk_wire', 'member'),
                ('room_night_wire', 'bot_risk_desk', 'member')",
    )
    .execute(&pool)
    .await
    .expect("seed room members");
    sqlx::query(
        "UPDATE room_privacy_policies
         SET memory_capture_mode = 'suggest_only',
             memory_recall_enabled = 1,
             updated_by_principal_id = 'prn_owner_a',
             updated_at = ?
         WHERE room_id = 'room_night_wire'",
    )
    .bind(T0)
    .execute(&pool)
    .await
    .expect("configure persistent room privacy policy");

    // Temporary room with disabled durable memory capture.
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_temp_desk', 'prn_owner_a', 'Temp Desk', ?)",
    )
    .bind(T0)
    .execute(&pool)
    .await
    .expect("seed temporary room");
    sqlx::query(
        "UPDATE room_settings
         SET room_kind = 'temporary',
             room_status = 'active',
             backup_excluded = 1,
             durable_memory_enabled = 0,
             expires_at = ?,
             updated_at = ?
         WHERE room_id = 'room_temp_desk'",
    )
    .bind(T_FUTURE)
    .bind(T0)
    .execute(&pool)
    .await
    .expect("seed temporary room settings");
    sqlx::query(
        "UPDATE room_privacy_policies
         SET memory_capture_mode = 'disabled',
             memory_recall_enabled = 0,
             updated_by_principal_id = 'prn_owner_a',
             updated_at = ?
         WHERE room_id = 'room_temp_desk'",
    )
    .bind(T0)
    .execute(&pool)
    .await
    .expect("configure temp room privacy policy");

    let store = MemoryStore::new(pool.clone(), PolicyMode::Synthetic);
    TestDb { pool, store, root }
}

fn human_caller(id: &str, name: &str, role: PrincipalRole) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let principal =
        Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Human, name).unwrap();
    let identity =
        CallerIdentity::authenticated_human(principal, format!("ses_{id}"), role).unwrap();
    let (resolved, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(identity),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Memory,
            operation: OperationKind::Write,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: T0_MS,
        })
        .expect("resolve human caller");
    resolved
}

fn bot_caller(
    bot_id: &str,
    bot_name: &str,
    owner_id: &str,
    room_id: &str,
    run_id: &str,
) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let bot_principal = Principal::new(
        PrincipalId::parse(bot_id).unwrap(),
        PrincipalKind::Bot,
        bot_name,
    )
    .unwrap();
    let owner_principal = Principal::new(
        PrincipalId::parse(owner_id).unwrap(),
        PrincipalKind::Human,
        "Owner",
    )
    .unwrap();
    let attr = BotActionAttribution::new(
        bot_principal,
        BotId::parse(bot_id).unwrap(),
        owner_principal,
        format!("ses_{owner_id}"),
        PrincipalRole::Owner,
        RoomId::parse(room_id).unwrap(),
        BotRunId::parse(run_id).unwrap(),
    )
    .unwrap();
    let (resolved, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(CallerIdentity::Bot(attr)),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Memory,
            operation: OperationKind::Write,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: T0_MS,
        })
        .expect("resolve bot caller");
    resolved
}

#[tokio::test]
async fn four_scope_persistence_and_temporary_room_capture_policy_enforced() {
    let db = boot_db("four_scopes").await;
    let owner_a = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);

    // 1. user_private
    let m1 = db
        .store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_upriv_01".to_owned()),
                subject: "Concentration cap".to_owned(),
                content: "Keep single-name synthetic exposure under 12 percent.".to_owned(),
                scope: MemoryScope::UserPrivate,
                room_id: None,
                bot_id: None,
                visibility: None,
                origin_evidence_ref: Some(ResourceId::parse("evd_filing_001").unwrap()),
                capture_method: Some(MemoryCaptureMethod::ExplicitUserSave),
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create user_private");
    assert_eq!(m1.memory.scope, "user_private");
    assert_eq!(m1.memory.visibility, "owner_private");
    assert_eq!(m1.memory.confirmation_status, "confirmed");
    assert!(m1.event.is_none());

    // 2. user_bot
    let m2 = db
        .store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_ubot_01".to_owned()),
                subject: "Digest format".to_owned(),
                content: "Desk Wire should open with three bulleted risk drivers.".to_owned(),
                scope: MemoryScope::UserBot,
                room_id: None,
                bot_id: Some(BotId::parse("bot_desk_wire").unwrap()),
                visibility: None,
                origin_evidence_ref: None,
                capture_method: None,
                confidence: None,
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create user_bot");
    assert_eq!(m2.memory.scope, "user_bot");
    assert_eq!(m2.memory.bot_id.as_deref(), Some("bot_desk_wire"));

    // 3. room_shared (emits metadata-only memory.updated event)
    let m3 = db
        .store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_rshared_01".to_owned()),
                subject: "Briefing provenance rule".to_owned(),
                content: "Always separate dissent from consensus synthesis.".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
                bot_id: None,
                visibility: None,
                origin_evidence_ref: Some(ResourceId::parse("ctb_0001").unwrap()),
                capture_method: None,
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create room_shared");
    assert_eq!(m3.memory.scope, "room_shared");
    assert_eq!(m3.memory.visibility, "room_shared");
    let evt = m3.event.expect("room_shared emits memory.updated event");
    assert_eq!(evt.event_type(), "memory.updated");
    assert!(
        !evt.payload_json().contains("consensus synthesis"),
        "durable memory.updated event must be metadata-only and never carry memory content"
    );

    // 4. room_bot
    let m4 = db
        .store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_rbot_01".to_owned()),
                subject: "Liquidity threshold".to_owned(),
                content: "Flag runway under five trading sessions.".to_owned(),
                scope: MemoryScope::RoomBot,
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
                bot_id: Some(BotId::parse("bot_risk_desk").unwrap()),
                visibility: None,
                origin_evidence_ref: None,
                capture_method: None,
                confidence: Some(1.0),
                expires_at: Some(T_FUTURE.to_owned()),
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create room_bot");
    assert_eq!(m4.memory.scope, "room_bot");
    assert_eq!(m4.memory.room_id.as_deref(), Some("room_night_wire"));
    assert_eq!(m4.memory.bot_id.as_deref(), Some("bot_risk_desk"));

    // Temporary room with capture_mode = 'disabled' rejects durable saves.
    let err = db
        .store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: None,
                subject: "Temp note".to_owned(),
                content: "Must not persist in disabled temporary room.".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_temp_desk").unwrap()),
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                capture_method: None,
                confidence: None,
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect_err("disabled temporary room must reject durable memory");
    assert!(matches!(
        err,
        MemoryStoreError::Conflict {
            code: PrivacyConflictCode::PolicyChanged,
            ..
        }
    ));
}

#[tokio::test]
async fn bot_non_upgrade_and_non_promotion_enforced_by_store_and_v6_sqlite_triggers() {
    let db = boot_db("triggers").await;
    let owner_a = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);
    let bot_desk = bot_caller(
        "bot_desk_wire",
        "Desk Wire",
        "prn_owner_a",
        "room_night_wire",
        "run_001",
    );

    // Bots cannot create confirmed explicit_user_save memory.
    let err = db
        .store
        .create_memory(
            &bot_desk,
            CreateMemoryRequest {
                memory_id: Some("mem_bot_forbid".to_owned()),
                subject: "Forbidden confirmed".to_owned(),
                content: "Bot tried to save confirmed memory.".to_owned(),
                scope: MemoryScope::UserBot,
                room_id: None,
                bot_id: Some(BotId::parse("bot_desk_wire").unwrap()),
                visibility: None,
                origin_evidence_ref: Some(ResourceId::parse("ctb_001").unwrap()),
                capture_method: Some(MemoryCaptureMethod::ExplicitUserSave),
                confidence: Some(0.9),
                expires_at: None,
                allow_bot_inferred_opt_in: true,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect_err("bot must not create confirmed memory");
    assert!(matches!(err, MemoryStoreError::Unauthorized(_)));

    // Bot creates an inferred user_bot memory when opted in.
    let inferred = db
        .store
        .create_memory(
            &bot_desk,
            CreateMemoryRequest {
                memory_id: Some("mem_bot_inf_01".to_owned()),
                subject: "Preferred currency display".to_owned(),
                content: "Inferred preference for USD notation.".to_owned(),
                scope: MemoryScope::UserBot,
                room_id: None,
                bot_id: Some(BotId::parse("bot_desk_wire").unwrap()),
                visibility: None,
                origin_evidence_ref: Some(ResourceId::parse("ctb_002").unwrap()),
                capture_method: Some(MemoryCaptureMethod::BotInferred),
                confidence: Some(0.72),
                expires_at: None,
                allow_bot_inferred_opt_in: true,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("bot creates inferred memory");
    assert_eq!(inferred.memory.confirmation_status, "inferred");
    assert_eq!(inferred.memory.capture_method, "bot_inferred");

    // Bot cannot upgrade inferred -> confirmed via MemoryStore.
    let upgrade_err = db
        .store
        .update_memory(
            &bot_desk,
            "mem_bot_inf_01",
            UpdateMemoryRequest {
                expected_revision: Revision::new(1).unwrap(),
                excluded_from_recall: None,
                expires_at: None,
                scope: None,
                room_id: None,
                bot_id: None,
                visibility: None,
                confirmation_status: Some(MemoryConfirmationStatus::Confirmed),
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect_err("bot cannot upgrade inferred to confirmed");
    assert!(matches!(upgrade_err, MemoryStoreError::Unauthorized(_)));

    // Bot cannot promote user_bot -> room_shared via MemoryStore.
    let promote_err = db
        .store
        .update_memory(
            &bot_desk,
            "mem_bot_inf_01",
            UpdateMemoryRequest {
                expected_revision: Revision::new(1).unwrap(),
                excluded_from_recall: None,
                expires_at: None,
                scope: Some(MemoryScope::RoomShared),
                room_id: Some(Some(RoomId::parse("room_night_wire").unwrap())),
                bot_id: Some(None),
                visibility: None,
                confirmation_status: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect_err("bot cannot promote private scope to shared");
    assert!(matches!(promote_err, MemoryStoreError::Unauthorized(_)));

    // Direct SQL v6 trigger backstop: bot upgrade inferred -> confirmed MUST abort.
    let sql_upgrade_err = sqlx::query(
        "UPDATE memories
         SET confirmation_status = 'confirmed',
             updated_by_principal_id = 'bot_desk_wire'
         WHERE memory_id = 'mem_bot_inf_01'",
    )
    .execute(&db.pool)
    .await
    .expect_err("SQLite trigger must abort bot inference upgrade");
    assert!(
        sql_upgrade_err
            .to_string()
            .contains("bots cannot upgrade inferred memory")
    );

    // Direct SQL v6 trigger backstop: bot scope promotion MUST abort.
    let sql_promote_err = sqlx::query(
        "UPDATE memories
         SET scope = 'room_shared',
             visibility = 'room_shared',
             room_id = 'room_night_wire',
             bot_id = NULL,
             updated_by_principal_id = 'bot_desk_wire'
         WHERE memory_id = 'mem_bot_inf_01'",
    )
    .execute(&db.pool)
    .await
    .expect_err("SQLite trigger must abort bot scope promotion");
    assert!(
        sql_promote_err
            .to_string()
            .contains("bots cannot upgrade inferred memory")
    );

    // Human owner CAN explicitly confirm and promote to room_shared.
    let updated = db
        .store
        .update_memory(
            &owner_a,
            "mem_bot_inf_01",
            UpdateMemoryRequest {
                expected_revision: Revision::new(1).unwrap(),
                excluded_from_recall: None,
                expires_at: None,
                scope: Some(MemoryScope::RoomShared),
                room_id: Some(Some(RoomId::parse("room_night_wire").unwrap())),
                bot_id: Some(None),
                visibility: None,
                confirmation_status: Some(MemoryConfirmationStatus::Confirmed),
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("owner confirms and promotes");
    assert_eq!(updated.memory.confirmation_status, "confirmed");
    assert_eq!(updated.memory.scope, "room_shared");
    assert_eq!(updated.memory.visibility, "room_shared");
    assert_eq!(updated.memory.revision, 2);
}

#[tokio::test]
async fn bot_suggestions_require_explicit_owner_decision() {
    let db = boot_db("suggestions").await;
    let owner_a = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);
    let owner_b = human_caller("prn_owner_b", "Owner Beta", PrincipalRole::Member);
    let bot_desk = bot_caller(
        "bot_desk_wire",
        "Desk Wire",
        "prn_owner_a",
        "room_night_wire",
        "run_sug_01",
    );

    let suggested = db
        .store
        .propose_suggestion(
            &bot_desk,
            ProposeSuggestionRequest {
                suggestion_id: Some("sug_pref_01".to_owned()),
                owner_principal_id: PrincipalId::parse("prn_owner_a").unwrap(),
                proposing_bot_display_name: "Desk Wire".to_owned(),
                origin_evidence_ref: ResourceId::parse("ctb_010").unwrap(),
                proposed_subject: "Quarterly earnings checklist".to_owned(),
                proposed_content: "Include free cash flow bridge before valuation multiples."
                    .to_owned(),
                proposed_scope: MemoryScope::UserBot,
                proposed_room_id: None,
                proposed_bot_id: Some(BotId::parse("bot_desk_wire").unwrap()),
                confidence: 0.85,
                expires_at: Some(T_FUTURE.to_owned()),
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("propose suggestion");
    assert_eq!(suggested.status, "pending");
    assert_eq!(suggested.revision, 1);

    // Bot cannot self-accept its suggestion.
    let bot_err = db
        .store
        .decide_suggestion(
            &bot_desk,
            "sug_pref_01",
            DecideSuggestionRequest {
                decision: MemorySuggestionDecisionKind::Accept,
                expected_revision: Revision::new(1).unwrap(),
                override_scope: None,
                override_subject: None,
                override_content: None,
                expires_at: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect_err("bot cannot self-accept suggestion");
    assert!(matches!(bot_err, MemoryStoreError::Unauthorized(_)));

    // Foreign human cannot accept owner's suggestion.
    let foreign_err = db
        .store
        .decide_suggestion(
            &owner_b,
            "sug_pref_01",
            DecideSuggestionRequest {
                decision: MemorySuggestionDecisionKind::Accept,
                expected_revision: Revision::new(1).unwrap(),
                override_scope: None,
                override_subject: None,
                override_content: None,
                expires_at: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect_err("foreign human cannot accept owner's suggestion");
    assert!(matches!(foreign_err, MemoryStoreError::Unauthorized(_)));

    // Owner lists pending suggestions.
    let listed = db
        .store
        .list_suggestions(
            &owner_a,
            ListSuggestionsFilter {
                status: Some(MemorySuggestionStatus::Pending),
                room_id: None,
                bot_id: None,
                limit: Some(10),
                cursor: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("list owner suggestions");
    assert_eq!(listed.pending_count, 1);
    assert_eq!(listed.items.len(), 1);

    // Owner accepts with override_scope -> room_shared.
    let accepted = db
        .store
        .decide_suggestion(
            &owner_a,
            "sug_pref_01",
            DecideSuggestionRequest {
                decision: MemorySuggestionDecisionKind::Accept,
                expected_revision: Revision::new(1).unwrap(),
                override_scope: Some(MemoryScope::RoomShared),
                override_subject: Some("Night Wire earnings checklist".to_owned()),
                override_content: None,
                expires_at: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("owner accepts suggestion");
    assert_eq!(accepted.result.suggestion.status, "accepted");
    assert_eq!(accepted.result.suggestion.revision, 2);
    let created = accepted
        .result
        .created_memory
        .expect("accepting creates confirmed memory");
    assert_eq!(created.confirmation_status, "confirmed");
    assert_eq!(created.capture_method, "accepted_bot_suggestion");
    assert_eq!(created.scope, "room_shared");
    assert_eq!(created.subject, "Night Wire earnings checklist");
    assert_eq!(
        accepted.result.suggestion.created_memory_id.as_deref(),
        Some(created.memory_id.as_str())
    );

    // Re-deciding fails closed with 409 StaleRevision.
    let dup_err = db
        .store
        .decide_suggestion(
            &owner_a,
            "sug_pref_01",
            DecideSuggestionRequest {
                decision: MemorySuggestionDecisionKind::Dismiss,
                expected_revision: Revision::new(1).unwrap(),
                override_scope: None,
                override_subject: None,
                override_content: None,
                expires_at: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect_err("duplicate decision must conflict");
    assert!(matches!(
        dup_err,
        MemoryStoreError::Conflict {
            code: PrivacyConflictCode::StaleRevision,
            ..
        }
    ));
}

#[tokio::test]
async fn fts5_authorized_before_ranking_prevents_unauthorized_rows_from_distorting_bm25() {
    let db = boot_db("fts5_bm25_isolation").await;
    let owner_a = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);
    let owner_b = human_caller("prn_owner_b", "Owner Beta", PrincipalRole::Member);
    let bot_desk = bot_caller(
        "bot_desk_wire",
        "Desk Wire",
        "prn_owner_a",
        "room_night_wire",
        "run_bm25_01",
    );
    let bot_risk = bot_caller(
        "bot_risk_desk",
        "Risk Desk",
        "prn_owner_a",
        "room_night_wire",
        "run_bm25_02",
    );

    // Owner A creates two authorized memories that both match "helium" and
    // each carries a distinct secondary term ("cobalt" vs "quartz").
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_rank_01".to_owned()),
                subject: "Helium cobalt mandate".to_owned(),
                content: "Track helium cobalt exposure and quarterly margin drift.".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
                bot_id: None,
                visibility: None,
                origin_evidence_ref: Some(ResourceId::parse("evd_rank_01").unwrap()),
                capture_method: None,
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create mem_rank_01");

    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_rank_02".to_owned()),
                subject: "Helium quartz mandate".to_owned(),
                content: "Track helium quartz exposure with cobalt sensitivity notes.".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
                bot_id: None,
                visibility: None,
                origin_evidence_ref: Some(ResourceId::parse("evd_rank_02").unwrap()),
                capture_method: None,
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create mem_rank_02");

    // Baseline recall BEFORE adding unauthorized/excluded/expired/superseded/deleted noise rows.
    let baseline = db
        .store
        .recall_memories(
            &bot_desk,
            MemoryRecallRequest {
                query: "helium cobalt".to_owned(),
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
                scope: None,
                limit: Some(10),
                execution_id: Some(BotRunId::parse("run_bm25_01").unwrap()),
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("baseline recall");
    assert_eq!(baseline.items.len(), 2);
    assert_eq!(baseline.items[0].memory.memory_id, "mem_rank_01");
    assert_eq!(baseline.items[1].memory.memory_id, "mem_rank_02");
    let baseline_scores: Vec<(String, u64)> = baseline
        .items
        .iter()
        .map(|i| (i.memory.memory_id.clone(), i.bm25_score.to_bits()))
        .collect();

    // Now inject 30+ unauthorized/excluded/expired/superseded/deleted/other-bot
    // memories saturated with "helium cobalt" that would distort global BM25
    // IDF/avgdl if ranking ran on the shared `memories_fts` table.
    for idx in 0..20 {
        db.store
            .create_memory(
                &owner_b,
                CreateMemoryRequest {
                    memory_id: Some(format!("mem_b_priv_{idx:02}")),
                    subject: format!("Helium cobalt private {idx}"),
                    content: "helium cobalt helium cobalt helium cobalt private secret".to_owned(),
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
            .expect("create foreign private noise");
    }

    // Excluded memory owned by owner_a.
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_excluded_01".to_owned()),
                subject: "Helium cobalt excluded".to_owned(),
                content: "helium cobalt excluded from recall".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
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
        .expect("create excluded");
    db.store
        .update_memory(
            &owner_a,
            "mem_excluded_01",
            UpdateMemoryRequest {
                expected_revision: Revision::new(1).unwrap(),
                excluded_from_recall: Some(true),
                expires_at: None,
                scope: None,
                room_id: None,
                bot_id: None,
                visibility: None,
                confirmation_status: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("exclude memory");

    // Expired memory (expires at T_PAST_EXPIRY < T1).
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_expired_01".to_owned()),
                subject: "Helium cobalt expired".to_owned(),
                content: "helium cobalt already expired".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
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
        .expect("create expired");

    // Superseded memory (v1 superseded by v2 that does NOT contain "cobalt").
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_sup_v1".to_owned()),
                subject: "Helium cobalt old version".to_owned(),
                content: "helium cobalt superseded version".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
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
        .expect("create sup v1");
    db.store
        .correct_memory(
            &owner_a,
            "mem_sup_v1",
            CorrectMemoryRequest {
                new_memory_id: Some("mem_sup_v2".to_owned()),
                expected_revision: Revision::new(1).unwrap(),
                corrected_subject: Some("Unrelated silver note".to_owned()),
                corrected_content: "Switched away from older topic.".to_owned(),
                origin_evidence_ref: None,
                expires_at: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("correct sup v1");

    // Forgotten memory.
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_forgotten_01".to_owned()),
                subject: "Helium cobalt forgotten".to_owned(),
                content: "helium cobalt must vanish immediately".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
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
        .expect("create forgotten");
    db.store
        .forget_memory(
            &owner_a,
            "mem_forgotten_01",
            ForgetMemoryRequest {
                expected_revision: Some(Revision::new(1).unwrap()),
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("forget memory");

    // Memory scoped to a DIFFERENT bot (`bot_risk_desk`), unauthorized for `bot_desk_wire`.
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_other_bot_01".to_owned()),
                subject: "Helium cobalt risk bot only".to_owned(),
                content: "helium cobalt restricted to risk desk bot".to_owned(),
                scope: MemoryScope::RoomBot,
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
                bot_id: Some(BotId::parse("bot_risk_desk").unwrap()),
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
        .expect("create other bot memory");

    // Re-run recall for `bot_desk_wire`: scores and order MUST be bit-for-bit identical!
    let after_noise = db
        .store
        .recall_memories(
            &bot_desk,
            MemoryRecallRequest {
                query: "helium cobalt".to_owned(),
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
                scope: None,
                limit: Some(10),
                execution_id: Some(BotRunId::parse("run_bm25_03").unwrap()),
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("after-noise recall");

    let after_scores: Vec<(String, u64)> = after_noise
        .items
        .iter()
        .map(|i| (i.memory.memory_id.clone(), i.bm25_score.to_bits()))
        .collect();
    assert_eq!(
        after_scores, baseline_scores,
        "unauthorized, excluded, expired, superseded, deleted and foreign-bot rows must have zero effect on BM25 scores or rank order"
    );
    assert!(
        after_noise.denied_audit_count >= 4,
        "denied candidates must be audited without surfacing"
    );

    // `bot_risk_desk` DOES see `mem_other_bot_01` in addition to room_shared items.
    let risk_recall = db
        .store
        .recall_memories(
            &bot_risk,
            MemoryRecallRequest {
                query: "helium cobalt".to_owned(),
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
                scope: None,
                limit: Some(10),
                execution_id: Some(BotRunId::parse("run_bm25_02").unwrap()),
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("risk bot recall");
    assert_eq!(risk_recall.items.len(), 3);
    assert!(
        risk_recall
            .items
            .iter()
            .any(|i| i.memory.memory_id == "mem_other_bot_01")
    );
}

#[tokio::test]
async fn atomic_recall_audit_citations_and_restricted_deleted_redaction() {
    let db = boot_db("audit_citations").await;
    let owner_a = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);
    let owner_b = human_caller("prn_owner_b", "Owner Beta", PrincipalRole::Member);
    let peer_c = human_caller("prn_peer_c", "Peer Gamma", PrincipalRole::Reader);
    let bot_desk = bot_caller(
        "bot_desk_wire",
        "Desk Wire",
        "prn_owner_a",
        "room_night_wire",
        "run_audit_01",
    );

    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_priv_secret".to_owned()),
                subject: "Private family trust floor".to_owned(),
                content: "Hold 25 percent liquidity reserve in private synthetic account."
                    .to_owned(),
                scope: MemoryScope::UserPrivate,
                room_id: None,
                bot_id: None,
                visibility: None,
                origin_evidence_ref: Some(ResourceId::parse("evd_priv_01").unwrap()),
                capture_method: None,
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create private memory");

    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_shared_rule".to_owned()),
                subject: "Room citation standard".to_owned(),
                content: "Attach expandable provenance citations to every synthesis claim."
                    .to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
                bot_id: None,
                visibility: None,
                origin_evidence_ref: Some(ResourceId::parse("ctb_shared_01").unwrap()),
                capture_method: None,
                confidence: Some(1.0),
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create shared memory");

    // Bot recalls room_shared memory -> atomic audit + recall_count increment + expandable citation.
    let recalled = db
        .store
        .recall_memories(
            &bot_desk,
            MemoryRecallRequest {
                query: "expandable provenance".to_owned(),
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
                scope: None,
                limit: Some(5),
                execution_id: Some(BotRunId::parse("run_audit_01").unwrap()),
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("bot recall");
    assert_eq!(recalled.items.len(), 1);
    let hit = &recalled.items[0];
    assert_eq!(hit.memory.memory_id, "mem_shared_rule");
    assert_eq!(hit.memory.recall_count, 1);
    assert_eq!(hit.audit.memory_id, "mem_shared_rule");
    assert_eq!(hit.audit.memory_version, 1);
    assert_eq!(hit.audit.consuming_bot_id.as_deref(), Some("bot_desk_wire"));
    assert_eq!(hit.audit.execution_id.as_deref(), Some("run_audit_01"));
    assert_eq!(hit.audit.authorization_outcome, "allowed");
    assert_eq!(hit.audit.policy_version, 1);
    assert_eq!(hit.audit.recalled_at, T1);
    assert_eq!(hit.citation.visibility, "room_shared");
    assert_eq!(
        hit.citation.origin_evidence_ref.as_deref(),
        Some("ctb_shared_01")
    );
    assert_eq!(
        hit.citation.owner_principal_id.as_deref(),
        Some("prn_owner_a")
    );
    assert_eq!(hit.citation.scope.as_deref(), Some("room_shared"));
    assert_eq!(hit.citation.version, 1);
    assert_eq!(hit.citation.recorded_at.as_deref(), Some(T0));

    // Verify audit persisted in `memory_recall_audit` and append-only triggers hold.
    let audits = db
        .store
        .list_recall_audits(&owner_a, Some("mem_shared_rule"), Some(10))
        .await
        .expect("list recall audits");
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].recall_id, hit.audit.recall_id);

    let tamper_err = sqlx::query(
        "UPDATE memory_recall_audit SET authorization_outcome = 'denied' WHERE recall_id = ?",
    )
    .bind(&hit.audit.recall_id)
    .execute(&db.pool)
    .await
    .expect_err("recall audit must be append-only");
    assert!(tamper_err.to_string().contains("append-only"));

    // Citation projection: Owner A sees full private citation; Peer B sees opaque restricted citation.
    let owner_cit = db
        .store
        .project_citation(&owner_a, "mem_priv_secret", "cit_01", T1, T1_MS)
        .await
        .expect("owner citation");
    assert_eq!(owner_cit.visibility, "owner_private");
    assert_eq!(
        owner_cit.subject.as_deref(),
        Some("Private family trust floor")
    );
    assert_eq!(
        owner_cit.origin_evidence_ref.as_deref(),
        Some("evd_priv_01")
    );

    let peer_b_cit = db
        .store
        .project_citation(&owner_b, "mem_priv_secret", "cit_02", T1, T1_MS)
        .await
        .expect("restricted peer citation");
    assert_eq!(peer_b_cit.visibility, "restricted");
    assert_eq!(peer_b_cit.display_label, RESTRICTED_CITATION_LABEL);
    assert_eq!(
        peer_b_cit.redacted_reason.as_deref(),
        Some(RESTRICTED_CITATION_REASON)
    );
    assert!(peer_b_cit.subject.is_none());
    assert!(peer_b_cit.excerpt.is_none());
    assert!(peer_b_cit.owner_principal_id.is_none());
    assert!(peer_b_cit.scope.is_none());
    assert!(peer_b_cit.origin_evidence_ref.is_none());
    assert!(peer_b_cit.recorded_at.is_none());

    // Non-member Peer C also gets restricted placeholder for room_shared memory.
    let peer_c_cit = db
        .store
        .project_citation(&peer_c, "mem_shared_rule", "cit_03", T1, T1_MS)
        .await
        .expect("non-member citation");
    assert_eq!(peer_c_cit.visibility, "restricted");
    assert!(peer_c_cit.subject.is_none());
    assert!(peer_c_cit.excerpt.is_none());

    // After forgetting, even owner gets opaque deleted citation without reconstructing removed content.
    let forget = db
        .store
        .forget_memory(
            &owner_a,
            "mem_priv_secret",
            ForgetMemoryRequest {
                expected_revision: Some(Revision::new(1).unwrap()),
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("forget private memory");
    assert!(forget.result.immediately_unavailable);
    assert!(forget.result.conversation_history_unaffected);
    assert_eq!(forget.result.surfaces.len(), 7);

    let deleted_cit = db
        .store
        .project_citation(&owner_a, "mem_priv_secret", "cit_04", T1, T1_MS)
        .await
        .expect("deleted citation");
    assert_eq!(deleted_cit.visibility, "deleted");
    assert_eq!(deleted_cit.display_label, DELETED_CITATION_LABEL);
    assert_eq!(
        deleted_cit.redacted_reason.as_deref(),
        Some(DELETED_CITATION_REASON)
    );
    assert!(deleted_cit.subject.is_none());
    assert!(deleted_cit.excerpt.is_none());
    assert!(deleted_cit.owner_principal_id.is_none());

    // Verify FTS5 index has zero matches for the forgotten content.
    let fts_hits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memories_fts WHERE memories_fts MATCH '\"trust\"'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("fts check");
    assert_eq!(
        fts_hits, 0,
        "forgotten memory must be purged from memories_fts immediately"
    );
}

#[tokio::test]
async fn removed_room_member_immediately_loses_room_shared_memory_access() {
    let db = boot_db("removed_member").await;
    let owner_a = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);
    let member_b = human_caller("prn_owner_b", "Owner Beta", PrincipalRole::Member);

    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_room_acl_01".to_owned()),
                subject: "Shared room discipline".to_owned(),
                content: "Review downside scenarios before consensus lock.".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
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
        .expect("create room_shared");

    // Member B can read before removal.
    let before = db
        .store
        .list_memories(
            &member_b,
            ListMemoriesFilter {
                scope: Some(MemoryScope::RoomShared),
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
                bot_id: None,
                confirmation_status: None,
                include_excluded: false,
                include_superseded: false,
                query: Some("downside".to_owned()),
                limit: Some(10),
                cursor: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("member B lists room_shared");
    assert_eq!(before.items.len(), 1);

    // Remove Member B from room.
    sqlx::query(
        "DELETE FROM room_members WHERE room_id = 'room_night_wire' AND principal_id = 'prn_owner_b'",
    )
    .execute(&db.pool)
    .await
    .expect("remove member B");

    // Member B immediately sees 0 results and restricted citation.
    let after = db
        .store
        .list_memories(
            &member_b,
            ListMemoriesFilter {
                scope: Some(MemoryScope::RoomShared),
                room_id: Some(RoomId::parse("room_night_wire").unwrap()),
                bot_id: None,
                confirmation_status: None,
                include_excluded: false,
                include_superseded: false,
                query: Some("downside".to_owned()),
                limit: Some(10),
                cursor: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("removed member B search");
    assert_eq!(after.items.len(), 0);

    let get_err = db
        .store
        .get_memory(&member_b, "mem_room_acl_01", T1, T1_MS)
        .await
        .expect_err("removed member cannot inspect room_shared memory");
    assert!(matches!(get_err, MemoryStoreError::Unauthorized(_)));
}
