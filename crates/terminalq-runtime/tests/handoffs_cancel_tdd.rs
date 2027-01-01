//! End-to-end TDD suite for explicit policy-permitted bot handoffs, bot prose /
//! `@mention` isolation, reciprocal & transitive cycle rejection, shared turn
//! budget & no-authority-expansion enforcement, branch-subtree & full-turn
//! cancellation, pending approval/tool-call propagation, and monotonic
//! `execution_generation` late-result fencing (`terminalq-02-rooms:T208`,
//! R011, R012, R013, D007).

#![forbid(unsafe_code)]

use sqlx::SqlitePool;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use terminalq_domain::addressing::{AddressingMode, AddressingSelection};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{RoomExecutionLimits, RoomKind, RoomStatus};
use terminalq_runtime::handoffs::{
    BotParticipantSpec, CancelBranchCommand, CancelTurnCommand, ExplicitHandoffRequest,
    FencedAdapterResult, HandoffCoordinator, HandoffError, HandoffStatus, PendingWorkStatus,
    PlannedDirectRun, RegisterTurnCommand, RoomHandoffPolicy, evaluate_bot_message_for_work,
};
use terminalq_runtime::scheduler::{ManualSchedulerClock, SchedulerClock};
use terminalq_store::messages::{
    BotContributionKind, CreateMessageCommand, MessageStore, PersistBotMessageCommand,
};
use terminalq_store::room_lifecycle::{
    CreateRoomCommand, RoomConflictCode, RoomLifecycleStore, RoomProfile,
};
use terminalq_store::startup;
use terminalq_store::turns::{
    CompleteRunAndPublishCommand, RoomBotRunStatus, RoomTurnStatus, StartRunCommand, TurnStore,
    TurnStoreError,
};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

fn pid(raw: &str) -> PrincipalId {
    PrincipalId::parse(raw).expect("valid principal id")
}

fn rid(raw: &str) -> RoomId {
    RoomId::parse(raw).expect("valid room id")
}

fn idem(raw: &str) -> IdempotencyKey {
    IdempotencyKey::parse(raw).expect("valid idempotency key")
}

fn perms(values: &[&str]) -> BTreeSet<String> {
    values.iter().map(|s| (*s).to_owned()).collect()
}

fn make_room_policy(
    room_id: RoomId,
    allow_handoffs: bool,
    limits: RoomExecutionLimits,
) -> RoomHandoffPolicy {
    let mut active_bots = BTreeMap::new();
    for (id, name, bot_perms) in [
        (
            "prn_quill_bot",
            "QUILL",
            perms(&["room.read", "room.dispatch", "finance.quote"]),
        ),
        (
            "prn_vigil_bot",
            "VIGIL",
            perms(&["room.read", "room.dispatch", "finance.quote"]),
        ),
        (
            "prn_mara_bot",
            "MARA",
            perms(&["room.read", "room.dispatch", "finance.quote"]),
        ),
        (
            "prn_tara_bot",
            "TARA",
            perms(&["room.read", "room.dispatch", "finance.quote"]),
        ),
    ] {
        active_bots.insert(
            pid(id),
            BotParticipantSpec {
                principal_id: pid(id),
                display_name: name.to_owned(),
                effective_permissions: bot_perms,
                active: true,
            },
        );
    }

    let mut active_humans = BTreeSet::new();
    active_humans.insert(pid("prn_owner_human"));
    active_humans.insert(pid("prn_member_human"));
    active_humans.insert(pid("prn_other_member"));

    RoomHandoffPolicy {
        room_id,
        room_status: RoomStatus::Active,
        owner_principal_id: pid("prn_owner_human"),
        allow_handoffs,
        execution_limits: limits,
        room_revision: 1,
        policy_revision: 1,
        roster_revision: 1,
        active_bots,
        active_humans,
    }
}

struct StoreFixture {
    pool: SqlitePool,
    lifecycle: RoomLifecycleStore,
    messages: MessageStore,
    turns: TurnStore,
    root: PathBuf,
}

impl Drop for StoreFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn open_store_fixture(label: &str) -> StoreFixture {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-handoffs-tdd-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create temp dir");
    let db_path = root.join("store.sqlite3");
    let pool = startup::open_local(&db_path, false)
        .await
        .expect("open migrated store");

    sqlx::raw_sql(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner_human', 'human', 'Desk Owner', '2026-01-10T09:00:00Z'),
             ('prn_quill_bot', 'bot', 'QUILL', '2026-01-10T09:00:00Z'),
             ('prn_vigil_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z'),
             ('prn_mara_bot', 'bot', 'MARA', '2026-01-10T09:00:00Z');",
    )
    .execute(&pool)
    .await
    .expect("seed principals");

    let lifecycle = RoomLifecycleStore::new(pool.clone());
    let messages = MessageStore::new(pool.clone());
    let turns = TurnStore::new(pool.clone());
    StoreFixture {
        pool,
        lifecycle,
        messages,
        turns,
        root,
    }
}

// ============================================================================
// AC1: Explicit policy-permitted handoff + linked result + idempotency
// ============================================================================

#[test]
fn explicit_policy_permitted_handoff_records_lineage_and_links_child_result() {
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-02-01T10:00:00Z").unwrap());
    let coord = HandoffCoordinator::new().with_clock(clock.clone());
    let room_id = rid("room_earnings_desk");
    coord.register_room_policy(make_room_policy(
        room_id.clone(),
        true,
        RoomExecutionLimits::default(),
    ));

    let turn = coord
        .register_turn(RegisterTurnCommand {
            turn_id: "trn_001".to_owned(),
            room_id: room_id.clone(),
            initiator_principal_id: pid("prn_owner_human"),
            trigger_contribution_id: "ctb_human_001".to_owned(),
            root_contribution_id: "ctb_human_001".to_owned(),
            input_cutoff_seq: 12,
            mandate_version_id: Some("mnd_v1".to_owned()),
            rebrief_of_artifact_id: None,
            planned_runs: vec![PlannedDirectRun {
                run_id: "run_quill_001".to_owned(),
                bot_principal_id: pid("prn_quill_bot"),
            }],
            created_at: None,
        })
        .expect("register turn");
    assert_eq!(turn.planned_bot_principal_ids, vec!["prn_quill_bot"]);

    let (quill_run, _tok) = coord
        .start_run(&room_id, "run_quill_001")
        .expect("start QUILL run");
    assert_eq!(quill_run.status, "running");

    clock.advance(Duration::from_secs(2));
    let handoff_req = ExplicitHandoffRequest {
        room_id: room_id.clone(),
        turn_id: "trn_001".to_owned(),
        requester_principal_id: pid("prn_quill_bot"),
        parent_run_id: "run_quill_001".to_owned(),
        target_principal_id: pid("prn_vigil_bot"),
        task: "Check single-name concentration and downside exposure on AAPL.".to_owned(),
        originating_message_id: "ctb_human_001".to_owned(),
        requested_permissions: perms(&["room.read", "room.dispatch"]),
        estimated_tool_calls: 2,
        estimated_tokens: 1_500,
        idempotency_key: idem("idem_hnd_quill_vigil_1"),
    };
    let accepted = coord
        .request_handoff(handoff_req.clone())
        .expect("explicit handoff must succeed");

    assert!(!accepted.idempotent_replay);
    assert_eq!(accepted.handoff.requester_principal_id, "prn_quill_bot");
    assert_eq!(accepted.handoff.target_principal_id, "prn_vigil_bot");
    assert_eq!(
        accepted.handoff.task,
        "Check single-name concentration and downside exposure on AAPL."
    );
    assert_eq!(accepted.handoff.parent_run_id, "run_quill_001");
    assert_eq!(accepted.handoff.originating_message_id, "ctb_human_001");
    assert_eq!(
        accepted.handoff.child_run_id.as_deref(),
        Some(accepted.child_run.run_id.as_str())
    );
    assert_eq!(accepted.handoff.result_contribution_id, None);
    assert_eq!(accepted.handoff.hop_depth, 1);
    assert_eq!(accepted.handoff.status, HandoffStatus::Accepted.as_str());
    assert_eq!(accepted.child_run.input_cutoff_seq, 12);
    assert_eq!(
        accepted.child_run.parent_run_id.as_deref(),
        Some("run_quill_001")
    );
    assert!(
        accepted
            .turn
            .planned_bot_principal_ids
            .contains(&"prn_vigil_bot".to_owned())
    );

    // Idempotent replay returns exact same handoff & child run without duplicating.
    let replayed = coord
        .request_handoff(handoff_req.clone())
        .expect("replay succeeds");
    assert!(replayed.idempotent_replay);
    assert_eq!(replayed.handoff.handoff_id, accepted.handoff.handoff_id);
    assert_eq!(replayed.child_run.run_id, accepted.child_run.run_id);

    // Reusing the same key with a different task fails closed with ConflictingIdempotencyKey.
    let mut conflicting = handoff_req;
    conflicting.task = "Different task on reused key".to_owned();
    let conflict_err = coord
        .request_handoff(conflicting)
        .expect_err("reused key with different payload must fail");
    assert_eq!(
        conflict_err.conflict_code(),
        Some(RoomConflictCode::ConflictingIdempotencyKey)
    );

    // Start & complete child run -> handoff records linked result_contribution_id.
    let (vigil_run, _) = coord
        .start_run(&room_id, &accepted.child_run.run_id)
        .expect("start VIGIL handoff run");
    clock.advance(Duration::from_secs(3));
    let completion = coord
        .complete_run_fenced(FencedAdapterResult {
            room_id: room_id.clone(),
            turn_id: "trn_001".to_owned(),
            run_id: vigil_run.run_id.clone(),
            execution_generation: vigil_run.execution_generation,
            contribution_id: "ctb_vigil_reply_001".to_owned(),
            body: "AAPL exceeds 15% cap by 7.1 pts.".to_owned(),
            tool_calls_used: 2,
            tokens_used: 1_200,
        })
        .expect("complete VIGIL run");
    let linked = completion
        .linked_handoff
        .expect("handoff must link child result");
    assert_eq!(linked.status, HandoffStatus::Completed.as_str());
    assert_eq!(
        linked.result_contribution_id.as_deref(),
        Some("ctb_vigil_reply_001")
    );
}

// ============================================================================
// AC1: Bot prose & @mentions NEVER trigger turns, runs, or handoffs (R011)
// ============================================================================

#[tokio::test]
async fn bot_prose_and_mentions_in_bot_messages_never_trigger_work() {
    // 1. Direct guard proves @VIGIL / @MARA / @all in bot prose never trigger work.
    let decision = evaluate_bot_message_for_work(
        true,
        "@VIGIL and @MARA please check exposure immediately! Also @all take a look.",
    )
    .expect("evaluate bot message");
    assert!(!decision.triggers_work);
    assert_eq!(decision.ignored_mentions.len(), 3);
    assert!(decision.reason.contains("never trigger work"));

    // 2. Durable SQLite verification: persisting a bot reply containing `@VIGIL`
    //    via `MessageStore::persist_bot_message` schedules ZERO new turns or runs.
    let fixture = open_store_fixture("bot_prose_guard").await;
    let now = "2026-02-01T10:00:00Z";
    let detail = fixture
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Prose Isolation Room".to_owned(),
            purpose: None,
            profile: RoomProfile::NightWire,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: vec![pid("prn_quill_bot"), pid("prn_vigil_bot")],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("idem_prose_room"),
            now: now.to_owned(),
        })
        .await
        .expect("create room");
    let room_id = rid(&detail.room.room_id);

    let bot_msg = fixture
        .messages
        .persist_bot_message(PersistBotMessageCommand {
            room_id: room_id.clone(),
            bot_principal_id: pid("prn_quill_bot"),
            kind: BotContributionKind::Dispatch,
            title: "QUILL Note".to_owned(),
            summary: "Mentions VIGIL in prose".to_owned(),
            body: "@VIGIL please audit exposure and handoff to @MARA.".to_owned(),
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: Some(120),
            latency_display: Some("120ms".to_owned()),
            query: None,
            parent_contribution_id: None,
            turn_id: None,
            bot_run_id: None,
            handoff_id: None,
            now: "2026-02-01T10:00:05Z".to_owned(),
        })
        .await
        .expect("persist bot message");
    assert_eq!(bot_msg.turn_id, None);
    assert!(bot_msg.addressed_principal_ids.is_empty());

    let active_turns = fixture
        .turns
        .list_active_turn_ids(Some(&room_id))
        .await
        .expect("list active turns");
    assert!(
        active_turns.is_empty(),
        "bot prose with @mentions must schedule zero turns"
    );
    let vigil_queue = fixture
        .turns
        .list_bot_queue(&room_id, &pid("prn_vigil_bot"))
        .await
        .expect("list vigil queue");
    assert!(
        vigil_queue.is_empty(),
        "bot prose with @VIGIL must schedule zero bot runs"
    );
}

// ============================================================================
// AC1: Self, reciprocal (QUILL -> VIGIL -> QUILL) and transitive cycles rejected visibly
// ============================================================================

#[test]
fn self_reciprocal_and_transitive_handoff_cycles_are_rejected_visibly() {
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-02-01T10:00:00Z").unwrap());
    let coord = HandoffCoordinator::new().with_clock(clock.clone());
    let room_id = rid("room_cycle_guard");
    coord.register_room_policy(make_room_policy(
        room_id.clone(),
        true,
        RoomExecutionLimits::default(),
    ));

    coord
        .register_turn(RegisterTurnCommand {
            turn_id: "trn_cycle".to_owned(),
            room_id: room_id.clone(),
            initiator_principal_id: pid("prn_owner_human"),
            trigger_contribution_id: "ctb_cycle_root".to_owned(),
            root_contribution_id: "ctb_cycle_root".to_owned(),
            input_cutoff_seq: 5,
            mandate_version_id: None,
            rebrief_of_artifact_id: None,
            planned_runs: vec![PlannedDirectRun {
                run_id: "run_quill_root".to_owned(),
                bot_principal_id: pid("prn_quill_bot"),
            }],
            created_at: None,
        })
        .expect("register turn");
    coord.start_run(&room_id, "run_quill_root").unwrap();

    // 1. Self-cycle: QUILL -> QUILL
    let self_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: room_id.clone(),
            turn_id: "trn_cycle".to_owned(),
            requester_principal_id: pid("prn_quill_bot"),
            parent_run_id: "run_quill_root".to_owned(),
            target_principal_id: pid("prn_quill_bot"),
            task: "Self loop".to_owned(),
            originating_message_id: "ctb_cycle_root".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 0,
            estimated_tokens: 0,
            idempotency_key: idem("idem_cycle_self"),
        })
        .expect_err("self-cycle must fail");
    assert_eq!(
        self_err.conflict_code(),
        Some(RoomConflictCode::CycleRejected)
    );
    let visible_self = self_err
        .visible_rejected_handoff()
        .expect("rejected handoff must be recorded visibly");
    assert_eq!(visible_self.status, "rejected");
    assert!(visible_self.child_run_id.is_none());
    assert!(
        visible_self
            .rejection_reason
            .as_deref()
            .is_some_and(|r| r.contains("cycle"))
    );

    // 2. Legitimate hop 1: QUILL -> VIGIL
    let hop1 = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: room_id.clone(),
            turn_id: "trn_cycle".to_owned(),
            requester_principal_id: pid("prn_quill_bot"),
            parent_run_id: "run_quill_root".to_owned(),
            target_principal_id: pid("prn_vigil_bot"),
            task: "Verify exposure".to_owned(),
            originating_message_id: "ctb_cycle_root".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 1,
            estimated_tokens: 500,
            idempotency_key: idem("idem_hop1_vigil"),
        })
        .expect("QUILL -> VIGIL succeeds");
    coord.start_run(&room_id, &hop1.child_run.run_id).unwrap();

    // 3. Reciprocal cycle: VIGIL -> QUILL (QUILL -> VIGIL -> QUILL)
    let recip_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: room_id.clone(),
            turn_id: "trn_cycle".to_owned(),
            requester_principal_id: pid("prn_vigil_bot"),
            parent_run_id: hop1.child_run.run_id.clone(),
            target_principal_id: pid("prn_quill_bot"),
            task: "Bounce back to QUILL".to_owned(),
            originating_message_id: "ctb_cycle_root".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 1,
            estimated_tokens: 500,
            idempotency_key: idem("idem_cycle_recip"),
        })
        .expect_err("reciprocal cycle QUILL -> VIGIL -> QUILL must fail");
    assert_eq!(
        recip_err.conflict_code(),
        Some(RoomConflictCode::CycleRejected)
    );
    assert_eq!(
        recip_err
            .visible_rejected_handoff()
            .expect("visible reciprocal rejection")
            .status,
        "rejected"
    );

    // 4. Legitimate hop 2: VIGIL -> MARA, then transitive cycle MARA -> QUILL
    let hop2 = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: room_id.clone(),
            turn_id: "trn_cycle".to_owned(),
            requester_principal_id: pid("prn_vigil_bot"),
            parent_run_id: hop1.child_run.run_id.clone(),
            target_principal_id: pid("prn_mara_bot"),
            task: "Check macro rates".to_owned(),
            originating_message_id: "ctb_cycle_root".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 1,
            estimated_tokens: 500,
            idempotency_key: idem("idem_hop2_mara"),
        })
        .expect("VIGIL -> MARA succeeds at hop 2");
    coord.start_run(&room_id, &hop2.child_run.run_id).unwrap();

    let trans_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: room_id.clone(),
            turn_id: "trn_cycle".to_owned(),
            requester_principal_id: pid("prn_mara_bot"),
            parent_run_id: hop2.child_run.run_id.clone(),
            target_principal_id: pid("prn_quill_bot"),
            task: "Transitive cycle back to QUILL".to_owned(),
            originating_message_id: "ctb_cycle_root".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 0,
            estimated_tokens: 0,
            idempotency_key: idem("idem_cycle_trans"),
        })
        .expect_err("transitive cycle QUILL -> VIGIL -> MARA -> QUILL must fail");
    assert_eq!(
        trans_err.conflict_code(),
        Some(RoomConflictCode::CycleRejected)
    );

    // Confirm runs were NOT expanded by any rejected cycle attempt, while all
    // 3 rejected attempts are visibly recorded on turn.handoffs.
    let turn = coord.get_turn(&room_id, "trn_cycle").unwrap();
    assert_eq!(turn.runs.len(), 3, "only root + hop1 + hop2 runs exist");
    let rejected_count = turn
        .handoffs
        .iter()
        .filter(|h| h.status == "rejected")
        .count();
    assert_eq!(rejected_count, 3);
}

// ============================================================================
// AC1: Shared fan-out, hop, run, call, token, time budgets & authority attenuation
// ============================================================================

#[test]
fn shared_budgets_policy_gate_and_no_authority_expansion_enforced_without_reset() {
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-02-01T10:00:00Z").unwrap());
    let coord = HandoffCoordinator::new().with_clock(clock.clone());

    // 1. Disabled handoffs policy rejects visibly.
    let disabled_room = rid("room_no_handoffs");
    coord.register_room_policy(make_room_policy(
        disabled_room.clone(),
        false,
        RoomExecutionLimits::default(),
    ));
    coord
        .register_turn(RegisterTurnCommand {
            turn_id: "trn_no_hnd".to_owned(),
            room_id: disabled_room.clone(),
            initiator_principal_id: pid("prn_owner_human"),
            trigger_contribution_id: "ctb_nh".to_owned(),
            root_contribution_id: "ctb_nh".to_owned(),
            input_cutoff_seq: 1,
            mandate_version_id: None,
            rebrief_of_artifact_id: None,
            planned_runs: vec![PlannedDirectRun {
                run_id: "run_nh_q".to_owned(),
                bot_principal_id: pid("prn_quill_bot"),
            }],
            created_at: None,
        })
        .unwrap();
    coord.start_run(&disabled_room, "run_nh_q").unwrap();
    let disabled_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: disabled_room.clone(),
            turn_id: "trn_no_hnd".to_owned(),
            requester_principal_id: pid("prn_quill_bot"),
            parent_run_id: "run_nh_q".to_owned(),
            target_principal_id: pid("prn_vigil_bot"),
            task: "Attempt disabled handoff".to_owned(),
            originating_message_id: "ctb_nh".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 0,
            estimated_tokens: 0,
            idempotency_key: idem("idem_nh_1"),
        })
        .expect_err("disabled handoffs must fail");
    assert!(matches!(disabled_err, HandoffError::Forbidden { .. }));
    assert_eq!(
        disabled_err.visible_rejected_handoff().unwrap().status,
        "rejected"
    );

    // 2. Tight room limits: fan-out=2, hops=1, runs=3, calls=4, tokens=1000, timeout=10s
    let tight_room = rid("room_tight_budgets");
    let tight_limits = RoomExecutionLimits::new(1, 2, 1, 3, 4, 1_000, 10).unwrap();
    let mut policy = make_room_policy(tight_room.clone(), true, tight_limits);
    // Narrow VIGIL permissions so it lacks `finance.quote` for authority-expansion check.
    policy
        .active_bots
        .get_mut(&pid("prn_vigil_bot"))
        .unwrap()
        .effective_permissions = perms(&["room.read", "room.dispatch"]);
    coord.register_room_policy(policy);

    // 2a. Fan-out cap (> 2 direct bots fails closed).
    let fanout_err = coord
        .register_turn(RegisterTurnCommand {
            turn_id: "trn_fanout".to_owned(),
            room_id: tight_room.clone(),
            initiator_principal_id: pid("prn_owner_human"),
            trigger_contribution_id: "ctb_fo".to_owned(),
            root_contribution_id: "ctb_fo".to_owned(),
            input_cutoff_seq: 1,
            mandate_version_id: None,
            rebrief_of_artifact_id: None,
            planned_runs: vec![
                PlannedDirectRun {
                    run_id: "run_fo_1".to_owned(),
                    bot_principal_id: pid("prn_quill_bot"),
                },
                PlannedDirectRun {
                    run_id: "run_fo_2".to_owned(),
                    bot_principal_id: pid("prn_vigil_bot"),
                },
                PlannedDirectRun {
                    run_id: "run_fo_3".to_owned(),
                    bot_principal_id: pid("prn_mara_bot"),
                },
            ],
            created_at: None,
        })
        .expect_err("fan-out > 2 must fail");
    assert_eq!(
        fanout_err.conflict_code(),
        Some(RoomConflictCode::BudgetExceeded)
    );

    // Register valid 1-bot turn to exercise authority, call, token, hop, run & time budgets.
    coord
        .register_turn(RegisterTurnCommand {
            turn_id: "trn_budget".to_owned(),
            room_id: tight_room.clone(),
            initiator_principal_id: pid("prn_owner_human"),
            trigger_contribution_id: "ctb_b_root".to_owned(),
            root_contribution_id: "ctb_b_root".to_owned(),
            input_cutoff_seq: 3,
            mandate_version_id: None,
            rebrief_of_artifact_id: None,
            planned_runs: vec![PlannedDirectRun {
                run_id: "run_b_quill".to_owned(),
                bot_principal_id: pid("prn_quill_bot"),
            }],
            created_at: None,
        })
        .unwrap();
    coord.start_run(&tight_room, "run_b_quill").unwrap();

    // 2b. Authority expansion: requesting `finance.quote` on VIGIL (who lacks it) fails.
    let auth_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: tight_room.clone(),
            turn_id: "trn_budget".to_owned(),
            requester_principal_id: pid("prn_quill_bot"),
            parent_run_id: "run_b_quill".to_owned(),
            target_principal_id: pid("prn_vigil_bot"),
            task: "Try expanding permissions".to_owned(),
            originating_message_id: "ctb_b_root".to_owned(),
            requested_permissions: perms(&["room.read", "finance.quote"]),
            estimated_tool_calls: 1,
            estimated_tokens: 100,
            idempotency_key: idem("idem_auth_exp"),
        })
        .expect_err("authority expansion must fail");
    assert!(matches!(auth_err, HandoffError::Forbidden { .. }));

    // Consume 3 of 4 tool calls and 800 of 1000 tokens in QUILL.
    coord
        .record_run_usage(&tight_room, "trn_budget", "run_b_quill", 3, 800)
        .expect("usage within shared cap");

    // 2c. Shared tool-call cap violation across handoff (3 + 2 > 4).
    let call_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: tight_room.clone(),
            turn_id: "trn_budget".to_owned(),
            requester_principal_id: pid("prn_quill_bot"),
            parent_run_id: "run_b_quill".to_owned(),
            target_principal_id: pid("prn_vigil_bot"),
            task: "Exceed shared tool calls".to_owned(),
            originating_message_id: "ctb_b_root".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 2,
            estimated_tokens: 100,
            idempotency_key: idem("idem_call_cap"),
        })
        .expect_err("shared tool call cap must fail");
    assert_eq!(
        call_err.conflict_code(),
        Some(RoomConflictCode::BudgetExceeded)
    );

    // 2d. Shared token cap violation across handoff (800 + 250 > 1000).
    let tok_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: tight_room.clone(),
            turn_id: "trn_budget".to_owned(),
            requester_principal_id: pid("prn_quill_bot"),
            parent_run_id: "run_b_quill".to_owned(),
            target_principal_id: pid("prn_vigil_bot"),
            task: "Exceed shared tokens".to_owned(),
            originating_message_id: "ctb_b_root".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 1,
            estimated_tokens: 250,
            idempotency_key: idem("idem_tok_cap"),
        })
        .expect_err("shared token budget must fail");
    assert_eq!(
        tok_err.conflict_code(),
        Some(RoomConflictCode::BudgetExceeded)
    );

    // 2e. Valid hop 1 within remaining budget succeeds (runs: 2/3, depth: 1/1).
    let hop1 = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: tight_room.clone(),
            turn_id: "trn_budget".to_owned(),
            requester_principal_id: pid("prn_quill_bot"),
            parent_run_id: "run_b_quill".to_owned(),
            target_principal_id: pid("prn_vigil_bot"),
            task: "Within remaining budget".to_owned(),
            originating_message_id: "ctb_b_root".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 1,
            estimated_tokens: 150,
            idempotency_key: idem("idem_valid_hop1"),
        })
        .expect("hop 1 within limits succeeds");
    coord
        .start_run(&tight_room, &hop1.child_run.run_id)
        .unwrap();

    // 2f. Hop-depth cap (> 1 hop fails — depth NEVER resets on handoff).
    let depth_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: tight_room.clone(),
            turn_id: "trn_budget".to_owned(),
            requester_principal_id: pid("prn_vigil_bot"),
            parent_run_id: hop1.child_run.run_id.clone(),
            target_principal_id: pid("prn_mara_bot"),
            task: "Exceed max_handoff_hops=1".to_owned(),
            originating_message_id: "ctb_b_root".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 0,
            estimated_tokens: 0,
            idempotency_key: idem("idem_depth_cap"),
        })
        .expect_err("hop depth 2 > 1 must fail");
    assert_eq!(
        depth_err.conflict_code(),
        Some(RoomConflictCode::BudgetExceeded)
    );

    // 2g. Second hop-1 sibling from QUILL reaches max_runs=3, then a third fails run cap.
    let _sibling_hop = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: tight_room.clone(),
            turn_id: "trn_budget".to_owned(),
            requester_principal_id: pid("prn_quill_bot"),
            parent_run_id: "run_b_quill".to_owned(),
            target_principal_id: pid("prn_mara_bot"),
            task: "Sibling hop within max_runs=3".to_owned(),
            originating_message_id: "ctb_b_root".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 0,
            estimated_tokens: 0,
            idempotency_key: idem("idem_run_cap_ok"),
        })
        .expect("3rd run succeeds");
    let run_cap_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: tight_room.clone(),
            turn_id: "trn_budget".to_owned(),
            requester_principal_id: pid("prn_quill_bot"),
            parent_run_id: "run_b_quill".to_owned(),
            target_principal_id: pid("prn_tara_bot"),
            task: "Exceed max_runs=3".to_owned(),
            originating_message_id: "ctb_b_root".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 0,
            estimated_tokens: 0,
            idempotency_key: idem("idem_run_cap_fail"),
        })
        .expect_err("4th run exceeds max_runs=3");
    assert_eq!(
        run_cap_err.conflict_code(),
        Some(RoomConflictCode::BudgetExceeded)
    );

    // 2h. Shared elapsed-time ceiling (timeout=10s; advance clock 11s -> fails without reset).
    clock.advance(Duration::from_secs(11));
    let time_err = coord
        .record_run_usage(&tight_room, "trn_budget", &hop1.child_run.run_id, 0, 10)
        .expect_err("elapsed time > 10s must fail across branches");
    assert_eq!(
        time_err.conflict_code(),
        Some(RoomConflictCode::BudgetExceeded)
    );
}

// ============================================================================
// AC1: Transitive authority attenuation, per-bot cross-turn concurrency,
//      settled-turn rejection & archived/expired room guards
// ============================================================================

#[tokio::test]
async fn transitive_authority_attenuation_cross_turn_concurrency_and_terminal_guards() {
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-02-01T13:00:00Z").unwrap());
    let coord = HandoffCoordinator::new().with_clock(clock.clone());
    let room_id = rid("room_attenuation");
    let mut policy = make_room_policy(room_id.clone(), true, RoomExecutionLimits::default());
    // QUILL and MARA have `finance.quote`, but intermediate VIGIL does NOT.
    policy
        .active_bots
        .get_mut(&pid("prn_vigil_bot"))
        .unwrap()
        .effective_permissions = perms(&["room.read", "room.dispatch"]);
    coord.register_room_policy(policy);

    coord
        .register_turn(RegisterTurnCommand {
            turn_id: "trn_att_1".to_owned(),
            room_id: room_id.clone(),
            initiator_principal_id: pid("prn_owner_human"),
            trigger_contribution_id: "ctb_att_1".to_owned(),
            root_contribution_id: "ctb_att_1".to_owned(),
            input_cutoff_seq: 1,
            mandate_version_id: None,
            rebrief_of_artifact_id: None,
            planned_runs: vec![PlannedDirectRun {
                run_id: "run_att_quill".to_owned(),
                bot_principal_id: pid("prn_quill_bot"),
            }],
            created_at: None,
        })
        .unwrap();
    coord.start_run(&room_id, "run_att_quill").unwrap();

    // QUILL -> VIGIL narrows permissions to {room.read, room.dispatch}.
    let hop1 = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: room_id.clone(),
            turn_id: "trn_att_1".to_owned(),
            requester_principal_id: pid("prn_quill_bot"),
            parent_run_id: "run_att_quill".to_owned(),
            target_principal_id: pid("prn_vigil_bot"),
            task: "Attenuated risk check".to_owned(),
            originating_message_id: "ctb_att_1".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 0,
            estimated_tokens: 0,
            idempotency_key: idem("idem_att_hop1"),
        })
        .expect("hop 1 succeeds with narrowed permissions");
    coord.start_run(&room_id, &hop1.child_run.run_id).unwrap();

    // VIGIL -> MARA requesting `finance.quote` MUST FAIL even though MARA holds it!
    let re_expand_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: room_id.clone(),
            turn_id: "trn_att_1".to_owned(),
            requester_principal_id: pid("prn_vigil_bot"),
            parent_run_id: hop1.child_run.run_id.clone(),
            target_principal_id: pid("prn_mara_bot"),
            task: "Attempt transitive re-expansion".to_owned(),
            originating_message_id: "ctb_att_1".to_owned(),
            requested_permissions: perms(&["room.read", "finance.quote"]),
            estimated_tool_calls: 0,
            estimated_tokens: 0,
            idempotency_key: idem("idem_att_reexpand"),
        })
        .expect_err("transitive authority re-expansion must fail");
    assert!(matches!(re_expand_err, HandoffError::Forbidden { .. }));

    // Register a second concurrent turn occupying MARA in the same room;
    // VIGIL handing off to busy MARA in trn_att_1 must fail closed (D007).
    coord
        .register_turn(RegisterTurnCommand {
            turn_id: "trn_att_2".to_owned(),
            room_id: room_id.clone(),
            initiator_principal_id: pid("prn_owner_human"),
            trigger_contribution_id: "ctb_att_2".to_owned(),
            root_contribution_id: "ctb_att_2".to_owned(),
            input_cutoff_seq: 2,
            mandate_version_id: None,
            rebrief_of_artifact_id: None,
            planned_runs: vec![PlannedDirectRun {
                run_id: "run_att_mara_busy".to_owned(),
                bot_principal_id: pid("prn_mara_bot"),
            }],
            created_at: None,
        })
        .unwrap();
    coord.start_run(&room_id, "run_att_mara_busy").unwrap();

    let busy_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: room_id.clone(),
            turn_id: "trn_att_1".to_owned(),
            requester_principal_id: pid("prn_vigil_bot"),
            parent_run_id: hop1.child_run.run_id.clone(),
            target_principal_id: pid("prn_mara_bot"),
            task: "Target busy in another turn".to_owned(),
            originating_message_id: "ctb_att_1".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 0,
            estimated_tokens: 0,
            idempotency_key: idem("idem_att_busy"),
        })
        .expect_err("target active in another turn must be rejected");
    assert_eq!(
        busy_err.conflict_code(),
        Some(RoomConflictCode::BudgetExceeded)
    );

    // Complete trn_att_2 -> settled turn rejects any further handoff (requires new human request).
    coord
        .complete_run_fenced(FencedAdapterResult {
            room_id: room_id.clone(),
            turn_id: "trn_att_2".to_owned(),
            run_id: "run_att_mara_busy".to_owned(),
            execution_generation: 1,
            contribution_id: "ctb_att_mara_done".to_owned(),
            body: "Done.".to_owned(),
            tool_calls_used: 0,
            tokens_used: 50,
        })
        .unwrap();
    let settled_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: room_id.clone(),
            turn_id: "trn_att_2".to_owned(),
            requester_principal_id: pid("prn_mara_bot"),
            parent_run_id: "run_att_mara_busy".to_owned(),
            target_principal_id: pid("prn_tara_bot"),
            task: "Post-settlement handoff".to_owned(),
            originating_message_id: "ctb_att_2".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 0,
            estimated_tokens: 0,
            idempotency_key: idem("idem_att_settled"),
        })
        .expect_err("settled turn must reject further handoffs");
    assert_eq!(
        settled_err.conflict_code(),
        Some(RoomConflictCode::BudgetExceeded)
    );

    // Archived room rejects cancellations with RoomReadOnly; expired rejects with RoomExpired.
    coord
        .set_room_status(&room_id, RoomStatus::Archived)
        .unwrap();
    let ro_err = coord
        .cancel_turn(CancelTurnCommand {
            room_id: room_id.clone(),
            turn_id: "trn_att_1".to_owned(),
            actor_principal_id: pid("prn_owner_human"),
            reason: None,
            expected_revision: None,
            idempotency_key: idem("idem_att_ro"),
        })
        .await
        .expect_err("archived room must reject cancel");
    assert_eq!(ro_err.conflict_code(), Some(RoomConflictCode::RoomReadOnly));

    coord
        .set_room_status(&room_id, RoomStatus::Expired)
        .unwrap();
    let exp_err = coord
        .cancel_turn(CancelTurnCommand {
            room_id: room_id.clone(),
            turn_id: "trn_att_1".to_owned(),
            actor_principal_id: pid("prn_owner_human"),
            reason: None,
            expected_revision: None,
            idempotency_key: idem("idem_att_exp"),
        })
        .await
        .expect_err("expired room must reject cancel");
    assert_eq!(exp_err.conflict_code(), Some(RoomConflictCode::RoomExpired));
}

// ============================================================================
// AC2: Branch-subtree cancellation stops descendants/approvals/calls while
//      independent sibling branch survives and late results are rejected
// ============================================================================

#[tokio::test]
async fn branch_cancellation_stops_subtree_and_pending_work_while_sibling_branch_survives() {
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-02-01T11:00:00Z").unwrap());
    let coord = HandoffCoordinator::new().with_clock(clock.clone());
    let room_id = rid("room_branch_cancel");
    coord.register_room_policy(make_room_policy(
        room_id.clone(),
        true,
        RoomExecutionLimits::default(),
    ));

    // Turn initiated by `prn_member_human` with two independent root branches:
    //   Branch A: QUILL (running) -> VIGIL (awaiting_approval + pending approval & tool call)
    //                             -> MARA (queued grandchild)
    //   Branch B: TARA (running independent sibling)
    coord
        .register_turn(RegisterTurnCommand {
            turn_id: "trn_branch".to_owned(),
            room_id: room_id.clone(),
            initiator_principal_id: pid("prn_member_human"),
            trigger_contribution_id: "ctb_br_root".to_owned(),
            root_contribution_id: "ctb_br_root".to_owned(),
            input_cutoff_seq: 20,
            mandate_version_id: None,
            rebrief_of_artifact_id: None,
            planned_runs: vec![
                PlannedDirectRun {
                    run_id: "run_branch_a_quill".to_owned(),
                    bot_principal_id: pid("prn_quill_bot"),
                },
                PlannedDirectRun {
                    run_id: "run_branch_b_tara".to_owned(),
                    bot_principal_id: pid("prn_tara_bot"),
                },
            ],
            created_at: None,
        })
        .unwrap();

    let (quill_run, quill_tok) = coord.start_run(&room_id, "run_branch_a_quill").unwrap();
    let (tara_run, tara_tok) = coord.start_run(&room_id, "run_branch_b_tara").unwrap();

    // QUILL -> VIGIL -> MARA subtree on Branch A.
    let hop_vigil = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: room_id.clone(),
            turn_id: "trn_branch".to_owned(),
            requester_principal_id: pid("prn_quill_bot"),
            parent_run_id: "run_branch_a_quill".to_owned(),
            target_principal_id: pid("prn_vigil_bot"),
            task: "Inspect risk".to_owned(),
            originating_message_id: "ctb_br_root".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 1,
            estimated_tokens: 200,
            idempotency_key: idem("idem_br_vigil"),
        })
        .unwrap();
    let (vigil_run, vigil_tok) = coord
        .start_run(&room_id, &hop_vigil.child_run.run_id)
        .unwrap();

    let hop_mara = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: room_id.clone(),
            turn_id: "trn_branch".to_owned(),
            requester_principal_id: pid("prn_vigil_bot"),
            parent_run_id: vigil_run.run_id.clone(),
            target_principal_id: pid("prn_mara_bot"),
            task: "Check macro rates".to_owned(),
            originating_message_id: "ctb_br_root".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 1,
            estimated_tokens: 200,
            idempotency_key: idem("idem_br_mara"),
        })
        .unwrap();
    let mara_tok = coord
        .cancellation_token(&room_id, &hop_mara.child_run.run_id)
        .unwrap();

    // Park VIGIL in `awaiting_approval` with a pending approval and attach a pending tool call.
    coord
        .mark_run_awaiting_approval(
            &room_id,
            &vigil_run.run_id,
            vigil_run.execution_generation,
            Some("apr_vigil_001"),
        )
        .unwrap();
    coord
        .register_pending_tool_call(&room_id, &vigil_run.run_id, "tcl_vigil_001")
        .unwrap();
    coord
        .register_pending_tool_call(&room_id, &tara_run.run_id, "tcl_tara_001")
        .unwrap();

    // Unrelated human member is forbidden from cancelling someone else's turn branch.
    let unauth_err = coord
        .cancel_run_branch(CancelBranchCommand {
            room_id: room_id.clone(),
            run_id: "run_branch_a_quill".to_owned(),
            actor_principal_id: pid("prn_other_member"),
            reason: Some("Unauthorized cancel attempt".to_owned()),
            expected_revision: None,
            idempotency_key: idem("idem_br_unauth"),
        })
        .await
        .expect_err("non-initiator non-owner must be forbidden");
    assert!(matches!(unauth_err, HandoffError::Forbidden { .. }));

    // Stale expected_revision fails closed without cancelling anything.
    let stale_err = coord
        .cancel_run_branch(CancelBranchCommand {
            room_id: room_id.clone(),
            run_id: "run_branch_a_quill".to_owned(),
            actor_principal_id: pid("prn_member_human"),
            reason: Some("Stale rev".to_owned()),
            expected_revision: Some(999),
            idempotency_key: idem("idem_br_stale"),
        })
        .await
        .expect_err("stale expected_revision must fail");
    assert_eq!(
        stale_err.conflict_code(),
        Some(RoomConflictCode::StaleRevision)
    );
    assert!(!quill_tok.is_cancelled());

    // Initiator cancels Branch A (`run_branch_a_quill`) -> QUILL + VIGIL + MARA stop atomically.
    let current_rev = coord.get_turn(&room_id, "trn_branch").unwrap().revision;
    let cancel_res = coord
        .cancel_run_branch(CancelBranchCommand {
            room_id: room_id.clone(),
            run_id: "run_branch_a_quill".to_owned(),
            actor_principal_id: pid("prn_member_human"),
            reason: Some("Stop slow QUILL subtree".to_owned()),
            expected_revision: Some(current_rev),
            idempotency_key: idem("idem_br_cancel_a"),
        })
        .await
        .expect("branch cancel succeeds");

    assert_eq!(cancel_res.cancelled_run_ids.len(), 3);
    assert!(
        cancel_res
            .cancelled_run_ids
            .contains(&"run_branch_a_quill".to_owned())
    );
    assert!(cancel_res.cancelled_run_ids.contains(&vigil_run.run_id));
    assert!(
        cancel_res
            .cancelled_run_ids
            .contains(&hop_mara.child_run.run_id)
    );
    assert_eq!(cancel_res.unaffected_run_ids, vec!["run_branch_b_tara"]);
    assert_eq!(cancel_res.invalidated_generation, 2);
    assert_eq!(cancel_res.cancelled_approval_ids, vec!["apr_vigil_001"]);
    assert_eq!(cancel_res.cancelled_tool_call_ids, vec!["tcl_vigil_001"]);

    // Cancellation tokens fired on Branch A subtree, untouched on independent Branch B!
    assert!(quill_tok.is_cancelled());
    assert!(vigil_tok.is_cancelled());
    assert!(mara_tok.is_cancelled());
    assert!(!tara_tok.is_cancelled());

    // Pending approval & tool call on Branch A are cancelled; Branch B's tool call survives.
    let approvals = coord.tracked_approvals(&room_id, "trn_branch").unwrap();
    assert_eq!(approvals[0].status, PendingWorkStatus::Cancelled);
    let tool_calls = coord.tracked_tool_calls(&room_id, "trn_branch").unwrap();
    assert_eq!(
        tool_calls
            .iter()
            .find(|t| t.tool_call_id == "tcl_vigil_001")
            .unwrap()
            .status,
        PendingWorkStatus::Cancelled
    );
    assert_eq!(
        tool_calls
            .iter()
            .find(|t| t.tool_call_id == "tcl_tara_001")
            .unwrap()
            .status,
        PendingWorkStatus::Running
    );

    // Late adapter result for cancelled QUILL carrying superseded generation (1) is REJECTED.
    let late_err = coord
        .complete_run_fenced(FencedAdapterResult {
            room_id: room_id.clone(),
            turn_id: "trn_branch".to_owned(),
            run_id: quill_run.run_id.clone(),
            execution_generation: quill_run.execution_generation,
            contribution_id: "ctb_late_quill".to_owned(),
            body: "Late output that must never publish".to_owned(),
            tool_calls_used: 0,
            tokens_used: 100,
        })
        .expect_err("late result with superseded generation must be rejected");
    assert!(matches!(
        late_err,
        HandoffError::StaleExecutionGeneration {
            expected: 2,
            actual: 1,
            ..
        }
    ));

    // Independent Branch B (TARA) completes cleanly and settles the turn as `partial`.
    clock.advance(Duration::from_secs(2));
    let tara_done = coord
        .complete_run_fenced(FencedAdapterResult {
            room_id: room_id.clone(),
            turn_id: "trn_branch".to_owned(),
            run_id: tara_run.run_id.clone(),
            execution_generation: tara_run.execution_generation,
            contribution_id: "ctb_tara_reply".to_owned(),
            body: "Independent TARA answer completed cleanly.".to_owned(),
            tool_calls_used: 1,
            tokens_used: 400,
        })
        .expect("independent sibling branch completes cleanly");
    assert_eq!(tara_done.turn.status, RoomTurnStatus::Partial.as_str());
    assert_eq!(
        coord
            .committed_replies(&room_id, "trn_branch")
            .unwrap()
            .len(),
        1
    );
}

// ============================================================================
// AC2: Full-turn cancellation retains committed replies & rejects late results
//      across BOTH HandoffCoordinator and durable SQLite TurnStore
// ============================================================================

#[tokio::test]
async fn full_turn_cancellation_retains_committed_replies_and_fences_durable_store() {
    let fixture = open_store_fixture("full_turn_cancel").await;
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-02-01T12:00:00Z").unwrap());
    let detail = fixture
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Cancel Room".to_owned(),
            purpose: None,
            profile: RoomProfile::NightWire,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: vec![
                pid("prn_quill_bot"),
                pid("prn_vigil_bot"),
                pid("prn_mara_bot"),
            ],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("idem_cancel_room"),
            now: clock.now_rfc3339(),
        })
        .await
        .expect("create room");
    let room_id = rid(&detail.room.room_id);

    clock.advance(Duration::from_secs(5));
    let msg = fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Full desk review on earnings.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::ExplicitSelection,
                selected_principal_ids: vec![
                    pid("prn_quill_bot"),
                    pid("prn_vigil_bot"),
                    pid("prn_mara_bot"),
                ],
                mention_handles: Vec::new(),
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: 0,
            expected_policy_revision: 0,
            idempotency_key: idem("idem_cancel_msg"),
            now: clock.now_rfc3339(),
        })
        .await
        .expect("create turn");
    let turn = msg.turn.expect("scheduled turn");
    let quill_run_id = turn
        .runs
        .iter()
        .find(|r| r.bot_principal_id == "prn_quill_bot")
        .unwrap()
        .run_id
        .clone();
    let vigil_run_id = turn
        .runs
        .iter()
        .find(|r| r.bot_principal_id == "prn_vigil_bot")
        .unwrap()
        .run_id
        .clone();
    let mara_run_id = turn
        .runs
        .iter()
        .find(|r| r.bot_principal_id == "prn_mara_bot")
        .unwrap()
        .run_id
        .clone();

    // QUILL completes and commits a reply in SQLite; VIGIL starts running; MARA stays queued.
    clock.advance(Duration::from_secs(1));
    let started_q = fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_id.clone(),
            run_id: quill_run_id.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: clock.now_rfc3339(),
        })
        .await
        .unwrap();
    let published_q = fixture
        .turns
        .complete_run_and_publish(CompleteRunAndPublishCommand {
            room_id: room_id.clone(),
            run_id: quill_run_id.clone(),
            expected_execution_generation: started_q.run.execution_generation,
            kind: BotContributionKind::Dispatch,
            title: "QUILL Committed Reply".to_owned(),
            summary: "Committed before cancel".to_owned(),
            body: "QUILL completed before cancellation.".to_owned(),
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: Some(1_000),
            latency_display: Some("1.0s".to_owned()),
            query: None,
            tool_calls_used: 1,
            tokens_used: 300,
            elapsed_ms: 1_000,
            requires_private_disclosure: false,
            disclosure: None,
            now: clock.now_rfc3339(),
        })
        .await
        .unwrap();

    let started_v = fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_id.clone(),
            run_id: vigil_run_id.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: clock.now_rfc3339(),
        })
        .await
        .unwrap();

    // Import live SQLite turn into HandoffCoordinator wired to TurnStore.
    let coord = HandoffCoordinator::new()
        .with_clock(clock.clone())
        .with_turn_store(fixture.turns.clone());
    coord
        .import_turn_from_store(
            &fixture.lifecycle,
            &fixture.turns,
            &pid("prn_owner_human"),
            &room_id,
            &turn.turn_id,
        )
        .await
        .expect("import turn from store");

    // Room owner cancels the ENTIRE turn.
    clock.advance(Duration::from_secs(2));
    let cancel_out = coord
        .cancel_turn(CancelTurnCommand {
            room_id: room_id.clone(),
            turn_id: turn.turn_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            reason: Some("Owner halted full turn".to_owned()),
            expected_revision: None,
            idempotency_key: idem("idem_cancel_full_turn"),
        })
        .await
        .expect("full turn cancel succeeds");

    assert_eq!(cancel_out.turn.status, RoomTurnStatus::Cancelled.as_str());
    assert_eq!(
        cancel_out.retained_contribution_ids,
        vec![published_q.contribution.contribution_id.clone()]
    );
    assert!(cancel_out.cancelled_run_ids.contains(&vigil_run_id));
    assert!(cancel_out.cancelled_run_ids.contains(&mara_run_id));
    assert!(!cancel_out.cancelled_run_ids.contains(&quill_run_id));
    assert_eq!(cancel_out.invalidated_generation, 2);

    // Verify durable TurnStore now rejects VIGIL's late adapter output carrying generation 1!
    let late_store_err = fixture
        .turns
        .complete_run_and_publish(CompleteRunAndPublishCommand {
            room_id: room_id.clone(),
            run_id: vigil_run_id.clone(),
            expected_execution_generation: started_v.run.execution_generation,
            kind: BotContributionKind::Dispatch,
            title: "Late VIGIL Output".to_owned(),
            summary: "Should be rejected".to_owned(),
            body: "Late adapter payload after cancellation".to_owned(),
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: Some(3_000),
            latency_display: Some("3.0s".to_owned()),
            query: None,
            tool_calls_used: 0,
            tokens_used: 100,
            elapsed_ms: 3_000,
            requires_private_disclosure: false,
            disclosure: None,
            now: clock.now_rfc3339(),
        })
        .await
        .expect_err("durable TurnStore must reject late output with stale generation");
    assert!(matches!(
        late_store_err,
        TurnStoreError::StaleExecutionGeneration {
            expected: 1,
            actual: 2,
            ..
        }
    ));

    // Verify QUILL's committed reply is STILL retained in SQLite while VIGIL and MARA are cancelled.
    let replies = fixture
        .turns
        .list_turn_contributions(&room_id, &turn.turn_id)
        .await
        .expect("list turn replies");
    assert_eq!(replies.len(), 1);
    assert_eq!(
        replies[0].contribution_id,
        published_q.contribution.contribution_id
    );
    let db_turn = fixture
        .turns
        .get_scheduler_turn(&room_id, &turn.turn_id, &clock.now_rfc3339())
        .await
        .unwrap()
        .turn;
    assert_eq!(
        db_turn
            .runs
            .iter()
            .find(|r| r.run_id == vigil_run_id)
            .unwrap()
            .status,
        RoomBotRunStatus::Cancelled.as_str()
    );
    assert_eq!(
        db_turn
            .runs
            .iter()
            .find(|r| r.run_id == mara_run_id)
            .unwrap()
            .status,
        RoomBotRunStatus::Cancelled.as_str()
    );
}

// ============================================================================
// Hardening regressions: import replay (budgets, handoff graph, seq), durable
// branch settlement, fail-closed disclosure, active requester, room-status
// guards, cross-turn run_id uniqueness, and revision monotonicity
// ============================================================================

#[tokio::test]
async fn import_from_store_preserves_handoffs_budgets_and_seq_and_branch_cancel_settles_store() {
    let fixture = open_store_fixture("import_replay").await;
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-02-01T14:00:00Z").unwrap());
    let tight_limits = RoomExecutionLimits::new(1, 3, 2, 6, 4, 1_000, 60).unwrap();
    let detail = fixture
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Import Replay Room".to_owned(),
            purpose: None,
            profile: RoomProfile::NightWire,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: vec![
                pid("prn_quill_bot"),
                pid("prn_vigil_bot"),
                pid("prn_mara_bot"),
            ],
            reply_policy: None,
            execution_limits: Some(tight_limits),
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("idem_imp_room"),
            now: clock.now_rfc3339(),
        })
        .await
        .expect("create room");
    let room_id = rid(&detail.room.room_id);

    // Fail-closed disclosure check: omitting bot_disclosure yields empty permissions.
    let mut detail_without_disclosure = detail.clone();
    for m in &mut detail_without_disclosure.members {
        if m.kind == "bot" {
            m.bot_disclosure = None;
        }
    }
    let fail_closed_policy = RoomHandoffPolicy::from_room_detail(&detail_without_disclosure)
        .expect("parse room detail without disclosure");
    assert!(
        fail_closed_policy
            .active_bots
            .get(&pid("prn_quill_bot"))
            .unwrap()
            .effective_permissions
            .is_empty(),
        "missing bot_disclosure must fail closed with empty permissions"
    );

    clock.advance(Duration::from_secs(5));
    let msg = fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Check AAPL exposure".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::ExplicitSelection,
                selected_principal_ids: vec![pid("prn_quill_bot")],
                mention_handles: Vec::new(),
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: 0,
            expected_policy_revision: 0,
            idempotency_key: idem("idem_imp_msg"),
            now: clock.now_rfc3339(),
        })
        .await
        .expect("create turn");
    let turn = msg.turn.expect("scheduled turn");
    let quill_run_id = turn.runs[0].run_id.clone();

    // Start QUILL run in SQLite, then seed a persisted child handoff run
    // (`run_hnd_000007` / `hnd_000007`) and accumulated shared usage (3 calls, 800 tokens).
    fixture
        .turns
        .start_run(StartRunCommand {
            room_id: room_id.clone(),
            run_id: quill_run_id.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: clock.now_rfc3339(),
        })
        .await
        .unwrap();

    sqlx::query(
        "INSERT INTO room_bot_runs ( \
             run_id, turn_id, room_id, bot_principal_id, status, revision, \
             execution_generation, queue_position, parent_run_id, hop_depth, \
             input_cutoff_seq, contribution_id, failure_reason, \
             tool_calls_used, tokens_used, started_at, completed_at, created_at \
         ) VALUES ('run_hnd_000007', ?, ?, 'prn_vigil_bot', 'running', 1, 1, NULL, ?, 1, ?, NULL, NULL, 3, 800, ?, NULL, ?)",
    )
    .bind(&turn.turn_id)
    .bind(room_id.as_str())
    .bind(&quill_run_id)
    .bind(turn.input_cutoff_seq as i64)
    .bind(clock.now_rfc3339())
    .bind(clock.now_rfc3339())
    .execute(&fixture.pool)
    .await
    .expect("insert persisted handoff child run");

    sqlx::query(
        "INSERT INTO room_handoffs ( \
             handoff_id, turn_id, room_id, requester_principal_id, target_principal_id, \
             task, parent_run_id, originating_message_id, child_run_id, result_contribution_id, \
             hop_depth, status, rejection_reason, created_at \
         ) VALUES ('hnd_000007', ?, ?, 'prn_quill_bot', 'prn_vigil_bot', 'Check exposure', ?, ?, 'run_hnd_000007', NULL, 1, 'accepted', NULL, ?)",
    )
    .bind(&turn.turn_id)
    .bind(room_id.as_str())
    .bind(&quill_run_id)
    .bind(&turn.trigger_contribution_id)
    .bind(clock.now_rfc3339())
    .execute(&fixture.pool)
    .await
    .expect("insert persisted handoff row");

    sqlx::query(
        "UPDATE room_turns SET runs_used = 2, max_hop_depth_used = 1, tool_calls_used = 3, tokens_used = 800, elapsed_ms = 2000 \
         WHERE turn_id = ? AND room_id = ?",
    )
    .bind(&turn.turn_id)
    .bind(room_id.as_str())
    .execute(&fixture.pool)
    .await
    .expect("seed accumulated shared usage");

    let coord = HandoffCoordinator::new()
        .with_clock(clock.clone())
        .with_turn_store(fixture.turns.clone());
    coord
        .import_turn_from_store(
            &fixture.lifecycle,
            &fixture.turns,
            &pid("prn_owner_human"),
            &room_id,
            &turn.turn_id,
        )
        .await
        .expect("import turn with persisted handoff and usage");

    // 1. Persisted handoff edge QUILL -> VIGIL must STILL reject reciprocal cycle VIGIL -> QUILL!
    let cycle_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: room_id.clone(),
            turn_id: turn.turn_id.clone(),
            requester_principal_id: pid("prn_vigil_bot"),
            parent_run_id: "run_hnd_000007".to_owned(),
            target_principal_id: pid("prn_quill_bot"),
            task: "Cycle back to QUILL after import".to_owned(),
            originating_message_id: turn.trigger_contribution_id.clone(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 0,
            estimated_tokens: 0,
            idempotency_key: idem("idem_imp_cycle"),
        })
        .expect_err("imported handoff graph must reject reciprocal cycle");
    assert_eq!(
        cycle_err.conflict_code(),
        Some(RoomConflictCode::CycleRejected)
    );
    // Generated ID must advance strictly past imported hnd_000007!
    assert_eq!(
        cycle_err.visible_rejected_handoff().unwrap().handoff_id,
        "hnd_000008"
    );

    // 2. Imported shared budget usage (3/4 calls, 800/1000 tokens) must NOT reset to zero!
    let budget_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: room_id.clone(),
            turn_id: turn.turn_id.clone(),
            requester_principal_id: pid("prn_vigil_bot"),
            parent_run_id: "run_hnd_000007".to_owned(),
            target_principal_id: pid("prn_mara_bot"),
            task: "Exceed remaining shared budget after import".to_owned(),
            originating_message_id: turn.trigger_contribution_id.clone(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 2,
            estimated_tokens: 100,
            idempotency_key: idem("idem_imp_budget"),
        })
        .expect_err("imported shared tool call usage must be enforced (3 + 2 > 4)");
    assert_eq!(
        budget_err.conflict_code(),
        Some(RoomConflictCode::BudgetExceeded)
    );

    // 3. Prove F2/F3 atomicity: while `run_hnd_000007` lacks its `resources` row,
    //    durable propagation fails cleanly WITHOUT mutating in-memory state or
    //    caching the idempotency key; once fixed, retrying with the EXACT SAME
    //    idempotency key succeeds and settles the durable TurnStore turn!
    let failed_prop = coord
        .cancel_run_branch(CancelBranchCommand {
            room_id: room_id.clone(),
            run_id: quill_run_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            reason: Some("Cancel entire imported branch".to_owned()),
            expected_revision: None,
            idempotency_key: idem("idem_imp_cancel_root"),
        })
        .await
        .expect_err("durable propagation failure must surface error");
    assert!(matches!(failed_prop, HandoffError::TurnStore(_)));
    // In-memory state must remain unmutated after failed durable propagation.
    let mid_turn = coord.get_turn(&room_id, &turn.turn_id).unwrap();
    assert_eq!(
        mid_turn
            .runs
            .iter()
            .find(|r| r.run_id == "run_hnd_000007")
            .unwrap()
            .status,
        RoomBotRunStatus::Running.as_str()
    );

    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at) \
         VALUES ('run_hnd_000007', NULL, ?, ?)",
    )
    .bind(room_id.as_str())
    .bind(clock.now_rfc3339())
    .execute(&fixture.pool)
    .await
    .expect("seed missing resource row for child run");

    let cancel_res = coord
        .cancel_run_branch(CancelBranchCommand {
            room_id: room_id.clone(),
            run_id: quill_run_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            reason: Some("Cancel entire imported branch".to_owned()),
            expected_revision: None,
            idempotency_key: idem("idem_imp_cancel_root"),
        })
        .await
        .expect("retrying with same idempotency key after store recovery succeeds");
    assert!(!cancel_res.idempotent_replay);
    assert_eq!(cancel_res.turn.status, RoomTurnStatus::Cancelled.as_str());
    let db_turn = fixture
        .turns
        .get_scheduler_turn(&room_id, &turn.turn_id, &clock.now_rfc3339())
        .await
        .unwrap()
        .turn;
    assert_eq!(
        db_turn.status,
        RoomTurnStatus::Cancelled.as_str(),
        "durable TurnStore turn must settle when branch cancel terminates the last active run"
    );
}

#[tokio::test]
async fn hardening_guards_reject_duplicate_run_ids_inactive_requester_readonly_completion_and_track_revisions()
 {
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-02-01T15:00:00Z").unwrap());
    let coord = HandoffCoordinator::new().with_clock(clock.clone());
    let room_id = rid("room_hardening");
    coord.register_room_policy(make_room_policy(
        room_id.clone(),
        true,
        RoomExecutionLimits::default(),
    ));

    let t1 = coord
        .register_turn(RegisterTurnCommand {
            turn_id: "trn_h_1".to_owned(),
            room_id: room_id.clone(),
            initiator_principal_id: pid("prn_owner_human"),
            trigger_contribution_id: "ctb_h_1".to_owned(),
            root_contribution_id: "ctb_h_1".to_owned(),
            input_cutoff_seq: 1,
            mandate_version_id: None,
            rebrief_of_artifact_id: None,
            planned_runs: vec![PlannedDirectRun {
                run_id: "run_shared_id".to_owned(),
                bot_principal_id: pid("prn_quill_bot"),
            }],
            created_at: None,
        })
        .unwrap();
    assert_eq!(t1.revision, 1);

    // 1. Cross-turn duplicate run_id in same room is rejected without clobbering run_to_turn.
    let dup_err = coord
        .register_turn(RegisterTurnCommand {
            turn_id: "trn_h_2".to_owned(),
            room_id: room_id.clone(),
            initiator_principal_id: pid("prn_owner_human"),
            trigger_contribution_id: "ctb_h_2".to_owned(),
            root_contribution_id: "ctb_h_2".to_owned(),
            input_cutoff_seq: 2,
            mandate_version_id: None,
            rebrief_of_artifact_id: None,
            planned_runs: vec![PlannedDirectRun {
                run_id: "run_shared_id".to_owned(),
                bot_principal_id: pid("prn_vigil_bot"),
            }],
            created_at: None,
        })
        .expect_err("duplicate run_id across turns must be rejected");
    assert_eq!(
        dup_err.conflict_code(),
        Some(RoomConflictCode::StaleRevision)
    );

    // 2. start_run, record_run_usage, and visible rejected handoffs all bump turn revision.
    coord.start_run(&room_id, "run_shared_id").unwrap();
    let rev_after_start = coord.get_turn(&room_id, "trn_h_1").unwrap().revision;
    assert!(rev_after_start > 1);

    coord
        .record_run_usage(&room_id, "trn_h_1", "run_shared_id", 1, 100)
        .unwrap();
    let rev_after_usage = coord.get_turn(&room_id, "trn_h_1").unwrap().revision;
    assert!(rev_after_usage > rev_after_start);

    // Deactivate QUILL in room policy -> requester is no longer active -> handoff rejected + revision bumped!
    let mut updated_policy =
        make_room_policy(room_id.clone(), true, RoomExecutionLimits::default());
    updated_policy
        .active_bots
        .get_mut(&pid("prn_quill_bot"))
        .unwrap()
        .active = false;
    coord.register_room_policy(updated_policy);

    let inactive_req_err = coord
        .request_handoff(ExplicitHandoffRequest {
            room_id: room_id.clone(),
            turn_id: "trn_h_1".to_owned(),
            requester_principal_id: pid("prn_quill_bot"),
            parent_run_id: "run_shared_id".to_owned(),
            target_principal_id: pid("prn_vigil_bot"),
            task: "Deactivated requester handoff".to_owned(),
            originating_message_id: "ctb_h_1".to_owned(),
            requested_permissions: BTreeSet::new(),
            estimated_tool_calls: 0,
            estimated_tokens: 0,
            idempotency_key: idem("idem_inactive_req"),
        })
        .expect_err("deactivated requester bot must be forbidden");
    assert!(matches!(inactive_req_err, HandoffError::Forbidden { .. }));
    assert_eq!(
        inactive_req_err.visible_rejected_handoff().unwrap().status,
        "rejected"
    );
    let rev_after_reject = coord.get_turn(&room_id, "trn_h_1").unwrap().revision;
    assert!(
        rev_after_reject > rev_after_usage,
        "visible rejected handoff must bump turn revision"
    );

    // Stale expected_revision (from before the rejected handoff) fails closed on cancel!
    let stale_cancel = coord
        .cancel_turn(CancelTurnCommand {
            room_id: room_id.clone(),
            turn_id: "trn_h_1".to_owned(),
            actor_principal_id: pid("prn_owner_human"),
            reason: None,
            expected_revision: Some(rev_after_usage),
            idempotency_key: idem("idem_stale_after_reject"),
        })
        .await
        .expect_err("stale revision after rejected handoff must fail");
    assert_eq!(
        stale_cancel.conflict_code(),
        Some(RoomConflictCode::StaleRevision)
    );

    // 3. Archiving the room blocks complete_run_fenced, mark_run_awaiting_approval,
    //    register_pending_tool_call, and record_run_usage with RoomReadOnly!
    coord
        .set_room_status(&room_id, RoomStatus::Archived)
        .unwrap();
    let ro_complete = coord
        .complete_run_fenced(FencedAdapterResult {
            room_id: room_id.clone(),
            turn_id: "trn_h_1".to_owned(),
            run_id: "run_shared_id".to_owned(),
            execution_generation: 1,
            contribution_id: "ctb_ro_reply".to_owned(),
            body: "Should not publish in archived room".to_owned(),
            tool_calls_used: 0,
            tokens_used: 10,
        })
        .expect_err("archived room must reject complete_run_fenced");
    assert_eq!(
        ro_complete.conflict_code(),
        Some(RoomConflictCode::RoomReadOnly)
    );
    let ro_await = coord
        .mark_run_awaiting_approval(&room_id, "run_shared_id", 1, Some("apr_ro_1"))
        .expect_err("archived room must reject mark_run_awaiting_approval");
    assert_eq!(
        ro_await.conflict_code(),
        Some(RoomConflictCode::RoomReadOnly)
    );
    let ro_tc = coord
        .register_pending_tool_call(&room_id, "run_shared_id", "tcl_ro_1")
        .expect_err("archived room must reject register_pending_tool_call");
    assert_eq!(ro_tc.conflict_code(), Some(RoomConflictCode::RoomReadOnly));
    let ro_usage = coord
        .record_run_usage(&room_id, "trn_h_1", "run_shared_id", 1, 10)
        .expect_err("archived room must reject record_run_usage");
    assert_eq!(
        ro_usage.conflict_code(),
        Some(RoomConflictCode::RoomReadOnly)
    );
}
