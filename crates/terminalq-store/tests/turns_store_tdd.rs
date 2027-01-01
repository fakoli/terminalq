//! Durable store TDD suite for `Turn` and `BotRun` state machines, per-bot
//! room serialization, visible FIFO queueing, pre-execution / pre-publication
//! authorization rechecks, grouped trigger replies, and plan-based completion
//! settlement (`terminalq-02-rooms:T207`, R009, R010, R013, R014, D007).

#![forbid(unsafe_code)]

use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::addressing::{AddressingMode, AddressingSelection, ContributionId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::membership::{HistoryBoundaryMode, RoomMembershipRole};
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{RoomExecutionLimits, RoomKind, RoomReplyPolicy};
use terminalq_store::disclosures::compute_content_sha256;
use terminalq_store::membership::{
    AcceptInvitationCommand, CreateInvitationCommand, MembershipStore, RemoveMemberCommand,
    UpdateMemberCommand,
};
use terminalq_store::messages::{
    BotContributionKind, ContributionStance, CreateMessageCommand, MessageStore,
    RoomMessageCreateResultRecord,
};
use terminalq_store::room_lifecycle::{
    ArchiveRoomCommand, CreateRoomCommand, RoomLifecycleStore, RoomProfile,
};
use terminalq_store::startup;
use terminalq_store::turns::{
    CompleteRunAndPublishCommand, DEFAULT_ROOM_RUN_TIMEOUT_SECONDS, DisclosureCheckRequirement,
    EnqueueCoordinatorSynthesisCommand, ListTurnsQuery, MarkRunAwaitingApprovalCommand,
    MissingContributionReason, ResumeRunCommand, RoomBotRunStatus, RoomTurnStatus,
    SettleTurnCommand, StartRunCommand, TerminateRunCommand, TurnStore, TurnStoreError,
    VerifyRunAuthQuery, is_run_timed_out,
};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct StoreFixture {
    pool: SqlitePool,
    lifecycle: RoomLifecycleStore,
    membership: MembershipStore,
    messages: MessageStore,
    turns: TurnStore,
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
        "terminalq-store-turns-{label}-{}-{seq}",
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
             ('prn_viewer_human', 'human', 'Invited Reviewer', '2026-01-10T09:00:00Z'),
             ('prn_outsider_human', 'human', 'Outsider', '2026-01-10T09:00:00Z'),
             ('prn_quill_bot', 'bot', 'QUILL', '2026-01-10T09:00:00Z'),
             ('prn_vigil_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z'),
             ('prn_mara_bot', 'bot', 'MARA', '2026-01-10T09:00:00Z');",
    )
    .execute(&pool)
    .await
    .expect("seed principals");

    let lifecycle = RoomLifecycleStore::new(pool.clone());
    let membership = MembershipStore::new(pool.clone()).with_shared_human_rooms_enabled(true);
    let messages = MessageStore::new(pool.clone());
    let turns = TurnStore::new(pool.clone());

    StoreFixture {
        pool,
        lifecycle,
        membership,
        messages,
        turns,
        root,
    }
}

fn pid(value: &str) -> PrincipalId {
    PrincipalId::parse(value).expect("valid principal id")
}

fn idem(value: &str) -> IdempotencyKey {
    IdempotencyKey::parse(value).expect("valid idempotency key")
}

#[allow(clippy::too_many_arguments)]
async fn create_room(
    fixture: &StoreFixture,
    title: &str,
    bots: &[&str],
    kind: RoomKind,
    reply_policy: Option<RoomReplyPolicy>,
    execution_limits: Option<RoomExecutionLimits>,
    key: &str,
    now: &str,
) -> RoomId {
    let detail = fixture
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: title.to_owned(),
            purpose: Some("Turn scheduler store test room".to_owned()),
            profile: RoomProfile::NightWire,
            room_kind: kind,
            preset_id: None,
            initial_bot_principal_ids: bots.iter().map(|b| pid(b)).collect(),
            reply_policy,
            execution_limits,
            ttl_hours: if kind == RoomKind::Temporary {
                Some(24)
            } else {
                None
            },
            acknowledge_temporary_exceptions: kind == RoomKind::Temporary,
            idempotency_key: idem(key),
            now: now.to_owned(),
        })
        .await
        .expect("create room");
    RoomId::parse(detail.room.room_id).expect("valid room id")
}

#[allow(clippy::too_many_arguments)]
async fn post_addressed_message(
    fixture: &StoreFixture,
    room_id: &RoomId,
    body: &str,
    selected_bots: &[&str],
    parent: Option<ContributionId>,
    expected_roster_revision: u64,
    expected_policy_revision: u64,
    key: &str,
    now: &str,
) -> RoomMessageCreateResultRecord {
    fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: body.to_owned(),
            parent_contribution_id: parent,
            addressing: AddressingSelection {
                mode: if selected_bots.is_empty() {
                    AddressingMode::DefaultPolicy
                } else {
                    AddressingMode::ExplicitSelection
                },
                selected_principal_ids: selected_bots.iter().map(|b| pid(b)).collect(),
                mention_handles: Vec::new(),
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision,
            expected_policy_revision,
            idempotency_key: idem(key),
            now: now.to_owned(),
        })
        .await
        .expect("create addressed message")
}

#[allow(clippy::too_many_arguments)]
async fn invite_and_accept(
    membership: &MembershipStore,
    room_id: &RoomId,
    invitee: &str,
    kind: PrincipalKind,
    role: RoomMembershipRole,
    history_mode: HistoryBoundaryMode,
    key_prefix: &str,
    now: &str,
) {
    let inv = membership
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid(invitee),
            invitee_kind: kind,
            room_role: role,
            history_mode,
            history_visible_from_seq: match history_mode {
                HistoryBoundaryMode::FutureOnly => None,
                HistoryBoundaryMode::ExplicitRange => Some(0),
            },
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: Some(kind == PrincipalKind::Bot),
            expected_roster_revision: None,
            idempotency_key: idem(&format!("{key_prefix}_inv")),
            now: now.to_owned(),
        })
        .await
        .expect("create invitation");
    let inv_id = terminalq_domain::membership::InvitationId::parse(&inv.invitation_id)
        .expect("valid invitation id");
    membership
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: inv_id,
            actor_principal_id: pid(invitee),
            confirm_role_and_boundary: true,
            invitation_code: Some(inv.invitation_code),
            idempotency_key: idem(&format!("{key_prefix}_acc")),
            now: now.to_owned(),
        })
        .await
        .expect("accept invitation");
}

#[tokio::test]
async fn turn_records_trigger_cutoff_policy_versions_plan_and_enforces_history_bounded_reads() {
    let fixture = open_fixture("record_and_reads").await;
    let t0 = "2026-01-15T10:00:00Z";
    let room_id = create_room(
        &fixture,
        "Earnings Room",
        &["prn_quill_bot", "prn_vigil_bot"],
        RoomKind::Persistent,
        None,
        None,
        "idem_room_1",
        t0,
    )
    .await;

    // Seed a current mandate version so the turn captures `mandate_version_id`.
    sqlx::query(
        "INSERT INTO room_mandate_versions ( \
             artifact_id, room_id, version, revision, status, risk_band, \
             horizon, coverage, summary, supersedes_artifact_id, \
             linked_briefing_artifact_id, changed_fields_json, \
             created_by_principal_id, created_at \
         ) VALUES ( \
             'mandate_0001', ?, 1, 1, 'current', 'balanced', \
             '12m', 'core', 'Initial earnings desk mandate.', NULL, NULL, '[]', \
             'prn_owner_human', ? \
         )",
    )
    .bind(room_id.as_str())
    .bind(t0)
    .execute(&fixture.pool)
    .await
    .expect("seed mandate version");

    let created = post_addressed_message(
        &fixture,
        &room_id,
        "Compare Q4 margin resilience across both desks.",
        &["prn_quill_bot", "prn_vigil_bot"],
        None,
        0,
        0,
        "idem_msg_1",
        "2026-01-15T10:01:00Z",
    )
    .await;
    let turn_id = created
        .turn
        .as_ref()
        .expect("scheduled turn")
        .turn_id
        .clone();

    let fetched = fixture
        .turns
        .get_turn(
            &pid("prn_owner_human"),
            &room_id,
            &turn_id,
            "2026-01-15T10:01:05Z",
        )
        .await
        .expect("owner reads turn");

    assert_eq!(
        fetched.trigger_contribution_id,
        created.contribution.contribution_id
    );
    assert_eq!(
        fetched.root_contribution_id,
        created.contribution.contribution_id
    );
    assert_eq!(fetched.policy_revision, 0);
    assert_eq!(fetched.roster_revision, 0);
    assert_eq!(fetched.mandate_version_id.as_deref(), Some("mandate_0001"));
    assert_eq!(
        fetched.budget_usage.run_timeout_seconds,
        DEFAULT_ROOM_RUN_TIMEOUT_SECONDS
    );
    assert_eq!(
        fetched.planned_bot_principal_ids,
        vec!["prn_quill_bot".to_owned(), "prn_vigil_bot".to_owned()]
    );
    assert_eq!(fetched.runs.len(), 2);
    assert_eq!(fetched.runs[0].input_cutoff_seq, fetched.input_cutoff_seq);
    assert_eq!(fetched.runs[1].input_cutoff_seq, fetched.input_cutoff_seq);

    // Invite a viewer with future-only history AFTER the turn committed: the
    // earlier turn must stay hidden from both list_turns and get_turn.
    invite_and_accept(
        &fixture.membership,
        &room_id,
        "prn_viewer_human",
        PrincipalKind::Human,
        RoomMembershipRole::Viewer,
        HistoryBoundaryMode::FutureOnly,
        "viewer_future",
        "2026-01-15T10:02:00Z",
    )
    .await;

    let viewer_list = fixture
        .turns
        .list_turns(ListTurnsQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_viewer_human"),
            status: None,
            limit: None,
            now: "2026-01-15T10:02:05Z".to_owned(),
        })
        .await
        .expect("viewer lists turns");
    assert!(
        viewer_list.turns.is_empty(),
        "future-only viewer must not see turns below history_visible_from_seq"
    );

    let viewer_get = fixture
        .turns
        .get_turn(
            &pid("prn_viewer_human"),
            &room_id,
            &turn_id,
            "2026-01-15T10:02:05Z",
        )
        .await;
    assert!(matches!(viewer_get, Err(TurnStoreError::NotFound)));

    let outsider_get = fixture
        .turns
        .get_turn(
            &pid("prn_outsider_human"),
            &room_id,
            &turn_id,
            "2026-01-15T10:02:05Z",
        )
        .await;
    assert!(matches!(outsider_get, Err(TurnStoreError::Forbidden)));
}

#[tokio::test]
async fn per_bot_room_serialization_enforces_one_active_including_awaiting_approval_and_fifo_order()
{
    let fixture = open_fixture("serialization_fifo").await;
    let t0 = "2026-01-15T10:00:00Z";
    let room_a = create_room(
        &fixture,
        "Room A",
        &["prn_quill_bot", "prn_vigil_bot"],
        RoomKind::Persistent,
        None,
        None,
        "idem_room_a",
        t0,
    )
    .await;
    let room_b = create_room(
        &fixture,
        "Room B",
        &["prn_quill_bot"],
        RoomKind::Persistent,
        None,
        None,
        "idem_room_b",
        t0,
    )
    .await;

    // Three overlapping human requests addressing QUILL in Room A.
    let m1 = post_addressed_message(
        &fixture,
        &room_a,
        "First QUILL question",
        &["prn_quill_bot"],
        None,
        0,
        0,
        "idem_quill_1",
        "2026-01-15T10:01:00Z",
    )
    .await;
    let m2 = post_addressed_message(
        &fixture,
        &room_a,
        "Second QUILL question",
        &["prn_quill_bot"],
        None,
        0,
        0,
        "idem_quill_2",
        "2026-01-15T10:01:01Z",
    )
    .await;
    let m3 = post_addressed_message(
        &fixture,
        &room_a,
        "Third QUILL question",
        &["prn_quill_bot"],
        None,
        0,
        0,
        "idem_quill_3",
        "2026-01-15T10:01:02Z",
    )
    .await;

    // Concurrent request for VIGIL in Room A and for QUILL in Room B.
    let m_vigil = post_addressed_message(
        &fixture,
        &room_a,
        "VIGIL question in Room A",
        &["prn_vigil_bot"],
        None,
        0,
        0,
        "idem_vigil_1",
        "2026-01-15T10:01:03Z",
    )
    .await;
    let m_room_b = post_addressed_message(
        &fixture,
        &room_b,
        "QUILL question in Room B",
        &["prn_quill_bot"],
        None,
        0,
        0,
        "idem_room_b_1",
        "2026-01-15T10:01:04Z",
    )
    .await;

    let run1 = m1.turn.as_ref().unwrap().runs[0].run_id.clone();
    let run2 = m2.turn.as_ref().unwrap().runs[0].run_id.clone();
    let run3 = m3.turn.as_ref().unwrap().runs[0].run_id.clone();
    let run_vigil = m_vigil.turn.as_ref().unwrap().runs[0].run_id.clone();
    let run_room_b = m_room_b.turn.as_ref().unwrap().runs[0].run_id.clone();

    let queue_initial = fixture
        .turns
        .list_bot_queue(&room_a, &pid("prn_quill_bot"))
        .await
        .expect("initial queue");
    assert_eq!(queue_initial.len(), 3);
    assert_eq!(queue_initial[0].run_id, run1);
    assert_eq!(queue_initial[0].queue_position, Some(1));
    assert_eq!(queue_initial[1].run_id, run2);
    assert_eq!(queue_initial[1].queue_position, Some(2));
    assert_eq!(queue_initial[2].run_id, run3);
    assert_eq!(queue_initial[2].queue_position, Some(3));

    // Out-of-order start fails closed.
    let ooo = fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_a.clone(),
            run_id: run2.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-15T10:01:10Z".to_owned(),
        })
        .await;
    assert!(matches!(ooo, Err(TurnStoreError::OutOfFifoOrder { .. })));

    // Start FIFO head Run 1 -> Run 2 compacts to pos 1, Run 3 to pos 2.
    let started1 = fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_a.clone(),
            run_id: run1.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-15T10:01:10Z".to_owned(),
        })
        .await
        .expect("start run 1");
    assert_eq!(started1.run.status, "running");
    assert_eq!(started1.run.queue_position, None);
    assert_eq!(started1.turn.status, "running");

    let queue_after_start = fixture
        .turns
        .list_bot_queue(&room_a, &pid("prn_quill_bot"))
        .await
        .expect("queue after start");
    assert_eq!(queue_after_start[0].run_id, run1);
    assert_eq!(queue_after_start[0].status, RoomBotRunStatus::Running);
    assert_eq!(queue_after_start[1].run_id, run2);
    assert_eq!(queue_after_start[1].queue_position, Some(1));
    assert_eq!(queue_after_start[2].run_id, run3);
    assert_eq!(queue_after_start[2].queue_position, Some(2));

    // Second run for QUILL in Room A is blocked while Run 1 is running.
    let busy_running = fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_a.clone(),
            run_id: run2.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-15T10:01:11Z".to_owned(),
        })
        .await;
    assert!(matches!(
        busy_running,
        Err(TurnStoreError::BotBusyInRoom {
            active_status: RoomBotRunStatus::Running,
            ..
        })
    ));

    // Park Run 1 in `awaiting_approval` -> slot MUST stay held!
    let waiting = fixture
        .turns
        .mark_run_awaiting_approval(MarkRunAwaitingApprovalCommand {
            room_id: room_a.clone(),
            run_id: run1.clone(),
            expected_execution_generation: 1,
            now: "2026-01-15T10:01:12Z".to_owned(),
        })
        .await
        .expect("mark awaiting approval");
    assert_eq!(waiting.run.status, "awaiting_approval");
    assert_eq!(waiting.turn.status, "awaiting_approval");

    let busy_waiting = fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_a.clone(),
            run_id: run2.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-15T10:01:13Z".to_owned(),
        })
        .await;
    assert!(matches!(
        busy_waiting,
        Err(TurnStoreError::BotBusyInRoom {
            active_status: RoomBotRunStatus::AwaitingApproval,
            ..
        })
    ));

    // Other bot (VIGIL) in Room A AND same bot (QUILL) in Room B start concurrently!
    let started_vigil = fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_a.clone(),
            run_id: run_vigil,
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-15T10:01:14Z".to_owned(),
        })
        .await
        .expect("VIGIL in Room A runs concurrently");
    assert_eq!(started_vigil.run.status, "running");

    let started_room_b = fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_b.clone(),
            run_id: run_room_b,
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-15T10:01:14Z".to_owned(),
        })
        .await
        .expect("QUILL in Room B runs concurrently");
    assert_eq!(started_room_b.run.status, "running");

    // Resume and complete Run 1 -> Run 2 becomes startable, Run 3 compacts to pos 1.
    fixture
        .turns
        .resume_run_after_approval(ResumeRunCommand {
            room_id: room_a.clone(),
            run_id: run1.clone(),
            expected_execution_generation: 1,
            disclosure: None,
            now: "2026-01-15T10:01:15Z".to_owned(),
        })
        .await
        .expect("resume run 1");

    fixture
        .turns
        .complete_run_and_publish(CompleteRunAndPublishCommand {
            room_id: room_a.clone(),
            run_id: run1,
            expected_execution_generation: 1,
            kind: BotContributionKind::Dispatch,
            title: "QUILL #1".to_owned(),
            summary: "First answer".to_owned(),
            body: "Detailed first answer.".to_owned(),
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: Some(5000),
            latency_display: None,
            query: None,
            tool_calls_used: 1,
            tokens_used: 300,
            elapsed_ms: 5000,
            requires_private_disclosure: false,
            disclosure: None,
            now: "2026-01-15T10:01:16Z".to_owned(),
        })
        .await
        .expect("complete run 1");

    let started2 = fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_a.clone(),
            run_id: run2,
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-15T10:01:17Z".to_owned(),
        })
        .await
        .expect("start run 2 after run 1 completes");
    assert_eq!(started2.run.status, "running");

    let queue_final = fixture
        .turns
        .list_bot_queue(&room_a, &pid("prn_quill_bot"))
        .await
        .expect("queue after run 2 start");
    assert_eq!(queue_final.len(), 2);
    assert_eq!(queue_final[1].run_id, run3);
    assert_eq!(queue_final[1].queue_position, Some(1));
}

#[tokio::test]
async fn pre_execution_and_pre_publication_rechecks_block_removed_viewer_archived_expired_and_unapproved_disclosure()
 {
    let fixture = open_fixture("rechecks").await;
    let t0 = "2026-01-15T10:00:00Z";
    let room_id = create_room(
        &fixture,
        "Recheck Desk",
        &["prn_quill_bot", "prn_vigil_bot"],
        RoomKind::Persistent,
        None,
        None,
        "idem_recheck_room",
        t0,
    )
    .await;

    let msg = post_addressed_message(
        &fixture,
        &room_id,
        "Run both specialists with authorization rechecks.",
        &["prn_quill_bot", "prn_vigil_bot"],
        None,
        0,
        0,
        "idem_recheck_msg",
        "2026-01-15T10:01:00Z",
    )
    .await;
    let turn = msg.turn.as_ref().unwrap();
    let quill_run = turn
        .runs
        .iter()
        .find(|r| r.bot_principal_id == "prn_quill_bot")
        .unwrap()
        .run_id
        .clone();
    let vigil_run = turn
        .runs
        .iter()
        .find(|r| r.bot_principal_id == "prn_vigil_bot")
        .unwrap()
        .run_id
        .clone();

    // Start QUILL before downgrading VIGIL to viewer.
    fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_id.clone(),
            run_id: quill_run.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-15T10:01:05Z".to_owned(),
        })
        .await
        .expect("start quill");

    // Downgrade VIGIL to viewer BEFORE execution -> start_run must fail closed!
    fixture
        .membership
        .update_member(UpdateMemberCommand {
            bot_paused: None,
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_vigil_bot"),
            room_role: Some(RoomMembershipRole::Viewer),
            history_visible_from_seq: None,
            expected_roster_revision: 0,
            idempotency_key: Some(idem("idem_downgrade_vigil")),
            now: "2026-01-15T10:01:06Z".to_owned(),
        })
        .await
        .expect("downgrade vigil to viewer");

    let vigil_start = fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_id.clone(),
            run_id: vigil_run.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-15T10:01:07Z".to_owned(),
        })
        .await;
    assert!(matches!(
        vigil_start,
        Err(TurnStoreError::AuthorizationDenied {
            reason: MissingContributionReason::Removed,
            ..
        })
    ));

    // Private disclosure without approval must be blocked pre-publication.
    let private_body = "Derived private brokerage exposure summary.";
    let unapproved_pub = fixture
        .turns
        .complete_run_and_publish(CompleteRunAndPublishCommand {
            room_id: room_id.clone(),
            run_id: quill_run.clone(),
            expected_execution_generation: 1,
            kind: BotContributionKind::Dispatch,
            title: "Private Summary".to_owned(),
            summary: "Private".to_owned(),
            body: private_body.to_owned(),
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: Some(200),
            latency_display: None,
            query: None,
            tool_calls_used: 0,
            tokens_used: 120,
            elapsed_ms: 200,
            requires_private_disclosure: true,
            disclosure: None,
            now: "2026-01-15T10:01:10Z".to_owned(),
        })
        .await;
    assert!(matches!(
        unapproved_pub,
        Err(TurnStoreError::AuthorizationDenied {
            reason: MissingContributionReason::ApprovalDenied,
            ..
        })
    ));

    // Seed a pending disclosure proposal -> still denied until approved!
    let digest = compute_content_sha256(private_body);
    sqlx::query(
        "INSERT INTO disclosure_proposals ( \
             disclosure_id, owner_principal_id, requester_bot_id, requester_display_name, \
             initiating_principal_id, source_binding_id, source_run_id, destination_room_id, \
             audience_scope, proposed_summary, content_sha256, non_recallable_notice, \
             processing_destination_json, policy_version, status, revision, expires_at, \
             created_at, updated_at \
         ) VALUES ( \
             'dsc_private_01', 'prn_owner_human', 'prn_quill_bot', 'QUILL', \
             'prn_owner_human', NULL, ?, ?, 'room_members', ?, ?, \
             'Cannot be recalled once published.', '{\"kind\":\"local\",\"label\":\"Local\"}', \
             1, 'pending', 1, '2026-01-15T11:00:00Z', '2026-01-15T10:01:00Z', '2026-01-15T10:01:00Z' \
         )",
    )
    .bind(&quill_run)
    .bind(room_id.as_str())
    .bind(private_body)
    .bind(&digest)
    .execute(&fixture.pool)
    .await
    .expect("seed pending disclosure");

    let pending_pub = fixture
        .turns
        .verify_run_authorization(VerifyRunAuthQuery {
            room_id: room_id.clone(),
            run_id: quill_run.clone(),
            expected_execution_generation: Some(1),
            requires_private_disclosure: true,
            disclosure: Some(DisclosureCheckRequirement {
                disclosure_id: "dsc_private_01".to_owned(),
                expected_content_sha256: Some(digest.clone()),
                expected_audience_scope: Some("room_members".to_owned()),
            }),
            now: "2026-01-15T10:01:12Z".to_owned(),
        })
        .await;
    assert!(matches!(
        pending_pub,
        Err(TurnStoreError::AuthorizationDenied {
            reason: MissingContributionReason::ApprovalDenied,
            ..
        })
    ));

    // Approve disclosure proposal -> publication succeeds!
    sqlx::query(
        "UPDATE disclosure_proposals SET \
             status = 'approved', decider_principal_id = 'prn_owner_human', \
             decision = 'approve_once', decision_policy_version = 1, \
             non_recallable_acknowledged = 1, decided_at = '2026-01-15T10:01:13Z', \
             revision = 2, updated_at = '2026-01-15T10:01:13Z' \
         WHERE disclosure_id = 'dsc_private_01'",
    )
    .execute(&fixture.pool)
    .await
    .expect("approve disclosure");

    let approved_pub = fixture
        .turns
        .complete_run_and_publish(CompleteRunAndPublishCommand {
            room_id: room_id.clone(),
            run_id: quill_run,
            expected_execution_generation: 1,
            kind: BotContributionKind::Dispatch,
            title: "Approved Private Summary".to_owned(),
            summary: "Approved summary".to_owned(),
            body: private_body.to_owned(),
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: Some(300),
            latency_display: None,
            query: None,
            tool_calls_used: 1,
            tokens_used: 180,
            elapsed_ms: 300,
            requires_private_disclosure: true,
            disclosure: Some(DisclosureCheckRequirement {
                disclosure_id: "dsc_private_01".to_owned(),
                expected_content_sha256: Some(digest),
                expected_audience_scope: Some("room_members".to_owned()),
            }),
            now: "2026-01-15T10:01:14Z".to_owned(),
        })
        .await
        .expect("approved disclosure publishes");
    assert_eq!(approved_pub.run.status, "completed");

    // Now test temporary-room expiry and room archiving blocking execution/publication.
    let temp_room = create_room(
        &fixture,
        "Temp Room",
        &["prn_quill_bot"],
        RoomKind::Temporary,
        None,
        None,
        "idem_temp_room",
        t0,
    )
    .await;
    let temp_msg = post_addressed_message(
        &fixture,
        &temp_room,
        "Before expiry",
        &["prn_quill_bot"],
        None,
        0,
        0,
        "idem_temp_msg",
        "2026-01-15T10:01:00Z",
    )
    .await;
    let temp_run = temp_msg.turn.as_ref().unwrap().runs[0].run_id.clone();

    // After 24h TTL (`2026-01-16T10:00:00Z`), start_run denies execution!
    let expired_start = fixture
        .turns
        .start_run(StartRunCommand {
            room_id: temp_room.clone(),
            run_id: temp_run,
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-16T10:00:01Z".to_owned(),
        })
        .await;
    assert!(matches!(
        expired_start,
        Err(TurnStoreError::AuthorizationDenied {
            reason: MissingContributionReason::Cancelled,
            ..
        })
    ));

    // Archive a persistent room while a run is in-flight -> late publication is rejected!
    let arch_room = create_room(
        &fixture,
        "Archive Room",
        &["prn_quill_bot"],
        RoomKind::Persistent,
        None,
        None,
        "idem_arch_room",
        t0,
    )
    .await;
    let arch_msg = post_addressed_message(
        &fixture,
        &arch_room,
        "In-flight before archive",
        &["prn_quill_bot"],
        None,
        0,
        0,
        "idem_arch_msg",
        "2026-01-15T10:01:00Z",
    )
    .await;
    let arch_run = arch_msg.turn.as_ref().unwrap().runs[0].run_id.clone();
    fixture
        .turns
        .start_run(StartRunCommand {
            room_id: arch_room.clone(),
            run_id: arch_run.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-15T10:01:05Z".to_owned(),
        })
        .await
        .expect("start run before archive");

    fixture
        .lifecycle
        .archive_room(ArchiveRoomCommand {
            room_id: arch_room.clone(),
            actor_principal_id: pid("prn_owner_human"),
            reason: Some("Closing desk".to_owned()),
            expected_revision: arch_msg.room_revision,
            idempotency_key: Some(idem("idem_arch_now")),
            now: "2026-01-15T10:01:06Z".to_owned(),
        })
        .await
        .expect("archive room");

    let post_archive = fixture
        .turns
        .complete_run_and_publish(CompleteRunAndPublishCommand {
            room_id: arch_room.clone(),
            run_id: arch_run,
            expected_execution_generation: 1,
            kind: BotContributionKind::Dispatch,
            title: "Late".to_owned(),
            summary: "Late".to_owned(),
            body: "Should never publish after archive.".to_owned(),
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: Some(100),
            latency_display: None,
            query: None,
            tool_calls_used: 0,
            tokens_used: 50,
            elapsed_ms: 100,
            requires_private_disclosure: false,
            disclosure: None,
            now: "2026-01-15T10:01:07Z".to_owned(),
        })
        .await;
    assert!(post_archive.is_err());
    let replies = fixture
        .turns
        .list_trigger_replies(&arch_room, &arch_msg.contribution.contribution_id)
        .await
        .expect("list replies");
    assert!(
        replies.is_empty(),
        "archived room must not accept late replies"
    );

    // Removing a bot mid-flight also rejects late publication via generation fencing.
    let rem_room = create_room(
        &fixture,
        "Remove Room",
        &["prn_quill_bot"],
        RoomKind::Persistent,
        None,
        None,
        "idem_rem_room",
        t0,
    )
    .await;
    let rem_msg = post_addressed_message(
        &fixture,
        &rem_room,
        "In-flight before removal",
        &["prn_quill_bot"],
        None,
        0,
        0,
        "idem_rem_msg",
        "2026-01-15T10:01:00Z",
    )
    .await;
    let rem_run = rem_msg.turn.as_ref().unwrap().runs[0].run_id.clone();
    fixture
        .turns
        .start_run(StartRunCommand {
            room_id: rem_room.clone(),
            run_id: rem_run.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-15T10:01:05Z".to_owned(),
        })
        .await
        .expect("start run before removal");

    fixture
        .membership
        .remove_member(RemoveMemberCommand {
            room_id: rem_room.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_quill_bot"),
            expected_roster_revision: Some(0),
            now: "2026-01-15T10:01:06Z".to_owned(),
        })
        .await
        .expect("remove bot");

    let post_removal = fixture
        .turns
        .complete_run_and_publish(CompleteRunAndPublishCommand {
            room_id: rem_room.clone(),
            run_id: rem_run,
            expected_execution_generation: 1,
            kind: BotContributionKind::Dispatch,
            title: "Late removed".to_owned(),
            summary: "Late removed".to_owned(),
            body: "Should never publish after removal.".to_owned(),
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: Some(100),
            latency_display: None,
            query: None,
            tool_calls_used: 0,
            tokens_used: 50,
            elapsed_ms: 100,
            requires_private_disclosure: false,
            disclosure: None,
            now: "2026-01-15T10:01:07Z".to_owned(),
        })
        .await;
    assert!(matches!(
        post_removal,
        Err(TurnStoreError::StaleExecutionGeneration {
            expected: 1,
            actual: 2,
            ..
        })
    ));
}

#[tokio::test]
async fn trigger_reply_grouping_settlement_outcomes_and_coordinator_synthesis_guards() {
    let fixture = open_fixture("settlement").await;
    let t0 = "2026-01-15T10:00:00Z";
    let mara_principal = Principal::new(pid("prn_mara_bot"), PrincipalKind::Bot, "MARA")
        .expect("valid mara principal");
    let room_id = create_room(
        &fixture,
        "Settlement Room",
        &["prn_quill_bot", "prn_vigil_bot", "prn_mara_bot"],
        RoomKind::Persistent,
        Some(
            RoomReplyPolicy::coordinator_opt_in(&mara_principal, true, true)
                .expect("valid coordinator policy"),
        ),
        None,
        "idem_settle_room",
        t0,
    )
    .await;

    // 1. Partial turn: QUILL succeeds, VIGIL times out (60s D007), MARA synthesizes after both settle.
    let m1 = post_addressed_message(
        &fixture,
        &room_id,
        "Analyze exposure for Q4.",
        &["prn_quill_bot", "prn_vigil_bot"],
        None,
        0,
        0,
        "idem_settle_m1",
        "2026-01-15T10:01:00Z",
    )
    .await;
    let turn1 = m1.turn.as_ref().unwrap();
    let quill_run1 = turn1
        .runs
        .iter()
        .find(|r| r.bot_principal_id == "prn_quill_bot")
        .unwrap()
        .run_id
        .clone();
    let vigil_run1 = turn1
        .runs
        .iter()
        .find(|r| r.bot_principal_id == "prn_vigil_bot")
        .unwrap()
        .run_id
        .clone();

    fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_id.clone(),
            run_id: quill_run1.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-15T10:01:01Z".to_owned(),
        })
        .await
        .expect("start quill1");
    fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_id.clone(),
            run_id: vigil_run1.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-15T10:01:01Z".to_owned(),
        })
        .await
        .expect("start vigil1");

    // Coordinator synthesis CANNOT enqueue while planned contributors are still running!
    let early_synth = fixture
        .turns
        .enqueue_coordinator_synthesis_run(EnqueueCoordinatorSynthesisCommand {
            room_id: room_id.clone(),
            turn_id: turn1.turn_id.clone(),
            coordinator_principal_id: pid("prn_mara_bot"),
            now: "2026-01-15T10:01:05Z".to_owned(),
        })
        .await;
    assert!(early_synth.is_err());

    fixture
        .turns
        .complete_run_and_publish(CompleteRunAndPublishCommand {
            room_id: room_id.clone(),
            run_id: quill_run1,
            expected_execution_generation: 1,
            kind: BotContributionKind::Dispatch,
            title: "QUILL Note".to_owned(),
            summary: "Margins stable".to_owned(),
            body: "QUILL confirms Q4 margins remain within target band.".to_owned(),
            stance: Some(ContributionStance::Supports),
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: Some(4000),
            latency_display: None,
            query: None,
            tool_calls_used: 1,
            tokens_used: 450,
            elapsed_ms: 4000,
            requires_private_disclosure: false,
            disclosure: None,
            now: "2026-01-15T10:01:05Z".to_owned(),
        })
        .await
        .expect("complete quill1");

    // Confirm 60s D007 timeout helper boundary.
    assert!(!is_run_timed_out("2026-01-15T10:01:01Z", "2026-01-15T10:02:00Z", 60).unwrap());
    assert!(is_run_timed_out("2026-01-15T10:01:01Z", "2026-01-15T10:02:01Z", 60).unwrap());

    fixture
        .turns
        .terminate_run(TerminateRunCommand {
            room_id: room_id.clone(),
            run_id: vigil_run1.clone(),
            expected_execution_generation: Some(1),
            terminal_status: RoomBotRunStatus::TimedOut,
            reason: MissingContributionReason::TimedOut,
            detail: "exceeded 60s room timeout".to_owned(),
            tool_calls_used: 0,
            tokens_used: 0,
            elapsed_ms: 60_000,
            now: "2026-01-15T10:02:01Z".to_owned(),
        })
        .await
        .expect("timeout vigil1");

    // Late publication for timed-out VIGIL (gen 1 vs current gen 2) MUST be rejected.
    let late_vigil = fixture
        .turns
        .complete_run_and_publish(CompleteRunAndPublishCommand {
            room_id: room_id.clone(),
            run_id: vigil_run1,
            expected_execution_generation: 1,
            kind: BotContributionKind::Dispatch,
            title: "Late VIGIL".to_owned(),
            summary: "Late".to_owned(),
            body: "Late answer after timeout.".to_owned(),
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: Some(65_000),
            latency_display: None,
            query: None,
            tool_calls_used: 0,
            tokens_used: 100,
            elapsed_ms: 65_000,
            requires_private_disclosure: false,
            disclosure: None,
            now: "2026-01-15T10:02:05Z".to_owned(),
        })
        .await;
    assert!(matches!(
        late_vigil,
        Err(TurnStoreError::StaleExecutionGeneration {
            expected: 1,
            actual: 2,
            ..
        })
    ));

    // Now both planned contributors settled -> enqueue MARA synthesis!
    let mara_enqueued = fixture
        .turns
        .enqueue_coordinator_synthesis_run(EnqueueCoordinatorSynthesisCommand {
            room_id: room_id.clone(),
            turn_id: turn1.turn_id.clone(),
            coordinator_principal_id: pid("prn_mara_bot"),
            now: "2026-01-15T10:02:02Z".to_owned(),
        })
        .await
        .expect("enqueue mara synthesis");

    fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_id.clone(),
            run_id: mara_enqueued.run.run_id.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-01-15T10:02:03Z".to_owned(),
        })
        .await
        .expect("start mara synthesis");

    let mara_done = fixture
        .turns
        .complete_run_and_publish(CompleteRunAndPublishCommand {
            room_id: room_id.clone(),
            run_id: mara_enqueued.run.run_id,
            expected_execution_generation: 1,
            kind: BotContributionKind::Synthesis,
            title: "Desk Synthesis".to_owned(),
            summary: "QUILL filed; VIGIL timed out.".to_owned(),
            body: "Synthesized QUILL's dispatch while noting VIGIL timed out.".to_owned(),
            stance: Some(ContributionStance::Neutral),
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: Some(1000),
            latency_display: None,
            query: None,
            tool_calls_used: 0,
            tokens_used: 200,
            elapsed_ms: 1000,
            requires_private_disclosure: false,
            disclosure: None,
            now: "2026-01-15T10:02:04Z".to_owned(),
        })
        .await
        .expect("complete mara synthesis");

    let settled_partial = fixture
        .turns
        .settle_turn(SettleTurnCommand {
            room_id: room_id.clone(),
            turn_id: turn1.turn_id.clone(),
            now: "2026-01-15T10:02:05Z".to_owned(),
        })
        .await
        .expect("settle partial turn");
    assert_eq!(settled_partial.status, RoomTurnStatus::Partial.as_str());
    assert_eq!(
        settled_partial
            .coordinator_synthesis_contribution_id
            .as_deref(),
        Some(mara_done.contribution.contribution_id.as_str())
    );
    assert_eq!(settled_partial.missing_contributions.len(), 1);
    assert_eq!(
        settled_partial.missing_contributions[0].principal_id,
        "prn_vigil_bot"
    );
    assert_eq!(settled_partial.missing_contributions[0].reason, "timed_out");

    // Verify replies are grouped under the trigger in strict filing order.
    let grouped = fixture
        .turns
        .list_trigger_replies(&room_id, &m1.contribution.contribution_id)
        .await
        .expect("list grouped replies");
    assert_eq!(grouped.len(), 2);
    assert_eq!(grouped[0].author.principal_id, "prn_quill_bot");
    assert_eq!(grouped[1].author.principal_id, "prn_mara_bot");
    assert!(grouped[0].order < grouped[1].order);
    assert_eq!(
        grouped[0].parent_contribution_id.as_deref(),
        Some(m1.contribution.contribution_id.as_str())
    );
    assert_eq!(
        grouped[1].parent_contribution_id.as_deref(),
        Some(m1.contribution.contribution_id.as_str())
    );

    // 2. Zero usable contributions -> coordinator synthesis refused, turn settles as `failed`.
    let m2 = post_addressed_message(
        &fixture,
        &room_id,
        "Second check that fails.",
        &["prn_quill_bot"],
        None,
        0,
        0,
        "idem_settle_m2",
        "2026-01-15T10:03:00Z",
    )
    .await;
    let turn2 = m2.turn.as_ref().unwrap();
    fixture
        .turns
        .terminate_run(TerminateRunCommand {
            room_id: room_id.clone(),
            run_id: turn2.runs[0].run_id.clone(),
            expected_execution_generation: Some(1),
            terminal_status: RoomBotRunStatus::Failed,
            reason: MissingContributionReason::Failed,
            detail: "provider error".to_owned(),
            tool_calls_used: 0,
            tokens_used: 0,
            elapsed_ms: 500,
            now: "2026-01-15T10:03:02Z".to_owned(),
        })
        .await
        .expect("fail turn2 run");

    let refused_synth = fixture
        .turns
        .enqueue_coordinator_synthesis_run(EnqueueCoordinatorSynthesisCommand {
            room_id: room_id.clone(),
            turn_id: turn2.turn_id.clone(),
            coordinator_principal_id: pid("prn_mara_bot"),
            now: "2026-01-15T10:03:03Z".to_owned(),
        })
        .await;
    assert!(
        refused_synth.is_err(),
        "coordinator synthesis must refuse when zero usable contributions remain"
    );

    let settled_failed = fixture
        .turns
        .settle_turn(SettleTurnCommand {
            room_id: room_id.clone(),
            turn_id: turn2.turn_id.clone(),
            now: "2026-01-15T10:03:04Z".to_owned(),
        })
        .await
        .expect("settle failed turn");
    assert_eq!(settled_failed.status, RoomTurnStatus::Failed.as_str());
    assert!(
        settled_failed
            .coordinator_synthesis_contribution_id
            .is_none()
    );
    assert_eq!(settled_failed.missing_contributions.len(), 1);
    assert_eq!(settled_failed.missing_contributions[0].reason, "failed");

    // 3. All cancelled -> turn settles as `cancelled`.
    let m3 = post_addressed_message(
        &fixture,
        &room_id,
        "Third check cancelled.",
        &["prn_quill_bot"],
        None,
        0,
        0,
        "idem_settle_m3",
        "2026-01-15T10:04:00Z",
    )
    .await;
    let turn3 = m3.turn.as_ref().unwrap();
    fixture
        .turns
        .terminate_run(TerminateRunCommand {
            room_id: room_id.clone(),
            run_id: turn3.runs[0].run_id.clone(),
            expected_execution_generation: Some(1),
            terminal_status: RoomBotRunStatus::Cancelled,
            reason: MissingContributionReason::Cancelled,
            detail: "cancelled by initiator".to_owned(),
            tool_calls_used: 0,
            tokens_used: 0,
            elapsed_ms: 0,
            now: "2026-01-15T10:04:02Z".to_owned(),
        })
        .await
        .expect("cancel turn3 run");

    let settled_cancelled = fixture
        .turns
        .settle_turn(SettleTurnCommand {
            room_id: room_id.clone(),
            turn_id: turn3.turn_id.clone(),
            now: "2026-01-15T10:04:03Z".to_owned(),
        })
        .await
        .expect("settle cancelled turn");
    assert_eq!(settled_cancelled.status, RoomTurnStatus::Cancelled.as_str());
    assert_eq!(settled_cancelled.missing_contributions.len(), 1);
    assert_eq!(
        settled_cancelled.missing_contributions[0].reason,
        "cancelled"
    );
}

#[tokio::test]
async fn shared_cutoff_context_excludes_post_cutoff_messages_and_isolates_per_bot_boundaries() {
    let fixture = open_fixture("cutoff_isolation").await;
    let room_id = create_room(
        &fixture,
        "Cutoff Room",
        &["prn_quill_bot"],
        RoomKind::Persistent,
        None,
        None,
        "idem_cutoff_room",
        "2026-01-15T10:00:00Z",
    )
    .await;

    // Message M1 posted BEFORE VIGIL joins with FutureOnly history.
    let m1 = post_addressed_message(
        &fixture,
        &room_id,
        "Earlier note before VIGIL joined.",
        &[],
        None,
        0,
        0,
        "idem_cutoff_m1",
        "2026-01-15T10:01:00Z",
    )
    .await;

    invite_and_accept(
        &fixture.membership,
        &room_id,
        "prn_vigil_bot",
        PrincipalKind::Bot,
        RoomMembershipRole::Member,
        HistoryBoundaryMode::FutureOnly,
        "vigil_future",
        "2026-01-15T10:02:00Z",
    )
    .await;

    // Trigger message M2 addresses BOTH QUILL and VIGIL (roster_revision is now 1).
    let m2 = post_addressed_message(
        &fixture,
        &room_id,
        "Trigger addressing QUILL and VIGIL.",
        &["prn_quill_bot", "prn_vigil_bot"],
        None,
        1,
        0,
        "idem_cutoff_m2",
        "2026-01-15T10:03:00Z",
    )
    .await;
    let turn = m2.turn.as_ref().unwrap();
    let shared_cutoff = turn.input_cutoff_seq;

    // Message M3 arrives AFTER M2's input_cutoff_seq.
    let m3 = post_addressed_message(
        &fixture,
        &room_id,
        "Post-cutoff message that must not leak into earlier turn.",
        &[],
        None,
        1,
        0,
        "idem_cutoff_m3",
        "2026-01-15T10:04:00Z",
    )
    .await;

    let quill_ctx = fixture
        .turns
        .load_bot_context_at_cutoff(
            &pid("prn_quill_bot"),
            &room_id,
            shared_cutoff,
            "2026-01-15T10:04:05Z",
        )
        .await
        .expect("quill context");
    let vigil_ctx = fixture
        .turns
        .load_bot_context_at_cutoff(
            &pid("prn_vigil_bot"),
            &room_id,
            shared_cutoff,
            "2026-01-15T10:04:05Z",
        )
        .await
        .expect("vigil context");

    assert_eq!(quill_ctx.input_cutoff_seq, shared_cutoff);
    assert_eq!(vigil_ctx.input_cutoff_seq, shared_cutoff);
    assert!(!quill_ctx.personal_resource_access_granted);
    assert!(!quill_ctx.private_publish_permission_granted);
    assert!(!vigil_ctx.personal_resource_access_granted);
    assert!(!vigil_ctx.private_publish_permission_granted);

    let quill_ids: Vec<&str> = quill_ctx
        .messages
        .iter()
        .map(|m| m.contribution_id.as_str())
        .collect();
    let vigil_ids: Vec<&str> = vigil_ctx
        .messages
        .iter()
        .map(|m| m.contribution_id.as_str())
        .collect();

    assert!(quill_ids.contains(&m1.contribution.contribution_id.as_str()));
    assert!(quill_ids.contains(&m2.contribution.contribution_id.as_str()));
    assert!(
        !quill_ids.contains(&m3.contribution.contribution_id.as_str()),
        "post-cutoff message must be excluded"
    );

    assert!(
        !vigil_ids.contains(&m1.contribution.contribution_id.as_str()),
        "future-only bot must not see pre-join messages"
    );
    assert!(vigil_ids.contains(&m2.contribution.contribution_id.as_str()));
    assert!(
        !vigil_ids.contains(&m3.contribution.contribution_id.as_str()),
        "post-cutoff message must be excluded"
    );
}
