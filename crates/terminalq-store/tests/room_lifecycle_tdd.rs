//! Durable store TDD tests for private room lifecycle, temporary-room expiry
//! purge, renewal, promotion and archive (`terminalq-02-rooms:T204`).

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{
    DEFAULT_TEMPORARY_TTL_HOURS, MAX_TEMPORARY_PURGE_WITHIN_MINUTES, RoomExecutionLimits, RoomKind,
    RoomReplyPolicy, RoomReplyPolicyMode, TemporaryRoomTombstone,
};
use terminalq_store::room_lifecycle::{
    ArchiveRoomCommand, CreateRoomCommand, DEFAULT_EXPIRY_POLICY_REASON, PromoteRoomCommand,
    RenewRoomCommand, RoomConflictCode, RoomLifecycleError, RoomLifecycleStore, RoomProfile,
    UpdateRoomCommand, is_contract_identifier, preview_temporary_room_retention,
};
use terminalq_store::startup;

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "terminalq-room-lifecycle-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create test dir");
        Self(path)
    }

    fn db_path(&self) -> PathBuf {
        self.0.join("store.sqlite3")
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn open_seeded_store(path: &Path) -> RoomLifecycleStore {
    let pool = startup::open_local(path, false)
        .await
        .expect("open v5 sqlite store");
    sqlx::raw_sql(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner_human', 'human', 'Desk Owner', '2026-01-10T09:00:00Z'),
             ('prn_member_human', 'human', 'Invited Reviewer', '2026-01-10T09:00:00Z'),
             ('prn_outsider_human', 'human', 'Outsider Human', '2026-01-10T09:00:00Z'),
             ('prn_quill_bot', 'bot', 'QUILL', '2026-01-10T09:00:00Z'),
             ('prn_vigil_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z');",
    )
    .execute(&pool)
    .await
    .expect("seed principals");
    RoomLifecycleStore::new(pool)
}

fn pid(raw: &str) -> PrincipalId {
    PrincipalId::parse(raw).expect("valid principal id")
}

fn key(raw: &str) -> IdempotencyKey {
    IdempotencyKey::parse(raw).expect("valid idempotency key")
}

#[tokio::test]
async fn persistent_room_create_reopen_after_restart_idempotency_and_optimistic_concurrency() {
    let dir = TestDir::new("persistent-crud");
    let db_path = dir.db_path();
    let store = open_seeded_store(&db_path).await;

    let initial_limits =
        RoomExecutionLimits::new(1, 3, 2, 8, 24, 64_000, 45).expect("valid limits");
    let reply_policy = RoomReplyPolicy::new(
        RoomReplyPolicyMode::CoordinatorOptIn,
        Some(pid("prn_quill_bot")),
        true,
        true,
    )
    .expect("valid coordinator policy");

    let create_cmd = CreateRoomCommand {
        actor_principal_id: pid("prn_owner_human"),
        title: "Earnings Desk".to_owned(),
        purpose: Some("Compare filings and exposure dispatches.".to_owned()),
        profile: RoomProfile::NightWire,
        room_kind: RoomKind::Persistent,
        preset_id: Some("preset_earnings".to_owned()),
        initial_bot_principal_ids: vec![pid("prn_quill_bot"), pid("prn_vigil_bot")],
        reply_policy: Some(reply_policy.clone()),
        execution_limits: Some(initial_limits),
        ttl_hours: None,
        acknowledge_temporary_exceptions: false,
        idempotency_key: key("create-room-0001"),
        now: "2026-01-10T09:00:00Z".to_owned(),
    };

    let created = store
        .create_room(create_cmd.clone())
        .await
        .expect("create persistent room");
    assert_eq!(created.room.title, "Earnings Desk");
    assert_eq!(created.room.profile, RoomProfile::NightWire);
    assert_eq!(created.room.owner_principal_id, "prn_owner_human");
    assert_eq!(created.room.revision, 1);
    assert_eq!(created.room.room_role.as_deref(), Some("owner"));
    assert_eq!(
        created.room.purpose.as_deref(),
        Some("Compare filings and exposure dispatches.")
    );
    assert_eq!(created.policy.room_kind, "persistent");
    assert_eq!(created.policy.room_status, "active");
    assert_eq!(created.policy.policy_revision, 0);
    assert!(created.policy.durable_memory_enabled);
    assert!(!created.policy.backup_excluded);
    assert!(!created.policy.shared_human_rooms_enabled);
    assert_eq!(created.policy.expires_at, None);
    assert_eq!(created.policy.archived_at, None);
    assert!(created.policy.temporary_retention.is_none());
    assert_eq!(created.policy.reply_policy.mode, "coordinator_opt_in");
    assert_eq!(
        created
            .policy
            .reply_policy
            .coordinator_principal_id
            .as_deref(),
        Some("prn_quill_bot")
    );
    assert_eq!(created.policy.execution_limits.run_timeout_seconds, 45);
    assert_eq!(created.members.len(), 3);
    assert_eq!(created.watermark.event_seq, 1);

    // Human members never carry bot disclosure; bot members always carry safe disclosure.
    let owner_member = created
        .members
        .iter()
        .find(|m| m.principal_id == "prn_owner_human")
        .expect("owner member");
    assert!(owner_member.bot_disclosure.is_none());
    assert!(owner_member.availability_status.is_none());
    for bot_id in ["prn_quill_bot", "prn_vigil_bot"] {
        let bot = created
            .members
            .iter()
            .find(|m| m.principal_id == bot_id)
            .expect("bot member");
        let disc = bot.bot_disclosure.as_ref().expect("bot disclosure");
        assert!(!disc.personal_resource_access_granted);
        assert!(!disc.private_publish_permission_granted);
        assert_eq!(bot.availability_status.as_deref(), Some("available"));
    }

    // Exact idempotent replay returns the same room without creating duplicates.
    let replayed = store
        .create_room(create_cmd.clone())
        .await
        .expect("idempotent replay");
    assert_eq!(replayed.room.room_id, created.room.room_id);
    assert_eq!(replayed.room.revision, 1);

    // Conflicting idempotency key fails closed with 409 conflicting_idempotency_key.
    let mut conflicting = create_cmd;
    conflicting.title = "Different Room Name".to_owned();
    let err = store
        .create_room(conflicting)
        .await
        .expect_err("conflicting key must fail");
    assert!(matches!(
        err,
        RoomLifecycleError::Conflict {
            code: RoomConflictCode::ConflictingIdempotencyKey
        }
    ));

    // Seed a message and mandate artifact to prove restart persistence.
    let room_id = RoomId::parse(&created.room.room_id).expect("valid room_id");
    sqlx::query(
        "INSERT INTO room_messages ( \
             contribution_id, room_id, room_seq, message_order, author_principal_id, \
             contribution_kind, title, body, summary, created_at \
         ) VALUES ( \
             'ctb_persist_1', ?, 2, 1, 'prn_owner_human', \
             'message', '', 'Check Q4 margin guidance.', 'Check Q4 margin guidance.', '2026-01-10T09:05:00Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("insert room message");
    sqlx::query(
        "INSERT INTO room_mandate_versions ( \
             artifact_id, room_id, version, status, risk_band, horizon, coverage, \
             summary, created_by_principal_id, created_at \
         ) VALUES ( \
             'mnd_persist_1', ?, 1, 'current', 'balanced', '10y', 'us', \
             'Balanced US equity mandate', 'prn_owner_human', '2026-01-10T09:06:00Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("insert mandate artifact");

    // Simulate restart: close pool completely and reopen from disk.
    store.pool().close().await;
    let reopened = open_seeded_store(&db_path).await;

    let fetched = reopened
        .get_room_detail(&pid("prn_owner_human"), &room_id, "2026-01-10T10:00:00Z")
        .await
        .expect("reopen room after restart");
    assert_eq!(fetched.room.room_id, created.room.room_id);
    assert_eq!(fetched.room.title, "Earnings Desk");
    assert_eq!(fetched.members.len(), 3);
    let msg_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM room_messages WHERE room_id = ?")
        .bind(room_id.as_str())
        .fetch_one(reopened.pool())
        .await
        .expect("count messages");
    let mandate_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM room_mandate_versions WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_one(reopened.pool())
            .await
            .expect("count mandates");
    assert_eq!(msg_count, 1);
    assert_eq!(mandate_count, 1);

    // Stale expected_revision returns stale_revision without mutating state.
    let stale_err = reopened
        .update_room(UpdateRoomCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            title: Some("Should Not Persist".to_owned()),
            purpose: None,
            reply_policy: None,
            execution_limits: None,
            expected_revision: 0,
            expected_policy_revision: None,
            idempotency_key: Some(key("update-stale-0001")),
            now: "2026-01-10T10:01:00Z".to_owned(),
        })
        .await
        .expect_err("stale revision must fail");
    assert!(matches!(
        stale_err,
        RoomLifecycleError::Conflict {
            code: RoomConflictCode::StaleRevision
        }
    ));

    // Attempting to raise execution limits above current ceiling fails closed.
    let raised_limits = RoomExecutionLimits::new(1, 3, 2, 10, 24, 64_000, 45).expect("in ceiling");
    let raise_err = reopened
        .update_room(UpdateRoomCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            title: None,
            purpose: None,
            reply_policy: None,
            execution_limits: Some(raised_limits),
            expected_revision: 1,
            expected_policy_revision: Some(0),
            idempotency_key: None,
            now: "2026-01-10T10:02:00Z".to_owned(),
        })
        .await
        .expect_err("raising limits must fail");
    assert!(matches!(raise_err, RoomLifecycleError::Validation(_)));

    // Lowering execution limits and updating title + reply policy succeeds atomically.
    let tightened_limits = RoomExecutionLimits::new(1, 2, 1, 6, 16, 32_000, 30).expect("tighter");
    let updated = reopened
        .update_room(UpdateRoomCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            title: Some("Earnings Desk v2".to_owned()),
            purpose: Some(None),
            reply_policy: Some(RoomReplyPolicy::explicit_only(false, true)),
            execution_limits: Some(tightened_limits),
            expected_revision: 1,
            expected_policy_revision: Some(0),
            idempotency_key: Some(key("update-valid-0001")),
            now: "2026-01-10T10:03:00Z".to_owned(),
        })
        .await
        .expect("valid update");
    assert_eq!(updated.room.title, "Earnings Desk v2");
    assert_eq!(updated.room.purpose, None);
    assert_eq!(updated.room.revision, 2);
    assert_eq!(updated.policy.policy_revision, 1);
    assert_eq!(updated.policy.reply_policy.mode, "explicit_only");
    assert!(!updated.policy.reply_policy.allow_broadcast);
    assert_eq!(
        updated.policy.execution_limits.max_bot_replies_per_message,
        2
    );
    assert_eq!(updated.policy.execution_limits.run_timeout_seconds, 30);
    assert_eq!(updated.watermark.event_seq, 2);

    // Non-owner is forbidden from reading or updating.
    assert!(matches!(
        reopened
            .get_room_detail(&pid("prn_outsider_human"), &room_id, "2026-01-10T10:05:00Z")
            .await,
        Err(RoomLifecycleError::Forbidden)
    ));
    assert!(matches!(
        reopened
            .update_room(UpdateRoomCommand {
                room_id: room_id.clone(),
                actor_principal_id: pid("prn_outsider_human"),
                title: Some("Hijack".to_owned()),
                purpose: None,
                reply_policy: None,
                execution_limits: None,
                expected_revision: 2,
                expected_policy_revision: None,
                idempotency_key: None,
                now: "2026-01-10T10:05:00Z".to_owned(),
            })
            .await,
        Err(RoomLifecycleError::Forbidden)
    ));

    reopened.pool().close().await;
}

#[tokio::test]
async fn temporary_room_retention_exceptions_renewal_and_confirmed_promotion() {
    let dir = TestDir::new("temp-renew-promote");
    let store = open_seeded_store(&dir.db_path()).await;

    // 1. Pre-creation retention preview exposes 24h default and D006 exceptions.
    let preview = preview_temporary_room_retention(None).expect("default preview");
    assert_eq!(preview.ttl_hours, DEFAULT_TEMPORARY_TTL_HOURS);
    assert_eq!(
        preview.purge_within_minutes,
        MAX_TEMPORARY_PURGE_WITHIN_MINUTES
    );
    assert!(!preview.durable_memory_enabled);
    assert!(preview.backup_excluded);
    assert!(preview.tombstone_retained);
    assert!(preview.retention_notice.contains("24 hours"));

    // 2. Creating a temporary room without explicit acknowledgement fails closed.
    let unacked_err = store
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Scratch Comparison".to_owned(),
            purpose: None,
            profile: RoomProfile::General,
            room_kind: RoomKind::Temporary,
            preset_id: None,
            initial_bot_principal_ids: Vec::new(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: key("temp-unacked-0001"),
            now: "2026-01-10T09:00:00Z".to_owned(),
        })
        .await
        .expect_err("must require temporary exception acknowledgement");
    assert!(matches!(unacked_err, RoomLifecycleError::Validation(_)));

    // 3. Confirmed temporary room creation defaults to 24h TTL, memory off, backup excluded.
    let temp = store
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Scratch Comparison".to_owned(),
            purpose: Some("Compare independent specialist takes.".to_owned()),
            profile: RoomProfile::General,
            room_kind: RoomKind::Temporary,
            preset_id: None,
            initial_bot_principal_ids: vec![pid("prn_quill_bot")],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: true,
            idempotency_key: key("temp-create-0001"),
            now: "2026-01-10T09:00:00Z".to_owned(),
        })
        .await
        .expect("create temporary room");
    assert_eq!(temp.policy.room_kind, "temporary");
    assert_eq!(
        temp.policy.expires_at.as_deref(),
        Some("2026-01-11T09:00:00Z")
    );
    assert!(!temp.policy.durable_memory_enabled);
    assert!(temp.policy.backup_excluded);
    let retention = temp
        .policy
        .temporary_retention
        .as_ref()
        .expect("temporary retention present");
    assert_eq!(retention.ttl_hours, 24);
    assert_eq!(retention.purge_within_minutes, 60);
    assert!(retention.tombstone_retained);

    let room_id = RoomId::parse(&temp.room.room_id).expect("room_id");

    // 4. Renewing before expiry extends deadline by 12h.
    let renewed = store
        .renew_room(RenewRoomCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            extend_hours: 12,
            expected_revision: 1,
            idempotency_key: Some(key("temp-renew-0001")),
            now: "2026-01-11T08:00:00Z".to_owned(),
        })
        .await
        .expect("renew before expiry");
    assert_eq!(renewed.room.revision, 2);
    assert_eq!(renewed.policy.policy_revision, 1);
    assert_eq!(
        renewed.policy.expires_at.as_deref(),
        Some("2026-01-11T21:00:00Z")
    );

    // 5. Promotion without explicit owner confirmation fails closed.
    let unconfirmed_promote = store
        .promote_room(PromoteRoomCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            confirm_promotion: false,
            enable_durable_memory: Some(true),
            retained_content_ids: None,
            retained_memory_scope: None,
            audience_scope: None,
            retention_policy: None,
            expected_revision: 2,
            idempotency_key: None,
            now: "2026-01-11T10:00:00Z".to_owned(),
        })
        .await
        .expect_err("promotion requires explicit confirmation");
    assert!(matches!(
        unconfirmed_promote,
        RoomLifecycleError::Validation(_)
    ));

    // 6. Confirmed promotion transitions room to persistent and removes expiry.
    let promoted = store
        .promote_room(PromoteRoomCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            confirm_promotion: true,
            enable_durable_memory: Some(true),
            retained_content_ids: None,
            retained_memory_scope: Some("room_shared".to_owned()),
            audience_scope: Some("owner_only".to_owned()),
            retention_policy: Some("room_lifetime".to_owned()),
            expected_revision: 2,
            idempotency_key: Some(key("temp-promote-0001")),
            now: "2026-01-11T10:05:00Z".to_owned(),
        })
        .await
        .expect("promote temporary room");
    assert_eq!(promoted.room.revision, 3);
    assert_eq!(promoted.policy.policy_revision, 2);
    assert_eq!(promoted.policy.room_kind, "persistent");
    assert_eq!(promoted.policy.expires_at, None);
    assert!(promoted.policy.temporary_retention.is_none());
    assert!(!promoted.policy.backup_excluded);
    assert!(promoted.policy.durable_memory_enabled);

    // Sweep after old expiry leaves promoted persistent room untouched.
    let swept = store
        .sweep_expired_temporary_rooms("2026-01-12T12:00:00Z")
        .await
        .expect("sweep after promotion");
    assert!(swept.is_empty());
    let still_active = store
        .get_room_detail(&pid("prn_owner_human"), &room_id, "2026-01-12T12:00:00Z")
        .await
        .expect("promoted room stays readable");
    assert_eq!(still_active.policy.room_kind, "persistent");

    // Renewing an already-persistent room fails closed with conflict.
    let renew_persistent = store
        .renew_room(RenewRoomCommand {
            room_id,
            actor_principal_id: pid("prn_owner_human"),
            extend_hours: 6,
            expected_revision: 3,
            idempotency_key: None,
            now: "2026-01-12T12:01:00Z".to_owned(),
        })
        .await
        .expect_err("persistent room cannot be renewed");
    assert!(matches!(
        renew_persistent,
        RoomLifecycleError::Conflict {
            code: RoomConflictCode::RoomReadOnly
        }
    ));

    store.pool().close().await;
}

#[tokio::test]
async fn archive_cancels_active_work_and_invitations_while_preserving_readonly_history_and_authorship()
 {
    let dir = TestDir::new("archive-cancel");
    let store = open_seeded_store(&dir.db_path()).await;

    let created = store
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Quarter Review".to_owned(),
            purpose: Some("Q4 synthesis".to_owned()),
            profile: RoomProfile::General,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: vec![pid("prn_quill_bot"), pid("prn_vigil_bot")],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: key("archive-create-0001"),
            now: "2026-01-10T09:00:00Z".to_owned(),
        })
        .await
        .expect("create room");
    let room_id = RoomId::parse(&created.room.room_id).expect("room_id");

    // Add a human member who authored a message and later departed, plus active
    // turn, active bot run, active handoff and pending invitation.
    sqlx::query(
        "INSERT INTO room_members (room_id, principal_id, role) VALUES (?, 'prn_member_human', 'member')",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("add human member");
    sqlx::query(
        "UPDATE room_member_details SET status = 'removed', removed_at = '2026-01-10T09:30:00Z' \
         WHERE room_id = ? AND principal_id = 'prn_member_human'",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("mark member removed");
    sqlx::query(
        "INSERT INTO room_messages ( \
             contribution_id, room_id, room_seq, message_order, author_principal_id, \
             contribution_kind, title, body, summary, created_at \
         ) VALUES ( \
             'ctb_authored_1', ?, 2, 1, 'prn_member_human', \
             'message', '', 'Departed member note.', 'Departed member note.', '2026-01-10T09:10:00Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed authored message");
    sqlx::query(
        "INSERT INTO room_turns ( \
             turn_id, room_id, initiator_principal_id, trigger_contribution_id, root_contribution_id, \
             status, input_cutoff_seq, policy_revision, roster_revision, planned_bot_principal_ids_json, \
             max_bot_replies, max_handoff_hops, max_runs, max_tool_calls, token_budget, run_timeout_seconds, \
             created_at, updated_at \
         ) VALUES ( \
             'trn_active_1', ?, 'prn_owner_human', 'ctb_authored_1', 'ctb_authored_1', \
             'running', 2, 0, 0, '[\"prn_quill_bot\"]', 3, 2, 6, 16, 32000, 60, \
             '2026-01-10T09:11:00Z', '2026-01-10T09:11:00Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed active turn");
    sqlx::query(
        "INSERT INTO room_bot_runs ( \
             run_id, turn_id, room_id, bot_principal_id, status, revision, execution_generation, \
             hop_depth, input_cutoff_seq, started_at, created_at \
         ) VALUES ( \
             'run_active_1', 'trn_active_1', ?, 'prn_quill_bot', 'running', 1, 1, \
             0, 2, '2026-01-10T09:11:01Z', '2026-01-10T09:11:00Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed active bot run");
    sqlx::query(
        "INSERT INTO room_handoffs ( \
             handoff_id, turn_id, room_id, requester_principal_id, target_principal_id, \
             task, parent_run_id, originating_message_id, hop_depth, status, created_at \
         ) VALUES ( \
             'hnd_active_1', 'trn_active_1', ?, 'prn_quill_bot', 'prn_vigil_bot', \
             'Check exposure', 'run_active_1', 'ctb_authored_1', 1, 'accepted', '2026-01-10T09:11:02Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed active handoff");
    sqlx::query(
        "INSERT INTO room_invitations ( \
             invitation_id, room_id, invitation_code, invitee_principal_id, invited_by_principal_id, \
             room_role, status, revision, history_mode, history_visible_from_seq, \
             history_boundary_summary, included_context_summary, owner_confirmed_disclosure, \
             created_at, expires_at \
         ) VALUES ( \
             'inv_pending_1', ?, 'InviteCode1234', 'prn_outsider_human', 'prn_owner_human', \
             'viewer', 'pending', 1, 'future_only', 2, \
             'Future messages only', 'Future messages only', 0, \
             '2026-01-10T09:12:00Z', '2026-01-11T09:12:00Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed pending invitation");

    let archive_cmd = ArchiveRoomCommand {
        room_id: room_id.clone(),
        actor_principal_id: pid("prn_owner_human"),
        reason: Some("Quarter closed".to_owned()),
        expected_revision: 1,
        idempotency_key: Some(key("archive-room-0001")),
        now: "2026-01-10T10:00:00Z".to_owned(),
    };

    let archived = store
        .archive_room(archive_cmd.clone())
        .await
        .expect("archive room");
    assert_eq!(archived.room.revision, 2);
    assert_eq!(archived.policy.room_status, "archived");
    assert_eq!(
        archived.policy.archived_at.as_deref(),
        Some("2026-01-10T10:00:00Z")
    );
    assert_eq!(archived.cancelled_turn_ids, vec!["trn_active_1"]);
    assert_eq!(archived.cancelled_run_ids, vec!["run_active_1"]);
    assert_eq!(archived.revoked_invitation_ids, vec!["inv_pending_1"]);

    // Verify DB state: execution_generation bumped, handoff cancelled, invite revoked.
    let run_row: (String, i64, Option<String>) = sqlx::query_as(
        "SELECT status, execution_generation, completed_at FROM room_bot_runs WHERE run_id = 'run_active_1'",
    )
    .fetch_one(store.pool())
    .await
    .expect("read cancelled bot run");
    assert_eq!(run_row.0, "cancelled");
    assert_eq!(run_row.1, 2);
    assert_eq!(run_row.2.as_deref(), Some("2026-01-10T10:00:00Z"));

    let handoff_status: String =
        sqlx::query_scalar("SELECT status FROM room_handoffs WHERE handoff_id = 'hnd_active_1'")
            .fetch_one(store.pool())
            .await
            .expect("read cancelled handoff");
    assert_eq!(handoff_status, "cancelled");

    let inv_row: (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT status, revoke_reason, resolved_at FROM room_invitations WHERE invitation_id = 'inv_pending_1'",
    )
    .fetch_one(store.pool())
    .await
    .expect("read revoked invite");
    assert_eq!(inv_row.0, "revoked");
    assert_eq!(inv_row.1.as_deref(), Some("Quarter closed"));
    assert_eq!(inv_row.2.as_deref(), Some("2026-01-10T10:00:00Z"));

    // Idempotent replay returns identical cancellation receipt.
    let replayed = store
        .archive_room(archive_cmd)
        .await
        .expect("idempotent archive replay");
    assert_eq!(replayed, archived);

    // Further writes fail closed with room_read_only.
    let write_err = store
        .update_room(UpdateRoomCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            title: Some("Cannot Edit Archived".to_owned()),
            purpose: None,
            reply_policy: None,
            execution_limits: None,
            expected_revision: 2,
            expected_policy_revision: None,
            idempotency_key: None,
            now: "2026-01-10T10:05:00Z".to_owned(),
        })
        .await
        .expect_err("archived room must reject mutations");
    assert!(matches!(
        write_err,
        RoomLifecycleError::Conflict {
            code: RoomConflictCode::RoomReadOnly
        }
    ));

    // Authorized owner can still read archived room detail and departed author's message survives.
    let detail = store
        .get_room_detail(&pid("prn_owner_human"), &room_id, "2026-01-10T10:05:00Z")
        .await
        .expect("authorized read on archived room");
    assert_eq!(detail.policy.room_status, "archived");
    let author: String = sqlx::query_scalar(
        "SELECT author_principal_id FROM room_messages WHERE contribution_id = 'ctb_authored_1'",
    )
    .fetch_one(store.pool())
    .await
    .expect("departed authorship preserved");
    assert_eq!(author, "prn_member_human");

    // Removed member cannot read the archived room.
    assert!(matches!(
        store
            .get_room_detail(&pid("prn_member_human"), &room_id, "2026-01-10T10:05:00Z")
            .await,
        Err(RoomLifecycleError::Forbidden)
    ));

    store.pool().close().await;
}

#[tokio::test]
async fn temporary_room_expiry_denies_immediately_and_sweep_purges_content_leaving_non_content_tombstone()
 {
    let dir = TestDir::new("temp-expiry-purge");
    let store = open_seeded_store(&dir.db_path()).await;

    let temp = store
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Sensitive Deal Scratchpad".to_owned(),
            purpose: Some("Confidential valuation draft".to_owned()),
            profile: RoomProfile::General,
            room_kind: RoomKind::Temporary,
            preset_id: None,
            initial_bot_principal_ids: vec![pid("prn_quill_bot")],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: Some(24),
            acknowledge_temporary_exceptions: true,
            idempotency_key: key("temp-expire-0001"),
            now: "2026-01-10T09:00:00Z".to_owned(),
        })
        .await
        .expect("create temporary room");
    let room_id = RoomId::parse(&temp.room.room_id).expect("room_id");

    // Populate content across messages (root + reply), FTS5 search index, pins,
    // drafts, read state, mandate version, snapshot, active turn/run and invitation.
    sqlx::query(
        "INSERT INTO room_messages ( \
             contribution_id, room_id, room_seq, message_order, author_principal_id, \
             contribution_kind, title, body, summary, created_at \
         ) VALUES \
             ('ctb_tmp_root', ?, 2, 1, 'prn_owner_human', 'message', '', 'Confidential root text.', 'Confidential root text.', '2026-01-10T09:05:00Z')",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed root message");
    sqlx::query(
        "INSERT INTO room_messages ( \
             contribution_id, room_id, room_seq, message_order, author_principal_id, \
             contribution_kind, title, body, summary, root_contribution_id, parent_contribution_id, created_at \
         ) VALUES \
             ('ctb_tmp_reply', ?, 3, 2, 'prn_quill_bot', 'dispatch', 'QUILL', 'Confidential reply text.', 'Confidential reply text.', 'ctb_tmp_root', 'ctb_tmp_root', '2026-01-10T09:06:00Z')",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed reply message");
    sqlx::query(
        "INSERT INTO room_search_documents ( \
             hit_id, room_id, kind, entity_id, room_seq, author_principal_id, \
             author_display_name, title, body, created_at \
         ) VALUES ( \
             'hit_tmp_1', ?, 'message', 'ctb_tmp_root', 2, 'prn_owner_human', \
             'Desk Owner', 'Deal', 'Confidential valuation keyword', '2026-01-10T09:05:00Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed search document");
    sqlx::query(
        "INSERT INTO room_pins ( \
             pin_id, room_id, scope, owner_principal_id, target_kind, target_id, target_seq, \
             created_by_principal_id, created_at \
         ) VALUES ( \
             'pin_tmp_1', ?, 'room', NULL, 'contribution', 'ctb_tmp_root', 2, \
             'prn_owner_human', '2026-01-10T09:07:00Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed pin");
    sqlx::query(
        "INSERT INTO room_drafts ( \
             room_id, principal_id, body, parent_contribution_id, addressing_json, updated_at \
         ) VALUES ( \
             ?, 'prn_owner_human', 'Unsent confidential draft', 'ctb_tmp_root', '{}', '2026-01-10T09:08:00Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed draft");
    sqlx::query(
        "INSERT INTO room_read_states ( \
             room_id, principal_id, last_read_seq, reading_position_contribution_id, updated_at \
         ) VALUES ( \
             ?, 'prn_owner_human', 3, 'ctb_tmp_reply', '2026-01-10T09:08:00Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed read state");
    sqlx::query(
        "INSERT INTO room_mandate_versions ( \
             artifact_id, room_id, version, status, risk_band, summary, \
             created_by_principal_id, created_at \
         ) VALUES ( \
             'mnd_tmp_1', ?, 1, 'current', 'active', 'Temporary mandate', \
             'prn_owner_human', '2026-01-10T09:09:00Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed mandate");
    sqlx::query(
        "INSERT INTO room_snapshots (room_id, revision, snapshot_json, updated_at) \
         VALUES (?, 1, '{\"secret_note\":\"purge_me\"}', '2026-01-10T09:09:00Z')",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed snapshot");
    sqlx::query(
        "INSERT INTO room_turns ( \
             turn_id, room_id, initiator_principal_id, trigger_contribution_id, root_contribution_id, \
             status, input_cutoff_seq, policy_revision, roster_revision, planned_bot_principal_ids_json, \
             max_bot_replies, max_handoff_hops, max_runs, max_tool_calls, token_budget, run_timeout_seconds, \
             created_at, updated_at \
         ) VALUES ( \
             'trn_tmp_1', ?, 'prn_owner_human', 'ctb_tmp_root', 'ctb_tmp_root', \
             'running', 2, 0, 0, '[\"prn_quill_bot\"]', 3, 2, 6, 16, 32000, 60, \
             '2026-01-10T09:10:00Z', '2026-01-10T09:10:00Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed active turn");
    sqlx::query(
        "INSERT INTO room_bot_runs ( \
             run_id, turn_id, room_id, bot_principal_id, status, revision, execution_generation, \
             hop_depth, input_cutoff_seq, started_at, created_at \
         ) VALUES ( \
             'run_tmp_1', 'trn_tmp_1', ?, 'prn_quill_bot', 'running', 1, 1, \
             0, 2, '2026-01-10T09:10:01Z', '2026-01-10T09:10:00Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed active bot run");
    sqlx::query(
        "INSERT INTO room_invitations ( \
             invitation_id, room_id, invitation_code, invitee_principal_id, invited_by_principal_id, \
             room_role, status, revision, history_mode, history_visible_from_seq, \
             history_boundary_summary, included_context_summary, owner_confirmed_disclosure, \
             created_at, expires_at \
         ) VALUES ( \
             'inv_tmp_1', ?, 'TempInvite9999', 'prn_member_human', 'prn_owner_human', \
             'viewer', 'pending', 1, 'future_only', 3, \
             'Future only', 'Future only', 0, \
             '2026-01-10T09:11:00Z', '2026-01-11T09:00:00Z' \
         )",
    )
    .bind(room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed pending invite");

    // Verify FTS5 index contains the confidential keyword before expiry.
    let fts_hits_before: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_search_fts WHERE room_search_fts MATCH 'valuation'",
    )
    .fetch_one(store.pool())
    .await
    .expect("fts query before purge");
    assert_eq!(fts_hits_before, 1);

    // At expiry deadline (BEFORE sweep runs), reads and writes are IMMEDIATELY denied!
    let at_expiry = "2026-01-11T09:00:00Z";
    assert!(matches!(
        store
            .get_room_detail(&pid("prn_owner_human"), &room_id, at_expiry)
            .await,
        Err(RoomLifecycleError::RoomExpired)
    ));
    assert!(
        store
            .list_rooms(&pid("prn_owner_human"), at_expiry)
            .await
            .expect("list rooms")
            .iter()
            .all(|summary| summary.room_id != room_id.as_str())
    );
    assert!(matches!(
        store
            .renew_room(RenewRoomCommand {
                room_id: room_id.clone(),
                actor_principal_id: pid("prn_owner_human"),
                extend_hours: 12,
                expected_revision: 1,
                idempotency_key: None,
                now: at_expiry.to_owned(),
            })
            .await,
        Err(RoomLifecycleError::Conflict {
            code: RoomConflictCode::RoomExpired
        })
    ));
    assert!(matches!(
        store
            .promote_room(PromoteRoomCommand {
                room_id: room_id.clone(),
                actor_principal_id: pid("prn_owner_human"),
                confirm_promotion: true,
                enable_durable_memory: Some(false),
                retained_content_ids: None,
                retained_memory_scope: None,
                audience_scope: None,
                retention_policy: None,
                expected_revision: 1,
                idempotency_key: None,
                now: at_expiry.to_owned(),
            })
            .await,
        Err(RoomLifecycleError::Conflict {
            code: RoomConflictCode::RoomExpired
        })
    ));

    // Run expiry sweep 15 minutes after expiry (within <=1h SLA).
    let sweep_time = "2026-01-11T09:15:00Z";
    let reports = store
        .sweep_expired_temporary_rooms(sweep_time)
        .await
        .expect("sweep expired temporary rooms");
    assert_eq!(reports.len(), 1);
    let report = &reports[0];
    assert_eq!(report.tombstone.room_id, room_id.as_str());
    assert_eq!(report.tombstone.expired_at, "2026-01-11T09:00:00Z");
    assert_eq!(report.tombstone.purged_at.as_deref(), Some(sweep_time));
    assert_eq!(report.tombstone.policy_reason, DEFAULT_EXPIRY_POLICY_REASON);
    assert_eq!(report.cancelled_turn_ids, vec!["trn_tmp_1"]);
    assert_eq!(report.cancelled_run_ids, vec!["run_tmp_1"]);
    assert_eq!(report.revoked_invitation_ids, vec!["inv_tmp_1"]);
    assert_eq!(report.purged_message_count, 2);
    assert_eq!(report.purged_search_doc_count, 1);
    assert!(report.purged_artifact_count >= 1);

    // Verify SLA via domain TemporaryRoomTombstone.
    let expired_epoch = chrono::DateTime::parse_from_rfc3339(&report.tombstone.expired_at)
        .unwrap()
        .timestamp() as u64;
    let purged_epoch =
        chrono::DateTime::parse_from_rfc3339(report.tombstone.purged_at.as_deref().unwrap())
            .unwrap()
            .timestamp() as u64;
    let domain_tombstone = TemporaryRoomTombstone::new(
        room_id.clone(),
        expired_epoch,
        Some(purged_epoch),
        &report.tombstone.policy_reason,
    )
    .expect("valid domain tombstone");
    assert!(domain_tombstone.is_within_purge_sla(MAX_TEMPORARY_PURGE_WITHIN_MINUTES));

    // Verify ALL content tables and FTS5 index are purged to 0 rows.
    for table in [
        "room_messages",
        "room_search_documents",
        "room_pins",
        "room_drafts",
        "room_read_states",
        "room_mandate_versions",
        "room_turns",
        "room_bot_runs",
        "room_handoffs",
        "room_invitations",
        "room_snapshots",
        "resource_states",
    ] {
        let count: i64 =
            sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table} WHERE room_id = ?"))
                .bind(room_id.as_str())
                .fetch_one(store.pool())
                .await
                .expect("count purged table");
        assert_eq!(
            count, 0,
            "table {table} must be empty after temporary room purge"
        );
    }
    let fts_hits_after: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_search_fts WHERE room_search_fts MATCH 'valuation'",
    )
    .fetch_one(store.pool())
    .await
    .expect("fts query after purge");
    assert_eq!(fts_hits_after, 0, "FTS5 index must be purged");

    // Verify user-authored title/purpose and content-bearing events were scrubbed.
    let title_and_purpose: (String, Option<String>) = sqlx::query_as(
        "SELECT r.title, rs.purpose FROM rooms r JOIN room_settings rs ON rs.room_id = r.id WHERE r.id = ?",
    )
    .bind(room_id.as_str())
    .fetch_one(store.pool())
    .await
    .expect("read scrubbed metadata");
    assert_eq!(title_and_purpose.0, "[expired]");
    assert_eq!(title_and_purpose.1, None);

    let event_types: Vec<String> = sqlx::query_scalar(
        "SELECT event_type FROM durable_events WHERE room_id = ? ORDER BY room_sequence ASC",
    )
    .bind(room_id.as_str())
    .fetch_all(store.pool())
    .await
    .expect("read remaining durable events");
    assert_eq!(event_types, vec!["room.expired"]);

    // Owner can read the minimal non-content tombstone; non-owner is forbidden.
    let tombstone = store
        .get_room_tombstone(&pid("prn_owner_human"), &room_id)
        .await
        .expect("owner reads tombstone");
    assert_eq!(tombstone, report.tombstone);
    assert!(matches!(
        store
            .get_room_tombstone(&pid("prn_outsider_human"), &room_id)
            .await,
        Err(RoomLifecycleError::Forbidden)
    ));

    // Re-running sweep is idempotent.
    let second_sweep = store
        .sweep_expired_temporary_rooms("2026-01-11T09:20:00Z")
        .await
        .expect("idempotent second sweep");
    assert!(second_sweep.is_empty());

    store.pool().close().await;
}

#[tokio::test]
async fn promotion_scope_persistence_fail_closed_bot_permissions_tombstone_reason_and_sweep_isolation()
 {
    let dir = TestDir::new("hardening-invariants");
    let store = open_seeded_store(&dir.db_path()).await;

    // 1. Contract identifier helper enforces the 128-byte cap (F007).
    let exact_128 = format!("preset_{}", "a".repeat(121));
    let over_128 = format!("preset_{}", "a".repeat(122));
    assert_eq!(exact_128.len(), 128);
    assert!(is_contract_identifier(&exact_128));
    assert!(!is_contract_identifier(&over_128));

    // 2. Promotion validates retained_content_ids belong to the room and durably persists scope metadata (F002).
    let temp = store
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Scoped Promo".to_owned(),
            purpose: None,
            profile: RoomProfile::General,
            room_kind: RoomKind::Temporary,
            preset_id: None,
            initial_bot_principal_ids: vec![pid("prn_quill_bot")],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: Some(24),
            acknowledge_temporary_exceptions: true,
            idempotency_key: key("promo-scope-0001"),
            now: "2026-01-10T09:00:00Z".to_owned(),
        })
        .await
        .expect("create temporary room");
    let promo_room_id = RoomId::parse(&temp.room.room_id).expect("room_id");

    // Unknown retained_content_ids must fail closed without mutating the room.
    let bad_promo = store
        .promote_room(PromoteRoomCommand {
            room_id: promo_room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            confirm_promotion: true,
            enable_durable_memory: Some(true),
            retained_content_ids: Some(vec!["ctb_nonexistent".to_owned()]),
            retained_memory_scope: Some("room_shared".to_owned()),
            audience_scope: Some("owner_only".to_owned()),
            retention_policy: Some("room_lifetime".to_owned()),
            expected_revision: 1,
            idempotency_key: None,
            now: "2026-01-10T10:00:00Z".to_owned(),
        })
        .await
        .expect_err("unknown retained content id must fail closed");
    assert!(matches!(bad_promo, RoomLifecycleError::Validation(_)));

    // Seed a real message in the room and promote with confirmed scope metadata.
    sqlx::query(
        "INSERT INTO room_messages ( \
             contribution_id, room_id, room_seq, message_order, author_principal_id, \
             contribution_kind, title, body, summary, created_at \
         ) VALUES ( \
             'ctb_keep_1', ?, 2, 1, 'prn_owner_human', \
             'message', '', 'Retained briefing.', 'Retained briefing.', '2026-01-10T09:30:00Z' \
         )",
    )
    .bind(promo_room_id.as_str())
    .execute(store.pool())
    .await
    .expect("seed retained message");

    let promoted = store
        .promote_room(PromoteRoomCommand {
            room_id: promo_room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            confirm_promotion: true,
            enable_durable_memory: Some(true),
            retained_content_ids: Some(vec!["ctb_keep_1".to_owned()]),
            retained_memory_scope: Some("room_shared".to_owned()),
            audience_scope: Some("owner_only".to_owned()),
            retention_policy: Some("room_lifetime".to_owned()),
            expected_revision: 1,
            idempotency_key: Some(key("promo-scope-ok-1")),
            now: "2026-01-10T10:05:00Z".to_owned(),
        })
        .await
        .expect("valid scoped promotion");
    assert_eq!(promoted.policy.room_kind, "persistent");

    let stored_promo_json: String = sqlx::query_scalar(
        "SELECT state_json FROM resource_states WHERE room_id = ? AND resource_id LIKE 'prm_%'",
    )
    .bind(promo_room_id.as_str())
    .fetch_one(store.pool())
    .await
    .expect("promotion scope record persisted");
    let stored_promo: serde_json::Value =
        serde_json::from_str(&stored_promo_json).expect("valid json");
    assert_eq!(
        stored_promo["retained_content_ids"],
        serde_json::json!(["ctb_keep_1"])
    );
    assert_eq!(stored_promo["retained_memory_scope"], "room_shared");
    assert_eq!(stored_promo["audience_scope"], "owner_only");
    assert_eq!(stored_promo["retention_policy"], "room_lifetime");

    // 3. Fail-closed bot effective_permissions on NULL or corrupt JSON (F003).
    sqlx::query(
        "UPDATE room_member_details SET effective_permissions_json = NULL \
         WHERE room_id = ? AND principal_id = 'prn_quill_bot'",
    )
    .bind(promo_room_id.as_str())
    .execute(store.pool())
    .await
    .expect("null out effective_permissions_json");
    let detail_null = store
        .get_room_detail(
            &pid("prn_owner_human"),
            &promo_room_id,
            "2026-01-10T10:10:00Z",
        )
        .await
        .expect("read room detail with null effective perms");
    let quill = detail_null
        .members
        .iter()
        .find(|m| m.principal_id == "prn_quill_bot")
        .expect("quill bot");
    assert!(
        quill
            .bot_disclosure
            .as_ref()
            .expect("disclosure")
            .effective_permissions
            .is_empty(),
        "NULL effective_permissions_json must fail closed to empty Vec"
    );

    sqlx::query(
        "UPDATE room_member_details SET effective_permissions_json = '[123]' \
         WHERE room_id = ? AND principal_id = 'prn_quill_bot'",
    )
    .bind(promo_room_id.as_str())
    .execute(store.pool())
    .await
    .expect("corrupt effective_permissions_json");
    let corrupt_err = store
        .get_room_detail(
            &pid("prn_owner_human"),
            &promo_room_id,
            "2026-01-10T10:10:00Z",
        )
        .await
        .expect_err("malformed effective_permissions_json must fail with CorruptData");
    assert!(matches!(corrupt_err, RoomLifecycleError::CorruptData(_)));

    // 4. Completing purge on a pending tombstone preserves its persisted policy_reason (F005)
    //    AND future-dated pending tombstones do not block healthy rooms in sweep (F006).
    let pending_room = store
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Pending Tombstone Room".to_owned(),
            purpose: None,
            profile: RoomProfile::General,
            room_kind: RoomKind::Temporary,
            preset_id: None,
            initial_bot_principal_ids: Vec::new(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: Some(24),
            acknowledge_temporary_exceptions: true,
            idempotency_key: key("pending-tomb-0001"),
            now: "2026-01-10T09:00:00Z".to_owned(),
        })
        .await
        .expect("create pending tombstone room");
    let pending_room_id = RoomId::parse(&pending_room.room.room_id).expect("room_id");
    sqlx::query("UPDATE room_settings SET room_status = 'expired' WHERE room_id = ?")
        .bind(pending_room_id.as_str())
        .execute(store.pool())
        .await
        .expect("mark pending expired");
    sqlx::query(
        "INSERT INTO room_tombstones (room_id, expired_at, purged_at, policy_reason) \
         VALUES (?, '2026-01-11T09:00:00Z', NULL, 'owner_policy_expiry')",
    )
    .bind(pending_room_id.as_str())
    .execute(store.pool())
    .await
    .expect("insert pending tombstone with custom reason");

    // Seed a future-dated pending tombstone room that must be skipped without aborting sweep.
    let future_room = store
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Future Pending Tombstone".to_owned(),
            purpose: None,
            profile: RoomProfile::General,
            room_kind: RoomKind::Temporary,
            preset_id: None,
            initial_bot_principal_ids: Vec::new(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: Some(24),
            acknowledge_temporary_exceptions: true,
            idempotency_key: key("future-tomb-0001"),
            now: "2026-01-10T09:00:00Z".to_owned(),
        })
        .await
        .expect("create future pending room");
    let future_room_id = RoomId::parse(&future_room.room.room_id).expect("room_id");
    sqlx::query("UPDATE room_settings SET room_status = 'expired' WHERE room_id = ?")
        .bind(future_room_id.as_str())
        .execute(store.pool())
        .await
        .expect("mark future room expired");
    sqlx::query(
        "INSERT INTO room_tombstones (room_id, expired_at, purged_at, policy_reason) \
         VALUES (?, '2026-01-12T00:00:00Z', NULL, 'clock_skewed_future')",
    )
    .bind(future_room_id.as_str())
    .execute(store.pool())
    .await
    .expect("insert future pending tombstone");

    let swept = store
        .sweep_expired_temporary_rooms("2026-01-11T09:15:00Z")
        .await
        .expect("sweep skips future pending tombstone and purges ready room");
    assert_eq!(swept.len(), 1);
    assert_eq!(swept[0].tombstone.room_id, pending_room_id.as_str());
    assert_eq!(swept[0].tombstone.policy_reason, "owner_policy_expiry");
    let event_payload_json: String = sqlx::query_scalar(
        "SELECT payload_json FROM durable_events WHERE room_id = ? AND event_type = 'room.expired'",
    )
    .bind(pending_room_id.as_str())
    .fetch_one(store.pool())
    .await
    .expect("room.expired event");
    let event_payload: serde_json::Value =
        serde_json::from_str(&event_payload_json).expect("valid event json");
    assert_eq!(event_payload["policy_reason"], "owner_policy_expiry");

    // 5. Poison-pill corrupt room does not stall expiry purge of a healthy room in the same sweep (F006).
    let poison_room = store
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Poison Room".to_owned(),
            purpose: None,
            profile: RoomProfile::General,
            room_kind: RoomKind::Temporary,
            preset_id: None,
            initial_bot_principal_ids: Vec::new(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: Some(24),
            acknowledge_temporary_exceptions: true,
            idempotency_key: key("poison-room-0001"),
            now: "2026-01-10T09:00:00Z".to_owned(),
        })
        .await
        .expect("create poison room");
    let poison_room_id = RoomId::parse(&poison_room.room.room_id).expect("room_id");
    sqlx::query("UPDATE room_settings SET room_status = 'expired' WHERE room_id = ?")
        .bind(poison_room_id.as_str())
        .execute(store.pool())
        .await
        .expect("mark poison room expired");
    // 180-char reason satisfies SQLite CHECK (<=240) but exceeds room.expired event bound (<=160).
    let overlong_reason = "r".repeat(180);
    sqlx::query(
        "INSERT INTO room_tombstones (room_id, expired_at, purged_at, policy_reason) \
         VALUES (?, '2026-01-11T09:00:00Z', NULL, ?)",
    )
    .bind(poison_room_id.as_str())
    .bind(&overlong_reason)
    .execute(store.pool())
    .await
    .expect("insert poison tombstone");

    let healthy_room = store
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Healthy Expired Room".to_owned(),
            purpose: None,
            profile: RoomProfile::General,
            room_kind: RoomKind::Temporary,
            preset_id: None,
            initial_bot_principal_ids: Vec::new(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: Some(24),
            acknowledge_temporary_exceptions: true,
            idempotency_key: key("healthy-room-0001"),
            now: "2026-01-10T09:00:00Z".to_owned(),
        })
        .await
        .expect("create healthy expired room");
    let healthy_room_id = RoomId::parse(&healthy_room.room.room_id).expect("room_id");

    // Sweep reports the corrupt room's error AFTER purging the healthy room.
    let sweep_err = store
        .sweep_expired_temporary_rooms("2026-01-11T09:30:00Z")
        .await
        .expect_err("corrupt room surfaces error after isolating healthy rooms");
    assert!(matches!(sweep_err, RoomLifecycleError::CorruptData(_)));

    // Healthy room MUST still have been purged and tombstoned despite the poison pill!
    let healthy_tombstone = store
        .get_room_tombstone(&pid("prn_owner_human"), &healthy_room_id)
        .await
        .expect("healthy room purged despite sibling poison pill");
    assert_eq!(
        healthy_tombstone.purged_at.as_deref(),
        Some("2026-01-11T09:30:00Z")
    );

    store.pool().close().await;
}
