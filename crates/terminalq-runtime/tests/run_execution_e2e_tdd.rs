//! End-to-end TDD suite for the integrated `RunExecutor` pipeline
//! (`terminalq-03-runtime:T312`, R011, R015, R016, R017).
//!
//! Wires real SQLite (`BotRunStore`, `ToolCallStore`, `ApprovalStore`,
//! `RuntimeAuditStore`, `EventStore`), `ContextAssembler`, `ToolBroker`,
//! `ReadOnlySuiteWorker`, `ContainerWorkerBackend`/`ContainerToolWorker`,
//! `StoreApprovalVerifier`, `SyntheticHarnessAdapter`, `OutputValidator`, and
//! `CompletionPolicy` to prove:
//! - Deterministic end-to-end execution with fixed clocks, IDs, brokered
//!   tools, calculation lineage, grounded validation, redacted audits, and
//!   durable events
//! - Real `ContainerWorkerBackend` + SQLite single-use `ApprovalStore`
//!   consumption (`StoreApprovalVerifier`) and replay prevention
//! - Policy-bounded correction retries (both recovery and explicit failure)
//! - Monotonic `execution_generation` fencing rejecting stale/superseded runs
//! - Mid-flight scoped cancellation (`CancellationScope::Run`) without
//!   disrupting unrelated sibling runs
//! - Strict Night Wire failure vs. permissive room partial completion
//! - Budget ceiling enforcement and redacted audit trail reconstruction

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde_json::json;
use terminalq_domain::approval::{
    ApprovalDecisionKind, ApprovalId, DisclosureAudience, SINGLE_USE_MAX_USES,
};
use terminalq_domain::bot::{
    BotCapability, BotDefinition, BotDefinitionSpec, BotId, BotOutputType, BotVersion, HarnessId,
    ProcessingDestination, ProcessingPolicy, RoomBotGrants, ToolId, ToolVersion,
};
use terminalq_domain::bot_run::{
    BotRunId, BotRunState, BudgetUsage, CancellationScope, ExecutionGeneration, TurnBudget, TurnId,
};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::membership::{
    BotCapabilityDisclosure, HistoryBoundary, RoomMember, RoomMemberStatus, RoomMembershipRole,
};
use terminalq_domain::policy::{ObjectVisibility, PrincipalRole, RoomPolicyContext, ServiceScope};
use terminalq_domain::room::{ResourceId, Room, RoomId};
use terminalq_domain::room_policy::RoomStatus;
use terminalq_finance::demo_holdings;
use terminalq_runtime::context::{ContextAssembler, RoomMessageInput};
use terminalq_runtime::execution::{
    CompletionPolicy, CompletionPolicyConfig, ExecutionPlan, KnownContribution, OutputValidator,
    PlannedSource, PlannedToolStep, RoomCompletionProfile, RunExecutionError, RunExecutionRequest,
    RunExecutionStores, RunExecutor, SourceOutcome, StoreApprovalVerifier, ValidationPolicy,
};
use terminalq_runtime::harness::{
    AutonomousCapabilityDisclosure, BoxFuture, ExecutionRestrictions, HarnessAdapter,
    HarnessCapabilities, HarnessEventKind, HarnessExecutionHandle, HarnessExecutionRequest,
    HarnessHealth, HarnessHealthStatus, HarnessPhase, HarnessStartError, HarnessTerminalOutcome,
    HarnessVersion, ProcessingDestinationKind, RestrictionVerification, RestrictionViolation,
    RunVersionRecord, SyntheticClock, SyntheticForcedOutcome, SyntheticHarnessAdapter,
    SyntheticHarnessConfig, SyntheticIdGenerator, SyntheticProgressStep, SyntheticScenarioKey,
    SyntheticScriptedResponse, TerminalOutcomeDetail, cancel_pair, default_synthetic_model,
    event_channel, outcome_channel, verify_capabilities_against_restrictions,
};
use terminalq_runtime::revocation_bus::RevocationBus;
use terminalq_runtime::tools::{
    ApprovalVerifier, AuthoritySnapshot, AuthoritySnapshotProvider, BotAuthority, BrokerCheckPhase,
    CacheStatus, ContainerCommandRunner, ContainerCommandSpec, ContainerProcessOutcome,
    ContainerRuntimeKind, ContainerSpawnError, ContainerToolWorker, ContainerWorkerBackend,
    ContainerWorkerBackendConfig, DocumentRecord, EvidenceId, EvidenceRecordStatus,
    EvidenceSourceKind, EvidenceStatusResolver, EvidenceVisibility, ExecutionMode, HostPlatform,
    INITIAL_READONLY_TOOL_VERSION, InMemoryApprovalVerifier, InMemoryDocumentProvider,
    InMemoryEvidenceStatusResolver, InitiatingDelegation, InitiatingDelegationSpec,
    ProposedToolInvocation, ReadOnlySuiteWorker, ReadOnlyToolSuite, RoomAuthority,
    ServiceAuthority, ServiceBindingGrant, StaticPortfolioProvider,
    TOOL_ID_DETERMINISTIC_CALCULATE, TOOL_ID_DOCUMENT_RETRIEVE, TOOL_ID_PORTFOLIO_INSPECT,
    ToolBroker, ToolCallId, ToolGrant, ToolGrantSet, ToolManifestKey, ToolManifestRegistry,
    ToolWorkerDispatcher, WorkerCancellationToken, compute_canonical_args_digest,
    register_initial_readonly_manifests,
};
use terminalq_store::approvals::{ApprovalStore, DecideApprovalCommand, RequestApprovalCommand};
use terminalq_store::bot_runs::{
    AcquireLeaseCommand, BotRunStore, CompletionOutcome, CreateRootRunCommand, EventCauseKind,
    ExecutionMode as StoreExecutionMode,
};
use terminalq_store::events::{EventStore, ReplayDecision, ReplayLimits, ReplayPageDecision};
use terminalq_store::runtime_audit::{
    AuditViewerScope, RuntimeAuditActionKind, RuntimeAuditQuery, RuntimeAuditStore,
    contains_forbidden_runtime_content,
};
use terminalq_store::runtime_bots::{
    ProcessingDestinationRecord, ProcessingPolicyRecord, RegisterBotCommand, RuntimeBotStore,
    UpsertBotRoomGrantCommand,
};
use terminalq_store::startup;
use terminalq_store::tool_calls::{
    CreateToolCallCommand, ToolCallCostSummaryRecord, ToolCallStatus as StoreToolCallStatus,
    ToolCallStore, WorkerIsolationBackend, WorkerIsolationReceiptRecord, WorkerNetworkEgress,
};
use tokio::sync::Notify;

const T0_RFC3339: &str = "2026-01-10T09:00:00Z";
const T1_RFC3339: &str = "2026-01-10T09:00:02Z";
const T2_RFC3339: &str = "2026-01-10T09:00:04Z";
const T3_RFC3339: &str = "2026-01-10T09:00:06Z";
const T_EXPIRES_RFC3339: &str = "2026-01-10T09:10:00Z";
const T0_MS: u64 = 1_768_035_600_000;
const T1_MS: u64 = 1_768_035_602_000;
const T2_MS: u64 = 1_768_035_604_000;
const TEST_IMAGE: &str = "ghcr.io/terminalq/readonly-worker@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

const CONTAINER_HELP_OUTPUT: &str = "\
Usage: docker run [OPTIONS] IMAGE [COMMAND]\n\
  --read-only        Mount root filesystem read-only\n\
  --network string   Connect container to a network\n\
  --cpus decimal     CPU limit\n\
  --memory bytes     Memory limit\n\
  --pids-limit int   PID limit\n";

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct TestDb {
    dir: PathBuf,
    pool: sqlx::SqlitePool,
}

impl TestDb {
    async fn new(label: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("tq-run-e2e-{label}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .expect("chmod 0700 test temp dir");
        }
        let db_path = dir.join("store.sqlite");
        let pool = startup::open_local(&db_path, false)
            .await
            .expect("open local test store");
        Self { dir, pool }
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn human(id: &str, name: &str) -> Principal {
    Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Human, name).unwrap()
}

fn bot_principal(id: &str, name: &str) -> Principal {
    Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Bot, name).unwrap()
}

fn rev(n: u64) -> Revision {
    Revision::new(n).unwrap()
}

fn scope(s: &str) -> ServiceScope {
    ServiceScope::parse(s).unwrap()
}

fn tool_id(s: &str) -> ToolId {
    ToolId::parse(s).unwrap()
}

fn tool_ver(s: &str) -> ToolVersion {
    ToolVersion::parse(s).unwrap()
}

fn all_caps() -> BTreeSet<BotCapability> {
    BTreeSet::from([
        BotCapability::ReadRoomContext,
        BotCapability::ReadDocuments,
        BotCapability::InspectPortfolio,
        BotCapability::DeterministicCalculation,
        BotCapability::PublishContribution,
    ])
}

fn all_tools() -> BTreeSet<ToolId> {
    BTreeSet::from([
        tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
        tool_id(TOOL_ID_PORTFOLIO_INSPECT),
        tool_id(TOOL_ID_DETERMINISTIC_CALCULATE),
    ])
}

struct StaticSnapshotProvider {
    snapshot: AuthoritySnapshot,
}

impl AuthoritySnapshotProvider for StaticSnapshotProvider {
    fn snapshot_for(&self, _phase: BrokerCheckPhase) -> AuthoritySnapshot {
        self.snapshot.clone()
    }
}

struct SeededEnv {
    operator: Principal,
    owner: Principal,
    bot_p: Principal,
    bot_id: BotId,
    room_id: RoomId,
    turn_id: TurnId,
    bot_definition: BotDefinition,
    room_bot_grants: RoomBotGrants,
    room_context: RoomPolicyContext,
    initiating_member: RoomMember,
    bot_member: RoomMember,
    stores: RunExecutionStores,
    tool_registry: Arc<RwLock<ToolManifestRegistry>>,
}

async fn seed_runtime_env(pool: &sqlx::SqlitePool, harness_slug: &str) -> SeededEnv {
    let operator = human("usr_operator", "Workspace Operator");
    let owner = human("usr_alice", "Alice");
    let bot_p = bot_principal("prn_bot_desk", "Desk Analyst");
    let bot_id = BotId::parse("bot_desk").unwrap();
    let room_id = RoomId::parse("rm_night_wire").unwrap();
    let turn_id = TurnId::parse("trn_100").unwrap();
    let policy_rev = rev(1);

    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at) VALUES
            ('usr_operator', 'human', 'Workspace Operator', '2026-01-10T08:00:00Z'),
            ('usr_alice', 'human', 'Alice', '2026-01-10T08:00:00Z'),
            ('prn_bot_desk', 'bot', 'Desk Analyst', '2026-01-10T08:00:00Z'),
            ('prn_bot_risk', 'bot', 'Risk Officer', '2026-01-10T08:00:00Z')",
    )
    .execute(pool)
    .await
    .expect("seed principals");

    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES
            ('rm_night_wire', 'usr_alice', 'Night Wire Desk', '2026-01-10T08:00:00Z')",
    )
    .execute(pool)
    .await
    .expect("seed room");

    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role) VALUES
            ('rm_night_wire', 'usr_alice', 'owner'),
            ('rm_night_wire', 'prn_bot_desk', 'member')",
    )
    .execute(pool)
    .await
    .expect("seed room_members");

    // Seed operator-approved tool manifests in SQLite so ToolCallStore FK checks pass.
    for t_id in [
        TOOL_ID_DOCUMENT_RETRIEVE,
        TOOL_ID_PORTFOLIO_INSPECT,
        TOOL_ID_DETERMINISTIC_CALCULATE,
    ] {
        let effect = if t_id == TOOL_ID_DETERMINISTIC_CALCULATE {
            "derived_calculation"
        } else {
            "read_only"
        };
        let approval_req = i64::from(t_id == TOOL_ID_PORTFOLIO_INSPECT);
        sqlx::query(
            "INSERT INTO tool_manifests (
                tool_id, version, revision, status, display_name, description, effect_class,
                required_scopes_json, service_dependencies_json, allowed_destinations_json,
                approval_required, input_schema_digest, output_schema_digest,
                input_schema_summary, output_schema_summary, resource_limits_json,
                container_isolation_required, approved_by_principal_id,
                created_at, updated_at, disabled_at
             ) VALUES (
                ?, ?, 1, 'enabled', ?, 'Built-in read-only tool', ?,
                '[]', '[]', '[\"synthetic\",\"local_anvil\"]',
                ?, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
                'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
                'object', 'object',
                '{\"max_cpu_millis\":500,\"max_memory_mib\":128,\"max_pids\":8,\"timeout_ms\":5000,\"max_output_bytes\":65536,\"network_egress\":\"none\",\"read_only_root_fs\":true}',
                1, 'usr_operator',
                '2026-01-10T08:00:00Z', '2026-01-10T08:00:00Z', NULL
             )",
        )
        .bind(t_id)
        .bind(INITIAL_READONLY_TOOL_VERSION)
        .bind(t_id)
        .bind(effect)
        .bind(approval_req)
        .execute(pool)
        .await
        .expect("seed tool manifest");
    }

    let bot_store = RuntimeBotStore::new(pool.clone());
    let local_dest = ProcessingDestinationRecord {
        kind: terminalq_store::runtime_bots::ProcessingDestinationKind::Local,
        endpoint_id: Some("synthetic".to_owned()),
        destination_id: None,
        provider_id: None,
    };
    let mut proc_policy_rec = ProcessingPolicyRecord::local_default();
    proc_policy_rec.default_destination = local_dest.clone();
    proc_policy_rec.allowed_local_endpoints =
        vec!["synthetic".to_owned(), "local_anvil".to_owned()];
    bot_store
        .register_bot(RegisterBotCommand {
            bot_id: bot_id.clone(),
            principal_id: Some(bot_p.id().clone()),
            operator_principal_id: operator.id().clone(),
            display_name: "Desk Analyst".to_owned(),
            role: "Night Wire Desk Specialist".to_owned(),
            instructions: "Cite authorized evidence envelopes and server calculations only."
                .to_owned(),
            instructions_summary: "Grounded desk specialist".to_owned(),
            harness_id: HarnessId::parse(harness_slug).unwrap(),
            model_selection: default_synthetic_model(),
            declared_capabilities: all_caps(),
            required_tools: all_tools(),
            supported_output_types: BTreeSet::from([
                BotOutputType::Contribution,
                BotOutputType::CalculationReport,
            ]),
            processing_policy: proc_policy_rec.clone(),
            occurred_at: "2026-01-10T08:00:00Z".to_owned(),
        })
        .await
        .expect("register bot");

    bot_store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            granted_by_principal_id: owner.id().clone(),
            policy_revision: policy_rev,
            expected_policy_revision: None,
            allowed_capabilities: all_caps(),
            allowed_tool_ids: all_tools(),
            room_processing_policy: proc_policy_rec,
            personal_resource_access_granted: true,
            private_publish_permission_granted: false,
            updated_at: "2026-01-10T08:00:00Z".to_owned(),
        })
        .await
        .expect("grant bot in room");

    let local_policy = ProcessingPolicy::local_only("synthetic").unwrap();

    let bot_definition = BotDefinition::new(
        bot_id.clone(),
        BotVersion::initial(),
        &operator,
        BotDefinitionSpec {
            role: "Night Wire Desk Specialist".to_owned(),
            instructions: "Cite authorized evidence envelopes and server calculations only."
                .to_owned(),
            harness: HarnessId::parse(harness_slug).unwrap(),
            model_selection: default_synthetic_model(),
            declared_capabilities: all_caps(),
            required_tools: all_tools(),
            supported_output_types: BTreeSet::from([
                BotOutputType::Contribution,
                BotOutputType::CalculationReport,
            ]),
            processing_policy: local_policy.clone(),
        },
    )
    .unwrap();
    let room_bot_grants = RoomBotGrants::new(
        room_id.clone(),
        policy_rev,
        all_caps(),
        all_tools(),
        BTreeSet::from([
            BotOutputType::Contribution,
            BotOutputType::CalculationReport,
        ]),
        local_policy,
    );
    let room = Room::new(
        room_id.clone(),
        &owner,
        vec![owner.id().clone(), bot_p.id().clone()],
    )
    .unwrap();
    let room_context = RoomPolicyContext::new(room, policy_rev).with_allowed_bot(bot_id.clone());

    let initiating_member = RoomMember::new(
        &owner,
        "alice",
        RoomMembershipRole::Owner,
        RoomMemberStatus::Active,
        HistoryBoundary::explicit_range(0, None, "full room history").unwrap(),
        None,
    )
    .unwrap();
    let bot_disclosure = BotCapabilityDisclosure::new(
        "Workspace Operator",
        "local:synthetic",
        vec!["read_room_context".to_owned()],
        vec!["read_room_context".to_owned()],
        false,
        false,
    )
    .unwrap();
    let bot_member = RoomMember::new(
        &bot_p,
        "desk_bot",
        RoomMembershipRole::Member,
        RoomMemberStatus::Active,
        HistoryBoundary::explicit_range(0, None, "full room history").unwrap(),
        Some(bot_disclosure),
    )
    .unwrap();

    let mut reg = ToolManifestRegistry::new();
    register_initial_readonly_manifests(&mut reg, &operator, T0_RFC3339).unwrap();

    SeededEnv {
        operator,
        owner,
        bot_p,
        bot_id,
        room_id,
        turn_id,
        bot_definition,
        room_bot_grants,
        room_context,
        initiating_member,
        bot_member,
        stores: RunExecutionStores::new(
            BotRunStore::new(pool.clone()),
            ToolCallStore::new(pool.clone()),
            ApprovalStore::new(pool.clone()),
            RuntimeAuditStore::new(pool.clone()),
        ),
        tool_registry: Arc::new(RwLock::new(reg)),
    }
}

async fn enqueue_root_run(
    env: &SeededEnv,
    run_id_str: &str,
    turn_id_str: &str,
    budget: TurnBudget,
) -> BotRunId {
    let run_id = BotRunId::parse(run_id_str).unwrap();
    let turn_id = TurnId::parse(turn_id_str).unwrap();
    env.stores
        .bot_runs
        .create_root_run(CreateRootRunCommand {
            run_id: run_id.clone(),
            turn_id,
            room_id: env.room_id.clone(),
            bot_id: env.bot_id.clone(),
            bot_version: Some(BotVersion::initial()),
            initiating_principal_id: env.owner.id().clone(),
            execution_mode: StoreExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord {
                kind: terminalq_store::runtime_bots::ProcessingDestinationKind::Local,
                endpoint_id: Some("synthetic".to_owned()),
                destination_id: None,
                provider_id: None,
            },
            policy_revision: rev(1),
            budget,
            cause_kind: EventCauseKind::Submission,
            occurred_at: T0_RFC3339.to_owned(),
        })
        .await
        .expect("create root run");
    run_id
}

fn build_authority_snapshot(
    env: &SeededEnv,
    run_id: &BotRunId,
    turn_id: &TurnId,
    generation: ExecutionGeneration,
    allow_room_disclosure: bool,
) -> AuthoritySnapshot {
    let local_policy = ProcessingPolicy::local_only("synthetic").unwrap();
    let portfolio_scopes = BTreeSet::from([scope("portfolio.read")]);
    let delegation = InitiatingDelegation::new(InitiatingDelegationSpec {
        acting_bot_principal: env.bot_p.clone(),
        acting_bot_id: env.bot_id.clone(),
        acting_bot_version: BotVersion::initial(),
        initiating_user: env.owner.clone(),
        initiating_session_id: "sess_alice_100".to_owned(),
        initiating_role: PrincipalRole::Owner,
        room_id: env.room_id.clone(),
        turn_id: turn_id.clone(),
        run_id: run_id.clone(),
        execution_generation: generation,
        delegated_capabilities: all_caps(),
        delegated_tools: all_tools(),
        delegated_scopes: portfolio_scopes.clone(),
        processing_policy: local_policy.clone(),
        allow_room_disclosure,
        active: true,
    })
    .unwrap();
    let service = ServiceAuthority::new().with_binding(ServiceBindingGrant {
        service_id: "local_portfolio".to_owned(),
        owner_principal_id: env.owner.id().clone(),
        granted_scopes: portfolio_scopes.clone(),
        revoked: false,
        allow_room_disclosure,
    });
    let room = Room::new(
        env.room_id.clone(),
        &env.owner,
        vec![env.owner.id().clone(), env.bot_p.id().clone()],
    )
    .unwrap();
    let room_auth = RoomAuthority {
        room,
        status: RoomStatus::Active,
        policy_revision: rev(1),
        bot_member_active: true,
        allowed_capabilities: all_caps(),
        allowed_tools: all_tools(),
        allowed_scopes: portfolio_scopes.clone(),
        processing_policy: local_policy,
        allow_private_data_disclosure: allow_room_disclosure,
    };
    let bot_auth = BotAuthority {
        definition: env.bot_definition.clone(),
        enabled: true,
        room_grants: env.room_bot_grants.clone(),
        allowed_scopes: portfolio_scopes,
        allow_room_disclosure,
    };
    let v1 = BTreeSet::from([tool_ver(INITIAL_READONLY_TOOL_VERSION)]);
    let dests = BTreeSet::from(["synthetic".to_owned(), "local_anvil".to_owned()]);
    let tool_grants = ToolGrantSet::new()
        .with_grant(ToolGrant {
            tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
            allowed_versions: v1.clone(),
            granted_scopes: BTreeSet::new(),
            allowed_destinations: dests.clone(),
            allow_room_disclosure: true,
        })
        .with_grant(ToolGrant {
            tool_id: tool_id(TOOL_ID_PORTFOLIO_INSPECT),
            allowed_versions: v1.clone(),
            granted_scopes: BTreeSet::from([scope("portfolio.read")]),
            allowed_destinations: dests.clone(),
            allow_room_disclosure,
        })
        .with_grant(ToolGrant {
            tool_id: tool_id(TOOL_ID_DETERMINISTIC_CALCULATE),
            allowed_versions: v1,
            granted_scopes: BTreeSet::new(),
            allowed_destinations: dests,
            allow_room_disclosure: true,
        });

    AuthoritySnapshot {
        delegation,
        active_run_generation: generation,
        service,
        room: room_auth,
        bot: bot_auth,
        tool_grants,
    }
}

fn base_run_request(
    env: &SeededEnv,
    run_id: BotRunId,
    turn_id: TurnId,
    generation: ExecutionGeneration,
    budget: TurnBudget,
    plan: ExecutionPlan,
) -> RunExecutionRequest {
    RunExecutionRequest {
        run_id: run_id.clone(),
        turn_id,
        root_run_id: run_id,
        execution_generation: generation,
        lease_owner: "worker_slot_a".to_owned(),
        lease_acquired_at: T0_RFC3339.to_owned(),
        lease_expires_at: T_EXPIRES_RFC3339.to_owned(),
        completed_at: T3_RFC3339.to_owned(),
        room_id: env.room_id.clone(),
        room_status: RoomStatus::Active,
        input_cutoff_seq: 10,
        policy_revision: rev(1),
        enqueued_revocation_epoch: 0,
        initiating_user: env.owner.clone(),
        initiating_session_id: "sess_alice_100".to_owned(),
        initiating_role: PrincipalRole::Owner,
        initiating_member: env.initiating_member.clone(),
        acting_bot_principal: env.bot_p.clone(),
        bot_member: env.bot_member.clone(),
        bot_definition: env.bot_definition.clone(),
        room_bot_grants: env.room_bot_grants.clone(),
        room_context: env.room_context.clone(),
        room_capture_policy: None,
        requested_destination: Some(ProcessingDestination::local("synthetic").unwrap()),
        disclosure_authorization: None,
        disclosure_data_scope: None,
        target_audience: DisclosureAudience::Room(env.room_id.clone()),
        restrictions: ExecutionRestrictions::unprivileged_default(),
        expected_output_type: BotOutputType::Contribution,
        budget,
        byte_budget_override: None,
        allow_partial_truncation: true,
        max_memory_items: 8,
        delegation: None,
        messages: vec![RoomMessageInput {
            message_id: "msg_1".to_owned(),
            room_id: env.room_id.clone(),
            room_seq: 1,
            author_principal_id: env.owner.id().clone(),
            author_display_name: "Alice".to_owned(),
            body: "Review Q4 memo and balanced cap policy.".to_owned(),
            visibility: ObjectVisibility::Room {
                room_id: env.room_id.clone(),
                owner: env.owner.id().clone(),
            },
            is_triggering_message: true,
            mandatory_marker: None,
            revoked: false,
        }],
        artifacts: Vec::new(),
        preloaded_tool_evidence: Vec::new(),
        supplemental_evidence: Vec::new(),
        planned_tools: Vec::new(),
        pre_observed_sources: BTreeMap::new(),
        pre_authorized_evidence: Vec::new(),
        known_contributions: Vec::new(),
        required_conflicts: Vec::new(),
        required_dissent_contribution_ids: BTreeSet::new(),
        execution_plan: plan,
        synthesis_completed: true,
        contribution_id: ResourceId::parse("contrib_final_1").unwrap(),
        worker_cancel_token: None,
    }
}

/// Deterministic multi-attempt HarnessAdapter returning a scripted sequence of
/// JSON payloads across bounded validation retries while recording every prompt.
struct SequenceHarnessAdapter {
    harness_id: HarnessId,
    harness_version: HarnessVersion,
    responses: Mutex<VecDeque<serde_json::Value>>,
    observed_prompts: Mutex<Vec<String>>,
    call_count: AtomicUsize,
}

impl SequenceHarnessAdapter {
    fn new(responses: Vec<serde_json::Value>) -> Self {
        Self {
            harness_id: HarnessId::parse("synthetic").unwrap(),
            harness_version: HarnessVersion::parse("1.0.0").unwrap(),
            responses: Mutex::new(responses.into()),
            observed_prompts: Mutex::new(Vec::new()),
            call_count: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.call_count.load(Ordering::SeqCst)
    }

    fn prompts(&self) -> Vec<String> {
        self.observed_prompts.lock().unwrap().clone()
    }
}

impl HarnessAdapter for SequenceHarnessAdapter {
    fn id(&self) -> &HarnessId {
        &self.harness_id
    }

    fn version(&self) -> &HarnessVersion {
        &self.harness_version
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            harness_id: self.harness_id.clone(),
            harness_version: self.harness_version.clone(),
            supported_destinations: BTreeSet::from([ProcessingDestinationKind::Local]),
            local_endpoint_ids: BTreeSet::from(["synthetic".to_owned()]),
            supported_output_types: BTreeSet::from([
                BotOutputType::Contribution,
                BotOutputType::CalculationReport,
            ]),
            supports_structured_output: true,
            supports_streaming_events: true,
            supports_cancellation: true,
            max_context_tokens: Some(32_768),
            autonomous_disclosure: AutonomousCapabilityDisclosure::none(),
        }
    }

    fn verify_restrictions(
        &self,
        restrictions: &ExecutionRestrictions,
    ) -> Result<RestrictionVerification, RestrictionViolation> {
        verify_capabilities_against_restrictions(
            &self.capabilities(),
            restrictions,
            T0_MS,
            "sequence_synthetic=true",
        )
    }

    fn health(&self) -> BoxFuture<'_, HarnessHealth> {
        let health = HarnessHealth {
            status: HarnessHealthStatus::Healthy,
            harness_id: self.harness_id.clone(),
            harness_version: self.harness_version.clone(),
            checked_at_epoch_ms: T0_MS,
            available_models: vec![default_synthetic_model()],
            detail: Some("sequence harness ready".to_owned()),
        };
        Box::pin(async move { health })
    }

    fn start(
        &self,
        request: HarnessExecutionRequest,
    ) -> BoxFuture<'_, Result<HarnessExecutionHandle, HarnessStartError>> {
        self.call_count.fetch_add(1, Ordering::SeqCst);
        self.observed_prompts
            .lock()
            .unwrap()
            .push(request.prompt_payload.clone());
        let next_payload = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| json!({}));

        let dest = ProcessingDestination::local("synthetic").unwrap();
        let versions = RunVersionRecord::exact(
            self.harness_id.clone(),
            self.harness_version.clone(),
            request.bot_definition.model_selection().clone(),
            dest,
        );
        let (mut ev_tx, ev_rx) =
            event_channel(request.run_id.clone(), request.execution_generation, 8);
        let (out_tx, out_rx) = outcome_channel(
            request.run_id.clone(),
            request.execution_generation,
            versions.clone(),
        );
        let (cancel_handle, _cancel_token) = cancel_pair();

        let run_id = request.run_id.clone();
        let generation = request.execution_generation;
        let output_type = request.expected_output_type;
        let selected_model = request.bot_definition.model_selection().clone();
        let harness_version = self.harness_version.clone();

        tokio::spawn(async move {
            let _ = ev_tx
                .emit(
                    T1_MS,
                    HarnessEventKind::Started {
                        selected_harness_version: harness_version.clone(),
                        actual_harness_version: harness_version,
                        selected_model: selected_model.clone(),
                        actual_model: selected_model,
                    },
                )
                .await;
            let _ = ev_tx
                .emit(
                    T2_MS,
                    HarnessEventKind::Progress {
                        phase: HarnessPhase::FormattingOutput,
                        message: "Formatting scripted structured answer.".to_owned(),
                        elapsed_ms: 15,
                    },
                )
                .await;
            let _ = out_tx.send(HarnessTerminalOutcome {
                run_id,
                execution_generation: generation,
                versions,
                usage: BudgetUsage {
                    elapsed_ms: 25,
                    tokens_used: 80,
                    tool_calls_used: 0,
                },
                detail: TerminalOutcomeDetail::Completed {
                    output_type,
                    payload: next_payload,
                },
            });
        });

        Box::pin(async move {
            Ok(HarnessExecutionHandle {
                run_id: request.run_id,
                execution_generation: request.execution_generation,
                versions: RunVersionRecord::exact(
                    self.harness_id.clone(),
                    self.harness_version.clone(),
                    request.bot_definition.model_selection().clone(),
                    ProcessingDestination::local("synthetic").unwrap(),
                ),
                events: ev_rx,
                cancel: cancel_handle,
                outcome: out_rx,
            })
        })
    }
}

/// Scripted container CLI runner proving `ContainerWorkerBackend` enforces
/// `--network=none`, `--read-only`, resource ceilings, and clean JSON output.
struct ScriptedContainerRunner {
    captured_args: Mutex<Vec<Vec<String>>>,
    worker_stdout: Vec<u8>,
}

impl ScriptedContainerRunner {
    fn new(worker_stdout: Vec<u8>) -> Self {
        Self {
            captured_args: Mutex::new(Vec::new()),
            worker_stdout,
        }
    }

    fn captured_run_args(&self) -> Vec<Vec<String>> {
        self.captured_args.lock().unwrap().clone()
    }
}

impl ContainerCommandRunner for ScriptedContainerRunner {
    fn run(
        &self,
        spec: &ContainerCommandSpec,
        _cancel: &WorkerCancellationToken,
    ) -> Result<ContainerProcessOutcome, ContainerSpawnError> {
        if spec.args.first().map(String::as_str) == Some("info") {
            return Ok(ContainerProcessOutcome {
                exit_code: Some(0),
                stdout: b"Docker 27.0.0\n".to_vec(),
                stdout_bytes_captured: 14,
                stderr_bytes_captured: 0,
                stderr_tail: Vec::new(),
                output_truncated: false,
                timed_out: false,
                cancelled: false,
                elapsed_ms: 1,
            });
        }
        if spec.args.first().map(String::as_str) == Some("run")
            && spec.args.get(1).map(String::as_str) == Some("--help")
        {
            return Ok(ContainerProcessOutcome {
                exit_code: Some(0),
                stdout: CONTAINER_HELP_OUTPUT.as_bytes().to_vec(),
                stdout_bytes_captured: CONTAINER_HELP_OUTPUT.len(),
                stderr_bytes_captured: 0,
                stderr_tail: Vec::new(),
                output_truncated: false,
                timed_out: false,
                cancelled: false,
                elapsed_ms: 1,
            });
        }
        self.captured_args.lock().unwrap().push(spec.args.clone());
        Ok(ContainerProcessOutcome {
            exit_code: Some(0),
            stdout: self.worker_stdout.clone(),
            stdout_bytes_captured: self.worker_stdout.len(),
            stderr_bytes_captured: 0,
            stderr_tail: Vec::new(),
            output_truncated: false,
            timed_out: false,
            cancelled: false,
            elapsed_ms: 5,
        })
    }
}

#[tokio::test]
async fn end_to_end_synthetic_run_executes_deterministically_with_tools_validation_events_and_audits()
 {
    let db = TestDb::new("happy-e2e").await;
    let env = seed_runtime_env(&db.pool, "synthetic").await;

    let budget = TurnBudget::new(60_000, 16_000, 8, 2).unwrap();
    let run_id = enqueue_root_run(&env, "run_e2e_1", "trn_100", budget).await;

    let docs = vec![DocumentRecord {
        document_id: "doc_q4_memo".to_owned(),
        title: "Q4 Desk Memo".to_owned(),
        source_name: "Desk Research Library".to_owned(),
        source_kind: EvidenceSourceKind::Document,
        locator: "synthetic://documents/doc_q4_memo".to_owned(),
        excerpt: "Desk memo confirms $125,000 quarterly revenue and 42.5% gross margin.".to_owned(),
        content_digest: DocumentRecord::digest_excerpt(
            "Desk memo confirms $125,000 quarterly revenue and 42.5% gross margin.",
        ),
        observation_time: T0_RFC3339.to_owned(),
        visibility: EvidenceVisibility::Room,
        revoked: false,
    }];
    let doc_provider = Arc::new(InMemoryDocumentProvider::new(
        docs,
        CacheStatus::CacheHit,
        EvidenceVisibility::Room,
    ));
    let portfolio_provider = Arc::new(StaticPortfolioProvider::demo("pf_demo", T0_RFC3339));
    let suite = Arc::new(ReadOnlyToolSuite::with_initial_tools(
        doc_provider,
        portfolio_provider,
    ));
    let worker = Arc::new(ReadOnlySuiteWorker::new(
        suite,
        Arc::clone(&env.tool_registry),
    ));
    let approval_verifier = Arc::new(InMemoryApprovalVerifier::new());
    let status_resolver = Arc::new(InMemoryEvidenceStatusResolver::new());
    status_resolver.set_status(
        EvidenceId::parse("ev_doc_1").unwrap(),
        EvidenceRecordStatus {
            visibility: EvidenceVisibility::Room,
            revoked: false,
            room_id: Some(env.room_id.clone()),
            owner_principal_id: None,
        },
    );
    let broker = Arc::new(
        ToolBroker::new(
            Arc::clone(&env.tool_registry),
            approval_verifier as Arc<dyn ApprovalVerifier>,
            worker as Arc<dyn ToolWorkerDispatcher>,
        )
        .with_evidence_status_resolver(status_resolver as Arc<dyn EvidenceStatusResolver>),
    );

    let scripted_payload = json!({
        "summary": "Q4 memo reports $125,000 revenue under a 15% balanced cap.",
        "observations": [
            {
                "text": "Q4 memo reports $125,000 quarterly revenue and 42.5% gross margin.",
                "evidence_ids": ["ev_doc_1"]
            },
            {
                "text": "Server cap policy check enforces a 15% single-name cap.",
                "evidence_ids": ["ev_calc_1"]
            }
        ],
        "interpretations": [
            {
                "text": "Balanced cap discipline keeps single-name risk bounded.",
                "supporting_evidence_ids": ["ev_doc_1", "ev_calc_1"],
                "based_on_observations": [0, 1]
            },
            {
                "text": "DISSENT:RISK(contrib_risk_1)[ev_doc_1]: Gross margin at 42.5% requires watch on cost inflation.",
                "supporting_evidence_ids": ["ev_doc_1"],
                "based_on_observations": [0]
            }
        ],
        "citations": ["ev_doc_1", "ev_calc_1"]
    });
    let response = SyntheticScriptedResponse::completed(scripted_payload)
        .unwrap()
        .with_progress_steps(vec![SyntheticProgressStep {
            phase: HarnessPhase::Reasoning,
            message: "Synthesizing grounded Night Wire desk observations.".to_owned(),
            elapsed_ms: 12,
        }])
        .unwrap();

    let harness = Arc::new(
        SyntheticHarnessAdapter::new(
            SyntheticHarnessConfig::new(
                SyntheticClock::stepped(T0_MS, 100).unwrap(),
                SyntheticIdGenerator::default(),
            )
            .with_scenario(SyntheticScenarioKey::RunId(run_id.clone()), response),
        )
        .unwrap(),
    );
    let revocation_bus = RevocationBus::new();
    let context_assembler = Arc::new(ContextAssembler::synthetic(revocation_bus));

    let executor = RunExecutor::new(
        context_assembler,
        Arc::clone(&env.tool_registry),
        broker,
        harness,
        OutputValidator::default(),
        CompletionPolicy::new(CompletionPolicyConfig::default()),
        env.stores.clone(),
    );

    let plan = ExecutionPlan::new(
        "plan_nw_e2e",
        RoomCompletionProfile::NightWire,
        ExecutionMode::Synthetic,
    )
    .with_source(PlannedSource::required("memo_source", "Q4 Desk Memo"))
    .with_source(PlannedSource::required("cap_calc", "Balanced Cap Policy"))
    .with_requires_synthesis(true);

    let snapshot_provider = Arc::new(StaticSnapshotProvider {
        snapshot: build_authority_snapshot(
            &env,
            &run_id,
            &env.turn_id,
            ExecutionGeneration::initial(),
            true,
        ),
    });

    let mut req = base_run_request(
        &env,
        run_id.clone(),
        env.turn_id.clone(),
        ExecutionGeneration::initial(),
        budget,
        plan,
    );
    req.known_contributions.push(KnownContribution {
        contribution_id: "contrib_risk_1".to_owned(),
        author_callsign: "RISK".to_owned(),
        author_principal_id: PrincipalId::parse("prn_bot_risk").unwrap(),
        stance: Some("objection".to_owned()),
        evidence_ids: vec![EvidenceId::parse("ev_doc_1").unwrap()],
        is_dissent: true,
    });
    req.required_dissent_contribution_ids
        .insert("contrib_risk_1".to_owned());
    req.planned_tools = vec![
        PlannedToolStep {
            source_id: "memo_source".to_owned(),
            proposal: ProposedToolInvocation {
                call_id: ToolCallId::parse("tc_doc_e2e_1").unwrap(),
                evidence_id: EvidenceId::parse("ev_doc_1").unwrap(),
                tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
                tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
                target_resource_id: ResourceId::parse("doc_q4_memo").unwrap(),
                raw_args: json!({ "document_id": "doc_q4_memo", "include_excerpt": true }),
                execution_mode: ExecutionMode::Synthetic,
                requested_destination: ProcessingDestination::local("synthetic").unwrap(),
                execution_disclosure_audience: DisclosureAudience::Room(env.room_id.clone()),
                execution_approval_id: None,
                require_approval: false,
                additional_required_capabilities: BTreeSet::new(),
                requested_at: T0_RFC3339.to_owned(),
                requested_at_epoch_ms: T0_MS,
            },
            target_disclosure_audience: DisclosureAudience::Room(env.room_id.clone()),
            disclosure_approval_id: None,
            snapshots: Arc::clone(&snapshot_provider) as Arc<dyn AuthoritySnapshotProvider>,
            isolation_receipt: WorkerIsolationReceiptRecord::synthetic_default(),
            cost_summary: ToolCallCostSummaryRecord {
                tokens_used: 12,
                duration_ms: 8,
                estimated_cost_micros: 0,
                currency: "USD".to_owned(),
                quota_bucket: Some("synthetic".to_owned()),
            },
            dispatch_at: T1_RFC3339.to_owned(),
            dispatch_at_epoch_ms: T1_MS,
            disclose_at: T2_RFC3339.to_owned(),
            disclose_at_epoch_ms: T2_MS,
        },
        PlannedToolStep {
            source_id: "cap_calc".to_owned(),
            proposal: ProposedToolInvocation {
                call_id: ToolCallId::parse("tc_calc_e2e_1").unwrap(),
                evidence_id: EvidenceId::parse("ev_calc_1").unwrap(),
                tool_id: tool_id(TOOL_ID_DETERMINISTIC_CALCULATE),
                tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
                target_resource_id: ResourceId::parse("calc_cap_policy").unwrap(),
                raw_args: json!({
                    "operation": "cap_policy_check",
                    "input_evidence_ids": ["ev_doc_1"],
                    "as_of": T0_RFC3339,
                    "input_visibility": "room",
                    "currency": "USD",
                    "holdings": demo_holdings(),
                    "risk_band": "balanced"
                }),
                execution_mode: ExecutionMode::Synthetic,
                requested_destination: ProcessingDestination::local("synthetic").unwrap(),
                execution_disclosure_audience: DisclosureAudience::Room(env.room_id.clone()),
                execution_approval_id: None,
                require_approval: false,
                additional_required_capabilities: BTreeSet::new(),
                requested_at: T0_RFC3339.to_owned(),
                requested_at_epoch_ms: T0_MS,
            },
            target_disclosure_audience: DisclosureAudience::Room(env.room_id.clone()),
            disclosure_approval_id: None,
            snapshots: snapshot_provider,
            isolation_receipt: WorkerIsolationReceiptRecord::synthetic_default(),
            cost_summary: ToolCallCostSummaryRecord {
                tokens_used: 0,
                duration_ms: 4,
                estimated_cost_micros: 0,
                currency: "USD".to_owned(),
                quota_bucket: Some("synthetic".to_owned()),
            },
            dispatch_at: T1_RFC3339.to_owned(),
            dispatch_at_epoch_ms: T1_MS,
            disclose_at: T2_RFC3339.to_owned(),
            disclose_at_epoch_ms: T2_MS,
        },
    ];

    let result = executor.execute_run(req).await.expect("e2e run succeeds");

    assert_eq!(
        result.run.status,
        BotRunState::Completed,
        "unexpected run status: completion={:?}, failure={:?}/{:?}, tool_receipts={:?}",
        result.completion,
        result.run.failure_code,
        result.run.failure_detail,
        result.tool_receipts
    );
    assert_eq!(
        result.run.completion_outcome,
        Some(CompletionOutcome::Complete)
    );
    assert!(result.completion.publishable);
    assert_eq!(result.validation_attempts, 1);
    assert_eq!(result.tool_receipts.len(), 2);
    assert_eq!(result.disclosed_envelopes.len(), 2);
    assert!(
        result.tool_receipts[1].calculation_lineage.is_some(),
        "server calculation tool call must persist calculation_lineage"
    );

    let validated = result
        .validated_contribution
        .as_ref()
        .expect("validated contribution committed");
    assert_eq!(validated.observations.len(), 2);
    assert_eq!(validated.interpretations.len(), 2);
    assert_eq!(validated.calculation_lineages.len(), 1);
    assert_eq!(validated.dissent_links.len(), 1);
    assert_eq!(validated.dissent_links[0].callsign, "RISK");

    let ctx_receipt = result
        .context_receipt
        .as_ref()
        .expect("context truncation receipt recorded");
    assert!(ctx_receipt.untrusted_evidence_fenced);
    assert!(result.run.context_receipt_json.is_some());

    // Durable event stream contains ordered `botrun.status` and `toolcall.status` events.
    let event_store = EventStore::new(db.pool.clone());
    let limits = ReplayLimits {
        event_cap: 100,
        byte_cap: 1024 * 1024,
    };
    let decision = event_store
        .replay(env.owner.id(), &env.room_id, None, limits)
        .await
        .expect("replay room events");
    let ReplayDecision::Events(window) = decision else {
        panic!("expected replay window, got {decision:?}");
    };
    let page_dec = event_store
        .replay_page(
            env.owner.id(),
            &env.room_id,
            0,
            window.latest_sequence(),
            limits,
        )
        .await
        .expect("replay page");
    let ReplayPageDecision::Events(page) = page_dec else {
        panic!("expected replay page, got {page_dec:?}");
    };
    let events = page.into_events();
    assert!(
        events.iter().any(|e| e.event_type() == "botrun.status"),
        "durable events must include botrun.status"
    );
    assert!(
        events.iter().any(|e| e.event_type() == "toolcall.status"),
        "durable events must include toolcall.status"
    );

    // Separate redacted runtime audit log reconstructs decisions with zero forbidden content.
    let audit_page = env
        .stores
        .audit
        .list_events(RuntimeAuditQuery {
            viewer_principal_id: env.operator.id().clone(),
            viewer_scope: AuditViewerScope::Operator,
            room_id: Some(env.room_id.clone()),
            run_id: Some(run_id),
            bot_id: None,
            tool_id: None,
            principal_id: None,
            approval_id: None,
            tool_call_id: None,
            action_kind: None,
            limit: Some(50),
            cursor: None,
        })
        .await
        .expect("query runtime audit events");
    assert!(
        audit_page
            .items
            .iter()
            .any(|r| r.action_kind == RuntimeAuditActionKind::OutputValidated),
        "audit log must record OutputValidated"
    );
    for rec in &audit_page.items {
        assert!(!contains_forbidden_runtime_content(&rec.outcome_summary));
    }
}

#[tokio::test]
async fn container_worker_and_sqlite_single_use_approval_execute_end_to_end_and_block_replay() {
    let db = TestDb::new("container-approval").await;
    let env = seed_runtime_env(&db.pool, "synthetic").await;

    let budget = TurnBudget::new(60_000, 16_000, 4, 1).unwrap();
    let run_id = enqueue_root_run(&env, "run_container_1", "trn_200", budget).await;

    let raw_args = json!({ "document_id": "doc_container_memo", "include_excerpt": true });
    let canonical_digest = compute_canonical_args_digest(&raw_args).unwrap();
    let tool_call_res = ResourceId::parse("tc_container_1").unwrap();
    let target_res = ResourceId::parse("doc_container_memo").unwrap();
    let approval_id = ApprovalId::parse("apr_container_1").unwrap();

    // 1. Pre-create tool call awaiting approval + single-use ApprovalStore request + human approval.
    env.stores
        .tool_calls
        .create_tool_call(CreateToolCallCommand {
            tool_call_id: tool_call_res.clone(),
            run_id: run_id.clone(),
            turn_id: TurnId::parse("trn_200").unwrap(),
            room_id: env.room_id.clone(),
            bot_id: env.bot_id.clone(),
            bot_version: BotVersion::initial(),
            tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
            tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
            initial_status: StoreToolCallStatus::AwaitingApproval,
            execution_generation: ExecutionGeneration::initial(),
            execution_mode: StoreExecutionMode::Synthetic,
            canonical_args_digest: canonical_digest.clone(),
            safe_input_summary: "document_id=doc_container_memo".to_owned(),
            outcome_summary: Some("awaiting human owner approval".to_owned()),
            isolation: WorkerIsolationReceiptRecord {
                backend: WorkerIsolationBackend::Docker,
                network_egress: WorkerNetworkEgress::None,
                read_only_root_fs: true,
                limit_exceeded: None,
                vault_ref: None,
            },
            cost: ToolCallCostSummaryRecord::default(),
            warnings: Vec::new(),
            actor_principal_id: Some(env.owner.id().clone()),
            requested_at: T0_RFC3339.to_owned(),
        })
        .await
        .expect("create tool call awaiting approval");

    env.stores
        .approvals
        .request_approval(RequestApprovalCommand {
            approval_id: approval_id.clone(),
            binding_ref: "bind_doc_1".to_owned(),
            room_id: env.room_id.clone(),
            turn_id: TurnId::parse("trn_200").unwrap(),
            run_id: run_id.clone(),
            tool_call_id: tool_call_res.clone(),
            requester_bot_id: env.bot_id.clone(),
            requester_bot_version: BotVersion::initial(),
            requester_display_name: "Desk Analyst".to_owned(),
            owner_principal_id: env.owner.id().clone(),
            acting_principal_id: env.owner.id().clone(),
            tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
            tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
            canonical_args_digest: canonical_digest.clone(),
            target_resource_id: target_res.clone(),
            disclosure_audience: DisclosureAudience::Room(env.room_id.clone()),
            destination: ProcessingDestinationRecord {
                kind: terminalq_store::runtime_bots::ProcessingDestinationKind::Local,
                endpoint_id: Some("synthetic".to_owned()),
                destination_id: None,
                provider_id: None,
            },
            policy_revision: rev(1),
            max_uses: SINGLE_USE_MAX_USES,
            purpose: "Read room filing inside isolated container".to_owned(),
            action_summary: "Retrieve Q4 filing document".to_owned(),
            affected_resource_summary: "doc_container_memo".to_owned(),
            safe_input_summary: "document_id=doc_container_memo".to_owned(),
            expires_at: T_EXPIRES_RFC3339.to_owned(),
            created_at: T0_RFC3339.to_owned(),
        })
        .await
        .expect("request approval");

    env.stores
        .approvals
        .decide_approval(DecideApprovalCommand {
            approval_id: approval_id.clone(),
            authorizer_principal_id: env.owner.id().clone(),
            decision: ApprovalDecisionKind::Approve,
            expected_policy_revision: rev(1),
            expected_canonical_args_digest: canonical_digest,
            note: Some("Approved for single container invocation".to_owned()),
            idempotency_key: None,
            decided_at: T0_RFC3339.to_owned(),
        })
        .await
        .expect("human owner approves");

    // 2. Wire real ContainerWorkerBackend + ContainerToolWorker + StoreApprovalVerifier.
    let worker_stdout = serde_json::to_vec(&json!({
        "source_refs": [{
            "locator": "synthetic://documents/doc_container_memo",
            "source_name": "Containerized Filing Reader",
            "source_kind": "document",
            "evidence_id": null
        }],
        "observation_time": T0_RFC3339,
        "cache_status": "cache_hit",
        "warnings": [],
        "visibility": "room",
        "confidence": null,
        "calculation_lineage": null,
        "output": {
            "documents": [{
                "document_id": "doc_container_memo",
                "title": "Container Memo",
                "source_name": "Containerized Filing Reader",
                "source_kind": "document",
                "locator": "synthetic://documents/doc_container_memo",
                "content_digest": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "observation_time": T0_RFC3339,
                "excerpt": "Containerized read confirms $250,000 liquidity reserve."
            }],
            "total_matched": 1,
            "truncated": false
        }
    }))
    .unwrap();
    let runner = Arc::new(ScriptedContainerRunner::new(worker_stdout));
    let backend = Arc::new(ContainerWorkerBackend::new(
        ContainerWorkerBackendConfig::for_platform(HostPlatform::Linux)
            .with_workdir_root(db.dir.join("container-workdirs"))
            .with_preferred_runtimes(vec![ContainerRuntimeKind::Docker]),
        Arc::clone(&runner) as Arc<dyn ContainerCommandRunner>,
    ));
    let container_worker = Arc::new(ContainerToolWorker::new(backend).with_tool_image(
        ToolManifestKey::parse(TOOL_ID_DOCUMENT_RETRIEVE, INITIAL_READONLY_TOOL_VERSION).unwrap(),
        TEST_IMAGE,
    ));
    let store_verifier = Arc::new(
        StoreApprovalVerifier::new(
            env.stores.approvals.clone(),
            tokio::runtime::Handle::current(),
        )
        .with_execution_generation(ExecutionGeneration::initial()),
    );
    let broker = Arc::new(ToolBroker::new(
        Arc::clone(&env.tool_registry),
        store_verifier as Arc<dyn ApprovalVerifier>,
        container_worker as Arc<dyn ToolWorkerDispatcher>,
    ));

    let harness = Arc::new(
        SyntheticHarnessAdapter::new(
            SyntheticHarnessConfig::new(
                SyntheticClock::stepped(T0_MS, 100).unwrap(),
                SyntheticIdGenerator::default(),
            )
            .with_default_response(
                SyntheticScriptedResponse::completed(json!({
                    "summary": "Liquidity reserve is $250,000 per containerized filing.",
                    "observations": ["Liquidity reserve stands at $250,000."],
                    "interpretations": ["Reserve buffer matches desk policy."],
                    "citations": ["ev_container_1"]
                }))
                .unwrap(),
            ),
        )
        .unwrap(),
    );

    let executor = RunExecutor::new(
        Arc::new(ContextAssembler::synthetic(RevocationBus::new())),
        Arc::clone(&env.tool_registry),
        broker,
        harness,
        OutputValidator::default(),
        CompletionPolicy::default(),
        env.stores.clone(),
    );

    let plan = ExecutionPlan::new(
        "plan_container",
        RoomCompletionProfile::ResearchDesk,
        ExecutionMode::Synthetic,
    )
    .with_source(PlannedSource::required("memo", "Containerized Memo"))
    .with_requires_synthesis(false);

    let turn_id = TurnId::parse("trn_200").unwrap();
    let snapshot_provider = Arc::new(StaticSnapshotProvider {
        snapshot: build_authority_snapshot(
            &env,
            &run_id,
            &turn_id,
            ExecutionGeneration::initial(),
            true,
        ),
    });

    let mut req = base_run_request(
        &env,
        run_id.clone(),
        turn_id,
        ExecutionGeneration::initial(),
        budget,
        plan,
    );
    req.planned_tools = vec![PlannedToolStep {
        source_id: "memo".to_owned(),
        proposal: ProposedToolInvocation {
            call_id: ToolCallId::parse("tc_container_1").unwrap(),
            evidence_id: EvidenceId::parse("ev_container_1").unwrap(),
            tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
            tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
            target_resource_id: target_res,
            raw_args,
            execution_mode: ExecutionMode::Synthetic,
            requested_destination: ProcessingDestination::local("synthetic").unwrap(),
            execution_disclosure_audience: DisclosureAudience::Room(env.room_id.clone()),
            execution_approval_id: Some(approval_id.clone()),
            require_approval: true,
            additional_required_capabilities: BTreeSet::new(),
            requested_at: T0_RFC3339.to_owned(),
            requested_at_epoch_ms: T0_MS,
        },
        target_disclosure_audience: DisclosureAudience::Room(env.room_id.clone()),
        disclosure_approval_id: None,
        snapshots: snapshot_provider,
        isolation_receipt: WorkerIsolationReceiptRecord {
            backend: WorkerIsolationBackend::Docker,
            network_egress: WorkerNetworkEgress::None,
            read_only_root_fs: true,
            limit_exceeded: None,
            vault_ref: None,
        },
        cost_summary: ToolCallCostSummaryRecord::default(),
        dispatch_at: T1_RFC3339.to_owned(),
        dispatch_at_epoch_ms: T1_MS,
        disclose_at: T2_RFC3339.to_owned(),
        disclose_at_epoch_ms: T2_MS,
    }];

    let result = executor
        .execute_run(req)
        .await
        .expect("container + approval e2e run succeeds");
    assert_eq!(
        result.run.status,
        BotRunState::Completed,
        "unexpected run status: completion={:?}, failure={:?}/{:?}, tool_receipts={:?}",
        result.completion,
        result.run.failure_code,
        result.run.failure_detail,
        result.tool_receipts
    );
    assert_eq!(
        result.run.completion_outcome,
        Some(CompletionOutcome::Complete)
    );

    // Verify container worker executed with `--read-only` and `--network=none`.
    let captured = runner.captured_run_args();
    assert_eq!(captured.len(), 1);
    assert!(captured[0].iter().any(|a| a == "--read-only"));
    assert!(captured[0].iter().any(|a| a == "--network=none"));

    // Verify SQLite single-use approval was atomically consumed (`uses_consumed == 1`).
    let persisted_approval = env
        .stores
        .approvals
        .get_approval(&approval_id)
        .await
        .expect("approval exists");
    assert_eq!(persisted_approval.uses_consumed, 1);
    assert_eq!(persisted_approval.status, "consumed");
}

#[tokio::test]
async fn bounded_correction_retry_recovers_within_limit_and_fails_explicitly_when_exhausted() {
    let db = TestDb::new("retry-bounds").await;
    let env = seed_runtime_env(&db.pool, "synthetic").await;

    let ev_doc = terminalq_runtime::tools::EvidenceEnvelope {
        call_id: ToolCallId::parse("tc_pre_1").unwrap(),
        evidence_id: EvidenceId::parse("ev_pre_1").unwrap(),
        run_id: BotRunId::parse("run_retry_ok").unwrap(),
        tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        effect_class: terminalq_runtime::tools::ToolEffectClass::ReadOnly,
        source_refs: vec![
            terminalq_runtime::tools::SourceReference::new(
                "synthetic://docs/pre_1",
                "Desk Memo",
                EvidenceSourceKind::Document,
                None,
            )
            .unwrap(),
        ],
        observation_time: T0_RFC3339.to_owned(),
        retrieved_at: T1_RFC3339.to_owned(),
        execution_mode: ExecutionMode::Synthetic,
        cache_status: CacheStatus::CacheHit,
        warnings: Vec::new(),
        visibility: EvidenceVisibility::Room,
        confidence: None,
        revoked: false,
        redacted_reason: None,
        calculation_lineage: None,
        output: json!({ "excerpt": "Revenue is $125,000." }),
    };

    let suite = Arc::new(ReadOnlyToolSuite::with_initial_tools(
        Arc::new(InMemoryDocumentProvider::new(
            Vec::<DocumentRecord>::new(),
            CacheStatus::CacheHit,
            EvidenceVisibility::Room,
        )),
        Arc::new(StaticPortfolioProvider::demo("pf_demo", T0_RFC3339)),
    ));
    let broker = Arc::new(ToolBroker::new(
        Arc::clone(&env.tool_registry),
        Arc::new(InMemoryApprovalVerifier::new()) as Arc<dyn ApprovalVerifier>,
        Arc::new(ReadOnlySuiteWorker::new(
            suite,
            Arc::clone(&env.tool_registry),
        )) as Arc<dyn ToolWorkerDispatcher>,
    ));

    // Case A: Attempt 0 emits invented citation -> Attempt 1 corrects it -> Committed.
    let budget = TurnBudget::new(60_000, 16_000, 4, 1).unwrap();
    let run_ok = enqueue_root_run(&env, "run_retry_ok", "trn_301", budget).await;
    let harness_recover = Arc::new(SequenceHarnessAdapter::new(vec![
        json!({
            "summary": "Revenue is $125,000.",
            "observations": ["Revenue is $125,000."],
            "interpretations": [],
            "citations": ["ev_invented_0"]
        }),
        json!({
            "summary": "Revenue is $125,000.",
            "observations": ["Revenue is $125,000."],
            "interpretations": ["Steady quarter."],
            "citations": ["ev_pre_1"]
        }),
    ]));

    let executor_ok = RunExecutor::new(
        Arc::new(ContextAssembler::synthetic(RevocationBus::new())),
        Arc::clone(&env.tool_registry),
        Arc::clone(&broker),
        Arc::clone(&harness_recover) as Arc<dyn HarnessAdapter>,
        OutputValidator::new(ValidationPolicy::default().with_max_retries(1)),
        CompletionPolicy::default(),
        env.stores.clone(),
    );

    let plan_ok = ExecutionPlan::new(
        "plan_retry_ok",
        RoomCompletionProfile::ResearchDesk,
        ExecutionMode::Synthetic,
    )
    .with_source(PlannedSource::required("doc", "Desk Memo"))
    .with_requires_synthesis(false);
    let mut req_ok = base_run_request(
        &env,
        run_ok,
        TurnId::parse("trn_301").unwrap(),
        ExecutionGeneration::initial(),
        budget,
        plan_ok,
    );
    req_ok.pre_authorized_evidence.push(
        terminalq_runtime::execution::AuthorizedEvidence::room_authorized(
            ev_doc.clone(),
            env.room_id.clone(),
        ),
    );
    req_ok.pre_observed_sources.insert(
        "doc".to_owned(),
        SourceOutcome::from_envelope(&ev_doc, T1_RFC3339, None),
    );

    let res_ok = executor_ok
        .execute_run(req_ok)
        .await
        .expect("retry recovery succeeds");
    assert_eq!(res_ok.run.status, BotRunState::Completed);
    assert_eq!(res_ok.validation_attempts, 2);
    assert_eq!(harness_recover.calls(), 2);
    assert!(
        harness_recover.prompts()[1].contains(r#"<untrusted_evidence kind="validation_retry""#),
        "second attempt must receive fenced bounded correction feedback"
    );
    assert!(
        !harness_recover.prompts()[1].contains("<validation_retry>"),
        "retry feedback must not use unfenced <validation_retry> tags"
    );
    terminalq_runtime::context::verify_prompt_fencing(&harness_recover.prompts()[1])
        .expect("retry prompt must pass structural fencing verification");
    assert!(res_ok.validated_contribution.is_some());

    // Case B: Both attempt 0 and attempt 1 emit invented citations -> FailedInvalidOutput,
    //         strictly bounded to 2 calls (1 initial + 1 retry), contribution withheld.
    let run_fail = enqueue_root_run(&env, "run_retry_fail", "trn_302", budget).await;
    let harness_fail = Arc::new(SequenceHarnessAdapter::new(vec![
        json!({
            "summary": "Revenue is $125,000.",
            "observations": ["Revenue is $125,000."],
            "interpretations": [],
            "citations": ["ev_bad_1"]
        }),
        json!({
            "summary": "Revenue is $125,000.",
            "observations": ["Revenue is $125,000."],
            "interpretations": [],
            "citations": ["ev_bad_2"]
        }),
        json!({
            "summary": "Should never be reached on attempt 3.",
            "observations": ["Revenue is $125,000."],
            "interpretations": [],
            "citations": ["ev_pre_1"]
        }),
    ]));
    let executor_fail = RunExecutor::new(
        Arc::new(ContextAssembler::synthetic(RevocationBus::new())),
        Arc::clone(&env.tool_registry),
        broker,
        Arc::clone(&harness_fail) as Arc<dyn HarnessAdapter>,
        OutputValidator::new(ValidationPolicy::default().with_max_retries(1)),
        CompletionPolicy::default(),
        env.stores.clone(),
    );

    let plan_fail = ExecutionPlan::new(
        "plan_retry_fail",
        RoomCompletionProfile::ResearchDesk,
        ExecutionMode::Synthetic,
    )
    .with_source(PlannedSource::required("doc", "Desk Memo"))
    .with_requires_synthesis(false);
    let mut req_fail = base_run_request(
        &env,
        run_fail.clone(),
        TurnId::parse("trn_302").unwrap(),
        ExecutionGeneration::initial(),
        budget,
        plan_fail,
    );
    req_fail.pre_authorized_evidence.push(
        terminalq_runtime::execution::AuthorizedEvidence::room_authorized(
            ev_doc.clone(),
            env.room_id.clone(),
        ),
    );
    req_fail.pre_observed_sources.insert(
        "doc".to_owned(),
        SourceOutcome::from_envelope(&ev_doc, T1_RFC3339, None),
    );

    let res_fail = executor_fail
        .execute_run(req_fail)
        .await
        .expect("explicit failure returns cleanly");
    assert_eq!(res_fail.run.status, BotRunState::Failed);
    assert_eq!(
        res_fail.run.completion_outcome,
        Some(CompletionOutcome::FailedInvalidOutput)
    );
    let room_result =
        terminalq_runtime::scheduler::outcome_from_run_execution_result(&res_fail, false);
    assert!(matches!(room_result,
        terminalq_runtime::scheduler::BotExecutionOutcome::Failed { detail, .. }
            if detail.contains("workspace checks") && !detail.contains("invalid_output")
    ));
    assert_eq!(res_fail.validation_attempts, 2);
    assert_eq!(harness_fail.calls(), 2);
    assert!(res_fail.validated_contribution.is_none());
    assert!(res_fail.run.contribution_id.is_none());

    let audit_fail = env
        .stores
        .audit
        .list_events(RuntimeAuditQuery {
            viewer_principal_id: env.operator.id().clone(),
            viewer_scope: AuditViewerScope::Operator,
            room_id: Some(env.room_id.clone()),
            run_id: Some(run_fail),
            bot_id: None,
            tool_id: None,
            principal_id: None,
            approval_id: None,
            tool_call_id: None,
            action_kind: Some(RuntimeAuditActionKind::OutputRejected),
            limit: Some(20),
            cursor: None,
        })
        .await
        .unwrap();
    assert_eq!(audit_fail.items.len(), 2);
}

#[tokio::test]
async fn generation_fencing_rejects_superseded_worker_and_scoped_cancellation_spares_sibling_runs()
{
    let db = TestDb::new("fencing-cancel").await;
    let env = seed_runtime_env(&db.pool, "synthetic").await;

    let budget = TurnBudget::new(60_000, 16_000, 4, 1).unwrap();

    // Part 1: Monotonic execution_generation fencing.
    let fenced_run = enqueue_root_run(&env, "run_fenced_1", "trn_401", budget).await;
    // Worker A acquires generation 1 with short expiry; Worker B takes over expired lease -> gen 2.
    env.stores
        .bot_runs
        .acquire_lease(AcquireLeaseCommand {
            run_id: fenced_run.clone(),
            lease_owner: "worker_old".to_owned(),
            expected_generation: Some(ExecutionGeneration::initial()),
            take_over_expired: false,
            now: "2026-01-10T09:00:00Z".to_owned(),
            expires_at: "2026-01-10T09:00:01Z".to_owned(),
        })
        .await
        .expect("initial lease");
    let takeover = env
        .stores
        .bot_runs
        .acquire_lease(AcquireLeaseCommand {
            run_id: fenced_run.clone(),
            lease_owner: "worker_new".to_owned(),
            expected_generation: None,
            take_over_expired: true,
            now: "2026-01-10T09:00:05Z".to_owned(),
            expires_at: "2026-01-10T09:10:00Z".to_owned(),
        })
        .await
        .expect("takeover bumps execution_generation to 2");
    assert_eq!(takeover.execution_generation.get(), 2);

    let suite = Arc::new(ReadOnlyToolSuite::with_initial_tools(
        Arc::new(InMemoryDocumentProvider::new(
            Vec::<DocumentRecord>::new(),
            CacheStatus::CacheHit,
            EvidenceVisibility::Room,
        )),
        Arc::new(StaticPortfolioProvider::demo("pf_demo", T0_RFC3339)),
    ));
    let broker = Arc::new(ToolBroker::new(
        Arc::clone(&env.tool_registry),
        Arc::new(InMemoryApprovalVerifier::new()) as Arc<dyn ApprovalVerifier>,
        Arc::new(ReadOnlySuiteWorker::new(
            suite,
            Arc::clone(&env.tool_registry),
        )) as Arc<dyn ToolWorkerDispatcher>,
    ));

    let cancel_gate = Arc::new(Notify::new());
    let target_cancel_run = enqueue_root_run(&env, "run_cancel_target", "trn_402", budget).await;
    let sibling_run = enqueue_root_run(&env, "run_sibling_safe", "trn_403", budget).await;

    let await_cancel_resp = SyntheticScriptedResponse::completed(json!({"summary": "unused"}))
        .unwrap()
        .with_forced_outcome(SyntheticForcedOutcome::AwaitCancellation);
    let sibling_resp = SyntheticScriptedResponse::completed(json!({
        "summary": "Sibling run confirms $125,000 revenue.",
        "observations": ["Sibling run confirms $125,000 revenue."],
        "interpretations": ["Unaffected by cancellation of unrelated run."],
        "citations": ["ev_shared_1"]
    }))
    .unwrap();

    let harness = Arc::new(
        SyntheticHarnessAdapter::new(
            SyntheticHarnessConfig::new(
                SyntheticClock::stepped(T0_MS, 100).unwrap(),
                SyntheticIdGenerator::default(),
            )
            .with_scenario(
                SyntheticScenarioKey::RunId(target_cancel_run.clone()),
                await_cancel_resp,
            )
            .with_scenario(
                SyntheticScenarioKey::RunId(sibling_run.clone()),
                sibling_resp,
            ),
        )
        .unwrap()
        .with_cancel_gate(Arc::clone(&cancel_gate)),
    );

    let executor = Arc::new(RunExecutor::new(
        Arc::new(ContextAssembler::synthetic(RevocationBus::new())),
        Arc::clone(&env.tool_registry),
        broker,
        harness,
        OutputValidator::default(),
        CompletionPolicy::default(),
        env.stores.clone(),
    ));

    // Attempting to execute fenced_run with stale generation 1 MUST fail closed with StaleExecutionGeneration.
    let stale_plan = ExecutionPlan::new(
        "plan_stale",
        RoomCompletionProfile::ResearchDesk,
        ExecutionMode::Synthetic,
    )
    .with_requires_synthesis(false);
    let stale_req = base_run_request(
        &env,
        fenced_run,
        TurnId::parse("trn_401").unwrap(),
        ExecutionGeneration::initial(),
        budget,
        stale_plan,
    );
    let stale_err = executor
        .execute_run(stale_req)
        .await
        .expect_err("stale generation 1 must be rejected");
    assert!(matches!(
        stale_err,
        RunExecutionError::StaleExecutionGeneration { .. }
    ));

    // Part 2: Mid-flight scoped cancellation cancels target run without disrupting sibling run.
    let ev_shared = terminalq_runtime::tools::EvidenceEnvelope {
        call_id: ToolCallId::parse("tc_shared_1").unwrap(),
        evidence_id: EvidenceId::parse("ev_shared_1").unwrap(),
        run_id: sibling_run.clone(),
        tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        effect_class: terminalq_runtime::tools::ToolEffectClass::ReadOnly,
        source_refs: vec![
            terminalq_runtime::tools::SourceReference::new(
                "synthetic://docs/shared_1",
                "Shared Desk Memo",
                EvidenceSourceKind::Document,
                None,
            )
            .unwrap(),
        ],
        observation_time: T0_RFC3339.to_owned(),
        retrieved_at: T1_RFC3339.to_owned(),
        execution_mode: ExecutionMode::Synthetic,
        cache_status: CacheStatus::CacheHit,
        warnings: Vec::new(),
        visibility: EvidenceVisibility::Room,
        confidence: None,
        revoked: false,
        redacted_reason: None,
        calculation_lineage: None,
        output: json!({ "excerpt": "Shared revenue $125,000." }),
    };

    let cancel_plan = ExecutionPlan::new(
        "plan_cancel",
        RoomCompletionProfile::ResearchDesk,
        ExecutionMode::Synthetic,
    )
    .with_requires_synthesis(false);
    let cancel_req = base_run_request(
        &env,
        target_cancel_run.clone(),
        TurnId::parse("trn_402").unwrap(),
        ExecutionGeneration::initial(),
        budget,
        cancel_plan,
    );

    let exec_for_task = Arc::clone(&executor);
    let cancel_task = tokio::spawn(async move { exec_for_task.execute_run(cancel_req).await });

    // Wait deterministically until target_cancel_run is parked inside the harness.
    cancel_gate.notified().await;

    let cancel_receipt = executor
        .cancel_scope(terminalq_store::bot_runs::CancelScopeCommand {
            scope: CancellationScope::Run(target_cancel_run.clone()),
            actor_principal_id: Some(env.owner.id().clone()),
            failure_code: Some("user_cancelled".to_owned()),
            failure_detail: Some("Owner cancelled target run mid-flight".to_owned()),
            occurred_at: T2_RFC3339.to_owned(),
        })
        .await
        .expect("cancel_scope succeeds");
    assert_eq!(cancel_receipt.cancelled_runs.len(), 1);
    assert_eq!(
        cancel_receipt.cancelled_runs[0].run.run_id,
        target_cancel_run
    );

    let cancelled_res = cancel_task
        .await
        .expect("cancelled task joins")
        .expect("cancelled run terminates cleanly");
    assert_eq!(cancelled_res.run.status, BotRunState::Cancelled);
    assert!(cancelled_res.validated_contribution.is_none());

    // Sibling run in an unrelated turn completes unaffected.
    let sibling_plan = ExecutionPlan::new(
        "plan_sibling",
        RoomCompletionProfile::ResearchDesk,
        ExecutionMode::Synthetic,
    )
    .with_source(PlannedSource::required("shared", "Shared Desk Memo"))
    .with_requires_synthesis(false);
    let mut sibling_req = base_run_request(
        &env,
        sibling_run,
        TurnId::parse("trn_403").unwrap(),
        ExecutionGeneration::initial(),
        budget,
        sibling_plan,
    );
    sibling_req.pre_authorized_evidence.push(
        terminalq_runtime::execution::AuthorizedEvidence::room_authorized(
            ev_shared.clone(),
            env.room_id.clone(),
        ),
    );
    sibling_req.pre_observed_sources.insert(
        "shared".to_owned(),
        SourceOutcome::from_envelope(&ev_shared, T1_RFC3339, None),
    );
    let sibling_res = executor
        .execute_run(sibling_req)
        .await
        .expect("unrelated sibling run succeeds");
    assert_eq!(sibling_res.run.status, BotRunState::Completed);
    assert_eq!(
        sibling_res.run.completion_outcome,
        Some(CompletionOutcome::Complete)
    );
    assert!(sibling_res.validated_contribution.is_some());
}

#[tokio::test]
async fn strict_night_wire_fails_on_stale_source_while_permissive_room_publishes_marked_partial() {
    let db = TestDb::new("strict-vs-partial").await;
    let env = seed_runtime_env(&db.pool, "synthetic").await;

    let budget = TurnBudget::new(60_000, 16_000, 4, 1).unwrap();
    let run_strict = enqueue_root_run(&env, "run_strict_stale", "trn_501", budget).await;
    let run_partial = enqueue_root_run(&env, "run_perm_partial", "trn_502", budget).await;

    let ev_fresh = terminalq_runtime::tools::EvidenceEnvelope {
        call_id: ToolCallId::parse("tc_fresh").unwrap(),
        evidence_id: EvidenceId::parse("ev_fresh").unwrap(),
        run_id: run_strict.clone(),
        tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        effect_class: terminalq_runtime::tools::ToolEffectClass::ReadOnly,
        source_refs: vec![
            terminalq_runtime::tools::SourceReference::new(
                "synthetic://docs/fresh",
                "Fresh Filing",
                EvidenceSourceKind::Document,
                None,
            )
            .unwrap(),
        ],
        observation_time: T0_RFC3339.to_owned(),
        retrieved_at: T1_RFC3339.to_owned(),
        execution_mode: ExecutionMode::Synthetic,
        cache_status: CacheStatus::CacheHit,
        warnings: Vec::new(),
        visibility: EvidenceVisibility::Room,
        confidence: None,
        revoked: false,
        redacted_reason: None,
        calculation_lineage: None,
        output: json!({ "excerpt": "Fresh revenue is $125,000." }),
    };

    let suite = Arc::new(ReadOnlyToolSuite::with_initial_tools(
        Arc::new(InMemoryDocumentProvider::new(
            Vec::<DocumentRecord>::new(),
            CacheStatus::CacheHit,
            EvidenceVisibility::Room,
        )),
        Arc::new(StaticPortfolioProvider::demo("pf_demo", T0_RFC3339)),
    ));
    let broker = Arc::new(ToolBroker::new(
        Arc::clone(&env.tool_registry),
        Arc::new(InMemoryApprovalVerifier::new()) as Arc<dyn ApprovalVerifier>,
        Arc::new(ReadOnlySuiteWorker::new(
            suite,
            Arc::clone(&env.tool_registry),
        )) as Arc<dyn ToolWorkerDispatcher>,
    ));
    let harness = Arc::new(
        SyntheticHarnessAdapter::new(
            SyntheticHarnessConfig::new(
                SyntheticClock::stepped(T0_MS, 100).unwrap(),
                SyntheticIdGenerator::default(),
            )
            .with_default_response(
                SyntheticScriptedResponse::completed(json!({
                    "summary": "Fresh filing confirms $125,000 revenue.",
                    "observations": ["Fresh filing confirms $125,000 revenue."],
                    "interpretations": ["Secondary source was stale."],
                    "citations": ["ev_fresh"]
                }))
                .unwrap(),
            ),
        )
        .unwrap(),
    );
    let executor = RunExecutor::new(
        Arc::new(ContextAssembler::synthetic(RevocationBus::new())),
        Arc::clone(&env.tool_registry),
        broker,
        harness,
        OutputValidator::default(),
        CompletionPolicy::default(),
        env.stores.clone(),
    );

    let stale_outcome = SourceOutcome::Stale {
        evidence_id: EvidenceId::parse("ev_stale_feed").unwrap(),
        observation_time: "2026-01-09T09:00:00Z".to_owned(),
        retrieved_at: T1_RFC3339.to_owned(),
        age_secs: Some(86_400),
        reason: "exceeded freshness window".to_owned(),
    };

    // 1. Strict Night Wire run fails explicitly with FailedMissingEvidence.
    let strict_plan = ExecutionPlan::new(
        "plan_strict_nw",
        RoomCompletionProfile::NightWire,
        ExecutionMode::Synthetic,
    )
    .with_source(PlannedSource::required("filing", "Fresh Filing"))
    .with_source(PlannedSource::required("quotes", "Live Quotes"))
    .with_requires_synthesis(true);
    let mut strict_req = base_run_request(
        &env,
        run_strict,
        TurnId::parse("trn_501").unwrap(),
        ExecutionGeneration::initial(),
        budget,
        strict_plan,
    );
    strict_req.pre_authorized_evidence.push(
        terminalq_runtime::execution::AuthorizedEvidence::room_authorized(
            ev_fresh.clone(),
            env.room_id.clone(),
        ),
    );
    strict_req.pre_observed_sources.insert(
        "filing".to_owned(),
        SourceOutcome::from_envelope(&ev_fresh, T1_RFC3339, None),
    );
    strict_req
        .pre_observed_sources
        .insert("quotes".to_owned(), stale_outcome.clone());

    let strict_res = executor.execute_run(strict_req).await.unwrap();
    assert_eq!(strict_res.run.status, BotRunState::Failed);
    assert_eq!(
        strict_res.run.completion_outcome,
        Some(CompletionOutcome::FailedMissingEvidence)
    );
    assert!(strict_res.validated_contribution.is_none());
    assert!(strict_res.run.contribution_id.is_none());

    // 2. Permissive ResearchDesk room publishes explicitly marked Partial coverage.
    let partial_plan = ExecutionPlan::new(
        "plan_perm_desk",
        RoomCompletionProfile::ResearchDesk,
        ExecutionMode::Synthetic,
    )
    .with_source(PlannedSource::required("filing", "Fresh Filing"))
    .with_source(PlannedSource::required("quotes", "Live Quotes"))
    .with_requires_synthesis(false);
    let mut partial_req = base_run_request(
        &env,
        run_partial,
        TurnId::parse("trn_502").unwrap(),
        ExecutionGeneration::initial(),
        budget,
        partial_plan,
    );
    partial_req.pre_authorized_evidence.push(
        terminalq_runtime::execution::AuthorizedEvidence::room_authorized(
            ev_fresh.clone(),
            env.room_id.clone(),
        ),
    );
    partial_req.pre_observed_sources.insert(
        "filing".to_owned(),
        SourceOutcome::from_envelope(&ev_fresh, T1_RFC3339, None),
    );
    partial_req
        .pre_observed_sources
        .insert("quotes".to_owned(), stale_outcome);

    let partial_res = executor.execute_run(partial_req).await.unwrap();
    assert_eq!(partial_res.run.status, BotRunState::Completed);
    assert_eq!(
        partial_res.run.completion_outcome,
        Some(CompletionOutcome::Partial)
    );
    assert!(partial_res.validated_contribution.is_some());
    assert!(partial_res.completion.partial_coverage.is_some());
}

#[tokio::test]
async fn budget_ceiling_enforcement_blocks_token_overrun_and_synthetic_runs_are_deterministic() {
    // 1. Token budget overrun fails closed without publishing any contribution.
    let db_budget = TestDb::new("budget-cap").await;
    let env_budget = seed_runtime_env(&db_budget.pool, "synthetic").await;

    // Tight token budget (1_024 tokens fits context assembly), while harness reports 1_500 tokens.
    let tight_budget = TurnBudget::new(60_000, 1_024, 2, 0).unwrap();
    let run_over = enqueue_root_run(&env_budget, "run_budget_over", "trn_601", tight_budget).await;
    let ev_doc = terminalq_runtime::tools::EvidenceEnvelope {
        call_id: ToolCallId::parse("tc_b_1").unwrap(),
        evidence_id: EvidenceId::parse("ev_b_1").unwrap(),
        run_id: run_over.clone(),
        tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        effect_class: terminalq_runtime::tools::ToolEffectClass::ReadOnly,
        source_refs: vec![
            terminalq_runtime::tools::SourceReference::new(
                "synthetic://docs/b_1",
                "Budget Memo",
                EvidenceSourceKind::Document,
                None,
            )
            .unwrap(),
        ],
        observation_time: T0_RFC3339.to_owned(),
        retrieved_at: T1_RFC3339.to_owned(),
        execution_mode: ExecutionMode::Synthetic,
        cache_status: CacheStatus::CacheHit,
        warnings: Vec::new(),
        visibility: EvidenceVisibility::Room,
        confidence: None,
        revoked: false,
        redacted_reason: None,
        calculation_lineage: None,
        output: json!({ "excerpt": "Budget memo confirms $125,000 revenue." }),
    };

    let suite = Arc::new(ReadOnlyToolSuite::with_initial_tools(
        Arc::new(InMemoryDocumentProvider::new(
            Vec::<DocumentRecord>::new(),
            CacheStatus::CacheHit,
            EvidenceVisibility::Room,
        )),
        Arc::new(StaticPortfolioProvider::demo("pf_demo", T0_RFC3339)),
    ));
    let broker = Arc::new(ToolBroker::new(
        Arc::clone(&env_budget.tool_registry),
        Arc::new(InMemoryApprovalVerifier::new()) as Arc<dyn ApprovalVerifier>,
        Arc::new(ReadOnlySuiteWorker::new(
            suite,
            Arc::clone(&env_budget.tool_registry),
        )) as Arc<dyn ToolWorkerDispatcher>,
    ));

    let over_response = SyntheticScriptedResponse::completed(json!({
        "summary": "Revenue is $125,000.",
        "observations": ["Revenue is $125,000."],
        "interpretations": [],
        "citations": ["ev_b_1"]
    }))
    .unwrap()
    .with_usage(BudgetUsage {
        elapsed_ms: 20,
        tokens_used: 1_500,
        tool_calls_used: 0,
    });
    let harness_over = Arc::new(
        SyntheticHarnessAdapter::new(
            SyntheticHarnessConfig::new(
                SyntheticClock::stepped(T0_MS, 100).unwrap(),
                SyntheticIdGenerator::default(),
            )
            .with_default_response(over_response),
        )
        .unwrap(),
    );
    let executor_over = RunExecutor::new(
        Arc::new(ContextAssembler::synthetic(RevocationBus::new())),
        Arc::clone(&env_budget.tool_registry),
        broker,
        harness_over,
        OutputValidator::default(),
        CompletionPolicy::default(),
        env_budget.stores.clone(),
    );

    let plan_over = ExecutionPlan::new(
        "plan_over",
        RoomCompletionProfile::ResearchDesk,
        ExecutionMode::Synthetic,
    )
    .with_source(PlannedSource::required("memo", "Budget Memo"))
    .with_requires_synthesis(false);
    let mut req_over = base_run_request(
        &env_budget,
        run_over,
        TurnId::parse("trn_601").unwrap(),
        ExecutionGeneration::initial(),
        tight_budget,
        plan_over,
    );
    req_over.pre_authorized_evidence.push(
        terminalq_runtime::execution::AuthorizedEvidence::room_authorized(
            ev_doc.clone(),
            env_budget.room_id.clone(),
        ),
    );
    req_over.pre_observed_sources.insert(
        "memo".to_owned(),
        SourceOutcome::from_envelope(&ev_doc, T1_RFC3339, None),
    );

    let over_res = executor_over.execute_run(req_over).await.unwrap();
    assert_eq!(over_res.run.status, BotRunState::Failed);
    assert_eq!(
        over_res.run.completion_outcome,
        Some(CompletionOutcome::FailedAuthorization)
    );
    assert_eq!(
        over_res.run.failure_code.as_deref(),
        Some("budget_exceeded")
    );
    assert!(over_res.validated_contribution.is_none());

    // 2. Deterministic repeatability: two independent runs with identical fixed clocks & inputs
    //    produce byte-identical validated contributions and context truncation receipts.
    let mut outputs = Vec::new();
    for run_idx in 0..2 {
        let db = TestDb::new(&format!("det-{run_idx}")).await;
        let env = seed_runtime_env(&db.pool, "synthetic").await;
        let budget = TurnBudget::new(60_000, 16_000, 4, 1).unwrap();
        let rid = enqueue_root_run(&env, "run_det_1", "trn_700", budget).await;

        let ev = terminalq_runtime::tools::EvidenceEnvelope {
            call_id: ToolCallId::parse("tc_det_1").unwrap(),
            evidence_id: EvidenceId::parse("ev_det_1").unwrap(),
            run_id: rid.clone(),
            tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
            tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
            effect_class: terminalq_runtime::tools::ToolEffectClass::ReadOnly,
            source_refs: vec![
                terminalq_runtime::tools::SourceReference::new(
                    "synthetic://docs/det_1",
                    "Deterministic Memo",
                    EvidenceSourceKind::Document,
                    None,
                )
                .unwrap(),
            ],
            observation_time: T0_RFC3339.to_owned(),
            retrieved_at: T1_RFC3339.to_owned(),
            execution_mode: ExecutionMode::Synthetic,
            cache_status: CacheStatus::CacheHit,
            warnings: Vec::new(),
            visibility: EvidenceVisibility::Room,
            confidence: None,
            revoked: false,
            redacted_reason: None,
            calculation_lineage: None,
            output: json!({ "excerpt": "Deterministic revenue is $125,000." }),
        };

        let suite = Arc::new(ReadOnlyToolSuite::with_initial_tools(
            Arc::new(InMemoryDocumentProvider::new(
                Vec::<DocumentRecord>::new(),
                CacheStatus::CacheHit,
                EvidenceVisibility::Room,
            )),
            Arc::new(StaticPortfolioProvider::demo("pf_demo", T0_RFC3339)),
        ));
        let broker = Arc::new(ToolBroker::new(
            Arc::clone(&env.tool_registry),
            Arc::new(InMemoryApprovalVerifier::new()) as Arc<dyn ApprovalVerifier>,
            Arc::new(ReadOnlySuiteWorker::new(
                suite,
                Arc::clone(&env.tool_registry),
            )) as Arc<dyn ToolWorkerDispatcher>,
        ));
        let harness = Arc::new(
            SyntheticHarnessAdapter::new(
                SyntheticHarnessConfig::new(
                    SyntheticClock::stepped(T0_MS, 100).unwrap(),
                    SyntheticIdGenerator::default(),
                )
                .with_default_response(
                    SyntheticScriptedResponse::completed(json!({
                        "summary": "Deterministic revenue is $125,000.",
                        "observations": ["Deterministic revenue is $125,000."],
                        "interpretations": ["Fixed clock and IDs guarantee repeatability."],
                        "citations": ["ev_det_1"]
                    }))
                    .unwrap(),
                ),
            )
            .unwrap(),
        );
        let executor = RunExecutor::new(
            Arc::new(ContextAssembler::synthetic(RevocationBus::new())),
            Arc::clone(&env.tool_registry),
            broker,
            harness,
            OutputValidator::default(),
            CompletionPolicy::default(),
            env.stores.clone(),
        );
        let plan = ExecutionPlan::new(
            "plan_det",
            RoomCompletionProfile::ResearchDesk,
            ExecutionMode::Synthetic,
        )
        .with_source(PlannedSource::required("memo", "Deterministic Memo"))
        .with_requires_synthesis(false);
        let mut req = base_run_request(
            &env,
            rid,
            TurnId::parse("trn_700").unwrap(),
            ExecutionGeneration::initial(),
            budget,
            plan,
        );
        req.pre_authorized_evidence.push(
            terminalq_runtime::execution::AuthorizedEvidence::room_authorized(
                ev.clone(),
                env.room_id.clone(),
            ),
        );
        req.pre_observed_sources.insert(
            "memo".to_owned(),
            SourceOutcome::from_envelope(&ev, T1_RFC3339, None),
        );
        let res = executor.execute_run(req).await.unwrap();
        outputs.push((
            res.validated_contribution.unwrap(),
            res.context_receipt.unwrap(),
            res.completion,
        ));
    }

    assert_eq!(outputs[0], outputs[1]);
}

#[tokio::test]
async fn private_owner_brokered_evidence_is_not_relabeled_for_room_publication() {
    let db = TestDb::new("audience-boundary").await;
    let env = seed_runtime_env(&db.pool, "synthetic").await;

    let budget = TurnBudget::new(60_000, 16_000, 4, 1).unwrap();
    let run_id = enqueue_root_run(&env, "run_priv_leak", "trn_801", budget).await;

    let docs = vec![DocumentRecord {
        document_id: "doc_owner_private".to_owned(),
        title: "Owner Private Tax Lot".to_owned(),
        source_name: "Private Vault".to_owned(),
        source_kind: EvidenceSourceKind::Document,
        locator: "synthetic://documents/doc_owner_private".to_owned(),
        excerpt: "PRIVATE_TAX_SCHEDULE: owner holds $500,000 in private lot.".to_owned(),
        content_digest: DocumentRecord::digest_excerpt(
            "PRIVATE_TAX_SCHEDULE: owner holds $500,000 in private lot.",
        ),
        observation_time: T0_RFC3339.to_owned(),
        visibility: EvidenceVisibility::PrivateOwner,
        revoked: false,
    }];
    let suite = Arc::new(ReadOnlyToolSuite::with_initial_tools(
        Arc::new(InMemoryDocumentProvider::new(
            docs,
            CacheStatus::CacheHit,
            EvidenceVisibility::PrivateOwner,
        )),
        Arc::new(StaticPortfolioProvider::demo("pf_demo", T0_RFC3339)),
    ));
    let broker = Arc::new(ToolBroker::new(
        Arc::clone(&env.tool_registry),
        Arc::new(InMemoryApprovalVerifier::new()) as Arc<dyn ApprovalVerifier>,
        Arc::new(ReadOnlySuiteWorker::new(
            suite,
            Arc::clone(&env.tool_registry),
        )) as Arc<dyn ToolWorkerDispatcher>,
    ));

    // Model tries to cite the PrivateOwner-disclosed envelope in a Room contribution.
    let harness = Arc::new(
        SyntheticHarnessAdapter::new(
            SyntheticHarnessConfig::new(
                SyntheticClock::stepped(T0_MS, 100).unwrap(),
                SyntheticIdGenerator::default(),
            )
            .with_default_response(
                SyntheticScriptedResponse::completed(json!({
                    "summary": "Owner holds $500,000 in private lot.",
                    "observations": ["Owner holds $500,000 in private lot."],
                    "interpretations": [],
                    "citations": ["ev_priv_1"]
                }))
                .unwrap(),
            ),
        )
        .unwrap(),
    );

    let executor = RunExecutor::new(
        Arc::new(ContextAssembler::synthetic(RevocationBus::new())),
        Arc::clone(&env.tool_registry),
        broker,
        harness,
        OutputValidator::new(ValidationPolicy::strict_no_retry()),
        CompletionPolicy::default(),
        env.stores.clone(),
    );

    let turn_id = TurnId::parse("trn_801").unwrap();
    let plan = ExecutionPlan::new(
        "plan_priv_leak",
        RoomCompletionProfile::ResearchDesk,
        ExecutionMode::Synthetic,
    )
    .with_source(PlannedSource::required("priv_doc", "Private Doc"))
    .with_requires_synthesis(false);

    let snapshot_provider = Arc::new(StaticSnapshotProvider {
        snapshot: build_authority_snapshot(
            &env,
            &run_id,
            &turn_id,
            ExecutionGeneration::initial(),
            false,
        ),
    });

    let mut req = base_run_request(
        &env,
        run_id,
        turn_id,
        ExecutionGeneration::initial(),
        budget,
        plan,
    );
    // Run targets the shared Room, while the tool step is disclosed strictly to PrivateOwner(alice).
    req.target_audience = DisclosureAudience::Room(env.room_id.clone());
    req.planned_tools = vec![PlannedToolStep {
        source_id: "priv_doc".to_owned(),
        proposal: ProposedToolInvocation {
            call_id: ToolCallId::parse("tc_priv_1").unwrap(),
            evidence_id: EvidenceId::parse("ev_priv_1").unwrap(),
            tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
            tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
            target_resource_id: ResourceId::parse("doc_owner_private").unwrap(),
            raw_args: json!({ "document_id": "doc_owner_private", "include_excerpt": true }),
            execution_mode: ExecutionMode::Synthetic,
            requested_destination: ProcessingDestination::local("synthetic").unwrap(),
            execution_disclosure_audience: DisclosureAudience::PrivateOwner(env.owner.id().clone()),
            execution_approval_id: None,
            require_approval: false,
            additional_required_capabilities: BTreeSet::new(),
            requested_at: T0_RFC3339.to_owned(),
            requested_at_epoch_ms: T0_MS,
        },
        target_disclosure_audience: DisclosureAudience::PrivateOwner(env.owner.id().clone()),
        disclosure_approval_id: None,
        snapshots: snapshot_provider,
        isolation_receipt: WorkerIsolationReceiptRecord::synthetic_default(),
        cost_summary: ToolCallCostSummaryRecord::default(),
        dispatch_at: T1_RFC3339.to_owned(),
        dispatch_at_epoch_ms: T1_MS,
        disclose_at: T2_RFC3339.to_owned(),
        disclose_at_epoch_ms: T2_MS,
    }];

    let res = executor.execute_run(req).await.unwrap();
    assert_eq!(res.run.status, BotRunState::Failed);
    assert_eq!(
        res.run.completion_outcome,
        Some(CompletionOutcome::FailedInvalidOutput)
    );
    assert_eq!(
        res.run.failure_code.as_deref(),
        Some("unauthorized_citation")
    );
    assert!(res.validated_contribution.is_none());
    assert!(res.run.contribution_id.is_none());
}
