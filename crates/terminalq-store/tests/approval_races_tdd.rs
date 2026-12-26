//! TDD suite for invocation-bound single-use `approvals`, serialized SQLite
//! `BEGIN IMMEDIATE` concurrent consumption races, durable `approval.requested` /
//! `approval.resolved` / `toolcall.status` events and linked redacted audit
//! records (`terminalq-03-runtime:T311`, R008, R009).

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::approval::{
    ApprovalDecisionKind, ApprovalId, ApprovalInvocation, ApprovalStatus, CanonicalArgsDigest,
    DisclosureAudience, SINGLE_USE_MAX_USES,
};
use terminalq_domain::bot::{
    BotCapability, BotId, BotOutputType, BotVersion, HarnessId, ModelSelection,
    ProcessingDestination, ToolId, ToolVersion,
};
use terminalq_domain::bot_run::{
    BotRunId, CancellationScope, ExecutionGeneration, TurnBudget, TurnId,
};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::approvals::{
    ApprovalRejectionReason, ApprovalStore, ApprovalStoreError, CancelApprovalCommand,
    ConsumeApprovalCommand, DecideApprovalCommand, ListPersonalApprovalsQuery,
    RequestApprovalCommand, RevokeApprovalCommand, VerifyApprovalCommand,
};
use terminalq_store::bot_runs::{
    BotRunStore, CancelScopeCommand, CreateRootRunCommand, EventCauseKind, ExecutionMode,
};
use terminalq_store::events::{
    EventStore, ReplayCursor, ReplayDecision, ReplayLimits, ReplayPageDecision,
};
use terminalq_store::runtime_audit::{
    AuditViewerScope, RuntimeAuditActionKind, RuntimeAuditQuery, RuntimeAuditStore,
    RuntimePolicyDecision,
};
use terminalq_store::runtime_bots::{
    BotLifecycleStatus, ProcessingDestinationRecord, ProcessingPolicyRecord, RegisterBotCommand,
    RuntimeBotStore, RuntimeConflictCode, SetBotStatusCommand, UpsertBotRoomGrantCommand,
};
use terminalq_store::startup;
use terminalq_store::tool_calls::{
    CreateToolCallCommand, ToolCallCostSummaryRecord, ToolCallStatus, ToolCallStore,
    WorkerIsolationReceiptRecord,
};
use tokio::sync::Barrier;

const DIGEST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIGEST_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const DIGEST_C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct TestDb {
    _dir: PathBuf,
    pool: sqlx::SqlitePool,
}

impl TestDb {
    async fn new(label: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "terminalq-approval-races-{label}-{}-{seq}",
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
    bot_id: BotId,
    bot_principal: PrincipalId,
    room_id: RoomId,
    other_room_id: RoomId,
    turn_id: TurnId,
    run_id: BotRunId,
    tool_id: ToolId,
    tool_version: ToolVersion,
    alt_tool_version: ToolVersion,
}

async fn seed_fixture(pool: &sqlx::SqlitePool) -> Fixture {
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at) VALUES
            ('usr_alice', 'human', 'Alice', '2026-12-26T00:00:00Z'),
            ('usr_bob', 'human', 'Bob', '2026-12-26T00:00:00Z')",
    )
    .execute(pool)
    .await
    .expect("seed humans");

    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES
            ('room_desk_1', 'usr_alice', 'Research Desk', '2026-12-26T00:00:00Z'),
            ('room_desk_2', 'usr_bob', 'Secondary Desk', '2026-12-26T00:00:00Z')",
    )
    .execute(pool)
    .await
    .expect("seed rooms");

    sqlx::query(
        "INSERT INTO room_members (room_id, principal_id, role)
         VALUES ('room_desk_1', 'usr_bob', 'member')",
    )
    .execute(pool)
    .await
    .expect("add bob to room_desk_1");

    let alice = PrincipalId::parse("usr_alice").unwrap();
    let bob = PrincipalId::parse("usr_bob").unwrap();
    let room_id = RoomId::parse("room_desk_1").unwrap();
    let other_room_id = RoomId::parse("room_desk_2").unwrap();
    let bot_id = BotId::parse("bot_portfolio_1").unwrap();
    let tool_id = ToolId::parse("portfolio_inspect").unwrap();
    let tool_version = ToolVersion::parse("1.0.0").unwrap();
    let alt_tool_version = ToolVersion::parse("2.0.0").unwrap();

    let bot_store = RuntimeBotStore::new(pool.clone());
    let bot_detail = bot_store
        .register_bot(RegisterBotCommand {
            bot_id: bot_id.clone(),
            principal_id: None,
            operator_principal_id: alice.clone(),
            display_name: "Portfolio Analyst".to_owned(),
            role: "Read-only portfolio analyst".to_owned(),
            instructions: "Inspect authorized holdings only.".to_owned(),
            instructions_summary: "Inspects holdings read-only.".to_owned(),
            harness_id: HarnessId::parse("synthetic").unwrap(),
            model_selection: ModelSelection::new("local_anvil", "synthetic-v1").unwrap(),
            declared_capabilities: BTreeSet::from([
                BotCapability::ReadRoomContext,
                BotCapability::InspectPortfolio,
                BotCapability::PublishContribution,
            ]),
            required_tools: BTreeSet::from([tool_id.clone()]),
            supported_output_types: BTreeSet::from([
                BotOutputType::Contribution,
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
                BotCapability::InspectPortfolio,
            ]),
            allowed_tool_ids: BTreeSet::from([tool_id.clone()]),
            room_processing_policy: ProcessingPolicyRecord::local_default(),
            personal_resource_access_granted: true,
            private_publish_permission_granted: false,
            updated_at: "2026-12-26T00:01:30Z".to_owned(),
        })
        .await
        .expect("grant room policy rev 1");

    for version in ["1.0.0", "2.0.0"] {
        sqlx::query(
            "INSERT INTO tool_manifests (
                tool_id, version, revision, status, display_name, description, effect_class,
                required_scopes_json, service_dependencies_json, allowed_destinations_json,
                approval_required, input_schema_digest, output_schema_digest,
                input_schema_summary, output_schema_summary, resource_limits_json,
                container_isolation_required, approved_by_principal_id,
                created_at, updated_at, disabled_at
             ) VALUES (
                'portfolio_inspect', ?, 1, 'enabled', 'Portfolio Inspect', 'Read-only positions', 'read_only',
                '[\"portfolio:positions:read\"]', '[\"portfolio\"]', '[\"local_anvil\"]',
                1, ?, ?,
                'account_ref string', 'evidence envelope',
                '{\"max_cpu_millis\":500,\"max_memory_mib\":256,\"max_pids\":32,\"timeout_ms\":5000,\"max_output_bytes\":65536,\"network_egress\":\"none\",\"read_only_root_fs\":true}',
                1, 'usr_alice',
                '2026-12-26T00:02:00Z', '2026-12-26T00:02:00Z', NULL
             )",
        )
        .bind(version)
        .bind(DIGEST_A)
        .bind(DIGEST_B)
        .execute(pool)
        .await
        .expect("seed tool manifest");
    }

    let turn_id = TurnId::parse("trn_001").unwrap();
    let run_id = BotRunId::parse("run_001").unwrap();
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
        bot_id,
        bot_principal,
        room_id,
        other_room_id,
        turn_id,
        run_id,
        tool_id,
        tool_version,
        alt_tool_version,
    }
}

#[allow(clippy::too_many_arguments)]
async fn create_tool_call_and_pending_approval(
    pool: &sqlx::SqlitePool,
    fx: &Fixture,
    tc_id: &str,
    apr_id: &str,
    binding_ref: &str,
    target_resource_id: &str,
    owner: &PrincipalId,
    acting: &PrincipalId,
    audience: DisclosureAudience,
    expires_at: &str,
) -> (ResourceId, ApprovalId) {
    let tc_store = ToolCallStore::new(pool.clone());
    let apr_store = ApprovalStore::new(pool.clone());
    let tool_call_id = ResourceId::parse(tc_id).unwrap();
    let approval_id = ApprovalId::parse(apr_id).unwrap();

    tc_store
        .create_tool_call(CreateToolCallCommand {
            tool_call_id: tool_call_id.clone(),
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
            safe_input_summary: "Inspect read-only positions summary".to_owned(),
            outcome_summary: None,
            isolation: WorkerIsolationReceiptRecord::synthetic_default(),
            cost: ToolCallCostSummaryRecord::default(),
            warnings: Vec::new(),
            actor_principal_id: Some(acting.clone()),
            requested_at: "2026-12-26T00:10:00Z".to_owned(),
        })
        .await
        .expect("create tool call");

    apr_store
        .request_approval(RequestApprovalCommand {
            approval_id: approval_id.clone(),
            binding_ref: binding_ref.to_owned(),
            room_id: fx.room_id.clone(),
            turn_id: fx.turn_id.clone(),
            run_id: fx.run_id.clone(),
            tool_call_id: tool_call_id.clone(),
            requester_bot_id: fx.bot_id.clone(),
            requester_bot_version: BotVersion::new(1).unwrap(),
            requester_display_name: "Portfolio Analyst".to_owned(),
            owner_principal_id: owner.clone(),
            acting_principal_id: acting.clone(),
            tool_id: fx.tool_id.clone(),
            tool_version: fx.tool_version.clone(),
            canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            target_resource_id: ResourceId::parse(target_resource_id).unwrap(),
            disclosure_audience: audience,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::new(1).unwrap(),
            max_uses: SINGLE_USE_MAX_USES,
            purpose: "Read account positions for Q4 exposure check".to_owned(),
            action_summary: "Read-only portfolio_inspect call".to_owned(),
            affected_resource_summary: "Primary brokerage positions snapshot".to_owned(),
            safe_input_summary: "Inspect read-only positions summary".to_owned(),
            expires_at: expires_at.to_owned(),
            created_at: "2026-12-26T00:10:05Z".to_owned(),
        })
        .await
        .expect("request approval");

    (tool_call_id, approval_id)
}

fn matching_invocation(
    fx: &Fixture,
    target_resource_id: &str,
    acting: &PrincipalId,
    audience: DisclosureAudience,
    invoked_at_epoch_ms: u64,
) -> ApprovalInvocation {
    ApprovalInvocation {
        run_id: fx.run_id.clone(),
        tool_id: fx.tool_id.clone(),
        tool_version: fx.tool_version.clone(),
        canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
        target: ResourceId::parse(target_resource_id).unwrap(),
        acting_principal: acting.clone(),
        disclosure_audience: audience,
        destination: ProcessingDestination::local_default(),
        invoked_at_epoch_ms,
        policy_revision: Revision::new(1).unwrap(),
    }
}

fn utc_epoch_ms(ts: &str) -> u64 {
    chrono::DateTime::parse_from_rfc3339(ts)
        .unwrap()
        .timestamp_millis() as u64
}

async fn replay_room_event_types(
    pool: &sqlx::SqlitePool,
    principal: &PrincipalId,
    room_id: &RoomId,
) -> Vec<(String, serde_json::Value)> {
    let store = EventStore::new(pool.clone());
    let limits = ReplayLimits {
        event_cap: 200,
        byte_cap: 1_048_576,
    };
    let decision = store
        .replay(principal, room_id, Some(ReplayCursor::Sequence(0)), limits)
        .await
        .expect("replay open");
    let window = match decision {
        ReplayDecision::Events(w) => w,
        ReplayDecision::Reset { reason, .. } => panic!("unexpected replay reset: {reason:?}"),
    };
    let page = store
        .replay_page(principal, room_id, 0, window.latest_sequence(), limits)
        .await
        .expect("replay page");
    let events = match page {
        ReplayPageDecision::Events(p) => p.into_events(),
        ReplayPageDecision::Reset { reason } => panic!("unexpected page reset: {reason:?}"),
    };
    events
        .into_iter()
        .map(|ev| {
            let env = ev.envelope().expect("valid envelope");
            (ev.event_type().to_owned(), env["payload"].clone())
        })
        .collect()
}

#[tokio::test]
async fn creation_binds_single_use_invariants_and_bars_standing_or_bot_approvals() {
    let db = TestDb::new("creation").await;
    let fx = seed_fixture(&db.pool).await;
    let tc_store = ToolCallStore::new(db.pool.clone());
    let apr_store = ApprovalStore::new(db.pool.clone());

    let tc_id = ResourceId::parse("tc_create_1").unwrap();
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
            safe_input_summary: "Read positions summary".to_owned(),
            outcome_summary: None,
            isolation: WorkerIsolationReceiptRecord::synthetic_default(),
            cost: ToolCallCostSummaryRecord::default(),
            warnings: Vec::new(),
            actor_principal_id: Some(fx.alice.clone()),
            requested_at: "2026-12-26T00:10:00Z".to_owned(),
        })
        .await
        .expect("create tool call");

    let base_cmd = RequestApprovalCommand {
        approval_id: ApprovalId::parse("apr_create_1").unwrap(),
        binding_ref: "abind_create_1".to_owned(),
        room_id: fx.room_id.clone(),
        turn_id: fx.turn_id.clone(),
        run_id: fx.run_id.clone(),
        tool_call_id: tc_id.clone(),
        requester_bot_id: fx.bot_id.clone(),
        requester_bot_version: BotVersion::new(1).unwrap(),
        requester_display_name: "Portfolio Analyst".to_owned(),
        owner_principal_id: fx.alice.clone(),
        acting_principal_id: fx.alice.clone(),
        tool_id: fx.tool_id.clone(),
        tool_version: fx.tool_version.clone(),
        canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
        target_resource_id: ResourceId::parse("res_acct_1").unwrap(),
        disclosure_audience: DisclosureAudience::PrivateOwner(fx.alice.clone()),
        destination: ProcessingDestinationRecord::local_default(),
        policy_revision: Revision::new(1).unwrap(),
        max_uses: SINGLE_USE_MAX_USES,
        purpose: "Inspect account positions".to_owned(),
        action_summary: "Read positions".to_owned(),
        affected_resource_summary: "Primary brokerage account".to_owned(),
        safe_input_summary: "Read positions summary".to_owned(),
        expires_at: "2026-12-26T00:20:00Z".to_owned(),
        created_at: "2026-12-26T00:10:05Z".to_owned(),
    };

    // Standing approval (max_uses != 1) fails closed.
    let mut standing = base_cmd.clone();
    standing.max_uses = 2;
    assert!(matches!(
        apr_store.request_approval(standing).await,
        Err(ApprovalStoreError::Validation(_))
    ));

    // Already expired at creation fails closed.
    let mut expired = base_cmd.clone();
    expired.expires_at = "2026-12-26T00:10:05Z".to_owned();
    assert!(matches!(
        apr_store.request_approval(expired).await,
        Err(ApprovalStoreError::Validation(_))
    ));

    // Bot principal cannot own an approval request.
    let mut bot_owner = base_cmd.clone();
    bot_owner.owner_principal_id = fx.bot_principal.clone();
    bot_owner.disclosure_audience = DisclosureAudience::PrivateOwner(fx.bot_principal.clone());
    assert!(matches!(
        apr_store.request_approval(bot_owner).await,
        Err(ApprovalStoreError::Forbidden {
            reason: ApprovalRejectionReason::BotSelfApprovalForbidden,
            ..
        })
    ));

    // Audience mismatch (wrong owner or wrong room) fails closed.
    let mut wrong_audience = base_cmd.clone();
    wrong_audience.disclosure_audience = DisclosureAudience::Room(fx.other_room_id.clone());
    assert!(matches!(
        apr_store.request_approval(wrong_audience).await,
        Err(ApprovalStoreError::Validation(_))
    ));

    // Secrets / raw streams in purpose fail closed.
    let mut leaky = base_cmd.clone();
    leaky.purpose = "Fetch using Bearer tok_supersecret123456".to_owned();
    assert!(matches!(
        apr_store.request_approval(leaky).await,
        Err(ApprovalStoreError::Validation(_))
    ));

    // Valid creation commits atomically with approval.requested + toolcall.status + audit.
    let created = apr_store
        .request_approval(base_cmd)
        .await
        .expect("valid single-use approval");
    assert_eq!(created.status, "pending");
    assert_eq!(created.binding.max_uses, 1);
    assert_eq!(created.uses_consumed, 0);
    assert_eq!(created.binding.canonical_args_digest, DIGEST_A);
    assert_eq!(created.binding.tool_version, "1.0.0");

    // Bot principal attempting to approve fails closed AND records a durable audit entry.
    let bot_attempt = apr_store
        .decide_approval(DecideApprovalCommand {
            approval_id: ApprovalId::parse("apr_create_1").unwrap(),
            authorizer_principal_id: fx.bot_principal.clone(),
            decision: ApprovalDecisionKind::Approve,
            expected_policy_revision: Revision::new(1).unwrap(),
            expected_canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            note: Some("Self approve attempt".to_owned()),
            idempotency_key: None,
            decided_at: "2026-12-26T00:11:00Z".to_owned(),
        })
        .await;
    assert!(matches!(
        bot_attempt,
        Err(ApprovalStoreError::Forbidden {
            reason: ApprovalRejectionReason::BotSelfApprovalForbidden,
            ..
        })
    ));

    // Non-owner human attempting to approve fails closed AND records durable audit.
    let bob_attempt = apr_store
        .decide_approval(DecideApprovalCommand {
            approval_id: ApprovalId::parse("apr_create_1").unwrap(),
            authorizer_principal_id: fx.bob.clone(),
            decision: ApprovalDecisionKind::Approve,
            expected_policy_revision: Revision::new(1).unwrap(),
            expected_canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            note: None,
            idempotency_key: None,
            decided_at: "2026-12-26T00:11:05Z".to_owned(),
        })
        .await;
    assert!(matches!(
        bob_attempt,
        Err(ApprovalStoreError::Forbidden {
            reason: ApprovalRejectionReason::AuthorizerNotHumanOwner,
            ..
        })
    ));

    // Approval remains pending and both unauthorized attempts are durably audited.
    let still_pending = apr_store
        .get_approval(&ApprovalId::parse("apr_create_1").unwrap())
        .await
        .unwrap();
    assert_eq!(still_pending.status, "pending");

    let audit_store = RuntimeAuditStore::new(db.pool.clone());
    let audits = audit_store
        .list_events(RuntimeAuditQuery {
            viewer_principal_id: fx.alice.clone(),
            viewer_scope: AuditViewerScope::Operator,
            room_id: Some(fx.room_id.clone()),
            run_id: Some(fx.run_id.clone()),
            bot_id: None,
            tool_id: None,
            principal_id: None,
            approval_id: Some(ApprovalId::parse("apr_create_1").unwrap()),
            tool_call_id: None,
            action_kind: Some(RuntimeAuditActionKind::ApprovalRejected),
            limit: Some(20),
            cursor: None,
        })
        .await
        .expect("list rejection audits");
    assert_eq!(audits.total, 2);
    assert!(
        audits
            .items
            .iter()
            .any(|e| e.outcome_code == "bot_self_approval_forbidden"
                && e.policy_decision == RuntimePolicyDecision::FailClosed
                && e.authorizer_principal_id.is_none())
    );
    assert!(
        audits
            .items
            .iter()
            .any(|e| e.outcome_code == "approval_authorizer_mismatch")
    );
}

#[tokio::test]
async fn concurrent_single_use_consumption_race_commits_at_most_one_and_audits_all_losers() {
    let db = TestDb::new("race").await;
    let fx = seed_fixture(&db.pool).await;
    let apr_store = ApprovalStore::new(db.pool.clone());

    let (_tc_id, apr_id) = create_tool_call_and_pending_approval(
        &db.pool,
        &fx,
        "tc_race_1",
        "apr_race_1",
        "abind_race_1",
        "res_acct_race",
        &fx.alice,
        &fx.alice,
        DisclosureAudience::PrivateOwner(fx.alice.clone()),
        "2026-12-26T00:30:00Z",
    )
    .await;

    // Human owner approves with an idempotency key; verify replay & conflicting reuse.
    let idem_key = IdempotencyKey::parse("idem-approve-race-0001").unwrap();
    let decided = apr_store
        .decide_approval(DecideApprovalCommand {
            approval_id: apr_id.clone(),
            authorizer_principal_id: fx.alice.clone(),
            decision: ApprovalDecisionKind::Approve,
            expected_policy_revision: Revision::new(1).unwrap(),
            expected_canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            note: Some("Approved for single portfolio snapshot".to_owned()),
            idempotency_key: Some(idem_key.clone()),
            decided_at: "2026-12-26T00:11:00Z".to_owned(),
        })
        .await
        .expect("approve");
    assert!(!decided.idempotent_replay);
    assert_eq!(decided.approval.status, "approved");

    let replay = apr_store
        .decide_approval(DecideApprovalCommand {
            approval_id: apr_id.clone(),
            authorizer_principal_id: fx.alice.clone(),
            decision: ApprovalDecisionKind::Approve,
            expected_policy_revision: Revision::new(1).unwrap(),
            expected_canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            note: Some("Approved for single portfolio snapshot".to_owned()),
            idempotency_key: Some(idem_key.clone()),
            decided_at: "2026-12-26T00:11:01Z".to_owned(),
        })
        .await
        .expect("idempotent replay");
    assert!(replay.idempotent_replay);

    let conflict_replay = apr_store
        .decide_approval(DecideApprovalCommand {
            approval_id: apr_id.clone(),
            authorizer_principal_id: fx.alice.clone(),
            decision: ApprovalDecisionKind::Deny,
            expected_policy_revision: Revision::new(1).unwrap(),
            expected_canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            note: None,
            idempotency_key: Some(idem_key),
            decided_at: "2026-12-26T00:11:02Z".to_owned(),
        })
        .await;
    assert!(matches!(
        conflict_replay,
        Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::ConflictingIdempotencyKey,
            ..
        })
    ));

    // Launch 16 concurrent racers aligned on a barrier to consume the SAME single-use approval.
    let racers = 16_usize;
    let barrier = Arc::new(Barrier::new(racers));
    let invoked_ts = "2026-12-26T00:12:00Z";
    let invoked_ms = utc_epoch_ms(invoked_ts);

    let mut handles = Vec::with_capacity(racers);
    for _ in 0..racers {
        let store = apr_store.clone();
        let bar = Arc::clone(&barrier);
        let id = apr_id.clone();
        let owner = fx.alice.clone();
        let inv = matching_invocation(
            &fx,
            "res_acct_race",
            &fx.alice,
            DisclosureAudience::PrivateOwner(fx.alice.clone()),
            invoked_ms,
        );
        handles.push(tokio::spawn(async move {
            bar.wait().await;
            let cmd = ConsumeApprovalCommand::from_invocation(id, inv, owner).unwrap();
            store.verify_and_consume_approval(cmd).await
        }));
    }

    let mut wins = 0_usize;
    let mut exhausted = 0_usize;
    for handle in handles {
        match handle.await.expect("join racer") {
            Ok(verified) => {
                assert!(verified.consumed);
                assert_eq!(verified.status, ApprovalStatus::Consumed);
                assert_eq!(verified.uses_consumed, 1);
                wins += 1;
            }
            Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::AllowanceExhausted,
                reason: ApprovalRejectionReason::AllowanceExhausted,
                ..
            }) => {
                exhausted += 1;
            }
            Err(other) => panic!("unexpected race error: {other}"),
        }
    }
    assert_eq!(
        wins, 1,
        "exactly one racer must consume single-use approval"
    );
    assert_eq!(
        exhausted,
        racers - 1,
        "all losing racers must fail with AllowanceExhausted"
    );

    // Durable state check.
    let stored = apr_store.get_approval(&apr_id).await.unwrap();
    assert_eq!(stored.status, "consumed");
    assert_eq!(stored.uses_consumed, 1);

    // Durable SSE events replay cleanly and show exactly one consumed resolution.
    let events = replay_room_event_types(&db.pool, &fx.alice, &fx.room_id).await;
    let consumed_events = events
        .iter()
        .filter(|(ty, payload)| ty == "approval.resolved" && payload["status"] == "consumed")
        .count();
    assert_eq!(consumed_events, 1);
    assert!(events.iter().any(|(ty, _)| ty == "approval.requested"));
    assert!(
        events
            .iter()
            .any(|(ty, payload)| ty == "toolcall.status" && payload["status"] == "authorized")
    );

    // Durable audit check: 1 consumed + 15 allowance-exhausted rejections.
    let audit_store = RuntimeAuditStore::new(db.pool.clone());
    let consumed_audits = audit_store
        .list_events(RuntimeAuditQuery {
            viewer_principal_id: fx.alice.clone(),
            viewer_scope: AuditViewerScope::Operator,
            room_id: Some(fx.room_id.clone()),
            run_id: None,
            bot_id: None,
            tool_id: None,
            principal_id: None,
            approval_id: Some(apr_id.clone()),
            tool_call_id: None,
            action_kind: Some(RuntimeAuditActionKind::ApprovalConsumed),
            limit: Some(50),
            cursor: None,
        })
        .await
        .unwrap();
    assert_eq!(consumed_audits.total, 1);

    let rejected_audits = audit_store
        .list_events(RuntimeAuditQuery {
            viewer_principal_id: fx.alice.clone(),
            viewer_scope: AuditViewerScope::Operator,
            room_id: Some(fx.room_id.clone()),
            run_id: None,
            bot_id: None,
            tool_id: None,
            principal_id: None,
            approval_id: Some(apr_id),
            tool_call_id: None,
            action_kind: Some(RuntimeAuditActionKind::ApprovalRejected),
            limit: Some(50),
            cursor: None,
        })
        .await
        .unwrap();
    let exhausted_audits = rejected_audits
        .items
        .iter()
        .filter(|e| e.outcome_code == "approval_allowance_exhausted")
        .count();
    assert_eq!(exhausted_audits, racers - 1);
}

#[tokio::test]
async fn changed_binding_inputs_fail_closed_without_consuming_allowance() {
    let db = TestDb::new("binding-mismatch").await;
    let fx = seed_fixture(&db.pool).await;
    let apr_store = ApprovalStore::new(db.pool.clone());

    let (_tc_id, apr_id) = create_tool_call_and_pending_approval(
        &db.pool,
        &fx,
        "tc_bind_1",
        "apr_bind_1",
        "abind_bind_1",
        "res_acct_bind",
        &fx.alice,
        &fx.alice,
        DisclosureAudience::PrivateOwner(fx.alice.clone()),
        "2026-12-26T00:30:00Z",
    )
    .await;

    apr_store
        .decide_approval(DecideApprovalCommand {
            approval_id: apr_id.clone(),
            authorizer_principal_id: fx.alice.clone(),
            decision: ApprovalDecisionKind::Approve,
            expected_policy_revision: Revision::new(1).unwrap(),
            expected_canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            note: None,
            idempotency_key: None,
            decided_at: "2026-12-26T00:11:00Z".to_owned(),
        })
        .await
        .expect("approve");

    let invoked_ms = utc_epoch_ms("2026-12-26T00:12:00Z");
    let valid_inv = matching_invocation(
        &fx,
        "res_acct_bind",
        &fx.alice,
        DisclosureAudience::PrivateOwner(fx.alice.clone()),
        invoked_ms,
    );

    // Non-consuming verify_approval succeeds for exact match.
    let precheck = apr_store
        .verify_approval(VerifyApprovalCommand {
            approval_id: apr_id.clone(),
            invocation: valid_inv.clone(),
            expected_owner: fx.alice.clone(),
            expected_execution_generation: Some(ExecutionGeneration::new(1).unwrap()),
            expected_service_binding_id: None,
            occurred_at: "2026-12-26T00:12:00Z".to_owned(),
        })
        .await
        .expect("non-consuming verify succeeds");
    assert!(!precheck.consumed);
    assert_eq!(precheck.uses_consumed, 0);

    // 1. Changed canonical_args_digest.
    let mut bad_args = valid_inv.clone();
    bad_args.canonical_args_digest = CanonicalArgsDigest::parse(DIGEST_C).unwrap();
    let err = apr_store
        .verify_and_consume_approval(
            ConsumeApprovalCommand::from_invocation(apr_id.clone(), bad_args, fx.alice.clone())
                .unwrap(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::BindingMismatch,
            reason: ApprovalRejectionReason::ArgsDigestMismatch,
            ..
        }
    ));

    // 2. Changed target_resource_id.
    let mut bad_target = valid_inv.clone();
    bad_target.target = ResourceId::parse("res_acct_other").unwrap();
    let err = apr_store
        .verify_and_consume_approval(
            ConsumeApprovalCommand::from_invocation(apr_id.clone(), bad_target, fx.alice.clone())
                .unwrap(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::BindingMismatch,
            reason: ApprovalRejectionReason::TargetMismatch,
            ..
        }
    ));

    // 3. Changed acting_principal.
    let mut bad_principal = valid_inv.clone();
    bad_principal.acting_principal = fx.bob.clone();
    let err = apr_store
        .verify_and_consume_approval(
            ConsumeApprovalCommand::from_invocation(
                apr_id.clone(),
                bad_principal,
                fx.alice.clone(),
            )
            .unwrap(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::BindingMismatch,
            reason: ApprovalRejectionReason::ActingPrincipalMismatch,
            ..
        }
    ));

    // 4. Changed tool_version.
    let mut bad_version = valid_inv.clone();
    bad_version.tool_version = fx.alt_tool_version.clone();
    let err = apr_store
        .verify_and_consume_approval(
            ConsumeApprovalCommand::from_invocation(apr_id.clone(), bad_version, fx.alice.clone())
                .unwrap(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::BindingMismatch,
            reason: ApprovalRejectionReason::ToolMismatch,
            ..
        }
    ));

    // 5. Changed disclosure audience (read permission never implies room publish).
    let mut bad_audience = valid_inv.clone();
    bad_audience.disclosure_audience = DisclosureAudience::Room(fx.room_id.clone());
    let err = apr_store
        .verify_and_consume_approval(
            ConsumeApprovalCommand::from_invocation(apr_id.clone(), bad_audience, fx.alice.clone())
                .unwrap(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::BindingMismatch,
            reason: ApprovalRejectionReason::DisclosureAudienceMismatch,
            ..
        }
    ));

    // 6. Changed destination.
    let mut bad_dest = valid_inv.clone();
    bad_dest.destination = ProcessingDestination::Local {
        endpoint_id: "alt_local".to_owned(),
    };
    let err = apr_store
        .verify_and_consume_approval(
            ConsumeApprovalCommand::from_invocation(apr_id.clone(), bad_dest, fx.alice.clone())
                .unwrap(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::BindingMismatch,
            reason: ApprovalRejectionReason::DestinationMismatch,
            ..
        }
    ));

    // 7. Changed policy_revision.
    let mut bad_policy = valid_inv.clone();
    bad_policy.policy_revision = Revision::new(2).unwrap();
    let err = apr_store
        .verify_and_consume_approval(
            ConsumeApprovalCommand::from_invocation(apr_id.clone(), bad_policy, fx.alice.clone())
                .unwrap(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::StalePolicyRevision,
            reason: ApprovalRejectionReason::StalePolicyRevision,
            ..
        }
    ));

    // 8. Stale execution_generation.
    let mut stale_gen = ConsumeApprovalCommand::from_invocation(
        apr_id.clone(),
        valid_inv.clone(),
        fx.alice.clone(),
    )
    .unwrap();
    stale_gen.expected_execution_generation = Some(ExecutionGeneration::new(2).unwrap());
    let err = apr_store
        .verify_and_consume_approval(stale_gen)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::StaleExecutionGeneration,
            reason: ApprovalRejectionReason::StaleExecutionGeneration,
            ..
        }
    ));

    // Allowance was never consumed by rejected attempts; exact invocation now succeeds once.
    let stored = apr_store.get_approval(&apr_id).await.unwrap();
    assert_eq!(stored.status, "approved");
    assert_eq!(stored.uses_consumed, 0);

    let consumed = apr_store
        .verify_and_consume_approval(
            ConsumeApprovalCommand::from_invocation(apr_id.clone(), valid_inv, fx.alice.clone())
                .unwrap(),
        )
        .await
        .expect("exact invocation succeeds");
    assert!(consumed.consumed);
    assert_eq!(consumed.uses_consumed, 1);

    // Every single rejected mismatch was durably audited.
    let audit_store = RuntimeAuditStore::new(db.pool.clone());
    let rejections = audit_store
        .list_events(RuntimeAuditQuery {
            viewer_principal_id: fx.alice.clone(),
            viewer_scope: AuditViewerScope::Operator,
            room_id: None,
            run_id: None,
            bot_id: None,
            tool_id: None,
            principal_id: None,
            approval_id: Some(apr_id),
            tool_call_id: None,
            action_kind: Some(RuntimeAuditActionKind::ApprovalRejected),
            limit: Some(50),
            cursor: None,
        })
        .await
        .unwrap();
    assert_eq!(rejections.total, 8);
}

#[tokio::test]
async fn expiry_revocation_cancellation_policy_drift_and_membership_removal_invalidate_approvals() {
    // A. Expiry invalidates approved single-use approval and persists expired state.
    {
        let db = TestDb::new("expiry").await;
        let fx = seed_fixture(&db.pool).await;
        let apr_store = ApprovalStore::new(db.pool.clone());
        let (_tc, apr_id) = create_tool_call_and_pending_approval(
            &db.pool,
            &fx,
            "tc_exp_1",
            "apr_exp_1",
            "abind_exp_1",
            "res_exp_1",
            &fx.alice,
            &fx.alice,
            DisclosureAudience::PrivateOwner(fx.alice.clone()),
            "2026-12-26T00:15:00Z",
        )
        .await;
        apr_store
            .decide_approval(DecideApprovalCommand {
                approval_id: apr_id.clone(),
                authorizer_principal_id: fx.alice.clone(),
                decision: ApprovalDecisionKind::Approve,
                expected_policy_revision: Revision::new(1).unwrap(),
                expected_canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
                note: None,
                idempotency_key: None,
                decided_at: "2026-12-26T00:11:00Z".to_owned(),
            })
            .await
            .unwrap();

        let inv = matching_invocation(
            &fx,
            "res_exp_1",
            &fx.alice,
            DisclosureAudience::PrivateOwner(fx.alice.clone()),
            utc_epoch_ms("2026-12-26T00:15:00Z"),
        );
        let err = apr_store
            .verify_and_consume_approval(
                ConsumeApprovalCommand::from_invocation(apr_id.clone(), inv, fx.alice.clone())
                    .unwrap(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalExpired,
                reason: ApprovalRejectionReason::Expired,
                ..
            }
        ));
        let stored = apr_store.get_approval(&apr_id).await.unwrap();
        assert_eq!(stored.status, "expired");
        assert_eq!(stored.uses_consumed, 0);
    }

    // B. Owner revocation invalidates approved approval before consumption.
    {
        let db = TestDb::new("revoke").await;
        let fx = seed_fixture(&db.pool).await;
        let apr_store = ApprovalStore::new(db.pool.clone());
        let (_tc, apr_id) = create_tool_call_and_pending_approval(
            &db.pool,
            &fx,
            "tc_rev_1",
            "apr_rev_1",
            "abind_rev_1",
            "res_rev_1",
            &fx.alice,
            &fx.alice,
            DisclosureAudience::PrivateOwner(fx.alice.clone()),
            "2026-12-26T00:30:00Z",
        )
        .await;
        apr_store
            .decide_approval(DecideApprovalCommand {
                approval_id: apr_id.clone(),
                authorizer_principal_id: fx.alice.clone(),
                decision: ApprovalDecisionKind::Approve,
                expected_policy_revision: Revision::new(1).unwrap(),
                expected_canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
                note: None,
                idempotency_key: None,
                decided_at: "2026-12-26T00:11:00Z".to_owned(),
            })
            .await
            .unwrap();

        let revoked = apr_store
            .revoke_approval(RevokeApprovalCommand {
                approval_id: apr_id.clone(),
                actor_principal_id: fx.alice.clone(),
                reason: "Owner revoked permission prior to execution".to_owned(),
                occurred_at: "2026-12-26T00:11:30Z".to_owned(),
            })
            .await
            .expect("revoke approval");
        assert_eq!(revoked.status, "cancelled");

        let inv = matching_invocation(
            &fx,
            "res_rev_1",
            &fx.alice,
            DisclosureAudience::PrivateOwner(fx.alice.clone()),
            utc_epoch_ms("2026-12-26T00:12:00Z"),
        );
        let err = apr_store
            .verify_and_consume_approval(
                ConsumeApprovalCommand::from_invocation(apr_id, inv, fx.alice.clone()).unwrap(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalCancelled,
                ..
            }
        ));
    }

    // C. Policy revision drift, membership removal, bot disablement, tool disablement & service revocation.
    {
        let db = TestDb::new("live-invalidation").await;
        let fx = seed_fixture(&db.pool).await;
        let apr_store = ApprovalStore::new(db.pool.clone());
        let bot_store = RuntimeBotStore::new(db.pool.clone());

        // Seed connected personal service binding owned by Alice.
        sqlx::query(
            "INSERT INTO service_bindings (
                binding_id, owner_principal_id, provider, account_ref, account_label,
                granted_scopes_json, read_only, status, vault_ref, vault_status,
                processing_policy_json, revocation_epoch, policy_version, revision,
                created_at, updated_at
             ) VALUES (
                'svc_port_1', 'usr_alice', 'portfolio', 'acct-001', 'Primary Portfolio',
                '[\"portfolio:positions:read\"]', 1, 'connected', 'vlt_port_001', 'available',
                '{\"allow_local\":true,\"allow_external\":false,\"allow_paid_api\":false,\"paid_api_disabled_in_v1\":true}',
                0, 1, 1, '2026-12-26T00:00:00Z', '2026-12-26T00:00:00Z'
             )",
        )
        .execute(&db.pool)
        .await
        .expect("seed service binding");

        let (_tc, apr_id) = create_tool_call_and_pending_approval(
            &db.pool,
            &fx,
            "tc_inv_1",
            "apr_inv_1",
            "abind_inv_1",
            "svc_port_1",
            &fx.alice,
            &fx.bob,
            DisclosureAudience::PrivateOwner(fx.alice.clone()),
            "2026-12-26T00:30:00Z",
        )
        .await;
        apr_store
            .decide_approval(DecideApprovalCommand {
                approval_id: apr_id.clone(),
                authorizer_principal_id: fx.alice.clone(),
                decision: ApprovalDecisionKind::Approve,
                expected_policy_revision: Revision::new(1).unwrap(),
                expected_canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
                note: None,
                idempotency_key: None,
                decided_at: "2026-12-26T00:11:00Z".to_owned(),
            })
            .await
            .unwrap();

        let inv = matching_invocation(
            &fx,
            "svc_port_1",
            &fx.bob,
            DisclosureAudience::PrivateOwner(fx.alice.clone()),
            utc_epoch_ms("2026-12-26T00:12:00Z"),
        );

        // 1. Service binding revoked invalidates approval.
        sqlx::query(
            "UPDATE service_bindings
             SET status = 'revoked',
                 vault_status = 'revoked',
                 revoked_at = '2026-12-26T00:11:30Z',
                 revocation_epoch = 1,
                 revision = 2,
                 updated_at = '2026-12-26T00:11:30Z'
             WHERE binding_id = 'svc_port_1'",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        let err = apr_store
            .verify_and_consume_approval(
                ConsumeApprovalCommand::from_invocation(
                    apr_id.clone(),
                    inv.clone(),
                    fx.alice.clone(),
                )
                .unwrap(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalRevoked,
                reason: ApprovalRejectionReason::ServiceRevoked,
                ..
            }
        ));

        // 2. Acting member removed from room_members invalidates approval.
        sqlx::query(
            "DELETE FROM room_members WHERE room_id = 'room_desk_1' AND principal_id = 'usr_bob'",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        let err = apr_store
            .verify_and_consume_approval(
                ConsumeApprovalCommand::from_invocation(
                    apr_id.clone(),
                    inv.clone(),
                    fx.alice.clone(),
                )
                .unwrap(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalRevoked,
                reason: ApprovalRejectionReason::MembershipRevoked,
                ..
            }
        ));

        // 3. Room grant policy_revision bump invalidates approval.
        bot_store
            .upsert_room_grant(UpsertBotRoomGrantCommand {
                room_id: fx.room_id.clone(),
                bot_id: fx.bot_id.clone(),
                granted_by_principal_id: fx.alice.clone(),
                policy_revision: Revision::new(2).unwrap(),
                expected_policy_revision: Some(Revision::new(1).unwrap()),
                allowed_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
                allowed_tool_ids: BTreeSet::from([fx.tool_id.clone()]),
                room_processing_policy: ProcessingPolicyRecord::local_default(),
                personal_resource_access_granted: true,
                private_publish_permission_granted: false,
                updated_at: "2026-12-26T00:11:40Z".to_owned(),
            })
            .await
            .unwrap();
        let err = apr_store
            .verify_and_consume_approval(
                ConsumeApprovalCommand::from_invocation(
                    apr_id.clone(),
                    inv.clone(),
                    fx.alice.clone(),
                )
                .unwrap(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::StalePolicyRevision,
                reason: ApprovalRejectionReason::StalePolicyRevision,
                ..
            }
        ));

        // 4. Tool manifest disablement invalidates approval.
        sqlx::query(
            "UPDATE tool_manifests
             SET status = 'disabled',
                 revision = 2,
                 disabled_at = '2026-12-26T00:11:42Z',
                 updated_at = '2026-12-26T00:11:42Z'
             WHERE tool_id = 'portfolio_inspect' AND version = '1.0.0'",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        let err = apr_store
            .verify_and_consume_approval(
                ConsumeApprovalCommand::from_invocation(
                    apr_id.clone(),
                    inv.clone(),
                    fx.alice.clone(),
                )
                .unwrap(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ToolDisabled,
                reason: ApprovalRejectionReason::ToolDisabled,
                ..
            }
        ));

        // 5. Bot disablement invalidates approval.
        bot_store
            .set_bot_status(SetBotStatusCommand {
                bot_id: fx.bot_id.clone(),
                operator_principal_id: fx.alice.clone(),
                status: BotLifecycleStatus::Disabled,
                expected_revision: Revision::new(1).unwrap(),
                expected_version: None,
                reason: Some("Operator disabled bot".to_owned()),
                occurred_at: "2026-12-26T00:11:45Z".to_owned(),
            })
            .await
            .unwrap();
        let err = apr_store
            .verify_and_consume_approval(
                ConsumeApprovalCommand::from_invocation(
                    apr_id.clone(),
                    inv.clone(),
                    fx.alice.clone(),
                )
                .unwrap(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::BotDisabled,
                reason: ApprovalRejectionReason::BotDisabled,
                ..
            }
        ));

        // 5. Run cancellation via BotRunStore invalidates approval.
        let run_store = BotRunStore::new(db.pool.clone());
        run_store
            .cancel_scope(CancelScopeCommand {
                scope: CancellationScope::Run(fx.run_id.clone()),
                actor_principal_id: Some(fx.alice.clone()),
                failure_code: Some("user_cancelled".to_owned()),
                failure_detail: Some("User stopped run".to_owned()),
                occurred_at: "2026-12-26T00:11:50Z".to_owned(),
            })
            .await
            .unwrap();
        let err = apr_store
            .verify_and_consume_approval(
                ConsumeApprovalCommand::from_invocation(apr_id, inv, fx.alice.clone()).unwrap(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalCancelled,
                ..
            }
        ));
    }
}

#[tokio::test]
async fn personal_approval_queue_isolation_pagination_cancel_and_batch_expiry() {
    let db = TestDb::new("queue-and-expiry").await;
    let fx = seed_fixture(&db.pool).await;
    let apr_store = ApprovalStore::new(db.pool.clone());

    let (_tc1, apr1) = create_tool_call_and_pending_approval(
        &db.pool,
        &fx,
        "tc_q_1",
        "apr_q_1",
        "abind_q_1",
        "res_q_1",
        &fx.alice,
        &fx.alice,
        DisclosureAudience::PrivateOwner(fx.alice.clone()),
        "2026-12-26T00:15:00Z",
    )
    .await;
    let (_tc2, apr2) = create_tool_call_and_pending_approval(
        &db.pool,
        &fx,
        "tc_q_2",
        "apr_q_2",
        "abind_q_2",
        "res_q_2",
        &fx.alice,
        &fx.alice,
        DisclosureAudience::PrivateOwner(fx.alice.clone()),
        "2026-12-26T00:25:00Z",
    )
    .await;
    let (_tc3, apr3) = create_tool_call_and_pending_approval(
        &db.pool,
        &fx,
        "tc_q_3",
        "apr_q_3",
        "abind_q_3",
        "res_q_3",
        &fx.bob,
        &fx.bob,
        DisclosureAudience::PrivateOwner(fx.bob.clone()),
        "2026-12-26T00:25:00Z",
    )
    .await;

    // Bot cannot list personal approvals.
    assert!(matches!(
        apr_store
            .list_personal_approvals(ListPersonalApprovalsQuery {
                principal_id: fx.bot_principal.clone(),
                status: None,
                room_id: None,
                limit: Some(10),
                cursor: None,
            })
            .await,
        Err(ApprovalStoreError::Forbidden {
            reason: ApprovalRejectionReason::BotSelfApprovalForbidden,
            ..
        })
    ));

    // Alice sees only her 2 approvals (never Bob's), paginated cleanly.
    let page1 = apr_store
        .list_personal_approvals(ListPersonalApprovalsQuery {
            principal_id: fx.alice.clone(),
            status: Some(ApprovalStatus::Pending),
            room_id: Some(fx.room_id.clone()),
            limit: Some(1),
            cursor: None,
        })
        .await
        .expect("page 1");
    assert_eq!(page1.total, 2);
    assert_eq!(page1.pending_count, 2);
    assert_eq!(page1.items.len(), 1);
    assert_eq!(page1.items[0].approval_id, apr1.as_str());
    assert!(page1.next_cursor.is_some());

    let page2 = apr_store
        .list_personal_approvals(ListPersonalApprovalsQuery {
            principal_id: fx.alice.clone(),
            status: Some(ApprovalStatus::Pending),
            room_id: Some(fx.room_id.clone()),
            limit: Some(1),
            cursor: page1.next_cursor,
        })
        .await
        .expect("page 2");
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.items[0].approval_id, apr2.as_str());
    assert!(page2.next_cursor.is_none());

    // Alice cannot inspect Bob's personal approval.
    assert!(matches!(
        apr_store.get_approval_for_owner(&fx.alice, &apr3).await,
        Err(ApprovalStoreError::Forbidden {
            reason: ApprovalRejectionReason::AuthorizerNotHumanOwner,
            ..
        })
    ));

    // Batch expire overdue approvals expires apr1 (00:15) while leaving apr2 & apr3 (00:25).
    let expired_ids = apr_store
        .expire_overdue_approvals("2026-12-26T00:16:00Z")
        .await
        .expect("expire overdue");
    assert_eq!(expired_ids, vec![apr1.clone()]);

    // Outsider human outside the room cannot cancel another user's approval.
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES ('usr_outsider', 'human', 'Outsider', '2026-12-26T00:00:00Z')",
    )
    .execute(&db.pool)
    .await
    .expect("seed outsider");
    let outsider = PrincipalId::parse("usr_outsider").unwrap();
    let outsider_cancel = apr_store
        .cancel_approval(CancelApprovalCommand {
            approval_id: apr2.clone(),
            actor_principal_id: Some(outsider),
            reason: "Unauthorized outsider cancel attempt".to_owned(),
            occurred_at: "2026-12-26T00:16:15Z".to_owned(),
        })
        .await;
    assert!(matches!(
        outsider_cancel,
        Err(ApprovalStoreError::Forbidden {
            reason: ApprovalRejectionReason::AuthorizerNotHumanOwner,
            ..
        })
    ));

    // Cancel apr2 explicitly as owner.
    let cancelled = apr_store
        .cancel_approval(CancelApprovalCommand {
            approval_id: apr2.clone(),
            actor_principal_id: Some(fx.alice.clone()),
            reason: "Cancelled before human decision".to_owned(),
            occurred_at: "2026-12-26T00:16:30Z".to_owned(),
        })
        .await
        .expect("cancel apr2");
    assert_eq!(cancelled.status, "cancelled");
}
