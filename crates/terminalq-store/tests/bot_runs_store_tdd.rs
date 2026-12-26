//! TDD suite for durable `BotRun` transitions, atomic `botrun.status` events,
//! execution leases, monotonic `execution_generation` fencing, turn budgets,
//! scoped cancellation and restart recovery (`terminalq-03-runtime:T309`, R012, R013).

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::bot::{
    BotCapability, BotId, BotOutputType, HarnessId, ModelSelection, ToolId,
};
use terminalq_domain::bot_run::{
    BotRunError, BotRunId, BotRunState, BudgetUsage, CancellationScope, ExecutionGeneration,
    TurnBudget, TurnId,
};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::Revision;
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::bot_runs::{
    AcquireLeaseCommand, BotRunStore, BotRunStoreError, CancelScopeCommand, CompletionOutcome,
    ConsumeRunBudgetCommand, CreateRootRunCommand, EventCauseKind, ExecutionMode,
    RecordFencedOutputCommand, ReleaseLeaseCommand, RenewLeaseCommand, SpawnHandoffRunCommand,
    TransitionBotRunCommand,
};
use terminalq_store::events::{
    EventStore, EventStoreError, ReplayCursor, ReplayDecision, ReplayLimits, ReplayPageDecision,
};
use terminalq_store::run_recovery::{RestartRecoveryCommand, RunRecoveryError, RunRecoveryStore};
use terminalq_store::runtime_bots::{
    ProcessingDestinationRecord, ProcessingPolicyRecord, RegisterBotCommand, RuntimeBotStore,
    RuntimeConflictCode, UpsertBotRoomGrantCommand,
};
use terminalq_store::startup;

const SAMPLE_DIGEST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SAMPLE_DIGEST_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct TestDb {
    _dir: PathBuf,
    pool: sqlx::SqlitePool,
}

impl TestDb {
    async fn new(label: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "terminalq-bot-runs-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        let db_path = dir.join("store.sqlite");
        let pool = startup::open_local(&db_path, false)
            .await
            .expect("open local test store");
        Self { _dir: dir, pool }
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self._dir);
    }
}

struct Fixture {
    human: PrincipalId,
    room: RoomId,
    bot_a: BotId,
    bot_b: BotId,
}

async fn seed_fixture(pool: &sqlx::SqlitePool) -> Fixture {
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES ('usr_alice', 'human', 'Alice', '2026-12-26T00:00:00Z')",
    )
    .execute(pool)
    .await
    .expect("seed human");

    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_wire_1', 'usr_alice', 'Night Wire', '2026-12-26T00:00:00Z')",
    )
    .execute(pool)
    .await
    .expect("seed room");

    let human = PrincipalId::parse("usr_alice").unwrap();
    let room = RoomId::parse("room_wire_1").unwrap();
    let bot_store = RuntimeBotStore::new(pool.clone());

    for (bot_id, name) in [
        ("bot_analyst_a", "Analyst A"),
        ("bot_challenger_b", "Challenger B"),
    ] {
        bot_store
            .register_bot(RegisterBotCommand {
                bot_id: BotId::parse(bot_id).unwrap(),
                principal_id: None,
                operator_principal_id: human.clone(),
                display_name: name.to_owned(),
                role: format!("{name} specialist"),
                instructions: format!("Internal instructions for {name}."),
                instructions_summary: format!("Summary for {name}."),
                harness_id: HarnessId::parse("synthetic").unwrap(),
                model_selection: ModelSelection::new("local_anvil", "synthetic-v1").unwrap(),
                declared_capabilities: BTreeSet::from([
                    BotCapability::ReadRoomContext,
                    BotCapability::ReadDocuments,
                    BotCapability::DelegateHandoff,
                    BotCapability::PublishContribution,
                ]),
                required_tools: BTreeSet::from([ToolId::parse("doc_retrieve").unwrap()]),
                supported_output_types: BTreeSet::from([
                    BotOutputType::Contribution,
                    BotOutputType::EvidenceSummary,
                ]),
                processing_policy: ProcessingPolicyRecord::local_default(),
                occurred_at: "2026-12-26T00:01:00Z".to_owned(),
            })
            .await
            .expect("register fixture bot");
    }

    // Seed one operator-approved tool manifest for tool_calls + approvals propagation tests.
    sqlx::query(
        "INSERT INTO tool_manifests (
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
            1, 'usr_alice',
            '2026-12-26T00:02:00Z', '2026-12-26T00:02:00Z', NULL
         )",
    )
    .bind(SAMPLE_DIGEST_A)
    .bind(SAMPLE_DIGEST_B)
    .execute(pool)
    .await
    .expect("seed tool manifest");

    Fixture {
        human,
        room,
        bot_a: BotId::parse("bot_analyst_a").unwrap(),
        bot_b: BotId::parse("bot_challenger_b").unwrap(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn seed_tool_call(
    pool: &sqlx::SqlitePool,
    tool_call_id: &str,
    run_id: &str,
    turn_id: &str,
    room_id: &str,
    bot_id: &str,
    status: &str,
    execution_generation: i64,
) {
    let started_at = if status == "running" {
        Some("2026-12-26T00:10:01Z")
    } else {
        None
    };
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
            'doc_retrieve', '1.0.0', ?, 1, ?, 'synthetic',
            ?, 'Read Q4 filing', NULL, NULL,
            '[]', NULL,
            '{\"backend\":\"synthetic\",\"network_egress\":\"none\",\"read_only_root_fs\":true}',
            0, 0, 0, 'USD', NULL,
            0, '[]', '2026-12-26T00:10:00Z', ?, NULL
         )",
    )
    .bind(tool_call_id)
    .bind(run_id)
    .bind(turn_id)
    .bind(room_id)
    .bind(bot_id)
    .bind(status)
    .bind(execution_generation)
    .bind(SAMPLE_DIGEST_A)
    .bind(started_at)
    .execute(pool)
    .await
    .expect("seed tool call");
}

#[allow(clippy::too_many_arguments)]
async fn seed_pending_approval(
    pool: &sqlx::SqlitePool,
    approval_id: &str,
    binding_ref: &str,
    room_id: &str,
    turn_id: &str,
    run_id: &str,
    tool_call_id: &str,
    bot_id: &str,
    owner_id: &str,
) {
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
            ?, 1, 'Analyst A',
            ?, ?, 'doc_retrieve', '1.0.0',
            ?, 'doc_q4_filing',
            'private_owner', ?, NULL,
            'local', '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}', 1,
            1, 0, 'Verify filing numbers', 'Read filing summary',
            'Q4 filing document', 'Read Q4 filing',
            'pending', 1, NULL, NULL,
            NULL, NULL, NULL,
            '2026-12-26T02:00:00Z', '2026-12-26T00:10:00Z', '2026-12-26T00:10:00Z'
         )",
    )
    .bind(approval_id)
    .bind(binding_ref)
    .bind(room_id)
    .bind(turn_id)
    .bind(run_id)
    .bind(tool_call_id)
    .bind(bot_id)
    .bind(owner_id)
    .bind(owner_id)
    .bind(SAMPLE_DIGEST_A)
    .bind(owner_id)
    .execute(pool)
    .await
    .expect("seed pending approval");
}

#[tokio::test]
async fn bot_run_lifecycle_commits_ordered_botrun_status_events_and_tracks_budgets() {
    let db = TestDb::new("lifecycle-events").await;
    let fx = seed_fixture(&db.pool).await;
    let store = BotRunStore::new(db.pool.clone());
    let run_id = BotRunId::parse("run_alpha_1").unwrap();
    let turn_id = TurnId::parse("turn_alpha_1").unwrap();

    // Unselected external destination fails closed against bot's local-only processing policy.
    let unapproved_dest = store
        .create_root_run(CreateRootRunCommand {
            run_id: run_id.clone(),
            turn_id: turn_id.clone(),
            room_id: fx.room.clone(),
            bot_id: fx.bot_a.clone(),
            bot_version: None,
            initiating_principal_id: fx.human.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::external("ext_unapproved"),
            policy_revision: Revision::new(1).unwrap(),
            budget: TurnBudget::new(60_000, 10_000, 4, 2).unwrap(),
            cause_kind: EventCauseKind::Submission,
            occurred_at: "2026-12-26T00:59:59Z".to_owned(),
        })
        .await
        .expect_err("unselected external destination must be refused");
    assert!(matches!(unapproved_dest, BotRunStoreError::Forbidden(_)));

    // 1. Create root run -> queued (rev 1, gen 1) + botrun.status seq 1.
    let queued = store
        .create_root_run(CreateRootRunCommand {
            run_id: run_id.clone(),
            turn_id: turn_id.clone(),
            room_id: fx.room.clone(),
            bot_id: fx.bot_a.clone(),
            bot_version: None,
            initiating_principal_id: fx.human.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::new(1).unwrap(),
            budget: TurnBudget::new(60_000, 10_000, 4, 2).unwrap(),
            cause_kind: EventCauseKind::Submission,
            occurred_at: "2026-12-26T01:00:00Z".to_owned(),
        })
        .await
        .expect("create root run");
    assert_eq!(queued.run.status, BotRunState::Queued);
    assert_eq!(queued.run.revision, Revision::new(1).unwrap());
    assert_eq!(
        queued.run.execution_generation,
        ExecutionGeneration::initial()
    );
    assert_eq!(queued.room_sequence, 1);

    // Illegal transition queued -> completed must fail without emitting events.
    let illegal = store
        .transition_run(TransitionBotRunCommand {
            run_id: run_id.clone(),
            target_state: BotRunState::Completed,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: Some(Revision::new(1).unwrap()),
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: Some(CompletionOutcome::Complete),
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: Some(fx.human.clone()),
            cause_kind: EventCauseKind::Mutation,
            occurred_at: "2026-12-26T01:00:01Z".to_owned(),
        })
        .await
        .expect_err("queued -> completed is illegal");
    assert!(matches!(
        illegal,
        BotRunStoreError::Domain(BotRunError::IllegalStateTransition {
            from: BotRunState::Queued,
            to: BotRunState::Completed
        })
    ));

    // Acquire lease and advance queued -> running -> awaiting_approval -> running -> completed.
    let lease = store
        .acquire_lease(AcquireLeaseCommand {
            run_id: run_id.clone(),
            lease_owner: "worker-1".to_owned(),
            expected_generation: Some(ExecutionGeneration::initial()),
            take_over_expired: false,
            now: "2026-12-26T01:00:02Z".to_owned(),
            expires_at: "2026-12-26T01:01:02Z".to_owned(),
        })
        .await
        .expect("acquire lease");
    assert_eq!(lease.execution_generation, ExecutionGeneration::initial());

    let running = store
        .transition_run(TransitionBotRunCommand {
            run_id: run_id.clone(),
            target_state: BotRunState::Running,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: Some(Revision::new(1).unwrap()),
            lease_owner: Some("worker-1".to_owned()),
            budget_usage: BudgetUsage {
                elapsed_ms: 500,
                tokens_used: 400,
                tool_calls_used: 0,
            },
            actual_harness_id: Some(HarnessId::parse("synthetic").unwrap()),
            actual_model_id: Some("synthetic-v1".to_owned()),
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: Some(fx.human.clone()),
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-12-26T01:00:03Z".to_owned(),
        })
        .await
        .expect("queued -> running");
    assert_eq!(running.run.status, BotRunState::Running);
    assert_eq!(
        running.run.started_at.as_deref(),
        Some("2026-12-26T01:00:03Z")
    );
    assert_eq!(running.run.budget.remaining_time_ms, 59_500);
    assert_eq!(running.run.budget.remaining_tokens, 9_600);
    assert_eq!(running.room_sequence, 2);

    // Budget consumption over remaining fails closed with BudgetExceeded.
    let over_budget = store
        .consume_budget(ConsumeRunBudgetCommand {
            run_id: run_id.clone(),
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: Some(Revision::new(2).unwrap()),
            usage: BudgetUsage {
                elapsed_ms: 0,
                tokens_used: 50_000,
                tool_calls_used: 0,
            },
            actor_principal_id: None,
            occurred_at: "2026-12-26T01:00:04Z".to_owned(),
        })
        .await
        .expect_err("over-budget must fail closed");
    assert!(matches!(
        over_budget,
        BotRunStoreError::Conflict {
            code: RuntimeConflictCode::BudgetExceeded,
            ..
        }
    ));

    // running -> awaiting_approval -> running -> completed.
    let awaiting = store
        .transition_run(TransitionBotRunCommand {
            run_id: run_id.clone(),
            target_state: BotRunState::AwaitingApproval,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: Some(Revision::new(2).unwrap()),
            lease_owner: Some("worker-1".to_owned()),
            budget_usage: BudgetUsage {
                elapsed_ms: 200,
                tokens_used: 100,
                tool_calls_used: 1,
            },
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: None,
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-12-26T01:00:05Z".to_owned(),
        })
        .await
        .expect("running -> awaiting_approval");
    assert_eq!(awaiting.run.status, BotRunState::AwaitingApproval);
    assert_eq!(awaiting.room_sequence, 3);

    let resumed = store
        .transition_run(TransitionBotRunCommand {
            run_id: run_id.clone(),
            target_state: BotRunState::Running,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: Some(Revision::new(3).unwrap()),
            lease_owner: Some("worker-1".to_owned()),
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: Some(fx.human.clone()),
            cause_kind: EventCauseKind::Mutation,
            occurred_at: "2026-12-26T01:00:06Z".to_owned(),
        })
        .await
        .expect("awaiting_approval -> running");
    assert_eq!(resumed.room_sequence, 4);

    let completed = store
        .record_fenced_output(RecordFencedOutputCommand {
            run_id: run_id.clone(),
            output_generation: ExecutionGeneration::initial(),
            lease_owner: Some("worker-1".to_owned()),
            budget_usage: BudgetUsage {
                elapsed_ms: 800,
                tokens_used: 1_500,
                tool_calls_used: 0,
            },
            actual_harness_id: Some(HarnessId::parse("synthetic").unwrap()),
            actual_model_id: Some("synthetic-v1".to_owned()),
            context_receipt_json: Some("{\"truncated\":false}".to_owned()),
            contribution_id: Some(ResourceId::parse("contrib_final_1").unwrap()),
            completion_outcome: CompletionOutcome::Complete,
            actor_principal_id: Some(fx.human.clone()),
            occurred_at: "2026-12-26T01:00:08Z".to_owned(),
        })
        .await
        .expect("running -> completed");

    assert_eq!(completed.run.status, BotRunState::Completed);
    assert_eq!(completed.run.revision, Revision::new(5).unwrap());
    assert_eq!(completed.run.budget.elapsed_ms, 1_500);
    assert_eq!(completed.run.budget.tokens_used, 2_000);
    assert_eq!(completed.run.budget.tool_calls_used, 1);
    assert_eq!(completed.run.budget.remaining_time_ms, 58_500);
    assert_eq!(completed.run.budget.remaining_tokens, 8_000);
    assert_eq!(completed.run.budget.remaining_tool_calls, 3);
    assert_eq!(
        completed.run.completed_at.as_deref(),
        Some("2026-12-26T01:00:08Z")
    );
    // Lease must be deleted upon reaching terminal state.
    assert!(store.get_lease(&run_id).await.unwrap().is_none());

    // Durable event log replays all 5 ordered botrun.status events through EventStore.
    let event_store = EventStore::new(db.pool.clone());
    let limits = ReplayLimits {
        event_cap: 50,
        byte_cap: 65_536,
    };
    let decision = event_store
        .replay(&fx.human, &fx.room, Some(ReplayCursor::Sequence(0)), limits)
        .await
        .expect("open replay");
    let ReplayDecision::Events(window) = decision else {
        panic!("expected replay window");
    };
    assert_eq!(window.latest_sequence(), 5);
    let page = event_store
        .replay_page(&fx.human, &fx.room, 0, 5, limits)
        .await
        .expect("replay page");
    let ReplayPageDecision::Events(page) = page else {
        panic!("expected replay events");
    };
    let events = page.into_events();
    let statuses: Vec<String> = events
        .iter()
        .map(|ev| {
            assert_eq!(ev.event_type(), "botrun.status");
            let env = ev.envelope().expect("valid envelope");
            env["payload"]["status"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(
        statuses,
        vec![
            "queued",
            "running",
            "awaiting_approval",
            "running",
            "completed"
        ]
    );
}

#[tokio::test]
async fn expired_lease_takeover_advances_generation_and_rejects_late_stale_results() {
    let db = TestDb::new("lease-fencing").await;
    let fx = seed_fixture(&db.pool).await;
    let store = BotRunStore::new(db.pool.clone());
    let run_id = BotRunId::parse("run_lease_1").unwrap();

    store
        .create_root_run(CreateRootRunCommand {
            run_id: run_id.clone(),
            turn_id: TurnId::parse("turn_lease_1").unwrap(),
            room_id: fx.room.clone(),
            bot_id: fx.bot_a.clone(),
            bot_version: None,
            initiating_principal_id: fx.human.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::new(1).unwrap(),
            budget: TurnBudget::new(30_000, 4_000, 2, 1).unwrap(),
            cause_kind: EventCauseKind::Submission,
            occurred_at: "2026-12-26T02:00:00Z".to_owned(),
        })
        .await
        .unwrap();

    // Worker 1 acquires lease at generation 1 and starts run.
    let lease1 = store
        .acquire_lease(AcquireLeaseCommand {
            run_id: run_id.clone(),
            lease_owner: "worker-alpha".to_owned(),
            expected_generation: Some(ExecutionGeneration::new(1).unwrap()),
            take_over_expired: false,
            now: "2026-12-26T02:00:01Z".to_owned(),
            expires_at: "2026-12-26T02:00:30Z".to_owned(),
        })
        .await
        .expect("worker-alpha lease");
    assert_eq!(lease1.execution_generation.get(), 1);

    // Worker 2 cannot steal an unexpired lease.
    let stolen = store
        .acquire_lease(AcquireLeaseCommand {
            run_id: run_id.clone(),
            lease_owner: "worker-beta".to_owned(),
            expected_generation: None,
            take_over_expired: true,
            now: "2026-12-26T02:00:15Z".to_owned(),
            expires_at: "2026-12-26T02:00:45Z".to_owned(),
        })
        .await
        .expect_err("unexpired lease cannot be stolen");
    assert!(matches!(
        stolen,
        BotRunStoreError::Conflict {
            code: RuntimeConflictCode::StaleExecutionGeneration,
            ..
        }
    ));

    // Worker 1 heartbeats and transitions to running.
    let renewed = store
        .renew_lease(RenewLeaseCommand {
            run_id: run_id.clone(),
            lease_owner: "worker-alpha".to_owned(),
            execution_generation: ExecutionGeneration::new(1).unwrap(),
            now: "2026-12-26T02:00:20Z".to_owned(),
            expires_at: "2026-12-26T02:00:40Z".to_owned(),
        })
        .await
        .expect("renew lease");
    assert_eq!(renewed.expires_at, "2026-12-26T02:00:40Z");

    store
        .transition_run(TransitionBotRunCommand {
            run_id: run_id.clone(),
            target_state: BotRunState::Running,
            expected_generation: ExecutionGeneration::new(1).unwrap(),
            expected_revision: None,
            lease_owner: Some("worker-alpha".to_owned()),
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: None,
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-12-26T02:00:21Z".to_owned(),
        })
        .await
        .expect("start running");

    // Lease expires at 02:00:40Z; Worker 2 takes over at 02:00:45Z, bumping generation to 2.
    let lease2 = store
        .acquire_lease(AcquireLeaseCommand {
            run_id: run_id.clone(),
            lease_owner: "worker-beta".to_owned(),
            expected_generation: Some(ExecutionGeneration::new(1).unwrap()),
            take_over_expired: true,
            now: "2026-12-26T02:00:45Z".to_owned(),
            expires_at: "2026-12-26T02:01:15Z".to_owned(),
        })
        .await
        .expect("expired lease takeover");
    assert_eq!(lease2.lease_owner, "worker-beta");
    assert_eq!(lease2.execution_generation.get(), 2);

    // Late output from Worker 1 (generation 1) MUST be rejected!
    let late_output = store
        .record_fenced_output(RecordFencedOutputCommand {
            run_id: run_id.clone(),
            output_generation: ExecutionGeneration::new(1).unwrap(),
            lease_owner: Some("worker-alpha".to_owned()),
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: Some(ResourceId::parse("contrib_stale_1").unwrap()),
            completion_outcome: CompletionOutcome::Complete,
            actor_principal_id: None,
            occurred_at: "2026-12-26T02:00:46Z".to_owned(),
        })
        .await
        .expect_err("stale generation 1 output must be rejected");
    assert!(matches!(
        late_output,
        BotRunStoreError::Conflict {
            code: RuntimeConflictCode::StaleExecutionGeneration,
            ..
        }
    ));

    // Stale worker cannot release Worker 2's lease.
    let released_by_stale = store
        .release_lease(ReleaseLeaseCommand {
            run_id: run_id.clone(),
            lease_owner: "worker-alpha".to_owned(),
            execution_generation: ExecutionGeneration::new(1).unwrap(),
        })
        .await
        .expect("release check");
    assert!(!released_by_stale);

    // Worker 2 at generation 2 completes cleanly.
    let completed = store
        .record_fenced_output(RecordFencedOutputCommand {
            run_id: run_id.clone(),
            output_generation: ExecutionGeneration::new(2).unwrap(),
            lease_owner: Some("worker-beta".to_owned()),
            budget_usage: BudgetUsage {
                elapsed_ms: 1_200,
                tokens_used: 900,
                tool_calls_used: 1,
            },
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: Some(ResourceId::parse("contrib_valid_2").unwrap()),
            completion_outcome: CompletionOutcome::Complete,
            actor_principal_id: Some(fx.human.clone()),
            occurred_at: "2026-12-26T02:00:50Z".to_owned(),
        })
        .await
        .expect("generation 2 output succeeds");
    assert_eq!(completed.run.status, BotRunState::Completed);
    assert_eq!(completed.run.execution_generation.get(), 2);
    assert_eq!(
        completed
            .run
            .contribution_id
            .as_ref()
            .map(ResourceId::as_str),
        Some("contrib_valid_2")
    );
}

#[tokio::test]
async fn scoped_cancellation_propagates_to_branch_tool_calls_and_approvals_without_affecting_siblings()
 {
    let db = TestDb::new("scoped-cancel").await;
    let fx = seed_fixture(&db.pool).await;
    let store = BotRunStore::new(db.pool.clone());

    let turn_1 = TurnId::parse("turn_scope_1").unwrap();
    let turn_2 = TurnId::parse("turn_scope_2").unwrap();

    // Branch A (root + handoff child) in turn_1.
    let branch_a_root = BotRunId::parse("run_branch_a_root").unwrap();
    let branch_a_child = BotRunId::parse("run_branch_a_child").unwrap();
    // Branch B (unrelated sibling branch) in turn_1.
    let branch_b_root = BotRunId::parse("run_branch_b_root").unwrap();
    // Separate turn_2 run.
    let turn_2_run = BotRunId::parse("run_turn_2_root").unwrap();

    for (rid, tid, bot) in [
        (&branch_a_root, &turn_1, &fx.bot_a),
        (&branch_b_root, &turn_1, &fx.bot_b),
        (&turn_2_run, &turn_2, &fx.bot_a),
    ] {
        store
            .create_root_run(CreateRootRunCommand {
                run_id: rid.clone(),
                turn_id: tid.clone(),
                room_id: fx.room.clone(),
                bot_id: bot.clone(),
                bot_version: None,
                initiating_principal_id: fx.human.clone(),
                execution_mode: ExecutionMode::Synthetic,
                selected_harness_id: None,
                selected_model_id: None,
                destination: ProcessingDestinationRecord::local_default(),
                policy_revision: Revision::new(1).unwrap(),
                budget: TurnBudget::new(60_000, 10_000, 6, 3).unwrap(),
                cause_kind: EventCauseKind::Submission,
                occurred_at: "2026-12-26T03:00:00Z".to_owned(),
            })
            .await
            .unwrap();
        store
            .transition_run(TransitionBotRunCommand {
                run_id: rid.clone(),
                target_state: BotRunState::Running,
                expected_generation: ExecutionGeneration::initial(),
                expected_revision: None,
                lease_owner: None,
                budget_usage: BudgetUsage::default(),
                actual_harness_id: None,
                actual_model_id: None,
                context_receipt_json: None,
                contribution_id: None,
                completion_outcome: None,
                failure_code: None,
                failure_detail: None,
                has_uncertain_external_effect: None,
                actor_principal_id: None,
                cause_kind: EventCauseKind::System,
                occurred_at: "2026-12-26T03:00:01Z".to_owned(),
            })
            .await
            .unwrap();
    }

    // Attempt budget expansion on handoff fails closed.
    let expanded = store
        .spawn_handoff_run(SpawnHandoffRunCommand {
            parent_run_id: branch_a_root.clone(),
            expected_parent_generation: ExecutionGeneration::initial(),
            expected_parent_revision: None,
            child_run_id: branch_a_child.clone(),
            child_bot_id: fx.bot_b.clone(),
            child_bot_version: None,
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            child_policy_revision: Revision::new(1).unwrap(),
            requested_budget: TurnBudget::new(90_000, 10_000, 6, 2).unwrap(),
            actor_principal_id: Some(fx.human.clone()),
            occurred_at: "2026-12-26T03:00:02Z".to_owned(),
        })
        .await
        .expect_err("handoff budget expansion must fail");
    assert!(matches!(
        expanded,
        BotRunStoreError::Conflict {
            code: RuntimeConflictCode::BudgetExceeded,
            ..
        }
    ));

    // Valid handoff partitions parent budget.
    let child = store
        .spawn_handoff_run(SpawnHandoffRunCommand {
            parent_run_id: branch_a_root.clone(),
            expected_parent_generation: ExecutionGeneration::initial(),
            expected_parent_revision: None,
            child_run_id: branch_a_child.clone(),
            child_bot_id: fx.bot_b.clone(),
            child_bot_version: None,
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            child_policy_revision: Revision::new(1).unwrap(),
            requested_budget: TurnBudget::new(20_000, 3_000, 2, 1).unwrap(),
            actor_principal_id: Some(fx.human.clone()),
            occurred_at: "2026-12-26T03:00:03Z".to_owned(),
        })
        .await
        .expect("spawn valid handoff");
    assert_eq!(child.run.root_run_id, branch_a_root);
    assert_eq!(child.run.parent_run_id, Some(branch_a_root.clone()));

    let parent_after_handoff = store.get_run(&branch_a_root).await.unwrap();
    assert_eq!(parent_after_handoff.budget.remaining_time_ms, 40_000);
    assert_eq!(parent_after_handoff.budget.remaining_tokens, 7_000);
    assert_eq!(parent_after_handoff.budget.remaining_tool_calls, 4);
    assert_eq!(parent_after_handoff.budget.remaining_handoffs, 1); // 3 - (1 + 1)

    // Attach active tool call and pending approval to branch A root, and active tool call to branch B.
    seed_tool_call(
        &db.pool,
        "tc_branch_a_1",
        branch_a_root.as_str(),
        turn_1.as_str(),
        fx.room.as_str(),
        fx.bot_a.as_str(),
        "awaiting_approval",
        1,
    )
    .await;
    seed_pending_approval(
        &db.pool,
        "apr_branch_a_1",
        "bind_branch_a_1",
        fx.room.as_str(),
        turn_1.as_str(),
        branch_a_root.as_str(),
        "tc_branch_a_1",
        fx.bot_a.as_str(),
        fx.human.as_str(),
    )
    .await;
    seed_tool_call(
        &db.pool,
        "tc_branch_b_1",
        branch_b_root.as_str(),
        turn_1.as_str(),
        fx.room.as_str(),
        fx.bot_b.as_str(),
        "running",
        1,
    )
    .await;

    // Cancel ONLY Branch A.
    let receipt = store
        .cancel_scope(CancelScopeCommand {
            scope: CancellationScope::Branch {
                root_run_id: branch_a_root.clone(),
            },
            actor_principal_id: Some(fx.human.clone()),
            failure_code: Some("user_cancelled_branch".to_owned()),
            failure_detail: Some("User stopped branch A".to_owned()),
            occurred_at: "2026-12-26T03:00:10Z".to_owned(),
        })
        .await
        .expect("cancel branch A");

    assert_eq!(receipt.cancelled_runs.len(), 2);
    assert_eq!(receipt.cancelled_tool_call_ids, vec!["tc_branch_a_1"]);
    assert_eq!(receipt.cancelled_approval_ids, vec!["apr_branch_a_1"]);

    // Both branch A runs are cancelled with incremented execution_generation = 2.
    let a_root = store.get_run(&branch_a_root).await.unwrap();
    let a_child = store.get_run(&branch_a_child).await.unwrap();
    assert_eq!(a_root.status, BotRunState::Cancelled);
    assert_eq!(a_root.execution_generation.get(), 2);
    assert_eq!(a_child.status, BotRunState::Cancelled);
    assert_eq!(a_child.execution_generation.get(), 2);

    // Late output from cancelled branch A (gen 1) is fenced out!
    let late = store
        .record_fenced_output(RecordFencedOutputCommand {
            run_id: branch_a_root.clone(),
            output_generation: ExecutionGeneration::new(1).unwrap(),
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: Some(ResourceId::parse("contrib_late_a").unwrap()),
            completion_outcome: CompletionOutcome::Complete,
            actor_principal_id: None,
            occurred_at: "2026-12-26T03:00:11Z".to_owned(),
        })
        .await
        .expect_err("cancelled run must reject stale generation output");
    assert!(matches!(
        late,
        BotRunStoreError::Conflict {
            code: RuntimeConflictCode::StaleExecutionGeneration,
            ..
        }
    ));

    // Unrelated Branch B and Turn 2 remain completely intact and Running!
    let b_root = store.get_run(&branch_b_root).await.unwrap();
    let t2_root = store.get_run(&turn_2_run).await.unwrap();
    assert_eq!(b_root.status, BotRunState::Running);
    assert_eq!(b_root.execution_generation.get(), 1);
    assert_eq!(t2_root.status, BotRunState::Running);
    let tc_b_status: String =
        sqlx::query_scalar("SELECT status FROM tool_calls WHERE tool_call_id = 'tc_branch_b_1'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(tc_b_status, "running");

    // Bot-scoped cancellation cancels bot_a in turn_2 without touching bot_b in turn_1.
    let bot_cancel = store
        .cancel_scope(CancelScopeCommand {
            scope: CancellationScope::Bot {
                room_id: fx.room.clone(),
                bot_id: fx.bot_a.clone(),
            },
            actor_principal_id: Some(fx.human.clone()),
            failure_code: None,
            failure_detail: None,
            occurred_at: "2026-12-26T03:00:20Z".to_owned(),
        })
        .await
        .expect("cancel bot_a");
    assert_eq!(bot_cancel.cancelled_runs.len(), 1);
    assert_eq!(bot_cancel.cancelled_runs[0].run.run_id, turn_2_run);
    assert_eq!(bot_cancel.already_terminal_run_ids, vec![branch_a_root]);
    assert_eq!(
        store.get_run(&branch_b_root).await.unwrap().status,
        BotRunState::Running
    );

    // Turn-scoped cancellation finishes cancelling remaining active run in turn_1.
    let turn_cancel = store
        .cancel_scope(CancelScopeCommand {
            scope: CancellationScope::Turn(turn_1),
            actor_principal_id: Some(fx.human.clone()),
            failure_code: None,
            failure_detail: None,
            occurred_at: "2026-12-26T03:00:30Z".to_owned(),
        })
        .await
        .expect("cancel turn_1");
    assert_eq!(turn_cancel.cancelled_runs.len(), 1);
    assert_eq!(turn_cancel.cancelled_runs[0].run.run_id, branch_b_root);
    assert_eq!(turn_cancel.cancelled_tool_call_ids, vec!["tc_branch_b_1"]);
    assert_eq!(turn_cancel.already_terminal_run_ids.len(), 2);
}

#[tokio::test]
async fn restart_recovery_reconciles_inflight_runs_to_uncertain_and_replay_initiates_zero_executions()
 {
    let db = TestDb::new("restart-recovery").await;
    let fx = seed_fixture(&db.pool).await;
    let run_store = BotRunStore::new(db.pool.clone());
    let recovery = RunRecoveryStore::new(db.pool.clone());

    let turn_id = TurnId::parse("turn_crash_1").unwrap();
    let run_inflight = BotRunId::parse("run_crash_inflight").unwrap();
    let run_awaiting = BotRunId::parse("run_crash_awaiting").unwrap();
    let run_queued = BotRunId::parse("run_crash_queued").unwrap();
    let run_done = BotRunId::parse("run_crash_done").unwrap();

    for (rid, bot) in [
        (&run_inflight, &fx.bot_a),
        (&run_awaiting, &fx.bot_b),
        (&run_queued, &fx.bot_a),
        (&run_done, &fx.bot_b),
    ] {
        run_store
            .create_root_run(CreateRootRunCommand {
                run_id: rid.clone(),
                turn_id: turn_id.clone(),
                room_id: fx.room.clone(),
                bot_id: bot.clone(),
                bot_version: None,
                initiating_principal_id: fx.human.clone(),
                execution_mode: ExecutionMode::Synthetic,
                selected_harness_id: None,
                selected_model_id: None,
                destination: ProcessingDestinationRecord::local_default(),
                policy_revision: Revision::new(1).unwrap(),
                budget: TurnBudget::new(45_000, 6_000, 3, 1).unwrap(),
                cause_kind: EventCauseKind::Submission,
                occurred_at: "2026-12-26T04:00:00Z".to_owned(),
            })
            .await
            .unwrap();
    }

    // 1. Dispatched in-flight run with active lease + running tool call + pending approval.
    run_store
        .acquire_lease(AcquireLeaseCommand {
            run_id: run_inflight.clone(),
            lease_owner: "crashed-worker-1".to_owned(),
            expected_generation: Some(ExecutionGeneration::initial()),
            take_over_expired: false,
            now: "2026-12-26T04:00:01Z".to_owned(),
            expires_at: "2026-12-26T04:01:01Z".to_owned(),
        })
        .await
        .unwrap();
    run_store
        .transition_run(TransitionBotRunCommand {
            run_id: run_inflight.clone(),
            target_state: BotRunState::Running,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: None,
            lease_owner: Some("crashed-worker-1".to_owned()),
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: None,
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-12-26T04:00:02Z".to_owned(),
        })
        .await
        .unwrap();
    seed_tool_call(
        &db.pool,
        "tc_crash_running",
        run_inflight.as_str(),
        turn_id.as_str(),
        fx.room.as_str(),
        fx.bot_a.as_str(),
        "running",
        1,
    )
    .await;

    // 2. Awaiting-approval run with pending tool call + pending approval.
    run_store
        .transition_run(TransitionBotRunCommand {
            run_id: run_awaiting.clone(),
            target_state: BotRunState::Running,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: None,
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: None,
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-12-26T04:00:02Z".to_owned(),
        })
        .await
        .unwrap();
    run_store
        .transition_run(TransitionBotRunCommand {
            run_id: run_awaiting.clone(),
            target_state: BotRunState::AwaitingApproval,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: None,
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: None,
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-12-26T04:00:03Z".to_owned(),
        })
        .await
        .unwrap();
    seed_tool_call(
        &db.pool,
        "tc_crash_pending",
        run_awaiting.as_str(),
        turn_id.as_str(),
        fx.room.as_str(),
        fx.bot_b.as_str(),
        "awaiting_approval",
        1,
    )
    .await;
    seed_pending_approval(
        &db.pool,
        "apr_crash_pending",
        "bind_crash_pending",
        fx.room.as_str(),
        turn_id.as_str(),
        run_awaiting.as_str(),
        "tc_crash_pending",
        fx.bot_b.as_str(),
        fx.human.as_str(),
    )
    .await;

    // 3. Already completed run (must stay untouched).
    run_store
        .transition_run(TransitionBotRunCommand {
            run_id: run_done.clone(),
            target_state: BotRunState::Running,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: None,
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: None,
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-12-26T04:00:02Z".to_owned(),
        })
        .await
        .unwrap();
    run_store
        .record_fenced_output(RecordFencedOutputCommand {
            run_id: run_done.clone(),
            output_generation: ExecutionGeneration::initial(),
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: Some(ResourceId::parse("contrib_done_1").unwrap()),
            completion_outcome: CompletionOutcome::Complete,
            actor_principal_id: Some(fx.human.clone()),
            occurred_at: "2026-12-26T04:00:04Z".to_owned(),
        })
        .await
        .unwrap();

    // Simulate application restart recovery.
    let report = recovery
        .recover_on_restart(RestartRecoveryCommand {
            recovered_at: "2026-12-26T04:05:00Z".to_owned(),
            room_id: None,
            actor_principal_id: None,
        })
        .await
        .expect("recover on restart");

    assert_eq!(report.executions_initiated, 0);
    assert_eq!(report.released_lease_count, 1);
    assert_eq!(report.recovered_runs.len(), 3);

    // Check dispatched in-flight run -> interrupted_uncertain, gen 2, tool_call uncertain.
    let rec_inflight = report
        .recovered_runs
        .iter()
        .find(|item| item.run.run_id == run_inflight)
        .expect("recovered inflight run");
    assert_eq!(rec_inflight.run.status, BotRunState::Interrupted);
    assert_eq!(rec_inflight.run.execution_generation.get(), 2);
    assert!(rec_inflight.run.has_uncertain_external_effect);
    assert_eq!(
        rec_inflight.run.completion_outcome,
        Some(CompletionOutcome::InterruptedUncertain)
    );
    assert!(rec_inflight.requires_reconciliation);
    assert_eq!(
        rec_inflight.uncertain_tool_call_ids,
        vec!["tc_crash_running"]
    );

    // Domain safe-recovery check MUST refuse silent retry on uncertain external effect (O(1)).
    assert!(matches!(
        rec_inflight.run.require_safe_recovery(),
        Err(BotRunError::UncertainExternalEffectBlocksRetry { .. })
    ));

    // Check awaiting_approval run -> interrupted_uncertain, pending tool/approval cancelled.
    let rec_awaiting = report
        .recovered_runs
        .iter()
        .find(|item| item.run.run_id == run_awaiting)
        .expect("recovered awaiting run");
    assert_eq!(rec_awaiting.run.status, BotRunState::Interrupted);
    assert!(rec_awaiting.run.has_uncertain_external_effect);
    assert!(rec_awaiting.requires_reconciliation);
    assert_eq!(
        rec_awaiting.cancelled_tool_call_ids,
        vec!["tc_crash_pending"]
    );
    assert_eq!(
        rec_awaiting.cancelled_approval_ids,
        vec!["apr_crash_pending"]
    );

    // Check purely queued (never dispatched) run -> interrupted without uncertain external effect.
    let rec_queued = report
        .recovered_runs
        .iter()
        .find(|item| item.run.run_id == run_queued)
        .expect("recovered queued run");
    assert_eq!(rec_queued.run.status, BotRunState::Interrupted);
    assert!(!rec_queued.run.has_uncertain_external_effect);
    assert!(!rec_queued.requires_reconciliation);
    assert!(rec_queued.run.require_safe_recovery().is_ok());

    // Already completed run remains untouched.
    assert_eq!(
        run_store.get_run(&run_done).await.unwrap().status,
        BotRunState::Completed
    );

    // Late output from orphaned pre-crash worker (gen 1) is fenced out!
    let orphan_late = run_store
        .record_fenced_output(RecordFencedOutputCommand {
            run_id: run_inflight.clone(),
            output_generation: ExecutionGeneration::new(1).unwrap(),
            lease_owner: Some("crashed-worker-1".to_owned()),
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: Some(ResourceId::parse("contrib_orphan_1").unwrap()),
            completion_outcome: CompletionOutcome::Complete,
            actor_principal_id: None,
            occurred_at: "2026-12-26T04:05:01Z".to_owned(),
        })
        .await
        .expect_err("orphaned pre-crash output must be rejected");
    assert!(matches!(
        orphan_late,
        BotRunStoreError::Conflict {
            code: RuntimeConflictCode::StaleExecutionGeneration,
            ..
        }
    ));

    // Second restart recovery is a clean no-op.
    let second_report = recovery
        .recover_on_restart(RestartRecoveryCommand {
            recovered_at: "2026-12-26T04:06:00Z".to_owned(),
            room_id: None,
            actor_principal_id: None,
        })
        .await
        .expect("second recovery");
    assert!(second_report.recovered_runs.is_empty());
    assert!(second_report.orphaned_uncertain_tool_call_ids.is_empty());
    assert_eq!(second_report.executions_initiated, 0);

    // Capture row counts before history replay to prove replay has ZERO side effects.
    let before_counts: (i64, i64, i64, i64, i64) = (
        sqlx::query_scalar("SELECT COUNT(*) FROM bot_runs")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        sqlx::query_scalar("SELECT COUNT(*) FROM bot_run_leases")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        sqlx::query_scalar("SELECT COUNT(*) FROM tool_calls")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        sqlx::query_scalar("SELECT COUNT(*) FROM durable_events")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        sqlx::query_scalar("SELECT COUNT(*) FROM runtime_audit_records")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
    );
    assert_eq!(before_counts.1, 0); // zero active leases remain

    // Replaying durable history initiates zero executions and exposes reconciliation items.
    let replay = recovery
        .replay_room_history_readonly(
            &fx.human,
            &fx.room,
            Some(ReplayCursor::Sequence(0)),
            ReplayLimits {
                event_cap: 100,
                byte_cap: 131_072,
            },
        )
        .await
        .expect("replay history read-only");
    assert_eq!(replay.executions_initiated, 0);
    assert_eq!(replay.runs.len(), 4);
    assert!(!replay.events.is_empty());
    assert_eq!(replay.events.len() as i64, replay.latest_sequence);

    let needing_reconciliation: Vec<&BotRunId> = replay
        .reconciliation_items
        .iter()
        .filter(|item| item.requires_reconciliation)
        .map(|item| &item.run.run_id)
        .collect();
    assert_eq!(needing_reconciliation.len(), 2);
    assert!(needing_reconciliation.contains(&&run_inflight));
    assert!(needing_reconciliation.contains(&&run_awaiting));

    let after_counts: (i64, i64, i64, i64, i64) = (
        sqlx::query_scalar("SELECT COUNT(*) FROM bot_runs")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        sqlx::query_scalar("SELECT COUNT(*) FROM bot_run_leases")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        sqlx::query_scalar("SELECT COUNT(*) FROM tool_calls")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        sqlx::query_scalar("SELECT COUNT(*) FROM durable_events")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        sqlx::query_scalar("SELECT COUNT(*) FROM runtime_audit_records")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
    );
    assert_eq!(before_counts, after_counts);

    // Every replayed event builds a valid contract envelope; unauthorized principals are refused.
    for ev in &replay.events {
        let env = ev.envelope().expect("valid replayed event envelope");
        assert_eq!(env["room_id"].as_str(), Some(fx.room.as_str()));
    }
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES ('usr_outsider', 'human', 'Outsider', '2026-12-26T00:00:00Z')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let outsider = PrincipalId::parse("usr_outsider").unwrap();
    let unauth = recovery
        .replay_room_history_readonly(
            &outsider,
            &fx.room,
            Some(ReplayCursor::Sequence(0)),
            ReplayLimits {
                event_cap: 50,
                byte_cap: 65_536,
            },
        )
        .await
        .expect_err("non-member cannot replay room history");
    assert!(matches!(
        unauth,
        RunRecoveryError::EventStore(EventStoreError::Unauthorized)
    ));
}

#[tokio::test]
async fn room_grant_policy_and_membership_are_enforced_on_root_and_handoff_dispatch() {
    let db = TestDb::new("room-grant-dispatch-boundary").await;
    let fx = seed_fixture(&db.pool).await;
    let bot_store = RuntimeBotStore::new(db.pool.clone());
    let run_store = BotRunStore::new(db.pool.clone());

    // Register a bot declaring an optional external destination.
    let ext_bot = BotId::parse("bot_ext_capable").unwrap();
    let mut bot_policy = ProcessingPolicyRecord::local_default();
    bot_policy.selected_external_destinations = vec!["ext_partner".to_owned()];
    bot_store
        .register_bot(RegisterBotCommand {
            bot_id: ext_bot.clone(),
            principal_id: None,
            operator_principal_id: fx.human.clone(),
            display_name: "External Capable".to_owned(),
            role: "Supports optional external destination".to_owned(),
            instructions: "Internal instructions.".to_owned(),
            instructions_summary: "Summary.".to_owned(),
            harness_id: HarnessId::parse("synthetic").unwrap(),
            model_selection: ModelSelection::new("local_anvil", "synthetic-v1").unwrap(),
            declared_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
            required_tools: BTreeSet::new(),
            supported_output_types: BTreeSet::from([BotOutputType::Contribution]),
            processing_policy: bot_policy.clone(),
            occurred_at: "2026-12-26T05:00:00Z".to_owned(),
        })
        .await
        .expect("register ext-capable bot");

    // 1. Non-member human cannot dispatch in room.
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES ('usr_non_member', 'human', 'Non Member', '2026-12-26T00:00:00Z')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let non_member = PrincipalId::parse("usr_non_member").unwrap();
    let non_member_err = run_store
        .create_root_run(CreateRootRunCommand {
            run_id: BotRunId::parse("run_nm_1").unwrap(),
            turn_id: TurnId::parse("turn_nm_1").unwrap(),
            room_id: fx.room.clone(),
            bot_id: ext_bot.clone(),
            bot_version: None,
            initiating_principal_id: non_member,
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::new(1).unwrap(),
            budget: TurnBudget::new(30_000, 4_000, 2, 1).unwrap(),
            cause_kind: EventCauseKind::Submission,
            occurred_at: "2026-12-26T05:01:00Z".to_owned(),
        })
        .await
        .expect_err("non-member dispatch must fail");
    assert!(matches!(non_member_err, BotRunStoreError::Forbidden(_)));

    // 2. Without a room grant, external destination is refused fail-closed even though bot declared it.
    let no_grant_ext = run_store
        .create_root_run(CreateRootRunCommand {
            run_id: BotRunId::parse("run_ext_blocked_1").unwrap(),
            turn_id: TurnId::parse("turn_ext_1").unwrap(),
            room_id: fx.room.clone(),
            bot_id: ext_bot.clone(),
            bot_version: None,
            initiating_principal_id: fx.human.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::external("ext_partner"),
            policy_revision: Revision::new(1).unwrap(),
            budget: TurnBudget::new(30_000, 4_000, 2, 1).unwrap(),
            cause_kind: EventCauseKind::Submission,
            occurred_at: "2026-12-26T05:02:00Z".to_owned(),
        })
        .await
        .expect_err("external destination must fail without room grant");
    assert!(matches!(no_grant_ext, BotRunStoreError::Forbidden(_)));

    // 3. Granting ext_partner at policy_revision=2 permits dispatch at revision 2, but rejects stale revision 1.
    bot_store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: fx.room.clone(),
            bot_id: ext_bot.clone(),
            granted_by_principal_id: fx.human.clone(),
            policy_revision: Revision::new(2).unwrap(),
            expected_policy_revision: None,
            allowed_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
            allowed_tool_ids: BTreeSet::new(),
            room_processing_policy: bot_policy,
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: "2026-12-26T05:03:00Z".to_owned(),
        })
        .await
        .expect("grant external destination at rev 2");

    let stale_pol = run_store
        .create_root_run(CreateRootRunCommand {
            run_id: BotRunId::parse("run_ext_stale_1").unwrap(),
            turn_id: TurnId::parse("turn_ext_2").unwrap(),
            room_id: fx.room.clone(),
            bot_id: ext_bot.clone(),
            bot_version: None,
            initiating_principal_id: fx.human.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::external("ext_partner"),
            policy_revision: Revision::new(1).unwrap(),
            budget: TurnBudget::new(30_000, 4_000, 2, 1).unwrap(),
            cause_kind: EventCauseKind::Submission,
            occurred_at: "2026-12-26T05:04:00Z".to_owned(),
        })
        .await
        .expect_err("stale policy_revision must be rejected");
    assert!(matches!(
        stale_pol,
        BotRunStoreError::Conflict {
            code: RuntimeConflictCode::StalePolicyRevision,
            ..
        }
    ));

    let root = run_store
        .create_root_run(CreateRootRunCommand {
            run_id: BotRunId::parse("run_ext_ok_1").unwrap(),
            turn_id: TurnId::parse("turn_ext_2").unwrap(),
            room_id: fx.room.clone(),
            bot_id: ext_bot.clone(),
            bot_version: None,
            initiating_principal_id: fx.human.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::external("ext_partner"),
            policy_revision: Revision::new(2).unwrap(),
            budget: TurnBudget::new(30_000, 4_000, 2, 2).unwrap(),
            cause_kind: EventCauseKind::Submission,
            occurred_at: "2026-12-26T05:05:00Z".to_owned(),
        })
        .await
        .expect("root dispatch with matching room grant rev 2 succeeds");

    run_store
        .transition_run(TransitionBotRunCommand {
            run_id: root.run.run_id.clone(),
            target_state: BotRunState::Running,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: None,
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: None,
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-12-26T05:05:01Z".to_owned(),
        })
        .await
        .unwrap();

    // 4. Narrowing the room grant at policy_revision=3 removes ext_partner and blocks handoff dispatch.
    bot_store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: fx.room.clone(),
            bot_id: ext_bot.clone(),
            granted_by_principal_id: fx.human.clone(),
            policy_revision: Revision::new(3).unwrap(),
            expected_policy_revision: Some(Revision::new(2).unwrap()),
            allowed_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
            allowed_tool_ids: BTreeSet::new(),
            room_processing_policy: ProcessingPolicyRecord::local_default(),
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: "2026-12-26T05:06:00Z".to_owned(),
        })
        .await
        .expect("narrow room grant to local-only at rev 3");

    let blocked_handoff = run_store
        .spawn_handoff_run(SpawnHandoffRunCommand {
            parent_run_id: root.run.run_id.clone(),
            expected_parent_generation: ExecutionGeneration::initial(),
            expected_parent_revision: None,
            child_run_id: BotRunId::parse("run_ext_child_blocked").unwrap(),
            child_bot_id: ext_bot.clone(),
            child_bot_version: None,
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::external("ext_partner"),
            child_policy_revision: Revision::new(2).unwrap(),
            requested_budget: TurnBudget::new(10_000, 1_000, 1, 0).unwrap(),
            actor_principal_id: Some(fx.human.clone()),
            occurred_at: "2026-12-26T05:06:01Z".to_owned(),
        })
        .await
        .expect_err("narrowed room grant must block stale-policy handoff");
    assert!(matches!(
        blocked_handoff,
        BotRunStoreError::Conflict {
            code: RuntimeConflictCode::StalePolicyRevision,
            ..
        }
    ));

    // Even at matching rev 3, external destination is now forbidden by the narrowed room grant.
    let blocked_root_v3 = run_store
        .create_root_run(CreateRootRunCommand {
            run_id: BotRunId::parse("run_ext_blocked_v3").unwrap(),
            turn_id: TurnId::parse("turn_ext_3").unwrap(),
            room_id: fx.room.clone(),
            bot_id: ext_bot.clone(),
            bot_version: None,
            initiating_principal_id: fx.human.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::external("ext_partner"),
            policy_revision: Revision::new(3).unwrap(),
            budget: TurnBudget::new(30_000, 4_000, 2, 1).unwrap(),
            cause_kind: EventCauseKind::Submission,
            occurred_at: "2026-12-26T05:07:00Z".to_owned(),
        })
        .await
        .expect_err("narrowed local-only room grant must forbid external destination");
    assert!(matches!(blocked_root_v3, BotRunStoreError::Forbidden(_)));

    // 5. F12 regression: Cross-bot handoff where parent bot_a (grant rev 2) delegates to
    //    child bot_b (grant rev 1) succeeds with child_policy_revision=1 and rejects stale rev 2.
    bot_store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: fx.room.clone(),
            bot_id: fx.bot_a.clone(),
            granted_by_principal_id: fx.human.clone(),
            policy_revision: Revision::new(2).unwrap(),
            expected_policy_revision: None,
            allowed_capabilities: BTreeSet::from([
                BotCapability::ReadRoomContext,
                BotCapability::DelegateHandoff,
            ]),
            allowed_tool_ids: BTreeSet::new(),
            room_processing_policy: ProcessingPolicyRecord::local_default(),
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: "2026-12-26T05:08:00Z".to_owned(),
        })
        .await
        .expect("grant bot_a rev 2");
    bot_store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: fx.room.clone(),
            bot_id: fx.bot_b.clone(),
            granted_by_principal_id: fx.human.clone(),
            policy_revision: Revision::new(1).unwrap(),
            expected_policy_revision: None,
            allowed_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
            allowed_tool_ids: BTreeSet::new(),
            room_processing_policy: ProcessingPolicyRecord::local_default(),
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: "2026-12-26T05:08:01Z".to_owned(),
        })
        .await
        .expect("grant bot_b rev 1");

    let cross_parent = run_store
        .create_root_run(CreateRootRunCommand {
            run_id: BotRunId::parse("run_cross_parent").unwrap(),
            turn_id: TurnId::parse("turn_cross_1").unwrap(),
            room_id: fx.room.clone(),
            bot_id: fx.bot_a.clone(),
            bot_version: None,
            initiating_principal_id: fx.human.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::new(2).unwrap(),
            budget: TurnBudget::new(30_000, 4_000, 2, 2).unwrap(),
            cause_kind: EventCauseKind::Submission,
            occurred_at: "2026-12-26T05:08:02Z".to_owned(),
        })
        .await
        .expect("create cross-bot parent at rev 2");
    run_store
        .transition_run(TransitionBotRunCommand {
            run_id: cross_parent.run.run_id.clone(),
            target_state: BotRunState::Running,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: None,
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: None,
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-12-26T05:08:03Z".to_owned(),
        })
        .await
        .unwrap();

    // Wrong child_policy_revision (2 != bot_b's rev 1) fails closed.
    let stale_child_rev = run_store
        .spawn_handoff_run(SpawnHandoffRunCommand {
            parent_run_id: cross_parent.run.run_id.clone(),
            expected_parent_generation: ExecutionGeneration::initial(),
            expected_parent_revision: None,
            child_run_id: BotRunId::parse("run_cross_child_stale").unwrap(),
            child_bot_id: fx.bot_b.clone(),
            child_bot_version: None,
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            child_policy_revision: Revision::new(2).unwrap(),
            requested_budget: TurnBudget::new(10_000, 1_000, 1, 0).unwrap(),
            actor_principal_id: Some(fx.human.clone()),
            occurred_at: "2026-12-26T05:08:04Z".to_owned(),
        })
        .await
        .expect_err("mismatched child_policy_revision must fail");
    assert!(matches!(
        stale_child_rev,
        BotRunStoreError::Conflict {
            code: RuntimeConflictCode::StalePolicyRevision,
            ..
        }
    ));

    // Exact child_policy_revision (1 == bot_b's rev 1) succeeds even though parent is at rev 2.
    let cross_child = run_store
        .spawn_handoff_run(SpawnHandoffRunCommand {
            parent_run_id: cross_parent.run.run_id.clone(),
            expected_parent_generation: ExecutionGeneration::initial(),
            expected_parent_revision: None,
            child_run_id: BotRunId::parse("run_cross_child_ok").unwrap(),
            child_bot_id: fx.bot_b.clone(),
            child_bot_version: None,
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            child_policy_revision: Revision::new(1).unwrap(),
            requested_budget: TurnBudget::new(10_000, 1_000, 1, 0).unwrap(),
            actor_principal_id: Some(fx.human.clone()),
            occurred_at: "2026-12-26T05:08:05Z".to_owned(),
        })
        .await
        .expect("cross-bot handoff with distinct per-bot grant revisions succeeds");
    assert_eq!(cross_child.run.policy_revision, Revision::new(1).unwrap());
}

#[tokio::test]
async fn terminal_outcome_validation_cleanup_and_orphaned_tool_reconciliation_reasons() {
    let db = TestDb::new("terminal-validation-cleanup").await;
    let fx = seed_fixture(&db.pool).await;
    let run_store = BotRunStore::new(db.pool.clone());
    let recovery = RunRecoveryStore::new(db.pool.clone());
    let turn_id = TurnId::parse("turn_term_1").unwrap();

    // Run 1: verify incompatible completion_outcome and non-terminal failure fields are rejected (F4).
    let run_validate = BotRunId::parse("run_term_validate").unwrap();
    run_store
        .create_root_run(CreateRootRunCommand {
            run_id: run_validate.clone(),
            turn_id: turn_id.clone(),
            room_id: fx.room.clone(),
            bot_id: fx.bot_a.clone(),
            bot_version: None,
            initiating_principal_id: fx.human.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::new(1).unwrap(),
            budget: TurnBudget::new(30_000, 4_000, 2, 1).unwrap(),
            cause_kind: EventCauseKind::Submission,
            occurred_at: "2026-12-26T06:00:00Z".to_owned(),
        })
        .await
        .unwrap();

    let non_term_failure = run_store
        .transition_run(TransitionBotRunCommand {
            run_id: run_validate.clone(),
            target_state: BotRunState::Running,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: None,
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: Some("bad_leak".to_owned()),
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: None,
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-12-26T06:00:01Z".to_owned(),
        })
        .await
        .expect_err("non-terminal transition must reject failure_code");
    assert!(matches!(non_term_failure, BotRunStoreError::Validation(_)));

    run_store
        .transition_run(TransitionBotRunCommand {
            run_id: run_validate.clone(),
            target_state: BotRunState::Running,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: None,
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: None,
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-12-26T06:00:02Z".to_owned(),
        })
        .await
        .unwrap();

    let bad_outcome = run_store
        .record_fenced_output(RecordFencedOutputCommand {
            run_id: run_validate.clone(),
            output_generation: ExecutionGeneration::initial(),
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: Some(ResourceId::parse("contrib_bad_1").unwrap()),
            completion_outcome: CompletionOutcome::FailedProvider,
            actor_principal_id: None,
            occurred_at: "2026-12-26T06:00:03Z".to_owned(),
        })
        .await
        .expect_err("completed run must reject failed_provider outcome");
    assert!(matches!(bad_outcome, BotRunStoreError::Validation(_)));

    // F8: Seed a running tool call on run_validate, complete run_validate, then recover_on_restart
    // so the orphaned running tool call becomes `uncertain` on a `completed` run.
    seed_tool_call(
        &db.pool,
        "tc_orphan_completed",
        run_validate.as_str(),
        turn_id.as_str(),
        fx.room.as_str(),
        fx.bot_a.as_str(),
        "running",
        1,
    )
    .await;
    run_store
        .record_fenced_output(RecordFencedOutputCommand {
            run_id: run_validate.clone(),
            output_generation: ExecutionGeneration::initial(),
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: Some(ResourceId::parse("contrib_ok_1").unwrap()),
            completion_outcome: CompletionOutcome::Complete,
            actor_principal_id: Some(fx.human.clone()),
            occurred_at: "2026-12-26T06:00:04Z".to_owned(),
        })
        .await
        .expect("complete run");

    let orphan_report = recovery
        .recover_on_restart(RestartRecoveryCommand {
            recovered_at: "2026-12-26T06:00:05Z".to_owned(),
            room_id: Some(fx.room.clone()),
            actor_principal_id: None,
        })
        .await
        .expect("recover orphaned tool call");
    assert_eq!(
        orphan_report.orphaned_uncertain_tool_call_ids,
        vec!["tc_orphan_completed"]
    );
    let items = recovery
        .list_reconciliation_items(Some(&fx.room))
        .await
        .expect("list reconciliation items");
    let item = items
        .iter()
        .find(|entry| entry.run.run_id == run_validate)
        .expect("completed run with uncertain tool call must be listed");
    assert!(item.requires_reconciliation);
    assert_eq!(item.uncertain_tool_call_ids, vec!["tc_orphan_completed"]);
    let reason = item
        .retry_blocked_reason
        .as_deref()
        .expect("clear reconciliation reason");
    assert!(reason.contains("uncertain tool invocation"));
    assert!(!reason.contains("requires an interrupted run"));

    // F5: Non-Cancelled terminal transition (Failed) cancels pending approvals and active tool calls.
    let run_fail = BotRunId::parse("run_term_fail").unwrap();
    run_store
        .create_root_run(CreateRootRunCommand {
            run_id: run_fail.clone(),
            turn_id: turn_id.clone(),
            room_id: fx.room.clone(),
            bot_id: fx.bot_b.clone(),
            bot_version: None,
            initiating_principal_id: fx.human.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::new(1).unwrap(),
            budget: TurnBudget::new(30_000, 4_000, 2, 1).unwrap(),
            cause_kind: EventCauseKind::Submission,
            occurred_at: "2026-12-26T06:01:00Z".to_owned(),
        })
        .await
        .unwrap();
    run_store
        .transition_run(TransitionBotRunCommand {
            run_id: run_fail.clone(),
            target_state: BotRunState::Running,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: None,
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: None,
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-12-26T06:01:01Z".to_owned(),
        })
        .await
        .unwrap();
    seed_tool_call(
        &db.pool,
        "tc_fail_cleanup",
        run_fail.as_str(),
        turn_id.as_str(),
        fx.room.as_str(),
        fx.bot_b.as_str(),
        "awaiting_approval",
        1,
    )
    .await;
    seed_pending_approval(
        &db.pool,
        "apr_fail_cleanup",
        "bind_fail_cleanup",
        fx.room.as_str(),
        turn_id.as_str(),
        run_fail.as_str(),
        "tc_fail_cleanup",
        fx.bot_b.as_str(),
        fx.human.as_str(),
    )
    .await;

    run_store
        .transition_run(TransitionBotRunCommand {
            run_id: run_fail.clone(),
            target_state: BotRunState::Failed,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: None,
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: Some(CompletionOutcome::FailedProvider),
            failure_code: Some("provider_unavailable".to_owned()),
            failure_detail: Some("Local router returned 503".to_owned()),
            has_uncertain_external_effect: None,
            actor_principal_id: Some(fx.human.clone()),
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-12-26T06:01:02Z".to_owned(),
        })
        .await
        .expect("transition to failed");

    let tc_status: String =
        sqlx::query_scalar("SELECT status FROM tool_calls WHERE tool_call_id = 'tc_fail_cleanup'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    let apr_status: String =
        sqlx::query_scalar("SELECT status FROM approvals WHERE approval_id = 'apr_fail_cleanup'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(tc_status, "cancelled");
    assert_eq!(apr_status, "cancelled");
}
