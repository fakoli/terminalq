//! End-to-end runtime TDD suite for `TurnScheduler`: per-bot room serialization
//! (including `awaiting_approval` waits), visible FIFO queueing, concurrent
//! progress across other bots and rooms, shared `input_cutoff_seq` without
//! private context sharing, pre-execution / pre-publication reauthorization,
//! 60s D007 and wall-clock timeouts, coordinator synthesis sequencing, and
//! plan-based completion settlement (`terminalq-02-rooms:T207`, R009, R010,
//! R013, R014, D007).

#![forbid(unsafe_code)]

use sqlx::SqlitePool;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use terminalq_domain::addressing::{AddressingMode, AddressingSelection};
use terminalq_domain::bot::BotId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{RoomKind, RoomReplyPolicy};
use terminalq_runtime::revocation_bus::{
    DisclosureAudienceScope, PendingDisclosureSpec, RevocationBus, WorkAuthorization,
};
use terminalq_runtime::scheduler::{
    BotExecutionOutcome, BotReplyDraft, BotRunAuthorityResolver, BoxedExecutionFuture,
    CoordinatorSynthesisPolicy, IsolatedRunContext, ManualSchedulerClock, RunLifecycleHandle,
    ScheduledBotExecutor, SchedulerClock, SchedulerConfig, ScriptedBotCatalog, TurnScheduler,
    build_context_assembly_inputs, compute_sha256_hex, default_work_authorization,
};
use terminalq_store::messages::{
    BotContributionKind, BotRunRecord, CreateMessageCommand, MessageStore,
    RoomMessageCreateResultRecord, RoomTurnRecord,
};
use terminalq_store::room_lifecycle::{CreateRoomCommand, RoomLifecycleStore, RoomProfile};
use terminalq_store::startup;
use terminalq_store::turns::{
    MissingContributionReason, RoomBotRunStatus, RoomTurnStatus, TurnStore,
};
use tokio::sync::{Barrier, Notify};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct SchedulerFixture {
    pool: SqlitePool,
    lifecycle: RoomLifecycleStore,
    messages: MessageStore,
    turns: TurnStore,
    root: PathBuf,
}

impl Drop for SchedulerFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn open_fixture(label: &str) -> SchedulerFixture {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-runtime-scheduler-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create temp root");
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

    SchedulerFixture {
        pool,
        lifecycle,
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

async fn create_room(
    fixture: &SchedulerFixture,
    title: &str,
    bots: &[&str],
    kind: RoomKind,
    reply_policy: Option<RoomReplyPolicy>,
    key: &str,
    now: &str,
) -> RoomId {
    let detail = fixture
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: title.to_owned(),
            purpose: Some("Scheduler TDD room".to_owned()),
            profile: RoomProfile::NightWire,
            room_kind: kind,
            preset_id: None,
            initial_bot_principal_ids: bots.iter().map(|b| pid(b)).collect(),
            reply_policy,
            execution_limits: None,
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

async fn post_msg(
    fixture: &SchedulerFixture,
    room_id: &RoomId,
    body: &str,
    selected_bots: &[&str],
    key: &str,
    now: &str,
) -> RoomMessageCreateResultRecord {
    fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: body.to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: if selected_bots.is_empty() {
                    AddressingMode::DefaultPolicy
                } else {
                    AddressingMode::ExplicitSelection
                },
                selected_principal_ids: selected_bots.iter().map(|b| pid(b)).collect(),
                mention_handles: Vec::new(),
                broadcast_confirmed: false,
            },
            starter_id: None,
            expected_roster_revision: 0,
            expected_policy_revision: 0,
            idempotency_key: idem(key),
            now: now.to_owned(),
        })
        .await
        .expect("post message")
}

// ============================================================================
// Test 1: Parallel runs share exact input_cutoff_seq without sharing private context
// ============================================================================

struct PrivateNoteResolver {
    notes: BTreeMap<String, String>,
}

impl BotRunAuthorityResolver for PrivateNoteResolver {
    fn isolated_private_note(
        &self,
        _room_id: &RoomId,
        bot_principal_id: &PrincipalId,
        _run_id: &str,
    ) -> Option<String> {
        self.notes.get(bot_principal_id.as_str()).cloned()
    }
}

struct ParallelCutoffProbeExecutor {
    barrier: Arc<Barrier>,
    observed: Arc<Mutex<Vec<IsolatedRunContext>>>,
}

impl ScheduledBotExecutor for ParallelCutoffProbeExecutor {
    fn execute(
        &self,
        ctx: IsolatedRunContext,
        _lifecycle: RunLifecycleHandle,
    ) -> BoxedExecutionFuture {
        let barrier = Arc::clone(&self.barrier);
        let observed = Arc::clone(&self.observed);
        Box::pin(async move {
            // Proves both parallel bots truly execute concurrently: neither can
            // proceed past the barrier until the sibling is simultaneously running.
            barrier.wait().await;
            observed.lock().unwrap().push(ctx.clone());
            BotExecutionOutcome::Publish(BotReplyDraft::dispatch(
                format!("{} Parallel Reply", ctx.bot_display_name),
                format!(
                    "{} answered at cutoff {}",
                    ctx.bot_display_name, ctx.input_cutoff_seq
                ),
            ))
        })
    }
}

#[tokio::test]
async fn parallel_runs_share_exact_input_cutoff_without_sharing_private_context_and_group_replies()
{
    let fixture = open_fixture("parallel_cutoff").await;
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-01-15T10:00:00Z").unwrap());
    let room_id = create_room(
        &fixture,
        "Parallel Desk",
        &["prn_quill_bot", "prn_vigil_bot"],
        RoomKind::Persistent,
        None,
        "idem_par_room",
        &clock.now_rfc3339(),
    )
    .await;

    clock.advance(Duration::from_secs(10));
    let trigger = post_msg(
        &fixture,
        &room_id,
        "Assess Q4 earnings margin and downside risk.",
        &["prn_quill_bot", "prn_vigil_bot"],
        "idem_par_trigger",
        &clock.now_rfc3339(),
    )
    .await;
    let turn_id = trigger.turn.as_ref().unwrap().turn_id.clone();
    let expected_cutoff = trigger.turn.as_ref().unwrap().input_cutoff_seq;

    // Post a later human message AFTER the trigger cutoff before execution begins.
    clock.advance(Duration::from_secs(5));
    let post_cutoff_msg = post_msg(
        &fixture,
        &room_id,
        "Follow-up note filed after cutoff.",
        &[],
        "idem_par_post_cutoff",
        &clock.now_rfc3339(),
    )
    .await;

    let observed = Arc::new(Mutex::new(Vec::new()));
    let executor = Arc::new(ParallelCutoffProbeExecutor {
        barrier: Arc::new(Barrier::new(2)),
        observed: Arc::clone(&observed),
    });
    let mut notes = BTreeMap::new();
    notes.insert(
        "prn_quill_bot".to_owned(),
        "quill-isolated-private-brief".to_owned(),
    );
    notes.insert(
        "prn_vigil_bot".to_owned(),
        "vigil-isolated-private-brief".to_owned(),
    );
    let resolver = Arc::new(PrivateNoteResolver { notes });

    let scheduler = TurnScheduler::new(fixture.turns.clone(), RevocationBus::new(), executor)
        .with_clock(clock)
        .with_authority_resolver(resolver);

    let settled = scheduler
        .drive_turn(&room_id, &turn_id)
        .await
        .expect("drive parallel turn");
    assert_eq!(settled.status, RoomTurnStatus::Complete.as_str());
    assert!(settled.missing_contributions.is_empty());

    let contexts = observed.lock().unwrap().clone();
    assert_eq!(contexts.len(), 2);
    for ctx in &contexts {
        assert_eq!(ctx.input_cutoff_seq, expected_cutoff);
        assert!(ctx.settled_contributor_replies.is_empty());
        assert!(!ctx.bounded_room_context.personal_resource_access_granted);
        assert!(!ctx.bounded_room_context.private_publish_permission_granted);
        assert!(
            !ctx.bounded_room_context
                .messages
                .iter()
                .any(|m| m.contribution_id == post_cutoff_msg.contribution.contribution_id),
            "parallel runs must not see messages posted after input_cutoff_seq"
        );

        // Verify ContextAssembler input bridge works cleanly for each bot.
        let (msg_inputs, _art_inputs) = build_context_assembly_inputs(ctx);
        assert!(msg_inputs.iter().any(
            |m| m.message_id == trigger.contribution.contribution_id && m.is_triggering_message
        ));

        match ctx.bot_principal_id.as_str() {
            "prn_quill_bot" => assert_eq!(
                ctx.isolated_bot_private_note.as_deref(),
                Some("quill-isolated-private-brief")
            ),
            "prn_vigil_bot" => assert_eq!(
                ctx.isolated_bot_private_note.as_deref(),
                Some("vigil-isolated-private-brief")
            ),
            other => panic!("unexpected bot {other}"),
        }
    }

    let replies = fixture
        .turns
        .list_trigger_replies(&room_id, &trigger.contribution.contribution_id)
        .await
        .expect("grouped replies");
    assert_eq!(replies.len(), 2);
    assert!(replies[0].order < replies[1].order);
    for reply in &replies {
        assert_eq!(
            reply.parent_contribution_id.as_deref(),
            Some(trigger.contribution.contribution_id.as_str())
        );
        assert_eq!(reply.turn_id.as_deref(), Some(turn_id.as_str()));
    }
}

// ============================================================================
// Test 2: Per-bot room serialization during awaiting_approval + concurrent
//         progress for other bots in the room and same bot in another room
// ============================================================================

struct ApprovalGateExecutor {
    room1_id: String,
    first_run_id: String,
    entered_approval: Arc<Notify>,
    release_approval: Arc<Notify>,
    room1_quill_inflight: Arc<AtomicUsize>,
    room1_quill_max_inflight: Arc<AtomicUsize>,
    room1_quill_order: Arc<Mutex<Vec<String>>>,
    other_bot_done: Arc<Notify>,
    other_room_done: Arc<Notify>,
}

impl ScheduledBotExecutor for ApprovalGateExecutor {
    fn execute(
        &self,
        ctx: IsolatedRunContext,
        lifecycle: RunLifecycleHandle,
    ) -> BoxedExecutionFuture {
        let is_room1_quill = ctx.room_id.as_str() == self.room1_id
            && ctx.bot_principal_id.as_str() == "prn_quill_bot";
        let is_first_run = ctx.run_id == self.first_run_id;
        let is_room1_vigil = ctx.room_id.as_str() == self.room1_id
            && ctx.bot_principal_id.as_str() == "prn_vigil_bot";
        let is_room2_quill = ctx.room_id.as_str() != self.room1_id
            && ctx.bot_principal_id.as_str() == "prn_quill_bot";

        let entered_approval = Arc::clone(&self.entered_approval);
        let release_approval = Arc::clone(&self.release_approval);
        let inflight = Arc::clone(&self.room1_quill_inflight);
        let max_inflight = Arc::clone(&self.room1_quill_max_inflight);
        let order = Arc::clone(&self.room1_quill_order);
        let other_bot_done = Arc::clone(&self.other_bot_done);
        let other_room_done = Arc::clone(&self.other_room_done);

        Box::pin(async move {
            if is_room1_quill {
                let active_now = inflight.fetch_add(1, Ordering::SeqCst) + 1;
                max_inflight.fetch_max(active_now, Ordering::SeqCst);
                order.lock().unwrap().push(ctx.turn_id.clone());
            }

            if is_first_run {
                lifecycle
                    .enter_awaiting_approval()
                    .await
                    .expect("enter awaiting_approval");
                entered_approval.notify_one();
                release_approval.notified().await;
                lifecycle
                    .resume_from_approval()
                    .await
                    .expect("resume from approval");
            }

            if is_room1_quill {
                inflight.fetch_sub(1, Ordering::SeqCst);
            }
            if is_room1_vigil {
                other_bot_done.notify_one();
            }
            if is_room2_quill {
                other_room_done.notify_one();
            }

            BotExecutionOutcome::Publish(BotReplyDraft::dispatch(
                format!("{} Reply", ctx.bot_display_name),
                format!("Completed run {} for turn {}", ctx.run_id, ctx.turn_id),
            ))
        })
    }
}

#[tokio::test]
async fn overlapping_requests_serialize_per_bot_room_including_awaiting_approval_while_others_progress()
 {
    let fixture = open_fixture("approval_serialization").await;
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-01-15T11:00:00Z").unwrap());
    let room1 = create_room(
        &fixture,
        "Room One",
        &["prn_quill_bot", "prn_vigil_bot"],
        RoomKind::Persistent,
        None,
        "idem_ser_r1",
        &clock.now_rfc3339(),
    )
    .await;
    let room2 = create_room(
        &fixture,
        "Room Two",
        &["prn_quill_bot"],
        RoomKind::Persistent,
        None,
        "idem_ser_r2",
        &clock.now_rfc3339(),
    )
    .await;

    clock.advance(Duration::from_secs(1));
    let t1_msg = post_msg(
        &fixture,
        &room1,
        "Room 1 QUILL Turn 1 (needs approval)",
        &["prn_quill_bot"],
        "idem_ser_t1",
        &clock.now_rfc3339(),
    )
    .await;
    let t1_id = t1_msg.turn.as_ref().unwrap().turn_id.clone();
    let t1_run_id = t1_msg.turn.as_ref().unwrap().runs[0].run_id.clone();

    let entered_approval = Arc::new(Notify::new());
    let release_approval = Arc::new(Notify::new());
    let other_bot_done = Arc::new(Notify::new());
    let other_room_done = Arc::new(Notify::new());
    let max_inflight = Arc::new(AtomicUsize::new(0));
    let room1_quill_order = Arc::new(Mutex::new(Vec::new()));

    let executor = Arc::new(ApprovalGateExecutor {
        room1_id: room1.as_str().to_owned(),
        first_run_id: t1_run_id,
        entered_approval: Arc::clone(&entered_approval),
        release_approval: Arc::clone(&release_approval),
        room1_quill_inflight: Arc::new(AtomicUsize::new(0)),
        room1_quill_max_inflight: Arc::clone(&max_inflight),
        room1_quill_order: Arc::clone(&room1_quill_order),
        other_bot_done: Arc::clone(&other_bot_done),
        other_room_done: Arc::clone(&other_room_done),
    });

    let scheduler = TurnScheduler::new(fixture.turns.clone(), RevocationBus::new(), executor)
        .with_clock(clock.clone());

    let sched_bg = scheduler.clone();
    let drain_task = tokio::spawn(async move { sched_bg.drive_all().await });

    // Wait until Turn 1 (Room 1, QUILL) is parked in `awaiting_approval`.
    tokio::time::timeout(Duration::from_secs(5), entered_approval.notified())
        .await
        .expect("Turn 1 must enter awaiting_approval");

    // While Turn 1 is parked in `awaiting_approval`, enqueue:
    // - Turn 2 and Turn 3 for QUILL in Room 1 (must queue visibly in FIFO order!)
    // - Turn 4 for VIGIL in Room 1 (must progress concurrently!)
    // - Turn 5 for QUILL in Room 2 (must progress concurrently!)
    clock.advance(Duration::from_secs(1));
    let t2_msg = post_msg(
        &fixture,
        &room1,
        "Room 1 QUILL Turn 2",
        &["prn_quill_bot"],
        "idem_ser_t2",
        &clock.now_rfc3339(),
    )
    .await;
    let t2_id = t2_msg.turn.as_ref().unwrap().turn_id.clone();

    clock.advance(Duration::from_secs(1));
    let t3_msg = post_msg(
        &fixture,
        &room1,
        "Room 1 QUILL Turn 3",
        &["prn_quill_bot"],
        "idem_ser_t3",
        &clock.now_rfc3339(),
    )
    .await;
    let t3_id = t3_msg.turn.as_ref().unwrap().turn_id.clone();

    let t4_msg = post_msg(
        &fixture,
        &room1,
        "Room 1 VIGIL Turn 4",
        &["prn_vigil_bot"],
        "idem_ser_t4",
        &clock.now_rfc3339(),
    )
    .await;
    let t4_id = t4_msg.turn.as_ref().unwrap().turn_id.clone();

    let t5_msg = post_msg(
        &fixture,
        &room2,
        "Room 2 QUILL Turn 5",
        &["prn_quill_bot"],
        "idem_ser_t5",
        &clock.now_rfc3339(),
    )
    .await;
    let t5_id = t5_msg.turn.as_ref().unwrap().turn_id.clone();

    scheduler.notify_work();

    // Both VIGIL in Room 1 and QUILL in Room 2 must finish WHILE Turn 1 is still
    // parked in `awaiting_approval`!
    tokio::time::timeout(Duration::from_secs(5), other_bot_done.notified())
        .await
        .expect("VIGIL in Room 1 must progress concurrently");
    tokio::time::timeout(Duration::from_secs(5), other_room_done.notified())
        .await
        .expect("QUILL in Room 2 must progress concurrently");

    // Inspect Room 1 QUILL's visible FIFO queue while Turn 1 is still waiting for approval.
    let queue = fixture
        .turns
        .list_bot_queue(&room1, &pid("prn_quill_bot"))
        .await
        .expect("visible bot queue");
    assert_eq!(queue.len(), 3);
    assert_eq!(queue[0].turn_id, t1_id);
    assert_eq!(queue[0].status, RoomBotRunStatus::AwaitingApproval);
    assert_eq!(queue[1].turn_id, t2_id);
    assert_eq!(queue[1].status, RoomBotRunStatus::Queued);
    assert_eq!(queue[1].queue_position, Some(1));
    assert_eq!(queue[2].turn_id, t3_id);
    assert_eq!(queue[2].status, RoomBotRunStatus::Queued);
    assert_eq!(queue[2].queue_position, Some(2));

    // Release Turn 1's approval -> Turn 1 finishes, then Turn 2, then Turn 3 in strict FIFO order.
    release_approval.notify_one();
    let report = tokio::time::timeout(Duration::from_secs(5), drain_task)
        .await
        .expect("scheduler drain completes")
        .expect("join ok")
        .expect("drain ok");

    assert_eq!(
        max_inflight.load(Ordering::SeqCst),
        1,
        "at most one active turn per bot per room may execute at any time"
    );
    assert_eq!(
        *room1_quill_order.lock().unwrap(),
        vec![t1_id.clone(), t2_id.clone(), t3_id.clone()],
        "overlapping turns for the same bot in one room must execute in strict FIFO filing order"
    );

    for (rid, tid) in [
        (&room1, &t1_id),
        (&room1, &t2_id),
        (&room1, &t3_id),
        (&room1, &t4_id),
        (&room2, &t5_id),
    ] {
        let turn = fixture
            .turns
            .get_turn(&pid("prn_owner_human"), rid, tid, &clock.now_rfc3339())
            .await
            .expect("get settled turn");
        assert_eq!(turn.status, RoomTurnStatus::Complete.as_str());
    }
    assert!(report.settled_turn_ids.len() >= 5);
}

// ============================================================================
// Test 3: Pre-execution & pre-publication reauthorization via RevocationBus
//         and SQLite disclosure checks
// ============================================================================

struct MidFlightRevokeExecutor {
    bus: Arc<RevocationBus>,
    clock: Arc<ManualSchedulerClock>,
    room_id: RoomId,
    revoke_mid_flight: bool,
    disclosure_id: Option<String>,
    body: String,
    invocations: Arc<AtomicUsize>,
}

impl ScheduledBotExecutor for MidFlightRevokeExecutor {
    fn execute(
        &self,
        _ctx: IsolatedRunContext,
        _lifecycle: RunLifecycleHandle,
    ) -> BoxedExecutionFuture {
        let bus = Arc::clone(&self.bus);
        let now_dt = self.clock.now_utc();
        let room_id = self.room_id.clone();
        let revoke_mid_flight = self.revoke_mid_flight;
        let disclosure_id = self.disclosure_id.clone();
        let body = self.body.clone();
        let invocations = Arc::clone(&self.invocations);
        Box::pin(async move {
            invocations.fetch_add(1, Ordering::SeqCst);
            if revoke_mid_flight {
                bus.remove_room_member(&room_id, &pid("prn_owner_human"), now_dt)
                    .expect("revoke member mid-flight");
            }
            let mut draft = BotReplyDraft::dispatch("Disclosed Result", body);
            if let Some(did) = disclosure_id {
                draft.requires_private_disclosure = true;
                draft.required_disclosure_id = Some(did);
                draft.required_disclosure_audience = Some(DisclosureAudienceScope::RoomMembers);
            }
            BotExecutionOutcome::Publish(draft)
        })
    }
}

#[tokio::test]
async fn pre_execution_and_pre_publication_reauthorization_blocks_revoked_work_and_allows_approved_disclosure()
 {
    let fixture = open_fixture("reauth").await;
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-01-15T12:00:00Z").unwrap());
    let room_id = create_room(
        &fixture,
        "Reauth Room",
        &["prn_quill_bot"],
        RoomKind::Persistent,
        None,
        "idem_reauth_room",
        &clock.now_rfc3339(),
    )
    .await;

    // Subcase A: Pre-execution revocation on RevocationBus prevents executor from running at all.
    let m1 = post_msg(
        &fixture,
        &room_id,
        "Blocked pre-execution",
        &["prn_quill_bot"],
        "idem_reauth_m1",
        &clock.now_rfc3339(),
    )
    .await;
    let bus_pre = RevocationBus::new();
    bus_pre
        .remove_room_member(&room_id, &pid("prn_owner_human"), clock.now_utc())
        .expect("revoke before execution");
    let pre_invocations = Arc::new(AtomicUsize::new(0));
    let exec_pre = Arc::new(MidFlightRevokeExecutor {
        bus: Arc::clone(&bus_pre),
        clock: Arc::clone(&clock),
        room_id: room_id.clone(),
        revoke_mid_flight: false,
        disclosure_id: None,
        body: "Never executed.".to_owned(),
        invocations: Arc::clone(&pre_invocations),
    });
    let sched_pre =
        TurnScheduler::new(fixture.turns.clone(), bus_pre, exec_pre).with_clock(clock.clone());
    let settled1 = sched_pre
        .drive_turn(&room_id, &m1.turn.as_ref().unwrap().turn_id)
        .await
        .expect("drive revoked pre-exec turn");
    assert_eq!(
        pre_invocations.load(Ordering::SeqCst),
        0,
        "pre-execution revocation must prevent bot execution"
    );
    assert_eq!(settled1.status, RoomTurnStatus::Failed.as_str());
    assert_eq!(settled1.missing_contributions[0].reason, "removed");

    // Subcase B: Mid-flight revocation blocks publication before any message commits.
    let m2 = post_msg(
        &fixture,
        &room_id,
        "Blocked pre-publication",
        &["prn_quill_bot"],
        "idem_reauth_m2",
        &clock.now_rfc3339(),
    )
    .await;
    let bus_mid = RevocationBus::new();
    let mid_invocations = Arc::new(AtomicUsize::new(0));
    let exec_mid = Arc::new(MidFlightRevokeExecutor {
        bus: Arc::clone(&bus_mid),
        clock: Arc::clone(&clock),
        room_id: room_id.clone(),
        revoke_mid_flight: true,
        disclosure_id: None,
        body: "Must not publish after mid-flight revocation.".to_owned(),
        invocations: Arc::clone(&mid_invocations),
    });
    let sched_mid =
        TurnScheduler::new(fixture.turns.clone(), bus_mid, exec_mid).with_clock(clock.clone());
    let settled2 = sched_mid
        .drive_turn(&room_id, &m2.turn.as_ref().unwrap().turn_id)
        .await
        .expect("drive mid-flight revoked turn");
    assert_eq!(mid_invocations.load(Ordering::SeqCst), 1);
    assert_eq!(settled2.status, RoomTurnStatus::Failed.as_str());
    assert_eq!(settled2.missing_contributions[0].reason, "removed");
    let m2_replies = fixture
        .turns
        .list_trigger_replies(&room_id, &m2.contribution.contribution_id)
        .await
        .expect("replies for m2");
    assert!(
        m2_replies.is_empty(),
        "pre-publication revocation must block message persistence"
    );

    // Subcase C: Approved disclosure registered in BOTH RevocationBus and SQLite succeeds.
    let m3 = post_msg(
        &fixture,
        &room_id,
        "Approved private disclosure",
        &["prn_quill_bot"],
        "idem_reauth_m3",
        &clock.now_rfc3339(),
    )
    .await;
    let body = "Approved private exposure summary for room members.".to_owned();
    let sha = compute_sha256_hex(&body);
    let bus_ok = RevocationBus::new();
    let now_dt = clock.now_utc();
    let expires_dt = now_dt + chrono::Duration::hours(1);
    bus_ok
        .register_pending_disclosure(PendingDisclosureSpec {
            disclosure_id: "dsc_sched_ok".to_owned(),
            owner_principal_id: pid("prn_owner_human"),
            requester_bot_id: BotId::parse("prn_quill_bot").unwrap(),
            destination_room_id: room_id.clone(),
            source_binding_id: None,
            account_ref: None,
            source_grant_id: None,
            audience_scope: DisclosureAudienceScope::RoomMembers,
            content_sha256: sha.clone(),
            policy_version: 1,
            created_at: now_dt,
            expires_at: expires_dt,
        })
        .expect("register pending disclosure");
    let owner = Principal::new(pid("prn_owner_human"), PrincipalKind::Human, "Desk Owner").unwrap();
    bus_ok
        .approve_disclosure(
            "dsc_sched_ok",
            &owner,
            &sha,
            DisclosureAudienceScope::RoomMembers,
            &room_id,
            now_dt,
        )
        .expect("approve disclosure in bus");

    sqlx::query(
        "INSERT INTO disclosure_proposals ( \
             disclosure_id, owner_principal_id, requester_bot_id, requester_display_name, \
             initiating_principal_id, source_binding_id, source_run_id, destination_room_id, \
             audience_scope, proposed_summary, content_sha256, non_recallable_notice, \
             processing_destination_json, policy_version, status, revision, expires_at, \
             created_at, updated_at \
         ) VALUES ( \
             'dsc_sched_ok', 'prn_owner_human', 'prn_quill_bot', 'QUILL', \
             'prn_owner_human', NULL, ?, ?, 'room_members', ?, ?, \
             'Non-recallable.', '{\"kind\":\"local\",\"label\":\"Local\"}', \
             1, 'pending', 1, '2026-01-15T13:00:00Z', '2026-01-15T12:00:00Z', '2026-01-15T12:00:00Z' \
         )",
    )
    .bind(&m3.turn.as_ref().unwrap().runs[0].run_id)
    .bind(room_id.as_str())
    .bind(&body)
    .bind(&sha)
    .execute(&fixture.pool)
    .await
    .expect("seed pending disclosure in sqlite");

    sqlx::query(
        "UPDATE disclosure_proposals SET \
             status = 'approved', decider_principal_id = 'prn_owner_human', \
             decision = 'approve_once', decision_policy_version = 1, \
             non_recallable_acknowledged = 1, decided_at = '2026-01-15T12:00:01Z', \
             revision = 2, updated_at = '2026-01-15T12:00:01Z' \
         WHERE disclosure_id = 'dsc_sched_ok'",
    )
    .execute(&fixture.pool)
    .await
    .expect("approve disclosure in sqlite");

    struct DisclosureAuthResolver;
    impl BotRunAuthorityResolver for DisclosureAuthResolver {
        fn work_authorization(
            &self,
            room_id: &RoomId,
            turn: &RoomTurnRecord,
            run: &BotRunRecord,
            enqueued_epoch: u64,
        ) -> WorkAuthorization {
            default_work_authorization(room_id, turn, run, enqueued_epoch)
        }
    }

    let exec_ok = Arc::new(MidFlightRevokeExecutor {
        bus: Arc::clone(&bus_ok),
        clock: Arc::clone(&clock),
        room_id: room_id.clone(),
        revoke_mid_flight: false,
        disclosure_id: Some("dsc_sched_ok".to_owned()),
        body,
        invocations: Arc::new(AtomicUsize::new(0)),
    });
    let sched_ok = TurnScheduler::new(fixture.turns.clone(), bus_ok, exec_ok)
        .with_clock(clock)
        .with_authority_resolver(Arc::new(DisclosureAuthResolver));
    let settled3 = sched_ok
        .drive_turn(&room_id, &m3.turn.as_ref().unwrap().turn_id)
        .await
        .expect("drive approved disclosure turn");
    assert_eq!(settled3.status, RoomTurnStatus::Complete.as_str());
    let m3_replies = fixture
        .turns
        .list_trigger_replies(&room_id, &m3.contribution.contribution_id)
        .await
        .expect("replies for m3");
    assert_eq!(m3_replies.len(), 1);
}

// ============================================================================
// Test 4: Run timeouts (60s D007 logical timeout + real wall-clock timeout)
// ============================================================================

struct SlowClockExecutor {
    clock: Arc<ManualSchedulerClock>,
    turns: TurnStore,
    slow_bot: String,
    fast_bot: String,
    advance_secs: u64,
}

impl ScheduledBotExecutor for SlowClockExecutor {
    fn execute(
        &self,
        ctx: IsolatedRunContext,
        _lifecycle: RunLifecycleHandle,
    ) -> BoxedExecutionFuture {
        let clock = Arc::clone(&self.clock);
        let turns = self.turns.clone();
        let is_slow = ctx.bot_principal_id.as_str() == self.slow_bot;
        let fast_bot = self.fast_bot.clone();
        let advance_secs = self.advance_secs;
        Box::pin(async move {
            if is_slow {
                // Deterministically wait until the fast sibling has published before
                // advancing the shared manual clock by 60s so there is no race on
                // the shared clock.
                let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                loop {
                    if let Ok(snap) = turns
                        .get_scheduler_turn(&ctx.room_id, &ctx.turn_id, &clock.now_rfc3339())
                        .await
                    {
                        if snap
                            .turn
                            .runs
                            .iter()
                            .any(|r| r.bot_principal_id == fast_bot && r.status == "completed")
                        {
                            break;
                        }
                    }
                    if tokio::time::Instant::now() >= deadline {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                clock.advance(Duration::from_secs(advance_secs));
            }
            BotExecutionOutcome::Publish(BotReplyDraft::dispatch(
                format!("{} Reply", ctx.bot_display_name),
                "Completed work.",
            ))
        })
    }
}

struct HangingExecutor;

impl ScheduledBotExecutor for HangingExecutor {
    fn execute(
        &self,
        _ctx: IsolatedRunContext,
        _lifecycle: RunLifecycleHandle,
    ) -> BoxedExecutionFuture {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            BotExecutionOutcome::Publish(BotReplyDraft::dispatch("Late", "Should time out"))
        })
    }
}

#[tokio::test]
async fn run_timeouts_enforce_60s_default_d007_and_wall_clock_bounds() {
    let fixture = open_fixture("timeouts").await;
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-01-15T13:00:00Z").unwrap());
    let room_id = create_room(
        &fixture,
        "Timeout Desk",
        &["prn_quill_bot", "prn_vigil_bot"],
        RoomKind::Persistent,
        None,
        "idem_to_room",
        &clock.now_rfc3339(),
    )
    .await;

    // 1. Default 60s D007 timeout: QUILL finishes fast, VIGIL exceeds 60s -> partial!
    let m1 = post_msg(
        &fixture,
        &room_id,
        "Check timeout handling.",
        &["prn_quill_bot", "prn_vigil_bot"],
        "idem_to_m1",
        &clock.now_rfc3339(),
    )
    .await;
    let turn1 = m1.turn.as_ref().unwrap();
    assert_eq!(turn1.budget_usage.run_timeout_seconds, 60);

    let sched_logical = TurnScheduler::new(
        fixture.turns.clone(),
        RevocationBus::new(),
        Arc::new(SlowClockExecutor {
            clock: Arc::clone(&clock),
            turns: fixture.turns.clone(),
            slow_bot: "prn_vigil_bot".to_owned(),
            fast_bot: "prn_quill_bot".to_owned(),
            advance_secs: 60,
        }),
    )
    .with_clock(clock.clone());

    let settled1 = sched_logical
        .drive_turn(&room_id, &turn1.turn_id)
        .await
        .expect("drive logical timeout turn");
    assert_eq!(settled1.status, RoomTurnStatus::Partial.as_str());
    assert_eq!(settled1.missing_contributions.len(), 1);
    assert_eq!(
        settled1.missing_contributions[0].principal_id,
        "prn_vigil_bot"
    );
    assert_eq!(settled1.missing_contributions[0].reason, "timed_out");
    let vigil_run = settled1
        .runs
        .iter()
        .find(|r| r.bot_principal_id == "prn_vigil_bot")
        .unwrap();
    assert_eq!(vigil_run.status, "timed_out");
    assert_eq!(vigil_run.execution_generation, 2);

    // 2. Real wall-clock timeout via `tokio::time::timeout` -> settles as `failed`.
    let m2 = post_msg(
        &fixture,
        &room_id,
        "Hanging run.",
        &["prn_quill_bot"],
        "idem_to_m2",
        &clock.now_rfc3339(),
    )
    .await;
    let sched_wall = TurnScheduler::new(
        fixture.turns.clone(),
        RevocationBus::new(),
        Arc::new(HangingExecutor),
    )
    .with_clock(clock)
    .with_config(SchedulerConfig {
        wall_timeout_override: Some(Duration::from_millis(40)),
        coordinator_synthesis_policy: CoordinatorSynthesisPolicy::OnlyWhenCoordinatorPlanned,
    });

    let settled2 = sched_wall
        .drive_turn(&room_id, &m2.turn.as_ref().unwrap().turn_id)
        .await
        .expect("drive wall-clock timeout turn");
    assert_eq!(settled2.status, RoomTurnStatus::Failed.as_str());
    assert_eq!(settled2.missing_contributions.len(), 1);
    assert_eq!(settled2.missing_contributions[0].reason, "timed_out");
    assert!(
        settled2.budget_usage.elapsed_ms < 5_000,
        "wall_timeout_override should record actual elapsed_ms rather than flooring to 60s: {}",
        settled2.budget_usage.elapsed_ms
    );
}

// ============================================================================
// Test 5: Coordinator synthesis runs ONLY after planned contributors settle,
//         and NEVER fabricates a verdict when zero usable contributions remain
// ============================================================================

struct CoordinatorSequenceExecutor {
    events: Arc<Mutex<Vec<String>>>,
    mara_invocations: Arc<AtomicUsize>,
    quill_outcome: BotExecutionOutcome,
    vigil_outcome: BotExecutionOutcome,
}

impl ScheduledBotExecutor for CoordinatorSequenceExecutor {
    fn execute(
        &self,
        ctx: IsolatedRunContext,
        _lifecycle: RunLifecycleHandle,
    ) -> BoxedExecutionFuture {
        let events = Arc::clone(&self.events);
        let mara_invocations = Arc::clone(&self.mara_invocations);
        let quill_outcome = self.quill_outcome.clone();
        let vigil_outcome = self.vigil_outcome.clone();
        Box::pin(async move {
            match ctx.bot_principal_id.as_str() {
                "prn_quill_bot" => {
                    events.lock().unwrap().push("quill_start".to_owned());
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    events.lock().unwrap().push("quill_finish".to_owned());
                    quill_outcome
                }
                "prn_vigil_bot" => {
                    events.lock().unwrap().push("vigil_start".to_owned());
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    events.lock().unwrap().push("vigil_finish".to_owned());
                    vigil_outcome
                }
                "prn_mara_bot" => {
                    mara_invocations.fetch_add(1, Ordering::SeqCst);
                    events.lock().unwrap().push(format!(
                        "mara_synth:{}:missing:{}",
                        ctx.settled_contributor_replies.len(),
                        ctx.missing_contributors.len()
                    ));
                    assert!(ctx.is_coordinator_synthesis);
                    BotExecutionOutcome::Publish(BotReplyDraft::synthesis(
                        "MARA Synthesis",
                        format!(
                            "Synthesized {} reply(ies); {} missing voice(s).",
                            ctx.settled_contributor_replies.len(),
                            ctx.missing_contributors.len()
                        ),
                    ))
                }
                other => panic!("unexpected bot {other}"),
            }
        })
    }
}

#[tokio::test]
async fn coordinator_synthesis_waits_for_contributors_and_refuses_to_fabricate_verdict_when_none_usable()
 {
    let fixture = open_fixture("coordinator_synth").await;
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-01-15T14:00:00Z").unwrap());
    let mara_principal = Principal::new(pid("prn_mara_bot"), PrincipalKind::Bot, "MARA")
        .expect("valid mara principal");
    let room_id = create_room(
        &fixture,
        "Coordinated Desk",
        &["prn_quill_bot", "prn_vigil_bot", "prn_mara_bot"],
        RoomKind::Persistent,
        Some(
            RoomReplyPolicy::coordinator_opt_in(&mara_principal, true, true)
                .expect("valid coordinator policy"),
        ),
        "idem_coord_room",
        &clock.now_rfc3339(),
    )
    .await;

    // Case A: Both contributors succeed -> MARA synthesizes STRICTLY AFTER both settle -> `complete`.
    let m1 = post_msg(
        &fixture,
        &room_id,
        "Full panel review.",
        &["prn_quill_bot", "prn_vigil_bot", "prn_mara_bot"],
        "idem_coord_m1",
        &clock.now_rfc3339(),
    )
    .await;
    let events_a = Arc::new(Mutex::new(Vec::new()));
    let mara_a = Arc::new(AtomicUsize::new(0));
    let sched_a = TurnScheduler::new(
        fixture.turns.clone(),
        RevocationBus::new(),
        Arc::new(CoordinatorSequenceExecutor {
            events: Arc::clone(&events_a),
            mara_invocations: Arc::clone(&mara_a),
            quill_outcome: BotExecutionOutcome::Publish(BotReplyDraft::dispatch(
                "QUILL",
                "QUILL earnings view.",
            )),
            vigil_outcome: BotExecutionOutcome::Publish(BotReplyDraft::dispatch(
                "VIGIL",
                "VIGIL risk view.",
            )),
        }),
    )
    .with_clock(clock.clone());

    let settled_a = sched_a
        .drive_turn(&room_id, &m1.turn.as_ref().unwrap().turn_id)
        .await
        .expect("drive coordinated complete turn");
    assert_eq!(settled_a.status, RoomTurnStatus::Complete.as_str());
    assert_eq!(mara_a.load(Ordering::SeqCst), 1);
    assert!(settled_a.coordinator_synthesis_contribution_id.is_some());

    let seq_a = events_a.lock().unwrap().clone();
    let quill_finish_idx = seq_a.iter().position(|e| e == "quill_finish").unwrap();
    let vigil_finish_idx = seq_a.iter().position(|e| e == "vigil_finish").unwrap();
    let mara_idx = seq_a
        .iter()
        .position(|e| e.starts_with("mara_synth:"))
        .unwrap();
    assert!(
        mara_idx > quill_finish_idx && mara_idx > vigil_finish_idx,
        "coordinator synthesis must execute only after all planned contributors settle: {seq_a:?}"
    );
    assert_eq!(seq_a[mara_idx], "mara_synth:2:missing:0");

    // Case B: One contributor succeeds, one fails -> MARA synthesizes with missing voice -> `partial`.
    let m2 = post_msg(
        &fixture,
        &room_id,
        "Partial panel review.",
        &["prn_quill_bot", "prn_vigil_bot"],
        "idem_coord_m2",
        &clock.now_rfc3339(),
    )
    .await;
    let events_b = Arc::new(Mutex::new(Vec::new()));
    let mara_b = Arc::new(AtomicUsize::new(0));
    let sched_b = TurnScheduler::new(
        fixture.turns.clone(),
        RevocationBus::new(),
        Arc::new(CoordinatorSequenceExecutor {
            events: Arc::clone(&events_b),
            mara_invocations: Arc::clone(&mara_b),
            quill_outcome: BotExecutionOutcome::Publish(BotReplyDraft::dispatch(
                "QUILL",
                "QUILL partial view.",
            )),
            vigil_outcome: BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: "risk feed offline".to_owned(),
                tool_calls_used: 0,
                tokens_used: 0,
            },
        }),
    )
    .with_clock(clock.clone());

    let settled_b = sched_b
        .drive_turn(&room_id, &m2.turn.as_ref().unwrap().turn_id)
        .await
        .expect("drive partial coordinated turn");
    assert_eq!(settled_b.status, RoomTurnStatus::Partial.as_str());
    assert_eq!(mara_b.load(Ordering::SeqCst), 1);
    assert!(settled_b.coordinator_synthesis_contribution_id.is_some());
    assert_eq!(settled_b.missing_contributions.len(), 1);
    assert_eq!(
        settled_b.missing_contributions[0].principal_id,
        "prn_vigil_bot"
    );
    assert_eq!(settled_b.missing_contributions[0].reason, "failed");
    assert!(
        events_b
            .lock()
            .unwrap()
            .iter()
            .any(|e| e == "mara_synth:1:missing:1")
    );

    // Case C: Zero usable contributions -> MARA NEVER executes, NO fabricated verdict, turn `failed`!
    let m3 = post_msg(
        &fixture,
        &room_id,
        "All contributors fail.",
        &["prn_quill_bot", "prn_vigil_bot", "prn_mara_bot"],
        "idem_coord_m3",
        &clock.now_rfc3339(),
    )
    .await;
    let mara_c = Arc::new(AtomicUsize::new(0));
    let sched_c = TurnScheduler::new(
        fixture.turns.clone(),
        RevocationBus::new(),
        Arc::new(CoordinatorSequenceExecutor {
            events: Arc::new(Mutex::new(Vec::new())),
            mara_invocations: Arc::clone(&mara_c),
            quill_outcome: BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: "provider error".to_owned(),
                tool_calls_used: 0,
                tokens_used: 0,
            },
            vigil_outcome: BotExecutionOutcome::TimedOut {
                detail: "risk worker timed out".to_owned(),
            },
        }),
    )
    .with_clock(clock.clone());

    let settled_c = sched_c
        .drive_turn(&room_id, &m3.turn.as_ref().unwrap().turn_id)
        .await
        .expect("drive zero-usable turn");
    assert_eq!(
        mara_c.load(Ordering::SeqCst),
        0,
        "coordinator must NEVER execute or fabricate a verdict when zero usable contributions remain"
    );
    assert_eq!(settled_c.status, RoomTurnStatus::Failed.as_str());
    assert!(settled_c.coordinator_synthesis_contribution_id.is_none());
    assert!(
        settled_c
            .missing_contributions
            .iter()
            .any(|m| m.principal_id == "prn_quill_bot" && m.reason == "failed")
    );
    assert!(
        settled_c
            .missing_contributions
            .iter()
            .any(|m| m.principal_id == "prn_vigil_bot" && m.reason == "timed_out")
    );

    let m3_replies = fixture
        .turns
        .list_trigger_replies(&room_id, &m3.contribution.contribution_id)
        .await
        .expect("replies for failed turn");
    assert!(
        m3_replies.is_empty(),
        "failed turn with zero usable contributions must not publish a fabricated synthesis"
    );

    // Case D: All planned runs cancelled -> turn settles as `cancelled` without synthesis.
    let m4 = post_msg(
        &fixture,
        &room_id,
        "Cancelled panel.",
        &["prn_quill_bot", "prn_vigil_bot"],
        "idem_coord_m4",
        &clock.now_rfc3339(),
    )
    .await;
    let sched_d = TurnScheduler::new(
        fixture.turns.clone(),
        RevocationBus::new(),
        Arc::new(
            ScriptedBotCatalog::default()
                .with_bot_outcome(
                    "prn_quill_bot",
                    BotExecutionOutcome::Cancelled {
                        detail: "stopped by owner".to_owned(),
                    },
                )
                .with_bot_outcome(
                    "prn_vigil_bot",
                    BotExecutionOutcome::Cancelled {
                        detail: "stopped by owner".to_owned(),
                    },
                ),
        ),
    )
    .with_clock(clock);

    let settled_d = sched_d
        .drive_turn(&room_id, &m4.turn.as_ref().unwrap().turn_id)
        .await
        .expect("drive cancelled turn");
    assert_eq!(settled_d.status, RoomTurnStatus::Cancelled.as_str());
    assert!(settled_d.coordinator_synthesis_contribution_id.is_none());
    assert_eq!(settled_d.missing_contributions.len(), 2);
    assert!(
        settled_d
            .missing_contributions
            .iter()
            .all(|m| m.reason == "cancelled")
    );
    let replies_a = fixture
        .turns
        .list_trigger_replies(&room_id, &m1.contribution.contribution_id)
        .await
        .expect("replies for m1");
    assert_eq!(replies_a.len(), 3);
    assert_eq!(replies_a[2].kind, BotContributionKind::Synthesis.as_str());
}

// ============================================================================
// Test 6: Concurrent drains racing on auto coordinator synthesis never abort
//         with StaleRevision (F1 regression)
// ============================================================================

#[tokio::test]
async fn concurrent_drains_handle_coordinator_enqueue_race_cleanly() {
    let fixture = open_fixture("concurrent_coord_race").await;
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-01-15T15:00:00Z").unwrap());
    let mara_principal = Principal::new(pid("prn_mara_bot"), PrincipalKind::Bot, "MARA")
        .expect("valid mara principal");
    let room_id = create_room(
        &fixture,
        "Race Desk",
        &["prn_quill_bot", "prn_vigil_bot", "prn_mara_bot"],
        RoomKind::Persistent,
        Some(
            RoomReplyPolicy::coordinator_opt_in(&mara_principal, true, true)
                .expect("valid coordinator policy"),
        ),
        "idem_race_room",
        &clock.now_rfc3339(),
    )
    .await;

    let msg = post_msg(
        &fixture,
        &room_id,
        "Run both specialists with racing drains.",
        &["prn_quill_bot", "prn_vigil_bot"],
        "idem_race_msg",
        &clock.now_rfc3339(),
    )
    .await;
    let turn_id = msg.turn.as_ref().unwrap().turn_id.clone();

    let sched_a = TurnScheduler::new(
        fixture.turns.clone(),
        RevocationBus::new(),
        Arc::new(ScriptedBotCatalog::default()),
    )
    .with_clock(clock.clone());
    let sched_b = TurnScheduler::new(
        fixture.turns.clone(),
        RevocationBus::new(),
        Arc::new(ScriptedBotCatalog::default()),
    )
    .with_clock(clock.clone());

    let (res_a, res_b) = tokio::join!(sched_a.drive_room(&room_id), sched_b.drive_room(&room_id));
    res_a.expect("first concurrent drain must not abort on StaleRevision");
    res_b.expect("second concurrent drain must not abort on StaleRevision");

    let settled = fixture
        .turns
        .get_turn(
            &pid("prn_owner_human"),
            &room_id,
            &turn_id,
            &clock.now_rfc3339(),
        )
        .await
        .expect("load settled turn");
    assert_eq!(settled.status, RoomTurnStatus::Complete.as_str());
    assert!(settled.coordinator_synthesis_contribution_id.is_some());
}

// ============================================================================
// Test 7: Panicking worker drains sibling runs cleanly and unblocks future
//         FIFO turns in SQLite (F2 regression)
// ============================================================================

struct PanickingQuillExecutor {
    panic_turn_id: String,
    barrier: Arc<Barrier>,
}

impl ScheduledBotExecutor for PanickingQuillExecutor {
    fn execute(
        &self,
        ctx: IsolatedRunContext,
        _lifecycle: RunLifecycleHandle,
    ) -> BoxedExecutionFuture {
        let should_panic =
            ctx.bot_principal_id.as_str() == "prn_quill_bot" && ctx.turn_id == self.panic_turn_id;
        let barrier = Arc::clone(&self.barrier);
        Box::pin(async move {
            if should_panic {
                barrier.wait().await;
                panic!("simulated worker crash in QUILL");
            }
            if ctx.bot_principal_id.as_str() == "prn_vigil_bot" {
                barrier.wait().await;
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            BotExecutionOutcome::Publish(BotReplyDraft::dispatch(
                format!("{} OK", ctx.bot_display_name),
                format!("{} completed cleanly", ctx.bot_display_name),
            ))
        })
    }
}

#[tokio::test]
async fn worker_panic_drains_siblings_cleans_sqlite_state_and_unblocks_next_fifo_turn() {
    let fixture = open_fixture("panic_cleanup").await;
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-01-15T16:00:00Z").unwrap());
    let room_id = create_room(
        &fixture,
        "Panic Recovery Desk",
        &["prn_quill_bot", "prn_vigil_bot"],
        RoomKind::Persistent,
        None,
        "idem_panic_room",
        &clock.now_rfc3339(),
    )
    .await;

    // Turn 1 runs QUILL (panics) and VIGIL (sibling that must still complete cleanly).
    let m1 = post_msg(
        &fixture,
        &room_id,
        "Turn 1 with panicking QUILL and healthy VIGIL",
        &["prn_quill_bot", "prn_vigil_bot"],
        "idem_panic_m1",
        &clock.now_rfc3339(),
    )
    .await;
    let turn1_id = m1.turn.as_ref().unwrap().turn_id.clone();

    // Turn 2 is queued behind Turn 1 for QUILL; it must NOT stay wedged after Turn 1 panics!
    clock.advance(Duration::from_secs(1));
    let m2 = post_msg(
        &fixture,
        &room_id,
        "Turn 2 queued behind panicking QUILL",
        &["prn_quill_bot"],
        "idem_panic_m2",
        &clock.now_rfc3339(),
    )
    .await;
    let turn2_id = m2.turn.as_ref().unwrap().turn_id.clone();

    let scheduler = TurnScheduler::new(
        fixture.turns.clone(),
        RevocationBus::new(),
        Arc::new(PanickingQuillExecutor {
            panic_turn_id: turn1_id.clone(),
            barrier: Arc::new(Barrier::new(2)),
        }),
    )
    .with_clock(clock.clone());

    let first_drain = scheduler.drive_room(&room_id).await;
    assert!(
        first_drain.is_err(),
        "drain should surface the worker panic after cleaning up siblings"
    );

    // Sibling VIGIL must have completed cleanly and Turn 1 settled as `partial`
    // (NOT left with wedged `running` rows in SQLite!).
    let turn1 = fixture
        .turns
        .get_turn(
            &pid("prn_owner_human"),
            &room_id,
            &turn1_id,
            &clock.now_rfc3339(),
        )
        .await
        .expect("load turn1");
    assert_eq!(turn1.status, RoomTurnStatus::Partial.as_str());
    assert_eq!(turn1.missing_contributions.len(), 1);
    assert_eq!(turn1.missing_contributions[0].principal_id, "prn_quill_bot");
    assert_eq!(turn1.missing_contributions[0].reason, "failed");

    // Subsequent drain must pick up Turn 2 for QUILL immediately (proving SQLite slot is unblocked!).
    scheduler
        .drive_room(&room_id)
        .await
        .expect("subsequent drain runs queued Turn 2 cleanly");
    let turn2 = fixture
        .turns
        .get_turn(
            &pid("prn_owner_human"),
            &room_id,
            &turn2_id,
            &clock.now_rfc3339(),
        )
        .await
        .expect("load turn2");
    assert_eq!(turn2.status, RoomTurnStatus::Complete.as_str());
}

// ============================================================================
// Test 8: Timeout actively signals cancellation tokens, stops detached workers,
//         and fences late writes via execution_generation (TQ-129)
// ============================================================================

struct DetachedTimeoutWorkerExecutor {
    worker_started: Arc<Notify>,
    harness_cancelled: Arc<std::sync::atomic::AtomicBool>,
    worker_cancelled: Arc<std::sync::atomic::AtomicBool>,
    detached_stopped: Arc<Notify>,
    captured_run: Arc<Mutex<Option<(RoomId, String, u64)>>>,
}

impl ScheduledBotExecutor for DetachedTimeoutWorkerExecutor {
    fn execute(
        &self,
        ctx: IsolatedRunContext,
        lifecycle: RunLifecycleHandle,
    ) -> BoxedExecutionFuture {
        let worker_started = Arc::clone(&self.worker_started);
        let harness_cancelled = Arc::clone(&self.harness_cancelled);
        let worker_cancelled = Arc::clone(&self.worker_cancelled);
        let detached_stopped = Arc::clone(&self.detached_stopped);
        let captured_run = Arc::clone(&self.captured_run);
        Box::pin(async move {
            *captured_run.lock().unwrap() = Some((
                ctx.room_id.clone(),
                ctx.run_id.clone(),
                ctx.execution_generation,
            ));
            let mut cancel_token = lifecycle.cancel_token();
            let worker_token = lifecycle.worker_cancel_token();
            tokio::spawn(async move {
                worker_started.notify_one();
                let _reason = cancel_token.cancelled().await;
                harness_cancelled.store(true, Ordering::SeqCst);
                if worker_token.is_cancelled() {
                    worker_cancelled.store(true, Ordering::SeqCst);
                }
                detached_stopped.notify_one();
            });
            // Intentionally never resolve on our own so the wall timeout fires.
            std::future::pending::<BotExecutionOutcome>().await
        })
    }
}

#[tokio::test]
async fn timeout_actively_cancels_detached_worker_and_fences_stale_writes_by_generation() {
    let fixture = open_fixture("timeout_active_cancel").await;
    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-01-15T12:00:00Z").unwrap());
    let room_id = create_room(
        &fixture,
        "Active Cancel Timeout Desk",
        &["prn_quill_bot"],
        RoomKind::Persistent,
        None,
        "idem_active_cancel_room",
        &clock.now_rfc3339(),
    )
    .await;

    let msg = post_msg(
        &fixture,
        &room_id,
        "Run with detached worker that must cancel on timeout.",
        &["prn_quill_bot"],
        "idem_active_cancel_msg",
        &clock.now_rfc3339(),
    )
    .await;
    let turn_id = msg.turn.as_ref().unwrap().turn_id.clone();

    let worker_started = Arc::new(Notify::new());
    let harness_cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let detached_stopped = Arc::new(Notify::new());
    let captured_run = Arc::new(Mutex::new(None));

    let scheduler = TurnScheduler::new(
        fixture.turns.clone(),
        RevocationBus::new(),
        Arc::new(DetachedTimeoutWorkerExecutor {
            worker_started: Arc::clone(&worker_started),
            harness_cancelled: Arc::clone(&harness_cancelled),
            worker_cancelled: Arc::clone(&worker_cancelled),
            detached_stopped: Arc::clone(&detached_stopped),
            captured_run: Arc::clone(&captured_run),
        }),
    )
    .with_clock(clock.clone())
    .with_config(SchedulerConfig {
        wall_timeout_override: Some(Duration::from_millis(50)),
        coordinator_synthesis_policy: CoordinatorSynthesisPolicy::OnlyWhenCoordinatorPlanned,
    });

    let settled = scheduler
        .drive_turn(&room_id, &turn_id)
        .await
        .expect("drive active cancel timeout turn");

    // Detached worker must observe active cancellation promptly (never left orphaned).
    tokio::time::timeout(Duration::from_secs(2), detached_stopped.notified())
        .await
        .expect("detached worker must be actively cancelled on timeout");
    assert!(
        harness_cancelled.load(Ordering::SeqCst),
        "harness cancel token must fire on timeout"
    );
    assert!(
        worker_cancelled.load(Ordering::SeqCst),
        "isolated worker cancel token must fire on timeout"
    );

    assert_eq!(settled.status, RoomTurnStatus::Failed.as_str());
    assert_eq!(settled.runs.len(), 1);
    assert_eq!(settled.runs[0].status, RoomBotRunStatus::TimedOut.as_str());
    assert_eq!(
        settled.runs[0].execution_generation, 2,
        "timeout must advance execution_generation to fence stale late writes"
    );

    // Late write attempting to publish with the pre-timeout generation (1) must fail closed.
    let (captured_room, captured_run_id, stale_gen) = captured_run
        .lock()
        .unwrap()
        .clone()
        .expect("captured run metadata");
    assert_eq!(stale_gen, 1);
    let late_write = fixture
        .turns
        .complete_run_and_publish(terminalq_store::turns::CompleteRunAndPublishCommand {
            room_id: captured_room,
            run_id: captured_run_id,
            expected_execution_generation: stale_gen,
            kind: BotContributionKind::Dispatch,
            title: "Stale Late Reply".to_owned(),
            summary: "Should be fenced".to_owned(),
            body: "Late output from timed-out worker must never publish.".to_owned(),
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: Some(100),
            latency_display: None,
            query: None,
            tool_calls_used: 0,
            tokens_used: 10,
            elapsed_ms: 100,
            requires_private_disclosure: false,
            disclosure: None,
            now: clock.now_rfc3339(),
        })
        .await;
    assert!(
        matches!(
            late_write,
            Err(
                terminalq_store::turns::TurnStoreError::StaleExecutionGeneration {
                    expected: 1,
                    actual: 2,
                    ..
                }
            )
        ),
        "late write with stale generation must be fenced: {late_write:?}"
    );
}
