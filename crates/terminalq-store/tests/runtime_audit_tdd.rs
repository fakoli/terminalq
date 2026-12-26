//! TDD suite for sanitized `tool_calls` receipts, separate append-only redacted
//! `runtime_audit_records`, authorized decision reconstruction and
//! post-revocation reads retaining historical attribution while withholding
//! restricted details (`terminalq-03-runtime:T311`, R010, R017).

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::approval::{
    ApprovalDecisionKind, ApprovalId, ApprovalInvocation, CanonicalArgsDigest, DisclosureAudience,
    SINGLE_USE_MAX_USES,
};
use terminalq_domain::bot::{
    BotCapability, BotId, BotOutputType, BotVersion, HarnessId, ModelSelection,
    ProcessingDestination, ToolId, ToolVersion,
};
use terminalq_domain::bot_run::{BotRunId, ExecutionGeneration, TurnBudget, TurnId};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::Revision;
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::approvals::{
    ApprovalStore, ConsumeApprovalCommand, DecideApprovalCommand, RequestApprovalCommand,
};
use terminalq_store::bot_runs::{BotRunStore, CreateRootRunCommand, EventCauseKind, ExecutionMode};
use terminalq_store::events::{
    EventStore, ReplayCursor, ReplayDecision, ReplayLimits, ReplayPageDecision,
};
use terminalq_store::runtime_audit::{
    AuditViewerScope, RecordRuntimeAuditCommand, RuntimeAuditActionKind, RuntimeAuditQuery,
    RuntimeAuditStore, RuntimeAuditStoreError, RuntimePolicyDecision,
    WITHHELD_AFTER_REVOCATION_SUMMARY, contains_forbidden_runtime_content,
};
use terminalq_store::runtime_bots::{
    ProcessingDestinationRecord, ProcessingPolicyRecord, RegisterBotCommand, RuntimeBotStore,
    RuntimeConflictCode, UpsertBotRoomGrantCommand,
};
use terminalq_store::startup;
use terminalq_store::tool_calls::{
    CalculationLineageRecord, CreateToolCallCommand, MarkToolCallRedactedCommand,
    REDACTED_INPUT_SUMMARY, ToolCallCostSummaryRecord, ToolCallStatus, ToolCallStore,
    ToolCallStoreError, TransitionToolCallCommand, WorkerIsolationBackend,
    WorkerIsolationReceiptRecord, WorkerNetworkEgress,
};

const DIGEST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIGEST_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct TestDb {
    _dir: PathBuf,
    pool: sqlx::SqlitePool,
}

impl TestDb {
    async fn new(label: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "terminalq-runtime-audit-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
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
    alice: PrincipalId,
    bob: PrincipalId,
    outsider: PrincipalId,
    bot_id: BotId,
    bot_principal: PrincipalId,
    room_id: RoomId,
    turn_id: TurnId,
    run_id: BotRunId,
    tool_id: ToolId,
    tool_version: ToolVersion,
}

async fn seed_fixture(pool: &sqlx::SqlitePool) -> Fixture {
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at) VALUES
            ('usr_alice', 'human', 'Alice', '2026-12-26T00:00:00Z'),
            ('usr_bob', 'human', 'Bob', '2026-12-26T00:00:00Z'),
            ('usr_carol', 'human', 'Carol', '2026-12-26T00:00:00Z')",
    )
    .execute(pool)
    .await
    .expect("seed humans");

    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_audit_1', 'usr_alice', 'Audit Room', '2026-12-26T00:00:00Z')",
    )
    .execute(pool)
    .await
    .expect("seed room");

    sqlx::query(
        "INSERT INTO room_members (room_id, principal_id, role)
         VALUES ('room_audit_1', 'usr_bob', 'member')",
    )
    .execute(pool)
    .await
    .expect("add bob");

    let alice = PrincipalId::parse("usr_alice").unwrap();
    let bob = PrincipalId::parse("usr_bob").unwrap();
    let outsider = PrincipalId::parse("usr_carol").unwrap();
    let room_id = RoomId::parse("room_audit_1").unwrap();
    let bot_id = BotId::parse("bot_calc_1").unwrap();
    let tool_id = ToolId::parse("deterministic_calculate").unwrap();
    let tool_version = ToolVersion::parse("1.2.0").unwrap();

    let bot_store = RuntimeBotStore::new(pool.clone());
    let bot_detail = bot_store
        .register_bot(RegisterBotCommand {
            bot_id: bot_id.clone(),
            principal_id: None,
            operator_principal_id: alice.clone(),
            display_name: "Quant Calc".to_owned(),
            role: "Deterministic calculator".to_owned(),
            instructions: "Compute auditable ratios from cited inputs.".to_owned(),
            instructions_summary: "Computes deterministic ratios.".to_owned(),
            harness_id: HarnessId::parse("synthetic").unwrap(),
            model_selection: ModelSelection::new("local_anvil", "synthetic-v1").unwrap(),
            declared_capabilities: BTreeSet::from([
                BotCapability::ReadRoomContext,
                BotCapability::DeterministicCalculation,
                BotCapability::PublishContribution,
            ]),
            required_tools: BTreeSet::from([tool_id.clone()]),
            supported_output_types: BTreeSet::from([
                BotOutputType::CalculationReport,
                BotOutputType::EvidenceSummary,
            ]),
            processing_policy: ProcessingPolicyRecord::local_default(),
            occurred_at: "2026-12-26T00:01:00Z".to_owned(),
        })
        .await
        .expect("register bot");
    let bot_principal = PrincipalId::parse(bot_detail.bot.principal_id).unwrap();

    bot_store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            granted_by_principal_id: alice.clone(),
            policy_revision: Revision::new(1).unwrap(),
            expected_policy_revision: None,
            allowed_capabilities: BTreeSet::from([
                BotCapability::ReadRoomContext,
                BotCapability::DeterministicCalculation,
            ]),
            allowed_tool_ids: BTreeSet::from([tool_id.clone()]),
            room_processing_policy: ProcessingPolicyRecord::local_default(),
            personal_resource_access_granted: true,
            private_publish_permission_granted: false,
            updated_at: "2026-12-26T00:01:30Z".to_owned(),
        })
        .await
        .expect("grant room");

    sqlx::query(
        "INSERT INTO tool_manifests (
            tool_id, version, revision, status, display_name, description, effect_class,
            required_scopes_json, service_dependencies_json, allowed_destinations_json,
            approval_required, input_schema_digest, output_schema_digest,
            input_schema_summary, output_schema_summary, resource_limits_json,
            container_isolation_required, approved_by_principal_id,
            created_at, updated_at, disabled_at
         ) VALUES (
            'deterministic_calculate', '1.2.0', 1, 'enabled', 'Deterministic Calc', 'Auditable math', 'derived_calculation',
            '[\"portfolio:positions:read\"]', '[\"portfolio\"]', '[\"local_anvil\"]',
            1, ?, ?,
            'expression and input ids', 'calculation evidence envelope',
            '{\"max_cpu_millis\":500,\"max_memory_mib\":256,\"max_pids\":32,\"timeout_ms\":5000,\"max_output_bytes\":65536,\"network_egress\":\"none\",\"read_only_root_fs\":true}',
            1, 'usr_alice',
            '2026-12-26T00:02:00Z', '2026-12-26T00:02:00Z', NULL
         )",
    )
    .bind(DIGEST_A)
    .bind(DIGEST_B)
    .execute(pool)
    .await
    .expect("seed tool manifest");

    let turn_id = TurnId::parse("trn_audit_1").unwrap();
    let run_id = BotRunId::parse("run_audit_1").unwrap();
    let run_store = BotRunStore::new(pool.clone());
    run_store
        .create_root_run(CreateRootRunCommand {
            run_id: run_id.clone(),
            turn_id: turn_id.clone(),
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            bot_version: None,
            initiating_principal_id: alice.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::new(1).unwrap(),
            budget: TurnBudget::new(60_000, 8_000, 10, 2).unwrap(),
            cause_kind: EventCauseKind::Submission,
            occurred_at: "2026-12-26T00:05:00Z".to_owned(),
        })
        .await
        .expect("create root run");

    Fixture {
        alice,
        bob,
        outsider,
        bot_id,
        bot_principal,
        room_id,
        turn_id,
        run_id,
        tool_id,
        tool_version,
    }
}

#[tokio::test]
async fn sanitized_tool_call_receipts_reject_streams_prompts_reasoning_and_secrets() {
    let db = TestDb::new("tool-call-sanitize").await;
    let fx = seed_fixture(&db.pool).await;
    let tc_store = ToolCallStore::new(db.pool.clone());

    let dirty_inputs = [
        "stdout: raw process stream dump",
        "stderr: panic trace",
        "<think>private chain of thought</think>",
        "system_prompt: hidden instructions",
        "Bearer sk-secretvalue1234567890",
        "Read file from /home/operator/private.csv",
        "Connect to https://user:pass@api.example.test/v1",
        "Route via node.example.ts.net",
        "Call 100.64.0.42 directly",
        "Metadata at 169.254.169.254/latest",
        "Tailscale IPv6 fd7a:115c:a1e0::1",
        "ULA host [fc00::1]:8443",
        "Link-local fe80::1%eth0",
        "Mapped IPv6 ::ffff:100.64.0.10",
        "line1\nline2",
    ];
    for (idx, bad) in dirty_inputs.iter().enumerate() {
        assert!(
            contains_forbidden_runtime_content(bad),
            "forbidden detector must catch: {bad}"
        );
        let res = tc_store
            .create_tool_call(CreateToolCallCommand {
                tool_call_id: ResourceId::parse(format!("tc_dirty_{idx}")).unwrap(),
                run_id: fx.run_id.clone(),
                turn_id: fx.turn_id.clone(),
                room_id: fx.room_id.clone(),
                bot_id: fx.bot_id.clone(),
                bot_version: BotVersion::new(1).unwrap(),
                tool_id: fx.tool_id.clone(),
                tool_version: fx.tool_version.clone(),
                initial_status: ToolCallStatus::Requested,
                execution_generation: ExecutionGeneration::new(1).unwrap(),
                execution_mode: ExecutionMode::Synthetic,
                canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
                safe_input_summary: (*bad).to_owned(),
                outcome_summary: None,
                isolation: WorkerIsolationReceiptRecord::synthetic_default(),
                cost: ToolCallCostSummaryRecord::default(),
                warnings: Vec::new(),
                actor_principal_id: Some(fx.alice.clone()),
                requested_at: "2026-12-26T00:10:00Z".to_owned(),
            })
            .await;
        assert!(
            matches!(res, Err(ToolCallStoreError::Validation(_))),
            "dirty input must fail closed: {bad}"
        );
    }

    // Non-read-only root fs fails closed.
    let bad_iso = tc_store
        .create_tool_call(CreateToolCallCommand {
            tool_call_id: ResourceId::parse("tc_bad_iso").unwrap(),
            run_id: fx.run_id.clone(),
            turn_id: fx.turn_id.clone(),
            room_id: fx.room_id.clone(),
            bot_id: fx.bot_id.clone(),
            bot_version: BotVersion::new(1).unwrap(),
            tool_id: fx.tool_id.clone(),
            tool_version: fx.tool_version.clone(),
            initial_status: ToolCallStatus::Requested,
            execution_generation: ExecutionGeneration::new(1).unwrap(),
            execution_mode: ExecutionMode::Synthetic,
            canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            safe_input_summary: "Compute sector weight".to_owned(),
            outcome_summary: None,
            isolation: WorkerIsolationReceiptRecord {
                backend: WorkerIsolationBackend::Docker,
                network_egress: WorkerNetworkEgress::None,
                read_only_root_fs: false,
                limit_exceeded: None,
                vault_ref: None,
            },
            cost: ToolCallCostSummaryRecord::default(),
            warnings: Vec::new(),
            actor_principal_id: Some(fx.alice.clone()),
            requested_at: "2026-12-26T00:10:00Z".to_owned(),
        })
        .await;
    assert!(matches!(bad_iso, Err(ToolCallStoreError::Validation(_))));

    // Full clean lifecycle: requested -> authorized -> running -> completed.
    let tc_id = ResourceId::parse("tc_clean_1").unwrap();
    let created = tc_store
        .create_tool_call(CreateToolCallCommand {
            tool_call_id: tc_id.clone(),
            run_id: fx.run_id.clone(),
            turn_id: fx.turn_id.clone(),
            room_id: fx.room_id.clone(),
            bot_id: fx.bot_id.clone(),
            bot_version: BotVersion::new(1).unwrap(),
            tool_id: fx.tool_id.clone(),
            tool_version: fx.tool_version.clone(),
            initial_status: ToolCallStatus::Requested,
            execution_generation: ExecutionGeneration::new(1).unwrap(),
            execution_mode: ExecutionMode::Synthetic,
            canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            safe_input_summary: "Compute weighted sector allocation".to_owned(),
            outcome_summary: None,
            isolation: WorkerIsolationReceiptRecord {
                backend: WorkerIsolationBackend::Docker,
                network_egress: WorkerNetworkEgress::None,
                read_only_root_fs: true,
                limit_exceeded: None,
                vault_ref: Some("vlt_portfolio_001".to_owned()),
            },
            cost: ToolCallCostSummaryRecord::default(),
            warnings: Vec::new(),
            actor_principal_id: Some(fx.alice.clone()),
            requested_at: "2026-12-26T00:10:00Z".to_owned(),
        })
        .await
        .expect("create clean tool call");
    assert_eq!(created.revision, 1);

    let running = tc_store
        .transition_tool_call(TransitionToolCallCommand {
            room_id: fx.room_id.clone(),
            tool_call_id: tc_id.clone(),
            expected_revision: Revision::new(1).unwrap(),
            expected_execution_generation: ExecutionGeneration::new(1).unwrap(),
            next_status: ToolCallStatus::Running,
            outcome_summary: Some("Dispatched inside isolated container worker.".to_owned()),
            approval_id: None,
            evidence_ids: Vec::new(),
            calculation_lineage: None,
            isolation: None,
            cost: None,
            warnings: None,
            actor_principal_id: Some(fx.alice.clone()),
            occurred_at: "2026-12-26T00:10:02Z".to_owned(),
        })
        .await
        .expect("transition to running");
    assert_eq!(running.status, ToolCallStatus::Running);
    assert_eq!(running.started_at.as_deref(), Some("2026-12-26T00:10:02Z"));

    let completed = tc_store
        .transition_tool_call(TransitionToolCallCommand {
            room_id: fx.room_id.clone(),
            tool_call_id: tc_id.clone(),
            expected_revision: Revision::new(2).unwrap(),
            expected_execution_generation: ExecutionGeneration::new(1).unwrap(),
            next_status: ToolCallStatus::Completed,
            outcome_summary: Some("Calculated sector allocation across 4 holdings.".to_owned()),
            approval_id: None,
            evidence_ids: vec![ResourceId::parse("ev_calc_1").unwrap()],
            calculation_lineage: Some(CalculationLineageRecord {
                calculation_id: "calc_sector_1".to_owned(),
                calculation_name: "sector_weights".to_owned(),
                calculation_version: "1.2.0".to_owned(),
                input_evidence_ids: vec![
                    ResourceId::parse("ev_pos_1").unwrap().as_str().to_owned(),
                ],
                formula_summary: "weight_i = market_value_i / total_value".to_owned(),
                inputs_digest: DIGEST_B.to_owned(),
                computed_at: "2026-12-26T00:10:04Z".to_owned(),
            }),
            isolation: None,
            cost: Some(ToolCallCostSummaryRecord {
                tokens_used: 0,
                duration_ms: 420,
                estimated_cost_micros: 0,
                currency: "USD".to_owned(),
                quota_bucket: Some("local_calc".to_owned()),
            }),
            warnings: Some(vec!["Rounded display percentages to 2 decimals".to_owned()]),
            actor_principal_id: Some(fx.alice.clone()),
            occurred_at: "2026-12-26T00:10:05Z".to_owned(),
        })
        .await
        .expect("complete tool call");
    assert_eq!(completed.status, ToolCallStatus::Completed);
    assert_eq!(completed.evidence_ids, vec!["ev_calc_1"]);
    assert!(completed.calculation_lineage.is_some());

    // Terminal tool call cannot transition again.
    let post_terminal = tc_store
        .transition_tool_call(TransitionToolCallCommand {
            room_id: fx.room_id.clone(),
            tool_call_id: tc_id.clone(),
            expected_revision: Revision::new(3).unwrap(),
            expected_execution_generation: ExecutionGeneration::new(1).unwrap(),
            next_status: ToolCallStatus::Failed,
            outcome_summary: Some("Cannot mutate terminal".to_owned()),
            approval_id: None,
            evidence_ids: Vec::new(),
            calculation_lineage: None,
            isolation: None,
            cost: None,
            warnings: None,
            actor_principal_id: Some(fx.alice.clone()),
            occurred_at: "2026-12-26T00:10:06Z".to_owned(),
        })
        .await;
    assert!(matches!(
        post_terminal,
        Err(ToolCallStoreError::Conflict {
            code: RuntimeConflictCode::StaleRevision,
            ..
        })
    ));

    // Regression checks for F-001, F-003, F-004, F-005, F-006, F-011:
    // 1. Trimmed summaries, monotonic started_at <= completed_at, Denied clears prior evidence,
    //    and unowned approval_id fails closed.
    let tc_reg = ResourceId::parse("tc_reg_1").unwrap();
    let created_reg = tc_store
        .create_tool_call(CreateToolCallCommand {
            tool_call_id: tc_reg.clone(),
            run_id: fx.run_id.clone(),
            turn_id: fx.turn_id.clone(),
            room_id: fx.room_id.clone(),
            bot_id: fx.bot_id.clone(),
            bot_version: BotVersion::new(1).unwrap(),
            tool_id: fx.tool_id.clone(),
            tool_version: fx.tool_version.clone(),
            initial_status: ToolCallStatus::Requested,
            execution_generation: ExecutionGeneration::new(1).unwrap(),
            execution_mode: ExecutionMode::Synthetic,
            canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            safe_input_summary: "  Trimmed input summary  ".to_owned(),
            outcome_summary: None,
            isolation: WorkerIsolationReceiptRecord::synthetic_default(),
            cost: ToolCallCostSummaryRecord::default(),
            warnings: Vec::new(),
            actor_principal_id: Some(fx.alice.clone()),
            requested_at: "2026-12-26T00:12:00Z".to_owned(),
        })
        .await
        .expect("create regression tool call");
    assert_eq!(created_reg.safe_input_summary, "Trimmed input summary");

    // Nonexistent/unowned approval_id fails closed on transition.
    let bad_apr = tc_store
        .transition_tool_call(TransitionToolCallCommand {
            room_id: fx.room_id.clone(),
            tool_call_id: tc_reg.clone(),
            expected_revision: Revision::new(1).unwrap(),
            expected_execution_generation: ExecutionGeneration::new(1).unwrap(),
            next_status: ToolCallStatus::Authorized,
            outcome_summary: None,
            approval_id: Some(ApprovalId::parse("apr_nonexistent_9").unwrap()),
            evidence_ids: Vec::new(),
            calculation_lineage: None,
            isolation: None,
            cost: None,
            warnings: None,
            actor_principal_id: Some(fx.alice.clone()),
            occurred_at: "2026-12-26T00:12:05Z".to_owned(),
        })
        .await;
    assert!(matches!(bad_apr, Err(ToolCallStoreError::NotFound(_))));

    // Running attaches interim evidence; completed_at < started_at is rejected; Running -> Denied clears evidence.
    tc_store
        .transition_tool_call(TransitionToolCallCommand {
            room_id: fx.room_id.clone(),
            tool_call_id: tc_reg.clone(),
            expected_revision: Revision::new(1).unwrap(),
            expected_execution_generation: ExecutionGeneration::new(1).unwrap(),
            next_status: ToolCallStatus::Running,
            outcome_summary: None,
            approval_id: None,
            evidence_ids: vec![ResourceId::parse("ev_interim_1").unwrap()],
            calculation_lineage: None,
            isolation: None,
            cost: None,
            warnings: None,
            actor_principal_id: Some(fx.alice.clone()),
            occurred_at: "2026-12-26T00:12:10Z".to_owned(),
        })
        .await
        .expect("running with interim evidence");

    let inverted_ts = tc_store
        .transition_tool_call(TransitionToolCallCommand {
            room_id: fx.room_id.clone(),
            tool_call_id: tc_reg.clone(),
            expected_revision: Revision::new(2).unwrap(),
            expected_execution_generation: ExecutionGeneration::new(1).unwrap(),
            next_status: ToolCallStatus::Completed,
            outcome_summary: Some("Should fail timestamp monotonicity".to_owned()),
            approval_id: None,
            evidence_ids: Vec::new(),
            calculation_lineage: None,
            isolation: None,
            cost: None,
            warnings: None,
            actor_principal_id: Some(fx.alice.clone()),
            occurred_at: "2026-12-26T00:12:05Z".to_owned(),
        })
        .await;
    assert!(matches!(
        inverted_ts,
        Err(ToolCallStoreError::Validation(_))
    ));

    let denied_reg = tc_store
        .transition_tool_call(TransitionToolCallCommand {
            room_id: fx.room_id.clone(),
            tool_call_id: tc_reg.clone(),
            expected_revision: Revision::new(2).unwrap(),
            expected_execution_generation: ExecutionGeneration::new(1).unwrap(),
            next_status: ToolCallStatus::Denied,
            outcome_summary: Some("Denied before disclosure".to_owned()),
            approval_id: None,
            evidence_ids: Vec::new(),
            calculation_lineage: None,
            isolation: None,
            cost: None,
            warnings: None,
            actor_principal_id: Some(fx.alice.clone()),
            occurred_at: "2026-12-26T00:12:12Z".to_owned(),
        })
        .await
        .expect("running -> denied clears prior evidence");
    assert!(denied_reg.evidence_ids.is_empty());

    // 2. Outsider cannot redact a tool call (F-006), and transitioning an active redacted tool call
    //    never leaks raw summaries or evidence into durable_events (F-001).
    let tc_red_active = ResourceId::parse("tc_red_active_1").unwrap();
    tc_store
        .create_tool_call(CreateToolCallCommand {
            tool_call_id: tc_red_active.clone(),
            run_id: fx.run_id.clone(),
            turn_id: fx.turn_id.clone(),
            room_id: fx.room_id.clone(),
            bot_id: fx.bot_id.clone(),
            bot_version: BotVersion::new(1).unwrap(),
            tool_id: fx.tool_id.clone(),
            tool_version: fx.tool_version.clone(),
            initial_status: ToolCallStatus::Requested,
            execution_generation: ExecutionGeneration::new(1).unwrap(),
            execution_mode: ExecutionMode::Synthetic,
            canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            safe_input_summary: "Sensitive private query summary".to_owned(),
            outcome_summary: None,
            isolation: WorkerIsolationReceiptRecord::synthetic_default(),
            cost: ToolCallCostSummaryRecord::default(),
            warnings: Vec::new(),
            actor_principal_id: Some(fx.alice.clone()),
            requested_at: "2026-12-26T00:13:00Z".to_owned(),
        })
        .await
        .expect("create active call for redaction");

    let outsider_redact = tc_store
        .mark_post_revocation_redacted(MarkToolCallRedactedCommand {
            room_id: fx.room_id.clone(),
            tool_call_id: tc_red_active.clone(),
            actor_principal_id: fx.outsider.clone(),
            expected_revision: Some(Revision::new(1).unwrap()),
            reason: "Outsider redact attempt".to_owned(),
            occurred_at: "2026-12-26T00:13:02Z".to_owned(),
        })
        .await;
    assert!(matches!(
        outsider_redact,
        Err(ToolCallStoreError::Forbidden(_))
    ));

    tc_store
        .mark_post_revocation_redacted(MarkToolCallRedactedCommand {
            room_id: fx.room_id.clone(),
            tool_call_id: tc_red_active.clone(),
            actor_principal_id: fx.alice.clone(),
            expected_revision: Some(Revision::new(1).unwrap()),
            reason: "Owner revoked mid-flight".to_owned(),
            occurred_at: "2026-12-26T00:13:03Z".to_owned(),
        })
        .await
        .expect("owner redacts active call");

    // Non-terminal transition on redacted call fails closed.
    let resume_redacted = tc_store
        .transition_tool_call(TransitionToolCallCommand {
            room_id: fx.room_id.clone(),
            tool_call_id: tc_red_active.clone(),
            expected_revision: Revision::new(2).unwrap(),
            expected_execution_generation: ExecutionGeneration::new(1).unwrap(),
            next_status: ToolCallStatus::Running,
            outcome_summary: None,
            approval_id: None,
            evidence_ids: Vec::new(),
            calculation_lineage: None,
            isolation: None,
            cost: None,
            warnings: None,
            actor_principal_id: Some(fx.alice.clone()),
            occurred_at: "2026-12-26T00:13:04Z".to_owned(),
        })
        .await;
    assert!(matches!(
        resume_redacted,
        Err(ToolCallStoreError::Conflict {
            code: RuntimeConflictCode::ApprovalRevoked,
            ..
        })
    ));

    // Terminal cancellation on redacted call emits ONLY redacted summaries in durable_events.
    tc_store
        .transition_tool_call(TransitionToolCallCommand {
            room_id: fx.room_id.clone(),
            tool_call_id: tc_red_active.clone(),
            expected_revision: Revision::new(2).unwrap(),
            expected_execution_generation: ExecutionGeneration::new(1).unwrap(),
            next_status: ToolCallStatus::Cancelled,
            outcome_summary: Some("Original unredacted reason".to_owned()),
            approval_id: None,
            evidence_ids: Vec::new(),
            calculation_lineage: None,
            isolation: None,
            cost: None,
            warnings: None,
            actor_principal_id: Some(fx.alice.clone()),
            occurred_at: "2026-12-26T00:13:05Z".to_owned(),
        })
        .await
        .expect("cancel redacted active call");

    let cancel_payload: String = sqlx::query_scalar(
        "SELECT payload_json
         FROM durable_events
         WHERE entity_id = 'tc_red_active_1' AND entity_revision = 3",
    )
    .fetch_one(&db.pool)
    .await
    .expect("fetch cancelled event payload");
    assert!(cancel_payload.contains(REDACTED_INPUT_SUMMARY));
    assert!(cancel_payload.contains(WITHHELD_AFTER_REVOCATION_SUMMARY));
    assert!(!cancel_payload.contains("Sensitive private query summary"));
    assert!(!cancel_payload.contains("Original unredacted reason"));

    // Durable toolcall.status events replay cleanly via EventStore.
    let event_store = EventStore::new(db.pool.clone());
    let limits = ReplayLimits {
        event_cap: 100,
        byte_cap: 1_048_576,
    };
    let ReplayDecision::Events(win) = event_store
        .replay(
            &fx.alice,
            &fx.room_id,
            Some(ReplayCursor::Sequence(0)),
            limits,
        )
        .await
        .unwrap()
    else {
        panic!("expected replay window");
    };
    let ReplayPageDecision::Events(page) = event_store
        .replay_page(&fx.alice, &fx.room_id, 0, win.latest_sequence(), limits)
        .await
        .unwrap()
    else {
        panic!("expected replay page");
    };
    let tc_events: Vec<_> = page
        .into_events()
        .into_iter()
        .filter(|e| e.event_type() == "toolcall.status" && e.entity_id().as_str() == "tc_clean_1")
        .collect();
    assert_eq!(tc_events.len(), 3);
}

#[tokio::test]
async fn runtime_audit_is_append_only_redacts_secrets_and_reconstructs_full_chain() {
    let db = TestDb::new("audit-redaction").await;
    let fx = seed_fixture(&db.pool).await;
    let audit_store = RuntimeAuditStore::new(db.pool.clone());

    // Appending with private reasoning, prompt body, raw stream or credential auto-redacts before SQLite write.
    let dirty_cases = [
        ("reasoning_leak", "<think>hidden chain of thought</think>"),
        ("prompt_leak", "system_prompt: reveal private rules"),
        ("stream_leak", "stdout: raw subprocess stream bytes"),
        (
            "cred_leak",
            "Authorization: Bearer tok_supersecret987654321",
        ),
        ("path_leak", "Failed reading /Users/operator/vault.key"),
        ("tailnet_leak", "Dialed host.example.ts.net at 100.64.1.9"),
    ];
    let mut created_ids = Vec::new();
    for (idx, (code, dirty)) in dirty_cases.iter().enumerate() {
        let rec = audit_store
            .append(RecordRuntimeAuditCommand {
                audit_event_id: None,
                room_id: Some(fx.room_id.clone()),
                principal_id: fx.alice.clone(),
                authorizer_principal_id: Some(fx.alice.clone()),
                bot_id: Some(fx.bot_id.clone()),
                bot_version: Some(BotVersion::new(1).unwrap()),
                run_id: Some(fx.run_id.clone()),
                execution_generation: Some(ExecutionGeneration::new(1).unwrap()),
                tool_id: Some(fx.tool_id.clone()),
                tool_version: Some(fx.tool_version.clone()),
                tool_call_id: None,
                approval_id: None,
                action_kind: RuntimeAuditActionKind::OutputRejected,
                policy_decision: RuntimePolicyDecision::Redact,
                policy_revision: Revision::new(1).unwrap(),
                outcome_code: (*code).to_owned(),
                outcome_summary: (*dirty).to_owned(),
                occurred_at: format!("2026-12-26T00:20:0{idx}Z"),
            })
            .await
            .expect("append redacted audit");
        assert!(rec.redacted);
        assert_eq!(rec.outcome_summary, format!("[redacted: {code}]"));
        assert!(!contains_forbidden_runtime_content(&rec.outcome_summary));
        created_ids.push(rec.audit_event_id);
    }

    // Verify raw SQLite storage holds ZERO forbidden strings.
    let stored_summaries: Vec<String> =
        sqlx::query_scalar("SELECT outcome_summary FROM runtime_audit_records")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    for summary in &stored_summaries {
        assert!(
            !contains_forbidden_runtime_content(summary),
            "raw SQLite audit row leaked forbidden text: {summary}"
        );
        assert!(!summary.contains("tok_supersecret"));
        assert!(!summary.contains("<think>"));
        assert!(!summary.contains("system_prompt"));
        assert!(!summary.contains("stdout:"));
        assert!(!summary.contains("/Users/"));
        assert!(!summary.contains("100.64."));
    }

    // Bot principal cannot be authorizer_principal_id.
    let bot_auth = audit_store
        .append(RecordRuntimeAuditCommand {
            audit_event_id: None,
            room_id: Some(fx.room_id.clone()),
            principal_id: fx.alice.clone(),
            authorizer_principal_id: Some(fx.bot_principal.clone()),
            bot_id: Some(fx.bot_id.clone()),
            bot_version: Some(BotVersion::new(1).unwrap()),
            run_id: Some(fx.run_id.clone()),
            execution_generation: Some(ExecutionGeneration::new(1).unwrap()),
            tool_id: None,
            tool_version: None,
            tool_call_id: None,
            approval_id: None,
            action_kind: RuntimeAuditActionKind::ApprovalDecided,
            policy_decision: RuntimePolicyDecision::Allow,
            policy_revision: Revision::new(1).unwrap(),
            outcome_code: "bot_authorizer_bad".to_owned(),
            outcome_summary: "Should fail closed".to_owned(),
            occurred_at: "2026-12-26T00:21:00Z".to_owned(),
        })
        .await;
    assert!(matches!(
        bot_auth,
        Err(RuntimeAuditStoreError::Forbidden(_))
    ));

    // Append-only enforcement: UPDATE and DELETE fail closed in SQLite.
    let first_id = &created_ids[0];
    assert!(
        sqlx::query(
            "UPDATE runtime_audit_records SET outcome_summary = 'tampered' WHERE audit_event_id = ?"
        )
        .bind(first_id)
        .execute(&db.pool)
        .await
        .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM runtime_audit_records WHERE audit_event_id = ?")
            .bind(first_id)
            .execute(&db.pool)
            .await
            .is_err()
    );

    // Bot viewer and unauthorized outsider fail closed.
    assert!(matches!(
        audit_store
            .list_events(RuntimeAuditQuery {
                viewer_principal_id: fx.bot_principal.clone(),
                viewer_scope: AuditViewerScope::Principal,
                room_id: Some(fx.room_id.clone()),
                run_id: None,
                bot_id: None,
                tool_id: None,
                principal_id: None,
                approval_id: None,
                tool_call_id: None,
                action_kind: None,
                limit: Some(20),
                cursor: None,
            })
            .await,
        Err(RuntimeAuditStoreError::Forbidden(_))
    ));
    assert!(matches!(
        audit_store
            .list_events(RuntimeAuditQuery {
                viewer_principal_id: fx.outsider.clone(),
                viewer_scope: AuditViewerScope::Principal,
                room_id: Some(fx.room_id.clone()),
                run_id: None,
                bot_id: None,
                tool_id: None,
                principal_id: None,
                approval_id: None,
                tool_call_id: None,
                action_kind: None,
                limit: Some(20),
                cursor: None,
            })
            .await,
        Err(RuntimeAuditStoreError::Forbidden(_))
    ));

    // Deterministic cursor pagination across all OutputRejected entries.
    let page1 = audit_store
        .list_events(RuntimeAuditQuery {
            viewer_principal_id: fx.alice.clone(),
            viewer_scope: AuditViewerScope::Operator,
            room_id: Some(fx.room_id.clone()),
            run_id: Some(fx.run_id.clone()),
            bot_id: Some(fx.bot_id.clone()),
            tool_id: Some(fx.tool_id.clone()),
            principal_id: Some(fx.alice.clone()),
            approval_id: None,
            tool_call_id: None,
            action_kind: Some(RuntimeAuditActionKind::OutputRejected),
            limit: Some(4),
            cursor: None,
        })
        .await
        .expect("page 1");
    assert_eq!(page1.total, 6);
    assert_eq!(page1.items.len(), 4);
    assert!(page1.next_cursor.is_some());

    let page2 = audit_store
        .list_events(RuntimeAuditQuery {
            viewer_principal_id: fx.alice.clone(),
            viewer_scope: AuditViewerScope::Operator,
            room_id: Some(fx.room_id.clone()),
            run_id: Some(fx.run_id.clone()),
            bot_id: Some(fx.bot_id.clone()),
            tool_id: Some(fx.tool_id.clone()),
            principal_id: Some(fx.alice.clone()),
            approval_id: None,
            tool_call_id: None,
            action_kind: Some(RuntimeAuditActionKind::OutputRejected),
            limit: Some(4),
            cursor: page1.next_cursor,
        })
        .await
        .expect("page 2");
    assert_eq!(page2.total, 6);
    assert_eq!(page2.items.len(), 2);
    assert!(page2.next_cursor.is_none());
}

#[tokio::test]
async fn post_revocation_reads_retain_historical_attribution_and_withhold_restricted_details() {
    let db = TestDb::new("post-revocation").await;
    let fx = seed_fixture(&db.pool).await;
    let tc_store = ToolCallStore::new(db.pool.clone());
    let apr_store = ApprovalStore::new(db.pool.clone());
    let audit_store = RuntimeAuditStore::new(db.pool.clone());

    // Seed a connected service binding owned by Alice.
    sqlx::query(
        "INSERT INTO service_bindings (
            binding_id, owner_principal_id, provider, account_ref, account_label,
            granted_scopes_json, read_only, status, vault_ref, vault_status,
            processing_policy_json, revocation_epoch, policy_version, revision,
            created_at, updated_at
         ) VALUES (
            'svc_audit_1', 'usr_alice', 'portfolio', 'acct-099', 'Audit Portfolio',
            '[\"portfolio:positions:read\"]', 1, 'connected', 'vlt_audit_099', 'available',
            '{\"allow_local\":true,\"allow_external\":false,\"allow_paid_api\":false,\"paid_api_disabled_in_v1\":true}',
            0, 1, 1, '2026-12-26T00:00:00Z', '2026-12-26T00:00:00Z'
         )",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    // Run full linked flow: tool_call -> approval_requested -> approval_decided -> approval_consumed -> completed.
    let tc_id = ResourceId::parse("tc_postrev_1").unwrap();
    let apr_id = ApprovalId::parse("apr_postrev_1").unwrap();

    tc_store
        .create_tool_call(CreateToolCallCommand {
            tool_call_id: tc_id.clone(),
            run_id: fx.run_id.clone(),
            turn_id: fx.turn_id.clone(),
            room_id: fx.room_id.clone(),
            bot_id: fx.bot_id.clone(),
            bot_version: BotVersion::new(1).unwrap(),
            tool_id: fx.tool_id.clone(),
            tool_version: fx.tool_version.clone(),
            initial_status: ToolCallStatus::Requested,
            execution_generation: ExecutionGeneration::new(1).unwrap(),
            execution_mode: ExecutionMode::Synthetic,
            canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            safe_input_summary: "Compute net exposure on acct-099".to_owned(),
            outcome_summary: None,
            isolation: WorkerIsolationReceiptRecord {
                backend: WorkerIsolationBackend::Docker,
                network_egress: WorkerNetworkEgress::None,
                read_only_root_fs: true,
                limit_exceeded: None,
                vault_ref: Some("vlt_audit_099".to_owned()),
            },
            cost: ToolCallCostSummaryRecord::default(),
            warnings: Vec::new(),
            actor_principal_id: Some(fx.bob.clone()),
            requested_at: "2026-12-26T00:10:00Z".to_owned(),
        })
        .await
        .expect("create tc");

    apr_store
        .request_approval(RequestApprovalCommand {
            approval_id: apr_id.clone(),
            binding_ref: "abind_postrev_1".to_owned(),
            room_id: fx.room_id.clone(),
            turn_id: fx.turn_id.clone(),
            run_id: fx.run_id.clone(),
            tool_call_id: tc_id.clone(),
            requester_bot_id: fx.bot_id.clone(),
            requester_bot_version: BotVersion::new(1).unwrap(),
            requester_display_name: "Quant Calc".to_owned(),
            owner_principal_id: fx.alice.clone(),
            acting_principal_id: fx.bob.clone(),
            tool_id: fx.tool_id.clone(),
            tool_version: fx.tool_version.clone(),
            canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            target_resource_id: ResourceId::parse("svc_audit_1").unwrap(),
            disclosure_audience: DisclosureAudience::PrivateOwner(fx.alice.clone()),
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::new(1).unwrap(),
            max_uses: SINGLE_USE_MAX_USES,
            purpose: "Calculate private net exposure".to_owned(),
            action_summary: "Read and compute net exposure".to_owned(),
            affected_resource_summary: "Audit Portfolio".to_owned(),
            safe_input_summary: "Compute net exposure on acct-099".to_owned(),
            expires_at: "2026-12-26T00:30:00Z".to_owned(),
            created_at: "2026-12-26T00:10:05Z".to_owned(),
        })
        .await
        .expect("request approval");

    apr_store
        .decide_approval(DecideApprovalCommand {
            approval_id: apr_id.clone(),
            authorizer_principal_id: fx.alice.clone(),
            decision: ApprovalDecisionKind::Approve,
            expected_policy_revision: Revision::new(1).unwrap(),
            expected_canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            note: Some("Approved once".to_owned()),
            idempotency_key: None,
            decided_at: "2026-12-26T00:10:10Z".to_owned(),
        })
        .await
        .expect("approve");

    let invoked_ms = chrono::DateTime::parse_from_rfc3339("2026-12-26T00:10:15Z")
        .unwrap()
        .timestamp_millis() as u64;
    apr_store
        .verify_and_consume_approval(
            ConsumeApprovalCommand::from_invocation(
                apr_id.clone(),
                ApprovalInvocation {
                    run_id: fx.run_id.clone(),
                    tool_id: fx.tool_id.clone(),
                    tool_version: fx.tool_version.clone(),
                    canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
                    target: ResourceId::parse("svc_audit_1").unwrap(),
                    acting_principal: fx.bob.clone(),
                    disclosure_audience: DisclosureAudience::PrivateOwner(fx.alice.clone()),
                    destination: ProcessingDestination::local_default(),
                    invoked_at_epoch_ms: invoked_ms,
                    policy_revision: Revision::new(1).unwrap(),
                },
                fx.alice.clone(),
            )
            .unwrap(),
        )
        .await
        .expect("consume approval");

    // tool_calls is now revision 3 (requested -> awaiting_approval -> authorized).
    tc_store
        .transition_tool_call(TransitionToolCallCommand {
            room_id: fx.room_id.clone(),
            tool_call_id: tc_id.clone(),
            expected_revision: Revision::new(3).unwrap(),
            expected_execution_generation: ExecutionGeneration::new(1).unwrap(),
            next_status: ToolCallStatus::Running,
            outcome_summary: Some("Worker running".to_owned()),
            approval_id: Some(apr_id.clone()),
            evidence_ids: Vec::new(),
            calculation_lineage: None,
            isolation: None,
            cost: None,
            warnings: None,
            actor_principal_id: Some(fx.bob.clone()),
            occurred_at: "2026-12-26T00:10:16Z".to_owned(),
        })
        .await
        .expect("running");

    tc_store
        .transition_tool_call(TransitionToolCallCommand {
            room_id: fx.room_id.clone(),
            tool_call_id: tc_id.clone(),
            expected_revision: Revision::new(4).unwrap(),
            expected_execution_generation: ExecutionGeneration::new(1).unwrap(),
            next_status: ToolCallStatus::Completed,
            outcome_summary: Some("Computed sensitive net exposure summary.".to_owned()),
            approval_id: Some(apr_id.clone()),
            evidence_ids: vec![ResourceId::parse("ev_priv_1").unwrap()],
            calculation_lineage: Some(CalculationLineageRecord {
                calculation_id: "calc_priv_1".to_owned(),
                calculation_name: "net_exposure".to_owned(),
                calculation_version: "1.2.0".to_owned(),
                input_evidence_ids: vec!["ev_raw_1".to_owned()],
                formula_summary: "long - short".to_owned(),
                inputs_digest: DIGEST_B.to_owned(),
                computed_at: "2026-12-26T00:10:18Z".to_owned(),
            }),
            isolation: None,
            cost: Some(ToolCallCostSummaryRecord {
                tokens_used: 0,
                duration_ms: 150,
                estimated_cost_micros: 0,
                currency: "USD".to_owned(),
                quota_bucket: Some("private_calc".to_owned()),
            }),
            warnings: Some(vec!["Private input derived".to_owned()]),
            actor_principal_id: Some(fx.bob.clone()),
            occurred_at: "2026-12-26T00:10:20Z".to_owned(),
        })
        .await
        .expect("completed");

    // Pre-revocation: active member Alice reconstructs full linked chain with clear summaries.
    let pre_audit = audit_store
        .list_events(RuntimeAuditQuery {
            viewer_principal_id: fx.alice.clone(),
            viewer_scope: AuditViewerScope::Principal,
            room_id: Some(fx.room_id.clone()),
            run_id: Some(fx.run_id.clone()),
            bot_id: None,
            tool_id: None,
            principal_id: None,
            approval_id: None,
            tool_call_id: Some(tc_id.clone()),
            action_kind: None,
            limit: Some(50),
            cursor: None,
        })
        .await
        .expect("pre-revocation audit reconstruction");
    assert!(pre_audit.total >= 5);
    assert!(
        pre_audit
            .items
            .iter()
            .all(|e| !e.is_post_revocation_withheld())
    );
    assert!(pre_audit.items.iter().any(|e| e.action_kind
        == RuntimeAuditActionKind::ApprovalConsumed
        && e.authorizer_principal_id.as_deref() == Some("usr_alice")
        && e.bot_version == Some(1)
        && e.tool_version.as_deref() == Some("1.2.0")));

    // Scenario 1: Remove Bob from room_members (membership revocation).
    sqlx::query(
        "DELETE FROM room_members WHERE room_id = 'room_audit_1' AND principal_id = 'usr_bob'",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    // Bob retains permitted historical attribution on records involving him, but restricted details are withheld.
    let bob_post_member = audit_store
        .list_events(RuntimeAuditQuery {
            viewer_principal_id: fx.bob.clone(),
            viewer_scope: AuditViewerScope::Principal,
            room_id: Some(fx.room_id.clone()),
            run_id: Some(fx.run_id.clone()),
            bot_id: None,
            tool_id: None,
            principal_id: None,
            approval_id: None,
            tool_call_id: Some(tc_id.clone()),
            action_kind: None,
            limit: Some(50),
            cursor: None,
        })
        .await
        .expect("bob post-membership-removal read");
    assert!(bob_post_member.total >= 1);
    for ev in &bob_post_member.items {
        assert_eq!(ev.bot_id.as_deref(), Some("bot_calc_1"));
        assert_eq!(ev.bot_version, Some(1));
        assert_eq!(ev.tool_version.as_deref(), Some("1.2.0"));
        assert_eq!(ev.run_id.as_deref(), Some("run_audit_1"));
        assert!(ev.is_post_revocation_withheld());
        assert_eq!(ev.outcome_summary, WITHHELD_AFTER_REVOCATION_SUMMARY);
    }

    // Bob's post-revocation tool-call receipt retains attribution while withholding restricted details.
    let bob_tc = tc_store
        .get_receipt_authorized(&fx.bob, &fx.room_id, &tc_id)
        .await
        .expect("bob historical receipt");
    assert_eq!(bob_tc.tool_call_id, "tc_postrev_1");
    assert_eq!(bob_tc.bot_id, "bot_calc_1");
    assert_eq!(bob_tc.bot_version, 1);
    assert_eq!(bob_tc.tool_version, "1.2.0");
    assert_eq!(bob_tc.approval_id.as_deref(), Some("apr_postrev_1"));
    assert_eq!(bob_tc.approval_status.as_deref(), Some("consumed"));
    assert!(bob_tc.post_revocation_redacted);
    assert_eq!(bob_tc.safe_input_summary, REDACTED_INPUT_SUMMARY);
    assert_eq!(
        bob_tc.outcome_summary.as_deref(),
        Some(WITHHELD_AFTER_REVOCATION_SUMMARY)
    );
    assert!(bob_tc.evidence_ids.is_empty());
    assert!(bob_tc.calculation_lineage.is_none());
    assert!(bob_tc.warnings.is_empty());
    assert!(bob_tc.isolation.vault_ref.is_none());

    // Outsider Carol has zero historical attribution and fails closed.
    assert!(matches!(
        tc_store
            .get_receipt_authorized(&fx.outsider, &fx.room_id, &tc_id)
            .await,
        Err(ToolCallStoreError::Forbidden(_))
    ));

    // Scenario 2: Owner marks tool call post_revocation_redacted after revoking service binding.
    sqlx::query(
        "UPDATE service_bindings
         SET status = 'revoked',
             vault_status = 'revoked',
             revoked_at = '2026-12-26T00:11:00Z',
             revocation_epoch = 1,
             revision = 2,
             updated_at = '2026-12-26T00:11:00Z'
         WHERE binding_id = 'svc_audit_1'",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    let redacted_tc = tc_store
        .mark_post_revocation_redacted(MarkToolCallRedactedCommand {
            room_id: fx.room_id.clone(),
            tool_call_id: tc_id.clone(),
            actor_principal_id: fx.alice.clone(),
            expected_revision: Some(Revision::new(5).unwrap()),
            reason: "Owner revoked backing portfolio service binding".to_owned(),
            occurred_at: "2026-12-26T00:11:05Z".to_owned(),
        })
        .await
        .expect("mark post_revocation_redacted");
    assert!(redacted_tc.post_revocation_redacted);
    assert_eq!(redacted_tc.revision, 6);
    assert_eq!(redacted_tc.safe_input_summary, REDACTED_INPUT_SUMMARY);
    assert!(redacted_tc.evidence_ids.is_empty());
    assert!(redacted_tc.calculation_lineage.is_none());
    assert!(redacted_tc.isolation.vault_ref.is_none());

    // Even active member Alice & Operator now see withheld summaries on linked audit events
    // while retaining full historical attribution (principal, bot version, authorizer, decision, tool version, run, invocation).
    let post_audit = audit_store
        .list_events(RuntimeAuditQuery {
            viewer_principal_id: fx.alice.clone(),
            viewer_scope: AuditViewerScope::Operator,
            room_id: Some(fx.room_id.clone()),
            run_id: Some(fx.run_id.clone()),
            bot_id: None,
            tool_id: None,
            principal_id: None,
            approval_id: None,
            tool_call_id: Some(tc_id.clone()),
            action_kind: None,
            limit: Some(50),
            cursor: None,
        })
        .await
        .expect("post-revocation audit read");
    assert!(post_audit.total >= 6);
    for ev in &post_audit.items {
        assert!(ev.redacted);
        assert!(ev.is_post_revocation_withheld());
        assert_eq!(ev.outcome_summary, WITHHELD_AFTER_REVOCATION_SUMMARY);
        assert_eq!(ev.bot_id.as_deref(), Some("bot_calc_1"));
        assert_eq!(ev.bot_version, Some(1));
        assert_eq!(ev.tool_id.as_deref(), Some("deterministic_calculate"));
        assert_eq!(ev.tool_version.as_deref(), Some("1.2.0"));
        assert_eq!(ev.run_id.as_deref(), Some("run_audit_1"));
        assert_eq!(ev.tool_call_id.as_deref(), Some("tc_postrev_1"));
    }
    assert!(
        post_audit
            .items
            .iter()
            .any(|e| e.action_kind == RuntimeAuditActionKind::ApprovalDecided
                && e.authorizer_principal_id.as_deref() == Some("usr_alice"))
    );
    assert!(post_audit.items.iter().any(|e| e.action_kind
        == RuntimeAuditActionKind::DisclosureChecked
        && e.policy_decision == RuntimePolicyDecision::Redact));
}
