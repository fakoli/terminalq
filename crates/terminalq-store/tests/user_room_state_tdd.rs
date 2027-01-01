//! Durable store TDD suite for per-user read state, separated unread counters,
//! private drafts and ephemeral presence (`terminalq-02-rooms:T210`, R018, R019).

#![forbid(unsafe_code)]

use sqlx::SqlitePool;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::addressing::{AddressingMode, AddressingSelection, ContributionId};
use terminalq_domain::bot::{
    BotCapability, BotId, BotOutputType, HarnessId, ModelSelection, ToolId,
};
use terminalq_domain::bot_run::{BotRunId, TurnBudget, TurnId};
use terminalq_domain::identity::{PrincipalId, PrincipalKind};
use terminalq_domain::ids::{IdempotencyKey, Revision};
use terminalq_domain::membership::{HistoryBoundaryMode, InvitationId, RoomMembershipRole};
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::RoomKind;
use terminalq_store::bot_runs::{BotRunStore, CreateRootRunCommand, EventCauseKind, ExecutionMode};
use terminalq_store::membership::{
    AcceptInvitationCommand, CreateInvitationCommand, MembershipStore,
};
use terminalq_store::messages::{
    BotContributionKind, ContributionStance, CreateMessageCommand, MessageStore,
    PersistBotMessageCommand,
};
use terminalq_store::room_lifecycle::{
    ArchiveRoomCommand, CreateRoomCommand, RoomConflictCode, RoomLifecycleStore, RoomProfile,
};
use terminalq_store::runtime_bots::{
    ProcessingDestinationRecord, ProcessingPolicyRecord, RegisterBotCommand, RuntimeBotStore,
};
use terminalq_store::startup;
use terminalq_store::user_room_state::{
    AddressingSelectionRecord, BotAvailabilityStatus, DeleteDraftCommand, GetDraftQuery,
    GetPresenceQuery, GetReadStateQuery, HumanPresenceStatus, ReadingPositionPatch,
    UpdatePresenceCommand, UpdateReadStateCommand, UpsertDraftCommand, UserRoomStateError,
    UserRoomStateStore,
};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct StoreFixture {
    pool: SqlitePool,
    db_path: PathBuf,
    lifecycle: RoomLifecycleStore,
    membership: MembershipStore,
    messages: MessageStore,
    user_state: UserRoomStateStore,
    root: PathBuf,
}

impl Drop for StoreFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn open_fixture(label: &str) -> StoreFixture {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-store-user-room-state-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create test root");
    let db_path = root.join("store.sqlite3");
    let pool = startup::open_local(&db_path, false)
        .await
        .expect("open migrated sqlite store");

    sqlx::raw_sql(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner_human', 'human', 'Desk Owner', '2026-01-10T09:00:00Z'),
             ('prn_member_human', 'human', 'Peer Analyst', '2026-01-10T09:00:00Z'),
             ('prn_viewer_human', 'human', 'Invited Reviewer', '2026-01-10T09:00:00Z'),
             ('prn_outsider_human', 'human', 'Outsider', '2026-01-10T09:00:00Z'),
             ('prn_quill_bot', 'bot', 'QUILL', '2026-01-10T09:00:00Z'),
             ('prn_vigil_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z');",
    )
    .execute(&pool)
    .await
    .expect("seed principals");

    let lifecycle = RoomLifecycleStore::new(pool.clone());
    let membership = MembershipStore::new(pool.clone()).with_shared_human_rooms_enabled(true);
    let messages = MessageStore::new(pool.clone());
    let user_state = UserRoomStateStore::new(pool.clone());

    StoreFixture {
        pool,
        db_path,
        lifecycle,
        membership,
        messages,
        user_state,
        root,
    }
}

fn pid(value: &str) -> PrincipalId {
    PrincipalId::parse(value).expect("valid principal id")
}

fn idem(value: &str) -> IdempotencyKey {
    IdempotencyKey::parse(value).expect("valid idempotency key")
}

async fn current_revisions(pool: &SqlitePool, room_id: &RoomId) -> (u64, u64) {
    let (roster, policy): (i64, i64) = sqlx::query_as(
        "SELECT roster_revision, policy_revision FROM room_settings WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_one(pool)
    .await
    .expect("load revisions");
    (roster as u64, policy as u64)
}

async fn current_room_revision(pool: &SqlitePool, room_id: &RoomId) -> u64 {
    let rev: Option<i64> =
        sqlx::query_scalar("SELECT revision FROM room_mutation_heads WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_optional(pool)
            .await
            .expect("load room revision");
    rev.unwrap_or(0) as u64
}

async fn create_room_with_bots(
    fixture: &StoreFixture,
    title: &str,
    room_kind: RoomKind,
    key: &str,
    now: &str,
) -> RoomId {
    let created = fixture
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: title.to_owned(),
            purpose: Some("T210 read state, drafts and presence".to_owned()),
            profile: RoomProfile::General,
            room_kind,
            preset_id: None,
            initial_bot_principal_ids: vec![pid("prn_quill_bot"), pid("prn_vigil_bot")],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: room_kind == RoomKind::Temporary,
            idempotency_key: idem(key),
            now: now.to_owned(),
        })
        .await
        .expect("create room");
    RoomId::parse(&created.room.room_id).expect("valid room id")
}

#[allow(clippy::too_many_arguments)]
async fn invite_and_accept_human(
    fixture: &StoreFixture,
    room_id: &RoomId,
    invitee: &str,
    role: RoomMembershipRole,
    history_mode: HistoryBoundaryMode,
    history_from_seq: Option<u64>,
    key: &str,
    now: &str,
) {
    let inv = fixture
        .membership
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid(invitee),
            invitee_kind: PrincipalKind::Human,
            room_role: role,
            history_mode,
            history_visible_from_seq: history_from_seq,
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: Some(false),
            expected_roster_revision: None,
            idempotency_key: idem(&format!("{key}-inv")),
            now: now.to_owned(),
        })
        .await
        .expect("create human invitation");

    let inv_id = InvitationId::parse(&inv.invitation_id).expect("valid invitation id");
    fixture
        .membership
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: inv_id,
            actor_principal_id: pid(invitee),
            confirm_role_and_boundary: true,
            invitation_code: Some(inv.invitation_code),
            idempotency_key: idem(&format!("{key}-acc")),
            now: now.to_owned(),
        })
        .await
        .expect("accept human invitation");
}

async fn set_member_handle(pool: &SqlitePool, room_id: &RoomId, principal_id: &str, handle: &str) {
    sqlx::query("UPDATE room_member_details SET handle = ? WHERE room_id = ? AND principal_id = ?")
        .bind(handle)
        .bind(room_id.as_str())
        .bind(principal_id)
        .execute(pool)
        .await
        .expect("set handle");
}

async fn seed_pending_approval(
    pool: &SqlitePool,
    room_id: &RoomId,
    approval_id: &str,
    owner_id: &str,
    now: &str,
) {
    let binding_ref = format!("bind_{approval_id}");
    let run_id = format!("run_{approval_id}");
    let turn_id = format!("trn_{approval_id}");
    let tc_id = format!("tc_{approval_id}");
    let bot_id_str = format!("bot_{approval_id}");
    let digest = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    let bot_store = RuntimeBotStore::new(pool.clone());
    bot_store
        .register_bot(RegisterBotCommand {
            bot_id: BotId::parse(&bot_id_str).expect("valid bot id"),
            principal_id: Some(pid("prn_quill_bot")),
            operator_principal_id: pid(owner_id),
            display_name: "QUILL".to_owned(),
            role: "Earnings specialist".to_owned(),
            instructions: "Internal instructions for QUILL.".to_owned(),
            instructions_summary: "Summary for QUILL.".to_owned(),
            harness_id: HarnessId::parse("synthetic").expect("harness"),
            model_selection: ModelSelection::new("local_anvil", "synthetic-v1").expect("model"),
            declared_capabilities: BTreeSet::from([
                BotCapability::ReadRoomContext,
                BotCapability::ReadDocuments,
                BotCapability::PublishContribution,
            ]),
            required_tools: BTreeSet::from([ToolId::parse("doc_retrieve").expect("tool")]),
            supported_output_types: BTreeSet::from([BotOutputType::Contribution]),
            processing_policy: ProcessingPolicyRecord::local_default(),
            occurred_at: now.to_owned(),
        })
        .await
        .expect("register bot for approval");

    sqlx::query(
        "INSERT OR IGNORE INTO tool_manifests (
            tool_id, version, revision, status, display_name, description, effect_class,
            required_scopes_json, service_dependencies_json, allowed_destinations_json,
            approval_required, input_schema_digest, output_schema_digest,
            input_schema_summary, output_schema_summary, resource_limits_json,
            container_isolation_required, approved_by_principal_id,
            created_at, updated_at, disabled_at
         ) VALUES (
            'doc_retrieve', '1.0.0', 1, 'enabled', 'Doc Retrieve', 'Read-only doc fetch', 'read_only',
            '[\"docs.read\"]', '[]', '[\"local_anvil\"]',
            1, ?, ?,
            'query string', 'evidence envelope',
            '{\"max_cpu_millis\":500,\"max_memory_mib\":256,\"max_pids\":32,\"timeout_ms\":5000,\"max_output_bytes\":65536,\"network_egress\":\"none\",\"read_only_root_fs\":true}',
            1, ?, ?, ?, NULL
         )",
    )
    .bind(digest)
    .bind(digest)
    .bind(owner_id)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await
    .expect("seed tool_manifest");

    let run_store = BotRunStore::new(pool.clone());
    run_store
        .create_root_run(CreateRootRunCommand {
            run_id: BotRunId::parse(&run_id).expect("valid run id"),
            turn_id: TurnId::parse(&turn_id).expect("valid turn id"),
            room_id: room_id.clone(),
            bot_id: BotId::parse(&bot_id_str).expect("bot id"),
            bot_version: None,
            initiating_principal_id: pid(owner_id),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local("local_anvil"),
            policy_revision: Revision::new(1).expect("rev"),
            budget: TurnBudget::new(60_000, 10_000, 4, 2).expect("budget"),
            cause_kind: EventCauseKind::Submission,
            occurred_at: now.to_owned(),
        })
        .await
        .expect("create bot_run");

    sqlx::query(
        "INSERT INTO tool_calls (
            tool_call_id, run_id, turn_id, room_id, bot_id, bot_version,
            tool_id, tool_version, status, revision, execution_generation, execution_mode,
            canonical_args_digest, safe_input_summary, outcome_summary, approval_id,
            evidence_ids_json, calculation_lineage_json, isolation_json,
            tokens_used, duration_ms, estimated_cost_micros, currency, quota_bucket,
            post_revocation_redacted, warnings_json, requested_at, started_at, completed_at
         ) VALUES (
            ?, ?, ?, ?, ?, 1,
            'doc_retrieve', '1.0.0', 'awaiting_approval', 1, 1, 'synthetic',
            ?, 'Read Q4 filing', NULL, NULL,
            '[]', NULL,
            '{\"backend\":\"synthetic\",\"network_egress\":\"none\",\"read_only_root_fs\":true}',
            0, 0, 0, 'USD', NULL,
            0, '[]', ?, NULL, NULL
         )",
    )
    .bind(&tc_id)
    .bind(&run_id)
    .bind(&turn_id)
    .bind(room_id.as_str())
    .bind(&bot_id_str)
    .bind(digest)
    .bind(now)
    .execute(pool)
    .await
    .expect("seed tool_call");

    sqlx::query(
        "INSERT INTO approvals (
            approval_id, binding_ref, room_id, turn_id, run_id, tool_call_id,
            requester_bot_id, requester_bot_version, requester_display_name,
            owner_principal_id, acting_principal_id, tool_id, tool_version,
            canonical_args_digest, target_resource_id,
            disclosure_audience_kind, disclosure_principal_id, disclosure_room_id,
            destination_kind, destination_json, policy_revision,
            max_uses, uses_consumed, purpose, action_summary,
            affected_resource_summary, safe_input_summary,
            status, revision, authorizer_principal_id, decision,
            decision_policy_revision, decision_note, decided_at,
            expires_at, created_at, updated_at
         ) VALUES (
            ?, ?, ?, ?, ?, ?,
            ?, 1, 'QUILL',
            ?, ?, 'doc_retrieve', '1.0.0',
            ?, 'doc_q4_filing',
            'private_owner', ?, NULL,
            'local', '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}', 1,
            1, 0, 'Check exposure', 'Read portfolio positions',
            'Desk portfolio', 'Read Q4 filing',
            'pending', 1, NULL, NULL,
            NULL, NULL, NULL,
            '2026-01-11T09:00:00Z', ?, ?
         )",
    )
    .bind(approval_id)
    .bind(&binding_ref)
    .bind(room_id.as_str())
    .bind(&turn_id)
    .bind(&run_id)
    .bind(&tc_id)
    .bind(&bot_id_str)
    .bind(owner_id)
    .bind(owner_id)
    .bind(digest)
    .bind(owner_id)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await
    .expect("seed pending approval");
}

#[tokio::test]
async fn read_state_persists_cursor_and_reading_position_monotonically_with_separated_unread_counters()
 {
    let fx = open_fixture("read_state_monotonic").await;
    let now = "2026-01-10T10:00:00Z";
    let room_id = create_room_with_bots(
        &fx,
        "Read State Room",
        RoomKind::Persistent,
        "idem_rs_room_1",
        now,
    )
    .await;

    invite_and_accept_human(
        &fx,
        &room_id,
        "prn_member_human",
        RoomMembershipRole::Member,
        HistoryBoundaryMode::ExplicitRange,
        Some(0),
        "idem_rs_member",
        "2026-01-10T10:01:00Z",
    )
    .await;
    invite_and_accept_human(
        &fx,
        &room_id,
        "prn_viewer_human",
        RoomMembershipRole::Viewer,
        HistoryBoundaryMode::ExplicitRange,
        Some(0),
        "idem_rs_viewer",
        "2026-01-10T10:01:30Z",
    )
    .await;

    set_member_handle(&fx.pool, &room_id, "prn_owner_human", "@owner").await;
    let (roster_rev, policy_rev) = current_revisions(&fx.pool, &room_id).await;

    // 1. Member posts a general message (unread reply for owner, not a mention).
    let msg1 = fx
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            body: "Initial earnings summary from peer analyst.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::DefaultPolicy,
                selected_principal_ids: vec![],
                mention_handles: vec![],
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: roster_rev,
            expected_policy_revision: policy_rev,
            idempotency_key: idem("idem_rs_msg_1"),
            now: "2026-01-10T10:02:00Z".to_owned(),
        })
        .await
        .expect("create msg1");

    // 2. Member explicitly addresses owner (counts as both unread reply AND unread mention).
    let msg2 = fx
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            body: "@owner please review Q4 exposure before open.".to_owned(),
            parent_contribution_id: Some(
                ContributionId::parse(&msg1.contribution.contribution_id).expect("contrib id"),
            ),
            addressing: AddressingSelection {
                mode: AddressingMode::ExplicitSelection,
                selected_principal_ids: vec![pid("prn_owner_human")],
                mention_handles: vec![],
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: roster_rev,
            expected_policy_revision: policy_rev,
            idempotency_key: idem("idem_rs_msg_2"),
            now: "2026-01-10T10:03:00Z".to_owned(),
        })
        .await
        .expect("create msg2");

    // 3. Seed one pending approval for owner.
    seed_pending_approval(
        &fx.pool,
        &room_id,
        "apr_owner_1",
        "prn_owner_human",
        "2026-01-10T10:04:00Z",
    )
    .await;

    // Owner initial read state: 2 unread replies, 1 unread mention, 1 unread approval.
    let owner_initial = fx
        .user_state
        .get_read_state(GetReadStateQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            now: "2026-01-10T10:05:00Z".to_owned(),
        })
        .await
        .expect("owner initial read state");
    assert_eq!(owner_initial.last_read_seq, 0);
    assert_eq!(owner_initial.revision, 0);
    assert_eq!(owner_initial.unread_counts.unread_replies, 2);
    assert_eq!(owner_initial.unread_counts.unread_mentions, 1);
    assert_eq!(owner_initial.unread_counts.unread_approvals, 1);

    // Viewer sees unread_replies = 2, unread_mentions = 0, unread_approvals = 0 (viewers have no approval authority).
    let viewer_initial = fx
        .user_state
        .get_read_state(GetReadStateQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_viewer_human"),
            now: "2026-01-10T10:05:00Z".to_owned(),
        })
        .await
        .expect("viewer initial read state");
    assert_eq!(viewer_initial.unread_counts.unread_replies, 2);
    assert_eq!(viewer_initial.unread_counts.unread_mentions, 0);
    assert_eq!(viewer_initial.unread_counts.unread_approvals, 0);

    // Owner advances cursor to msg1 and saves reading position at msg1.
    let after_msg1 = fx
        .user_state
        .update_read_state(UpdateReadStateCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            last_read_seq: msg1.watermark.event_seq,
            reading_position: ReadingPositionPatch::Set(msg1.contribution.contribution_id.clone()),
            mark_all_read: false,
            expected_revision: Some(0),
            now: "2026-01-10T10:06:00Z".to_owned(),
        })
        .await
        .expect("advance to msg1");
    assert_eq!(after_msg1.last_read_seq, msg1.watermark.event_seq);
    assert_eq!(
        after_msg1.reading_position_contribution_id.as_deref(),
        Some(msg1.contribution.contribution_id.as_str())
    );
    assert_eq!(after_msg1.revision, 1);
    assert_eq!(after_msg1.unread_counts.unread_replies, 1);
    assert_eq!(after_msg1.unread_counts.unread_mentions, 1);
    assert_eq!(after_msg1.unread_counts.unread_approvals, 1);

    // Stale expected_revision is rejected with 409 StaleRevision.
    let stale_err = fx
        .user_state
        .update_read_state(UpdateReadStateCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            last_read_seq: msg2.watermark.event_seq,
            reading_position: ReadingPositionPatch::Unchanged,
            mark_all_read: false,
            expected_revision: Some(0),
            now: "2026-01-10T10:06:30Z".to_owned(),
        })
        .await
        .expect_err("stale revision must fail");
    assert!(matches!(
        stale_err,
        UserRoomStateError::Conflict {
            code: RoomConflictCode::StaleRevision
        }
    ));

    // Cannot advance past latest room seq.
    let future_err = fx
        .user_state
        .update_read_state(UpdateReadStateCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            last_read_seq: 99_999,
            reading_position: ReadingPositionPatch::Unchanged,
            mark_all_read: false,
            expected_revision: Some(1),
            now: "2026-01-10T10:06:40Z".to_owned(),
        })
        .await
        .expect_err("advancing past latest room seq must fail");
    assert!(matches!(future_err, UserRoomStateError::Validation(_)));

    // Explicit mark_all_read clears unread replies & mentions, while unread_approvals stays 1.
    let marked_all = fx
        .user_state
        .update_read_state(UpdateReadStateCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            last_read_seq: 0,
            reading_position: ReadingPositionPatch::Set(msg2.contribution.contribution_id.clone()),
            mark_all_read: true,
            expected_revision: Some(1),
            now: "2026-01-10T10:07:00Z".to_owned(),
        })
        .await
        .expect("mark all read");
    assert!(marked_all.last_read_seq >= msg2.watermark.event_seq);
    assert_eq!(marked_all.revision, 2);
    assert_eq!(marked_all.unread_counts.unread_replies, 0);
    assert_eq!(marked_all.unread_counts.unread_mentions, 0);
    assert_eq!(marked_all.unread_counts.unread_approvals, 1);

    // Passing a lower last_read_seq does NOT regress cursor, and explicitly clearing reading position sets it to None.
    let preserved_cursor = fx
        .user_state
        .update_read_state(UpdateReadStateCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            last_read_seq: 1,
            reading_position: ReadingPositionPatch::Clear,
            mark_all_read: false,
            expected_revision: Some(2),
            now: "2026-01-10T10:08:00Z".to_owned(),
        })
        .await
        .expect("monotonic cursor preserved");
    assert_eq!(preserved_cursor.last_read_seq, marked_all.last_read_seq);
    assert_eq!(preserved_cursor.reading_position_contribution_id, None);
    assert_eq!(preserved_cursor.revision, 3);

    // Durable `read.state.updated` events were committed atomically.
    let event_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM durable_events WHERE room_id = ? AND event_type = 'read.state.updated'",
    )
    .bind(room_id.as_str())
    .fetch_one(&fx.pool)
    .await
    .expect("count read.state.updated events");
    assert_eq!(event_count, 3);
}

#[tokio::test]
async fn read_state_strictly_bounds_unread_counts_and_reading_position_by_history_boundary() {
    let fx = open_fixture("history_boundary").await;
    let room_id = create_room_with_bots(
        &fx,
        "Boundary Room",
        RoomKind::Persistent,
        "idem_hb_room_1",
        "2026-01-10T11:00:00Z",
    )
    .await;

    let (roster_rev, policy_rev) = current_revisions(&fx.pool, &room_id).await;

    // Owner posts an early message BEFORE the reviewer is invited.
    let early_msg = fx
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Confidential pre-invite desk notes.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::DefaultPolicy,
                selected_principal_ids: vec![],
                mention_handles: vec![],
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: roster_rev,
            expected_policy_revision: policy_rev,
            idempotency_key: idem("idem_hb_early_1"),
            now: "2026-01-10T11:01:00Z".to_owned(),
        })
        .await
        .expect("early message");

    // Invite reviewer with future-only history boundary (strictly after early_msg).
    invite_and_accept_human(
        &fx,
        &room_id,
        "prn_viewer_human",
        RoomMembershipRole::Viewer,
        HistoryBoundaryMode::FutureOnly,
        None,
        "idem_hb_viewer",
        "2026-01-10T11:02:00Z",
    )
    .await;

    // Before any post-join message, reviewer sees 0 unread replies & 0 unread mentions.
    let before_new = fx
        .user_state
        .get_read_state(GetReadStateQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_viewer_human"),
            now: "2026-01-10T11:03:00Z".to_owned(),
        })
        .await
        .expect("viewer read state before post-join message");
    assert_eq!(before_new.unread_counts.unread_replies, 0);
    assert_eq!(before_new.unread_counts.unread_mentions, 0);

    // Attempting to set reading position to the pre-boundary message returns NotFound (no leak).
    let hidden_pos_err = fx
        .user_state
        .update_read_state(UpdateReadStateCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_viewer_human"),
            last_read_seq: early_msg.watermark.event_seq,
            reading_position: ReadingPositionPatch::Set(
                early_msg.contribution.contribution_id.clone(),
            ),
            mark_all_read: false,
            expected_revision: None,
            now: "2026-01-10T11:03:30Z".to_owned(),
        })
        .await
        .expect_err("pre-boundary reading position must fail with NotFound");
    assert!(matches!(hidden_pos_err, UserRoomStateError::NotFound));

    // Owner posts a post-join message mentioning viewer.
    set_member_handle(&fx.pool, &room_id, "prn_viewer_human", "@reviewer").await;
    let (roster_rev, policy_rev) = current_revisions(&fx.pool, &room_id).await;
    let post_join_msg = fx
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Welcome @reviewer, please inspect Q1 guidance.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::ExplicitSelection,
                selected_principal_ids: vec![pid("prn_viewer_human")],
                mention_handles: vec![],
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: roster_rev,
            expected_policy_revision: policy_rev,
            idempotency_key: idem("idem_hb_post_join"),
            now: "2026-01-10T11:04:00Z".to_owned(),
        })
        .await
        .expect("post-join message");

    let after_new = fx
        .user_state
        .get_read_state(GetReadStateQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_viewer_human"),
            now: "2026-01-10T11:05:00Z".to_owned(),
        })
        .await
        .expect("viewer read state after post-join message");
    assert_eq!(after_new.unread_counts.unread_replies, 1);
    assert_eq!(after_new.unread_counts.unread_mentions, 1);

    // Setting reading position to post_join_msg succeeds.
    let updated = fx
        .user_state
        .update_read_state(UpdateReadStateCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_viewer_human"),
            last_read_seq: post_join_msg.watermark.event_seq,
            reading_position: ReadingPositionPatch::Set(post_join_msg.contribution.contribution_id),
            mark_all_read: false,
            expected_revision: None,
            now: "2026-01-10T11:06:00Z".to_owned(),
        })
        .await
        .expect("viewer can save post-boundary reading position");
    assert_eq!(updated.unread_counts.unread_replies, 0);
    assert_eq!(updated.unread_counts.unread_mentions, 0);
}

#[tokio::test]
async fn drafts_persist_across_room_switches_and_restarts_without_principal_leakage() {
    let fx = open_fixture("drafts_isolation").await;
    let room_a = create_room_with_bots(
        &fx,
        "Room Alpha",
        RoomKind::Persistent,
        "idem_dr_room_a",
        "2026-01-10T12:00:00Z",
    )
    .await;
    let room_b = create_room_with_bots(
        &fx,
        "Room Beta",
        RoomKind::Persistent,
        "idem_dr_room_b",
        "2026-01-10T12:00:30Z",
    )
    .await;

    invite_and_accept_human(
        &fx,
        &room_a,
        "prn_member_human",
        RoomMembershipRole::Member,
        HistoryBoundaryMode::ExplicitRange,
        Some(0),
        "idem_dr_member",
        "2026-01-10T12:01:00Z",
    )
    .await;

    let (roster_rev, policy_rev) = current_revisions(&fx.pool, &room_a).await;
    let root_msg = fx
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_a.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Compare QUILL and VIGIL exposure checks.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::DefaultPolicy,
                selected_principal_ids: vec![],
                mention_handles: vec![],
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: roster_rev,
            expected_policy_revision: policy_rev,
            idempotency_key: idem("idem_dr_root_msg"),
            now: "2026-01-10T12:02:00Z".to_owned(),
        })
        .await
        .expect("seed root msg");

    // Owner saves a draft in Room A with parent link, explicit addressing and starter_id.
    let saved_a = fx
        .user_state
        .upsert_draft(UpsertDraftCommand {
            room_id: room_a.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Unsent follow-up on credit spread assumptions.".to_owned(),
            parent_contribution_id: Some(root_msg.contribution.contribution_id.clone()),
            addressing: AddressingSelectionRecord {
                mode: "explicit_selection".to_owned(),
                selected_principal_ids: vec!["prn_quill_bot".to_owned()],
                mention_handles: vec!["@quill".to_owned()],
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: Some("str_earnings_1".to_owned()),
            now: "2026-01-10T12:03:00Z".to_owned(),
        })
        .await
        .expect("save owner draft in room A");
    assert_eq!(
        saved_a.body,
        "Unsent follow-up on credit spread assumptions."
    );

    // Owner saves a separate draft in Room B (room switch isolation).
    let _ = fx
        .user_state
        .upsert_draft(UpsertDraftCommand {
            room_id: room_b.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Room B macro draft.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelectionRecord {
                mode: "default_policy".to_owned(),
                selected_principal_ids: vec![],
                mention_handles: vec![],
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            now: "2026-01-10T12:03:30Z".to_owned(),
        })
        .await
        .expect("save owner draft in room B");

    // Peer member in Room A sees NO draft (zero cross-principal leakage).
    let member_get = fx
        .user_state
        .get_draft(GetDraftQuery {
            room_id: room_a.clone(),
            actor_principal_id: pid("prn_member_human"),
            now: "2026-01-10T12:04:00Z".to_owned(),
        })
        .await
        .expect("member draft lookup");
    assert_eq!(member_get.draft, None);

    // Simulate process restart: open a brand-new pool & UserRoomStateStore on the same SQLite DB.
    let reopened_pool = startup::open_local(&fx.db_path, false)
        .await
        .expect("reopen sqlite");
    let reopened_store = UserRoomStateStore::new(reopened_pool);

    let owner_after_restart = reopened_store
        .get_draft(GetDraftQuery {
            room_id: room_a.clone(),
            actor_principal_id: pid("prn_owner_human"),
            now: "2026-01-10T12:05:00Z".to_owned(),
        })
        .await
        .expect("owner draft after restart");
    assert_eq!(owner_after_restart.draft, Some(saved_a));

    let owner_b_after_restart = reopened_store
        .get_draft(GetDraftQuery {
            room_id: room_b.clone(),
            actor_principal_id: pid("prn_owner_human"),
            now: "2026-01-10T12:05:00Z".to_owned(),
        })
        .await
        .expect("owner room B draft after restart");
    assert_eq!(
        owner_b_after_restart
            .draft
            .as_ref()
            .map(|d| d.body.as_str()),
        Some("Room B macro draft.")
    );

    // Deleting owner's draft in Room A clears it without affecting Room B.
    let del1 = reopened_store
        .delete_draft(DeleteDraftCommand {
            room_id: room_a.clone(),
            actor_principal_id: pid("prn_owner_human"),
            now: "2026-01-10T12:06:00Z".to_owned(),
        })
        .await
        .expect("delete owner draft room A");
    assert!(del1.cleared);

    let del2 = reopened_store
        .delete_draft(DeleteDraftCommand {
            room_id: room_a.clone(),
            actor_principal_id: pid("prn_owner_human"),
            now: "2026-01-10T12:06:10Z".to_owned(),
        })
        .await
        .expect("delete already-cleared draft");
    assert!(!del2.cleared);

    let still_in_b = reopened_store
        .get_draft(GetDraftQuery {
            room_id: room_b.clone(),
            actor_principal_id: pid("prn_owner_human"),
            now: "2026-01-10T12:06:20Z".to_owned(),
        })
        .await
        .expect("room B draft still intact");
    assert!(still_in_b.draft.is_some());
}

#[tokio::test]
async fn presence_is_ephemeral_non_durable_never_advances_room_seq_and_dissent_never_alters_bot_availability()
 {
    let fx = open_fixture("ephemeral_presence").await;
    let store = UserRoomStateStore::new(fx.pool.clone()).with_presence_ttl_secs(60);
    let room_id = create_room_with_bots(
        &fx,
        "Presence Room",
        RoomKind::Persistent,
        "idem_pr_room_1",
        "2026-01-10T13:00:00Z",
    )
    .await;

    // Seed a bot contribution marked DISSENT (`ContributionStance::Challenges`) from VIGIL.
    let _dissent_msg = fx
        .messages
        .persist_bot_message(PersistBotMessageCommand {
            room_id: room_id.clone(),
            bot_principal_id: pid("prn_vigil_bot"),
            kind: BotContributionKind::Dispatch,
            title: "Exposure Dissent".to_owned(),
            body: "VIGIL challenges the base-case liquidity assumption.".to_owned(),
            summary: "Liquidity dissent".to_owned(),
            stance: Some(ContributionStance::Challenges),
            parent_contribution_id: None,
            turn_id: None,
            bot_run_id: None,
            handoff_id: None,
            evidence_ids: vec![],
            linked_contribution_ids: vec![],
            latency_ms: Some(150),
            latency_display: None,
            dissent: true,
            query: None,
            now: "2026-01-10T13:01:00Z".to_owned(),
        })
        .await
        .expect("persist dissent bot message");

    // Mark QUILL as paused in room_member_details to verify paused status in words.
    sqlx::query(
        "UPDATE room_member_details \
         SET availability_status = 'paused', availability_label = 'Paused by owner' \
         WHERE room_id = ? AND principal_id = 'prn_quill_bot'",
    )
    .bind(room_id.as_str())
    .execute(&fx.pool)
    .await
    .expect("pause quill");

    // Capture room_seq and durable_events count BEFORE presence heartbeats.
    let head_before: (i64, i64) = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_one(&fx.pool)
    .await
    .expect("head before presence");
    let events_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM durable_events WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_one(&fx.pool)
            .await
            .expect("events before presence");

    // Human owner heartbeats online + typing.
    let snap = store
        .update_presence(UpdatePresenceCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            status: HumanPresenceStatus::Online,
            typing: true,
            now: "2026-01-10T13:02:00Z".to_owned(),
        })
        .await
        .expect("heartbeat online");

    assert!(!snap.durable, "presence snapshot must never be durable");
    assert_eq!(snap.human_presence.len(), 1);
    assert_eq!(snap.human_presence[0].principal_id, "prn_owner_human");
    assert_eq!(snap.human_presence[0].status, HumanPresenceStatus::Online);
    assert!(snap.human_presence[0].typing);

    // Bots are strictly in bot_availability, expressed in words, and VIGIL's DISSENT did NOT alter its availability!
    assert_eq!(snap.bot_availability.len(), 2);
    let quill = snap
        .bot_availability
        .iter()
        .find(|b| b.principal_id == "prn_quill_bot")
        .expect("quill entry");
    assert_eq!(quill.availability_status, BotAvailabilityStatus::Paused);
    assert_eq!(quill.status_text, "Paused by owner");

    let vigil = snap
        .bot_availability
        .iter()
        .find(|b| b.principal_id == "prn_vigil_bot")
        .expect("vigil entry");
    assert_eq!(vigil.availability_status, BotAvailabilityStatus::Available);
    assert_eq!(vigil.status_text, "Available");

    // Verify room_seq and durable_events did NOT advance!
    let head_after: (i64, i64) = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_one(&fx.pool)
    .await
    .expect("head after presence");
    let events_after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM durable_events WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_one(&fx.pool)
            .await
            .expect("events after presence");
    assert_eq!(head_before, head_after);
    assert_eq!(events_before, events_after);

    // Ephemeral TTL expiry prunes stale human presence.
    let expired_snap = store
        .get_presence(GetPresenceQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            now: "2026-01-10T13:05:00Z".to_owned(),
        })
        .await
        .expect("presence after ttl");
    assert!(expired_snap.human_presence.is_empty());

    // Fresh store instance (simulating restart) has empty human_presence (non-durable).
    let fresh_store = UserRoomStateStore::new(fx.pool.clone());
    let fresh_snap = fresh_store
        .get_presence(GetPresenceQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            now: "2026-01-10T13:02:10Z".to_owned(),
        })
        .await
        .expect("fresh store presence");
    assert!(fresh_snap.human_presence.is_empty());
}

#[tokio::test]
async fn archived_and_expired_rooms_enforce_read_only_and_expiry_rules() {
    let fx = open_fixture("lifecycle_guards").await;
    let persistent_id = create_room_with_bots(
        &fx,
        "Archive Me",
        RoomKind::Persistent,
        "idem_lg_pers",
        "2026-01-10T14:00:00Z",
    )
    .await;
    let temp_id = create_room_with_bots(
        &fx,
        "Temp Room",
        RoomKind::Temporary,
        "idem_lg_temp",
        "2026-01-10T14:00:00Z",
    )
    .await;

    let room_rev = current_room_revision(&fx.pool, &persistent_id).await;

    // Archive persistent room.
    fx.lifecycle
        .archive_room(ArchiveRoomCommand {
            room_id: persistent_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            expected_revision: room_rev,
            reason: None,
            idempotency_key: Some(idem("idem_lg_archive")),
            now: "2026-01-10T14:05:00Z".to_owned(),
        })
        .await
        .expect("archive room");

    // Archived room allows GET read-state, draft, and presence.
    assert!(
        fx.user_state
            .get_read_state(GetReadStateQuery {
                room_id: persistent_id.clone(),
                actor_principal_id: pid("prn_owner_human"),
                now: "2026-01-10T14:06:00Z".to_owned(),
            })
            .await
            .is_ok()
    );
    assert!(
        fx.user_state
            .get_draft(GetDraftQuery {
                room_id: persistent_id.clone(),
                actor_principal_id: pid("prn_owner_human"),
                now: "2026-01-10T14:06:00Z".to_owned(),
            })
            .await
            .is_ok()
    );
    assert!(
        fx.user_state
            .get_presence(GetPresenceQuery {
                room_id: persistent_id.clone(),
                actor_principal_id: pid("prn_owner_human"),
                now: "2026-01-10T14:06:00Z".to_owned(),
            })
            .await
            .is_ok()
    );

    // Archived room rejects mutations with RoomReadOnly.
    let err = fx
        .user_state
        .upsert_draft(UpsertDraftCommand {
            room_id: persistent_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "blocked".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelectionRecord {
                mode: "default_policy".to_owned(),
                selected_principal_ids: vec![],
                mention_handles: vec![],
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            now: "2026-01-10T14:06:00Z".to_owned(),
        })
        .await
        .expect_err("archived draft upsert must fail");
    assert!(matches!(
        err,
        UserRoomStateError::Conflict {
            code: RoomConflictCode::RoomReadOnly
        }
    ));

    // Expired temporary room (25h later) rejects GET with RoomExpired and PUT with Conflict(RoomExpired).
    let after_expiry = "2026-01-11T15:00:00Z";
    let get_exp = fx
        .user_state
        .get_presence(GetPresenceQuery {
            room_id: temp_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            now: after_expiry.to_owned(),
        })
        .await
        .expect_err("expired room GET must fail");
    assert!(matches!(get_exp, UserRoomStateError::RoomExpired));

    let put_exp = fx
        .user_state
        .update_presence(UpdatePresenceCommand {
            room_id: temp_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            status: HumanPresenceStatus::Online,
            typing: false,
            now: after_expiry.to_owned(),
        })
        .await
        .expect_err("expired room PUT must fail");
    assert!(matches!(
        put_exp,
        UserRoomStateError::Conflict {
            code: RoomConflictCode::RoomExpired
        }
    ));

    // Outsider gets Forbidden.
    let outsider_err = fx
        .user_state
        .get_read_state(GetReadStateQuery {
            room_id: persistent_id,
            actor_principal_id: pid("prn_outsider_human"),
            now: "2026-01-10T14:06:00Z".to_owned(),
        })
        .await
        .expect_err("outsider must be forbidden");
    assert!(matches!(outsider_err, UserRoomStateError::Forbidden));
}
