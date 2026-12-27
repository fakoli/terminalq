//! TDD suite for cross-owner memory recall isolation (`TQ-127`, R005).
//!
//! Proves that `MemoryStore::recall_memories` scopes SQL/FTS5 candidates
//! strictly to the caller's owned memories and active room memberships BEFORE
//! any post-filtering or denied-audit counting, eliminating cross-owner
//! `denied_audit_count` oracles and victim audit-table bloat while preserving
//! authorized-scope recall and authorized-scope denial audits.

#![forbid(unsafe_code)]

use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::memory::{MemoryScope, MemoryVisibility};
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyMode,
    PolicyService, PrincipalRole, ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::RoomId;
use terminalq_store::memory_store::{
    CorrectMemoryRequest, CreateMemoryRequest, MemoryRecallRequest, MemoryStore,
    UpdateMemoryRequest,
};
use terminalq_store::startup;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

const T0: &str = "2026-01-15T14:00:00Z";
const T0_MS: u64 = 1_768_485_600_000;
const T_PAST_EXPIRY: &str = "2026-01-15T14:05:00Z";
const T1: &str = "2026-01-15T14:10:00Z";
const T1_MS: u64 = 1_768_486_200_000;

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
        "terminalq-store-memory-isolation-{label}-{}-{seq}",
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
        ("prn_peer_c", "human", "Peer Gamma"),
        ("bot_desk_wire", "bot", "Desk Wire"),
        ("bot_risk_desk", "bot", "Risk Desk"),
        ("bot_ungranted", "bot", "Ungranted Bot"),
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

    // Room owned exclusively by Owner Alpha (Owner Beta is NOT a member).
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_alpha_only', 'prn_owner_a', 'Alpha Private Room', ?)",
    )
    .bind(T0)
    .execute(&pool)
    .await
    .expect("seed room_alpha_only");
    sqlx::query(
        "UPDATE room_privacy_policies
         SET memory_capture_mode = 'suggest_only',
             memory_recall_enabled = 1,
             updated_by_principal_id = 'prn_owner_a',
             updated_at = ?
         WHERE room_id = 'room_alpha_only'",
    )
    .bind(T0)
    .execute(&pool)
    .await
    .expect("configure room_alpha_only policy");

    // Shared room where Owner Alpha is owner, Owner Beta is active member, Peer Gamma is invited only.
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_shared_team', 'prn_owner_a', 'Shared Team Room', ?)",
    )
    .bind(T0)
    .execute(&pool)
    .await
    .expect("seed room_shared_team");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES ('room_shared_team', 'prn_owner_a', 'owner'),
                ('room_shared_team', 'prn_owner_b', 'member'),
                ('room_shared_team', 'prn_peer_c', 'member'),
                ('room_shared_team', 'bot_desk_wire', 'member'),
                ('room_shared_team', 'bot_risk_desk', 'member')",
    )
    .execute(&pool)
    .await
    .expect("seed room_shared_team members");
    sqlx::query(
        "UPDATE room_member_details
         SET status = 'invited'
         WHERE room_id = 'room_shared_team' AND principal_id = 'prn_peer_c'",
    )
    .execute(&pool)
    .await
    .expect("mark peer_c invited");
    sqlx::query(
        "UPDATE room_privacy_policies
         SET memory_capture_mode = 'suggest_only',
             memory_recall_enabled = 1,
             updated_by_principal_id = 'prn_owner_a',
             updated_at = ?
         WHERE room_id = 'room_shared_team'",
    )
    .bind(T0)
    .execute(&pool)
    .await
    .expect("configure room_shared_team policy");

    let store = MemoryStore::new(pool.clone(), PolicyMode::Synthetic);
    TestDb { pool, store, root }
}

fn bot_caller(
    bot_id: &str,
    bot_name: &str,
    initiating_user_id: &str,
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
    let user_principal = Principal::new(
        PrincipalId::parse(initiating_user_id).unwrap(),
        PrincipalKind::Human,
        "Initiating User",
    )
    .unwrap();
    let attr = BotActionAttribution::new(
        bot_principal,
        BotId::parse(bot_id).unwrap(),
        user_principal,
        format!("ses_{initiating_user_id}"),
        PrincipalRole::Member,
        RoomId::parse(room_id).unwrap(),
        BotRunId::parse(run_id).unwrap(),
    )
    .unwrap();
    let identity = CallerIdentity::bot_action(attr);
    let (resolved, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(identity),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Memory,
            operation: OperationKind::Read,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: T0_MS,
        })
        .expect("resolve bot caller");
    resolved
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

async fn count_audit_rows_for_owner(pool: &SqlitePool, owner_principal_id: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM memory_recall_audit WHERE owner_principal_id = ?",
    )
    .bind(owner_principal_id)
    .fetch_one(pool)
    .await
    .expect("count audit rows")
}

#[tokio::test]
async fn cross_owner_private_memory_search_has_zero_rows_zero_audits_and_zero_oracle() {
    let db = boot_db("private_oracle").await;
    let owner_a = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);
    let owner_b = human_caller("prn_owner_b", "Owner Beta", PrincipalRole::Owner);

    // Baseline probe by Principal B when Principal A has 0 matching private memories.
    let probe_before = db
        .store
        .recall_memories(
            &owner_b,
            MemoryRecallRequest {
                query: "zirconium_vault_991".to_owned(),
                room_id: None,
                scope: None,
                limit: Some(20),
                execution_id: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("baseline recall as owner_b");
    assert!(probe_before.items.is_empty());
    assert_eq!(probe_before.denied_audit_count, 0);
    assert_eq!(count_audit_rows_for_owner(&db.pool, "prn_owner_a").await, 0);

    // Seed Principal A with 100 user_private memories + 1 user_bot memory matching the token.
    for idx in 0..100 {
        db.store
            .create_memory(
                &owner_a,
                CreateMemoryRequest {
                    memory_id: Some(format!("mem_a_priv_{idx:03}")),
                    subject: format!("Private secret {idx}"),
                    content: format!("Confidential zirconium_vault_991 allocation {idx}"),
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
            .expect("seed owner_a private memory");
    }
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_a_user_bot_001".to_owned()),
                subject: "User bot secret".to_owned(),
                content: "Personal bot note mentioning zirconium_vault_991".to_owned(),
                scope: MemoryScope::UserBot,
                room_id: None,
                bot_id: Some(BotId::parse("bot_desk_wire").unwrap()),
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
        .expect("seed owner_a user_bot memory");

    // Probe again as Principal B: response and audit table must be completely indistinguishable.
    let probe_after = db
        .store
        .recall_memories(
            &owner_b,
            MemoryRecallRequest {
                query: "zirconium_vault_991".to_owned(),
                room_id: None,
                scope: None,
                limit: Some(20),
                execution_id: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("cross-owner recall as owner_b");
    assert!(probe_after.items.is_empty());
    assert_eq!(
        probe_after.denied_audit_count, probe_before.denied_audit_count,
        "denied_audit_count must not differ whether Principal A has 0 or 101 matching memories"
    );
    assert_eq!(probe_after.denied_audit_count, 0);
    assert_eq!(
        count_audit_rows_for_owner(&db.pool, "prn_owner_a").await,
        0,
        "cross-owner recall must insert zero rows into memory_recall_audit for Principal A"
    );

    // Owner A still recalls their own private memories cleanly.
    let owner_a_recall = db
        .store
        .recall_memories(
            &owner_a,
            MemoryRecallRequest {
                query: "zirconium_vault_991".to_owned(),
                room_id: None,
                scope: None,
                limit: Some(5),
                execution_id: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("owner_a self recall");
    assert_eq!(owner_a_recall.items.len(), 5);
    assert_eq!(owner_a_recall.denied_audit_count, 0);
}

#[tokio::test]
async fn non_member_removed_member_invited_member_and_restricted_room_memories_never_leak() {
    let db = boot_db("room_isolation").await;
    let owner_a = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);
    let owner_b = human_caller("prn_owner_b", "Owner Beta", PrincipalRole::Member);
    let peer_c = human_caller("prn_peer_c", "Peer Gamma", PrincipalRole::Member);

    // 1. Room memory in `room_alpha_only` (Owner Beta is NOT a member).
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_alpha_room_01".to_owned()),
                subject: "Alpha desk rule".to_owned(),
                content: "Secret obsidian_ledger_773 threshold".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_alpha_only").unwrap()),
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
        .expect("seed alpha room memory");

    // 2. Restricted (owner-only) memory inside `room_shared_team` where Owner Beta IS an active member.
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_shared_restricted_01".to_owned()),
                subject: "Owner restricted note".to_owned(),
                content: "Restricted obsidian_ledger_773 note".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_shared_team").unwrap()),
                bot_id: None,
                visibility: Some(MemoryVisibility::Restricted),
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
        .expect("seed restricted room memory");

    for room_filter in [
        None,
        Some(RoomId::parse("room_alpha_only").unwrap()),
        Some(RoomId::parse("room_shared_team").unwrap()),
    ] {
        let probe = db
            .store
            .recall_memories(
                &owner_b,
                MemoryRecallRequest {
                    query: "obsidian_ledger_773".to_owned(),
                    room_id: room_filter,
                    scope: None,
                    limit: Some(10),
                    execution_id: None,
                    now: T1.to_owned(),
                    timestamp_epoch_ms: T1_MS,
                },
            )
            .await
            .expect("probe unauthorized/restricted room memories");
        assert!(probe.items.is_empty());
        assert_eq!(probe.denied_audit_count, 0);
    }
    assert_eq!(count_audit_rows_for_owner(&db.pool, "prn_owner_a").await, 0);

    // 3. Normal `room_shared` memory in `room_shared_team`.
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_shared_active_01".to_owned()),
                subject: "Shared team briefing".to_owned(),
                content: "Agreed emerald_brief_552 policy".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_shared_team").unwrap()),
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
        .expect("seed shared active room memory");

    // Active member Owner Beta recalls it cleanly.
    let active_recall = db
        .store
        .recall_memories(
            &owner_b,
            MemoryRecallRequest {
                query: "emerald_brief_552".to_owned(),
                room_id: Some(RoomId::parse("room_shared_team").unwrap()),
                scope: None,
                limit: Some(10),
                execution_id: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("active member recall");
    assert_eq!(active_recall.items.len(), 1);
    assert_eq!(
        active_recall.items[0].memory.memory_id,
        "mem_shared_active_01"
    );
    assert_eq!(active_recall.denied_audit_count, 0);
    let audits_after_active = count_audit_rows_for_owner(&db.pool, "prn_owner_a").await;
    assert_eq!(audits_after_active, 1);

    // Invited (non-active) Peer Gamma sees 0 items, 0 denied_audit_count, 0 new audit rows.
    let invited_probe = db
        .store
        .recall_memories(
            &peer_c,
            MemoryRecallRequest {
                query: "emerald_brief_552".to_owned(),
                room_id: None,
                scope: None,
                limit: Some(10),
                execution_id: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("invited member probe");
    assert!(invited_probe.items.is_empty());
    assert_eq!(invited_probe.denied_audit_count, 0);
    assert_eq!(
        count_audit_rows_for_owner(&db.pool, "prn_owner_a").await,
        audits_after_active
    );

    // Mark Owner Beta removed from `room_shared_team`: immediate isolation with zero audit oracle.
    sqlx::query(
        "UPDATE room_member_details
         SET status = 'removed', removed_at = ?
         WHERE room_id = 'room_shared_team' AND principal_id = 'prn_owner_b'",
    )
    .bind(T1)
    .execute(&db.pool)
    .await
    .expect("remove owner_b from shared room");

    let removed_probe = db
        .store
        .recall_memories(
            &owner_b,
            MemoryRecallRequest {
                query: "emerald_brief_552".to_owned(),
                room_id: Some(RoomId::parse("room_shared_team").unwrap()),
                scope: None,
                limit: Some(10),
                execution_id: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("removed member probe");
    assert!(removed_probe.items.is_empty());
    assert_eq!(removed_probe.denied_audit_count, 0);
    assert_eq!(
        count_audit_rows_for_owner(&db.pool, "prn_owner_a").await,
        audits_after_active
    );
}

#[tokio::test]
async fn authorized_owner_excluded_and_room_policy_denials_still_record_audit_rows() {
    let db = boot_db("authorized_denials").await;
    let owner_a = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);
    let owner_b = human_caller("prn_owner_b", "Owner Beta", PrincipalRole::Member);

    // 1. Owner-excluded private memory recalled by its own owner still records 1 denied audit.
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_excl_owner_01".to_owned()),
                subject: "Owner excluded memo".to_owned(),
                content: "Hold sapphire_excluded_104 out of recall".to_owned(),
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
        .expect("seed excluded private memory");
    db.store
        .update_memory(
            &owner_a,
            "mem_excl_owner_01",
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
        .expect("exclude private memory");

    let excluded_recall = db
        .store
        .recall_memories(
            &owner_a,
            MemoryRecallRequest {
                query: "sapphire_excluded_104".to_owned(),
                room_id: None,
                scope: None,
                limit: Some(10),
                execution_id: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("owner recall of excluded memory");
    assert!(excluded_recall.items.is_empty());
    assert_eq!(excluded_recall.denied_audit_count, 1);

    let excl_audits = db
        .store
        .list_recall_audits(&owner_a, Some("mem_excl_owner_01"), Some(10))
        .await
        .expect("list excluded audits");
    assert_eq!(excl_audits.len(), 1);
    assert_eq!(excl_audits[0].authorization_outcome, "denied");

    // 2. Room-policy disabled denial for an authorized active room member still records 1 denied audit.
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_room_policy_01".to_owned()),
                subject: "Shared policy memo".to_owned(),
                content: "Room amber_policy_209 guidance".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_shared_team").unwrap()),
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
        .expect("seed room policy memory");

    sqlx::query(
        "UPDATE room_privacy_policies
         SET memory_recall_enabled = 0,
             updated_by_principal_id = 'prn_owner_a',
             updated_at = ?
         WHERE room_id = 'room_shared_team'",
    )
    .bind(T1)
    .execute(&db.pool)
    .await
    .expect("disable recall in room_shared_team");

    let policy_denied = db
        .store
        .recall_memories(
            &owner_b,
            MemoryRecallRequest {
                query: "amber_policy_209".to_owned(),
                room_id: Some(RoomId::parse("room_shared_team").unwrap()),
                scope: None,
                limit: Some(10),
                execution_id: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("active member recall when room policy disables recall");
    assert!(policy_denied.items.is_empty());
    assert_eq!(policy_denied.denied_audit_count, 1);

    let room_audits = db
        .store
        .list_recall_audits(&owner_a, Some("mem_room_policy_01"), Some(10))
        .await
        .expect("list room policy audits");
    assert_eq!(room_audits.len(), 1);
    assert_eq!(room_audits[0].authorization_outcome, "denied");
}

#[tokio::test]
async fn bot_caller_cross_room_and_other_bot_memories_never_leak_or_write_victim_audits() {
    let db = boot_db("bot_isolation").await;
    let owner_a = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);

    // Second shared room where BOTH Owner Alpha and Owner Beta (plus bot_desk_wire) are members,
    // but the bot caller is bound strictly to `room_shared_team` (NOT `room_second_shared`).
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_second_shared', 'prn_owner_a', 'Second Shared Room', ?)",
    )
    .bind(T0)
    .execute(&db.pool)
    .await
    .expect("seed room_second_shared");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES ('room_second_shared', 'prn_owner_a', 'owner'),
                ('room_second_shared', 'prn_owner_b', 'member'),
                ('room_second_shared', 'bot_desk_wire', 'member')",
    )
    .execute(&db.pool)
    .await
    .expect("seed room_second_shared members");
    sqlx::query(
        "UPDATE room_privacy_policies
         SET memory_capture_mode = 'suggest_only',
             memory_recall_enabled = 1,
             updated_by_principal_id = 'prn_owner_a',
             updated_at = ?
         WHERE room_id = 'room_second_shared'",
    )
    .bind(T0)
    .execute(&db.pool)
    .await
    .expect("configure room_second_shared policy");

    // 1. Cross-room memory owned by Owner Alpha in `room_second_shared`.
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_bot_other_room_01".to_owned()),
                subject: "Other room signal".to_owned(),
                content: "Cross-room cobalt_beacon_884 note".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_second_shared").unwrap()),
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
        .expect("seed cross-room memory");

    // 2. Other-bot memory owned by Owner Alpha in `room_shared_team` bound to `bot_risk_desk`.
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_bot_other_bot_01".to_owned()),
                subject: "Risk bot only signal".to_owned(),
                content: "Risk-bot cobalt_beacon_884 directive".to_owned(),
                scope: MemoryScope::RoomBot,
                room_id: Some(RoomId::parse("room_shared_team").unwrap()),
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
        .expect("seed other-bot memory");

    // 3. Authorized `room_shared` memory owned by Owner Alpha in `room_shared_team`.
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_bot_allowed_01".to_owned()),
                subject: "Desk shared guideline".to_owned(),
                content: "Authorized topaz_brief_331 guideline".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_shared_team").unwrap()),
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
        .expect("seed authorized room memory");

    let bot_b_desk = bot_caller(
        "bot_desk_wire",
        "Desk Wire",
        "prn_owner_b",
        "room_shared_team",
        "run_bot_iso_01",
    );

    // Bot searching for other-room / other-bot token sees 0 rows, 0 denied_audit_count, 0 victim audits.
    for room_filter in [None, Some(RoomId::parse("room_shared_team").unwrap())] {
        let probe = db
            .store
            .recall_memories(
                &bot_b_desk,
                MemoryRecallRequest {
                    query: "cobalt_beacon_884".to_owned(),
                    room_id: room_filter,
                    scope: None,
                    limit: Some(10),
                    execution_id: Some(BotRunId::parse("run_bot_iso_01").unwrap()),
                    now: T1.to_owned(),
                    timestamp_epoch_ms: T1_MS,
                },
            )
            .await
            .expect("bot cross-room/other-bot probe");
        assert!(probe.items.is_empty());
        assert_eq!(probe.denied_audit_count, 0);
    }
    assert_eq!(count_audit_rows_for_owner(&db.pool, "prn_owner_a").await, 0);

    // Ungranted bot acting for Owner Beta in `room_shared_team` also gets 0 rows, 0 denied_audit_count, 0 audits.
    let bot_b_ungranted = bot_caller(
        "bot_ungranted",
        "Ungranted Bot",
        "prn_owner_b",
        "room_shared_team",
        "run_bot_iso_02",
    );
    let ungranted_probe = db
        .store
        .recall_memories(
            &bot_b_ungranted,
            MemoryRecallRequest {
                query: "topaz_brief_331".to_owned(),
                room_id: Some(RoomId::parse("room_shared_team").unwrap()),
                scope: None,
                limit: Some(10),
                execution_id: Some(BotRunId::parse("run_bot_iso_02").unwrap()),
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("ungranted bot probe");
    assert!(ungranted_probe.items.is_empty());
    assert_eq!(ungranted_probe.denied_audit_count, 0);
    assert_eq!(count_audit_rows_for_owner(&db.pool, "prn_owner_a").await, 0);

    // Authorized bot acting for Owner Beta in `room_shared_team` recalls the shared memory cleanly.
    let allowed = db
        .store
        .recall_memories(
            &bot_b_desk,
            MemoryRecallRequest {
                query: "topaz_brief_331".to_owned(),
                room_id: Some(RoomId::parse("room_shared_team").unwrap()),
                scope: None,
                limit: Some(10),
                execution_id: Some(BotRunId::parse("run_bot_iso_03").unwrap()),
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("authorized bot recall");
    assert_eq!(allowed.items.len(), 1);
    assert_eq!(allowed.items[0].memory.memory_id, "mem_bot_allowed_01");
    assert_eq!(allowed.denied_audit_count, 0);
}

#[tokio::test]
async fn cross_owner_excluded_superseded_expired_and_expired_temp_room_never_leak() {
    let db = boot_db("lifecycle_isolation").await;
    let owner_a = human_caller("prn_owner_a", "Owner Alpha", PrincipalRole::Owner);
    let owner_b = human_caller("prn_owner_b", "Owner Beta", PrincipalRole::Member);

    // 1. Cross-owner excluded `room_shared` memory in active `room_shared_team`.
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_cross_excl_01".to_owned()),
                subject: "Excluded room note".to_owned(),
                content: "Excluded onyx_phantom_619 entry".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_shared_team").unwrap()),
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
        .expect("seed cross-owner excluded");
    db.store
        .update_memory(
            &owner_a,
            "mem_cross_excl_01",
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
        .expect("exclude cross-owner memory");

    // 2. Cross-owner superseded `room_shared` memory in active `room_shared_team`.
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_cross_sup_v1".to_owned()),
                subject: "Superseded room note".to_owned(),
                content: "Old onyx_phantom_619 version".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_shared_team").unwrap()),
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
        .expect("seed cross-owner superseded v1");
    db.store
        .correct_memory(
            &owner_a,
            "mem_cross_sup_v1",
            CorrectMemoryRequest {
                new_memory_id: Some("mem_cross_sup_v2".to_owned()),
                expected_revision: Revision::new(1).unwrap(),
                corrected_subject: Some("Updated unrelated note".to_owned()),
                corrected_content: "Replaced content without prior token.".to_owned(),
                origin_evidence_ref: None,
                expires_at: None,
                now: T1.to_owned(),
                timestamp_epoch_ms: T1_MS,
            },
        )
        .await
        .expect("supersede cross-owner memory");

    // 3. Cross-owner expired `room_shared` memory in active `room_shared_team`.
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_cross_exp_01".to_owned()),
                subject: "Expired room note".to_owned(),
                content: "Expired onyx_phantom_619 record".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_shared_team").unwrap()),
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
        .expect("seed cross-owner expired memory");

    // 4. Cross-owner memory inside an expired temporary room where Owner Beta is a member.
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_temp_expired', 'prn_owner_a', 'Expired Temp Room', ?)",
    )
    .bind(T0)
    .execute(&db.pool)
    .await
    .expect("seed expired temp room");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES ('room_temp_expired', 'prn_owner_a', 'owner'),
                ('room_temp_expired', 'prn_owner_b', 'member')",
    )
    .execute(&db.pool)
    .await
    .expect("seed expired temp room members");
    sqlx::query(
        "UPDATE room_privacy_policies
         SET memory_capture_mode = 'suggest_only',
             memory_recall_enabled = 1,
             updated_by_principal_id = 'prn_owner_a',
             updated_at = ?
         WHERE room_id = 'room_temp_expired'",
    )
    .bind(T0)
    .execute(&db.pool)
    .await
    .expect("configure temp room policy before expiry");
    db.store
        .create_memory(
            &owner_a,
            CreateMemoryRequest {
                memory_id: Some("mem_cross_temp_01".to_owned()),
                subject: "Temp room note".to_owned(),
                content: "Expired temp room onyx_phantom_619 entry".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(RoomId::parse("room_temp_expired").unwrap()),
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
        .expect("seed temp room memory");
    sqlx::query(
        "UPDATE room_settings
         SET room_kind = 'temporary',
             room_status = 'active',
             backup_excluded = 1,
             durable_memory_enabled = 0,
             expires_at = ?,
             updated_at = ?
         WHERE room_id = 'room_temp_expired'",
    )
    .bind(T_PAST_EXPIRY)
    .bind(T0)
    .execute(&db.pool)
    .await
    .expect("mark temp room expired before T1");

    for room_filter in [
        None,
        Some(RoomId::parse("room_shared_team").unwrap()),
        Some(RoomId::parse("room_temp_expired").unwrap()),
    ] {
        let probe = db
            .store
            .recall_memories(
                &owner_b,
                MemoryRecallRequest {
                    query: "onyx_phantom_619".to_owned(),
                    room_id: room_filter,
                    scope: None,
                    limit: Some(10),
                    execution_id: None,
                    now: T1.to_owned(),
                    timestamp_epoch_ms: T1_MS,
                },
            )
            .await
            .expect("cross-owner lifecycle probe");
        assert!(probe.items.is_empty());
        assert_eq!(
            probe.denied_audit_count, 0,
            "cross-owner excluded/superseded/expired/expired-temp-room memories must not leak denied_audit_count"
        );
    }
    assert_eq!(
        count_audit_rows_for_owner(&db.pool, "prn_owner_a").await,
        0,
        "cross-owner lifecycle denials must write zero rows to victim memory_recall_audit"
    );
}
