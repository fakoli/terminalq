//! End-to-end TDD suite for the centralized `ToolBroker`:
//! - Argument canonicalization, schema validation and digest binding
//! - 6-layer fail-closed intersection authorization
//! - Pre-execution recheck immediately before worker dispatch (membership
//!   removal, policy/grant/service/manifest changes, invalidated/raced
//!   single-use approvals) emitting sanitized denied receipts with zero worker
//!   dispatch
//! - Pre-disclosure recheck preventing private-origin read results from
//!   publishing into a room without separate disclosure authorization (T308)

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;

use serde_json::{Value, json};
use terminalq_domain::approval::{
    ApprovalBinding, ApprovalBindingSpec, ApprovalDecisionKind, ApprovalId, ApprovalRequest,
    ApprovalStatus, CanonicalArgsDigest, DisclosureAudience, SINGLE_USE_MAX_USES,
};
use terminalq_domain::bot::{
    BotCapability, BotDefinition, BotDefinitionSpec, BotId, BotOutputType, BotVersion, HarnessId,
    ModelSelection, ProcessingDestination, ProcessingPolicy, RoomBotGrants, ToolId, ToolVersion,
};
use terminalq_domain::bot_run::{BotRunId, ExecutionGeneration, TurnId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::{PrincipalRole, ServiceScope};
use terminalq_domain::room::{ResourceId, Room, RoomId};
use terminalq_domain::room_policy::RoomStatus;
use terminalq_runtime::tools::{
    ApprovalVerificationError, ApprovalVerifier, AuthorityDenialReason, AuthoritySnapshot,
    AuthoritySnapshotProvider, BotAuthority, BrokerCheckPhase, BrokerDenialKind,
    BrokerExecutionOutcome, CacheStatus, DisclosureDenialReason, DisclosureOutcome,
    DispatchOutcome, DocumentRecord, EffectiveAuthority, EvidenceEnvelope, EvidenceId,
    EvidenceRecordStatus, EvidenceSourceKind, EvidenceStatusResolver, EvidenceVisibility,
    ExecutionMode, INITIAL_READONLY_TOOL_VERSION, InMemoryApprovalVerifier,
    InMemoryDocumentProvider, InMemoryEvidenceStatusResolver, InitiatingDelegation,
    InitiatingDelegationSpec, ProposedToolInvocation, QueueOutcome, ReadOnlySuiteWorker,
    ReadOnlyToolSuite, RoomAuthority, ServiceAuthority, ServiceBindingGrant,
    StaticPortfolioProvider, TOOL_ID_DETERMINISTIC_CALCULATE, TOOL_ID_DOCUMENT_RETRIEVE,
    TOOL_ID_PORTFOLIO_INSPECT, ToolBroker, ToolCallId, ToolCallStatus, ToolExecutionError,
    ToolGrant, ToolGrantSet, ToolInvocationRequest, ToolManifest, ToolManifestKey,
    ToolManifestRegistry, ToolWorkerDispatcher, VerifiedApproval, compute_canonical_args_digest,
    document_retrieve_manifest_spec, register_initial_readonly_manifests,
};

const T0_RFC3339: &str = "2026-01-10T09:00:00Z";
const T1_RFC3339: &str = "2026-01-10T09:00:05Z";
const T2_RFC3339: &str = "2026-01-10T09:00:10Z";
const T0_MS: u64 = 1_768_035_600_000;
const T1_MS: u64 = 1_768_035_605_000;
const T2_MS: u64 = 1_768_035_610_000;
const EXPIRES_MS: u64 = 1_768_036_500_000;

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

/// Counting wrapper around [`ReadOnlySuiteWorker`] that records dispatch count
/// and the exact JSON input delivered to the worker.
struct CountingWorker {
    inner: ReadOnlySuiteWorker,
    dispatch_count: AtomicUsize,
    observed_inputs: Mutex<Vec<Value>>,
}

impl CountingWorker {
    fn new(suite: Arc<ReadOnlyToolSuite>, registry: Arc<RwLock<ToolManifestRegistry>>) -> Self {
        Self {
            inner: ReadOnlySuiteWorker::new(suite, registry),
            dispatch_count: AtomicUsize::new(0),
            observed_inputs: Mutex::new(Vec::new()),
        }
    }

    fn dispatches(&self) -> usize {
        self.dispatch_count.load(Ordering::SeqCst)
    }

    fn observed_inputs(&self) -> Vec<Value> {
        self.observed_inputs.lock().unwrap().clone()
    }
}

impl ToolWorkerDispatcher for CountingWorker {
    fn dispatch(
        &self,
        manifest: &ToolManifest,
        request: &ToolInvocationRequest,
        effective_authority: &EffectiveAuthority,
    ) -> Result<EvidenceEnvelope, ToolExecutionError> {
        self.dispatch_count.fetch_add(1, Ordering::SeqCst);
        self.observed_inputs
            .lock()
            .unwrap()
            .push(request.input.clone());
        self.inner.dispatch(manifest, request, effective_authority)
    }
}

struct BrokerHarness {
    operator: Principal,
    owner: Principal,
    other_human: Principal,
    bot_p: Principal,
    room_id: RoomId,
    run_id: BotRunId,
    registry: Arc<RwLock<ToolManifestRegistry>>,
    verifier: Arc<InMemoryApprovalVerifier>,
    worker: Arc<CountingWorker>,
    broker: ToolBroker,
    snapshot: AuthoritySnapshot,
}

fn build_broker_harness() -> BrokerHarness {
    let operator = human("prn_operator", "Workspace Operator");
    let owner = human("prn_owner", "Desk Owner");
    let other_human = human("prn_guest", "Desk Guest");
    let bot_p = bot_principal("prn_bot_wire", "Night Wire Specialist");
    let bot_id = BotId::parse("bot_wire").unwrap();
    let room_id = RoomId::parse("rm_desk").unwrap();
    let turn_id = TurnId::parse("trn_10").unwrap();
    let run_id = BotRunId::parse("run_10").unwrap();
    let policy_rev = rev(1);

    let mut reg = ToolManifestRegistry::new();
    register_initial_readonly_manifests(&mut reg, &operator, T0_RFC3339).unwrap();
    let registry = Arc::new(RwLock::new(reg));

    let docs = vec![
        DocumentRecord {
            document_id: "doc_room_memo".to_owned(),
            title: "Room Desk Memo".to_owned(),
            source_name: "Desk Research Library".to_owned(),
            source_kind: EvidenceSourceKind::Document,
            locator: "synthetic://documents/doc_room_memo".to_owned(),
            excerpt: "Public desk commentary for room participants.".to_owned(),
            content_digest: DocumentRecord::digest_excerpt(
                "Public desk commentary for room participants.",
            ),
            observation_time: "2026-01-10T08:00:00Z".to_owned(),
            visibility: EvidenceVisibility::Room,
            revoked: false,
        },
        DocumentRecord {
            document_id: "doc_private_tax".to_owned(),
            title: "Owner Private Tax Lot Note".to_owned(),
            source_name: "Owner Private Vault".to_owned(),
            source_kind: EvidenceSourceKind::Document,
            locator: "synthetic://documents/doc_private_tax".to_owned(),
            excerpt: "Confidential owner tax lot schedule.".to_owned(),
            content_digest: DocumentRecord::digest_excerpt("Confidential owner tax lot schedule."),
            observation_time: "2026-01-10T08:00:00Z".to_owned(),
            visibility: EvidenceVisibility::PrivateOwner,
            revoked: false,
        },
    ];
    let doc_provider = Arc::new(InMemoryDocumentProvider::new(
        docs,
        CacheStatus::CacheHit,
        EvidenceVisibility::Room,
    ));
    let portfolio_provider = Arc::new(StaticPortfolioProvider::demo(
        "pf_owner_primary",
        "2026-01-10T08:30:00Z",
    ));
    let suite = Arc::new(ReadOnlyToolSuite::with_initial_tools(
        doc_provider,
        portfolio_provider,
    ));
    let worker = Arc::new(CountingWorker::new(suite, Arc::clone(&registry)));
    let verifier = Arc::new(InMemoryApprovalVerifier::new());
    let broker = ToolBroker::new(
        Arc::clone(&registry),
        Arc::clone(&verifier) as Arc<dyn terminalq_runtime::tools::ApprovalVerifier>,
        Arc::clone(&worker) as Arc<dyn ToolWorkerDispatcher>,
    );

    let all_caps = BTreeSet::from([
        BotCapability::ReadRoomContext,
        BotCapability::ReadDocuments,
        BotCapability::InspectPortfolio,
        BotCapability::DeterministicCalculation,
        BotCapability::PublishContribution,
    ]);
    let all_tools = BTreeSet::from([
        tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
        tool_id(TOOL_ID_PORTFOLIO_INSPECT),
        tool_id(TOOL_ID_DETERMINISTIC_CALCULATE),
    ]);
    let portfolio_scopes = BTreeSet::from([scope("portfolio.read")]);
    let local_policy = ProcessingPolicy::local_default();

    let delegation = InitiatingDelegation::new(InitiatingDelegationSpec {
        acting_bot_principal: bot_p.clone(),
        acting_bot_id: bot_id.clone(),
        acting_bot_version: BotVersion::initial(),
        initiating_user: owner.clone(),
        initiating_session_id: "sess_owner_10".to_owned(),
        initiating_role: PrincipalRole::Owner,
        room_id: room_id.clone(),
        turn_id,
        run_id: run_id.clone(),
        execution_generation: ExecutionGeneration::initial(),
        delegated_capabilities: all_caps.clone(),
        delegated_tools: all_tools.clone(),
        delegated_scopes: portfolio_scopes.clone(),
        processing_policy: local_policy.clone(),
        allow_room_disclosure: false,
        active: true,
    })
    .unwrap();

    let service = ServiceAuthority::new().with_binding(ServiceBindingGrant {
        service_id: "local_portfolio".to_owned(),
        owner_principal_id: owner.id().clone(),
        granted_scopes: portfolio_scopes.clone(),
        revoked: false,
        allow_room_disclosure: false,
    });

    let room = Room::new(
        room_id.clone(),
        &owner,
        vec![owner.id().clone(), bot_p.id().clone()],
    )
    .unwrap();
    let room_auth = RoomAuthority {
        room,
        status: RoomStatus::Active,
        policy_revision: policy_rev,
        bot_member_active: true,
        allowed_capabilities: all_caps.clone(),
        allowed_tools: all_tools.clone(),
        allowed_scopes: portfolio_scopes.clone(),
        processing_policy: local_policy.clone(),
        allow_private_data_disclosure: false,
    };

    let bot_def = BotDefinition::new(
        bot_id,
        BotVersion::initial(),
        &operator,
        BotDefinitionSpec {
            role: "Desk specialist".to_owned(),
            instructions: "Use brokered read-only tools only.".to_owned(),
            harness: HarnessId::parse("synthetic").unwrap(),
            model_selection: ModelSelection::new("local_anvil", "synthetic-v1").unwrap(),
            declared_capabilities: all_caps.clone(),
            required_tools: all_tools.clone(),
            supported_output_types: BTreeSet::from([BotOutputType::Contribution]),
            processing_policy: local_policy.clone(),
        },
    )
    .unwrap();
    let room_grants = RoomBotGrants::new(
        room_id.clone(),
        policy_rev,
        all_caps,
        all_tools,
        BTreeSet::from([BotOutputType::Contribution]),
        local_policy,
    );
    let bot_auth = BotAuthority {
        definition: bot_def,
        enabled: true,
        room_grants,
        allowed_scopes: portfolio_scopes.clone(),
        allow_room_disclosure: false,
    };

    let v1 = BTreeSet::from([tool_ver(INITIAL_READONLY_TOOL_VERSION)]);
    let dests = BTreeSet::from(["local_anvil".to_owned(), "synthetic".to_owned()]);
    let tool_grants = ToolGrantSet::new()
        .with_grant(ToolGrant {
            tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
            allowed_versions: v1.clone(),
            granted_scopes: BTreeSet::new(),
            allowed_destinations: dests.clone(),
            allow_room_disclosure: false,
        })
        .with_grant(ToolGrant {
            tool_id: tool_id(TOOL_ID_PORTFOLIO_INSPECT),
            allowed_versions: v1.clone(),
            granted_scopes: portfolio_scopes,
            allowed_destinations: dests.clone(),
            allow_room_disclosure: false,
        })
        .with_grant(ToolGrant {
            tool_id: tool_id(TOOL_ID_DETERMINISTIC_CALCULATE),
            allowed_versions: v1,
            granted_scopes: BTreeSet::new(),
            allowed_destinations: dests,
            allow_room_disclosure: false,
        });

    let snapshot = AuthoritySnapshot {
        delegation,
        active_run_generation: ExecutionGeneration::initial(),
        service,
        room: room_auth,
        bot: bot_auth,
        tool_grants,
    };

    BrokerHarness {
        operator,
        owner,
        other_human,
        bot_p,
        room_id,
        run_id,
        registry,
        verifier,
        worker,
        broker,
        snapshot,
    }
}

fn approve_invocation(
    h: &BrokerHarness,
    approval_id: &str,
    tool: &str,
    digest: &CanonicalArgsDigest,
    target: &ResourceId,
    audience: DisclosureAudience,
    policy_rev: Revision,
) -> ApprovalId {
    let id = ApprovalId::parse(approval_id).unwrap();
    let binding = ApprovalBinding::new(ApprovalBindingSpec {
        tool_id: tool_id(tool),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        canonical_args_digest: digest.clone(),
        target: target.clone(),
        acting_principal: h.owner.id().clone(),
        disclosure_audience: audience,
        destination: ProcessingDestination::local_default(),
        expires_at_epoch_ms: EXPIRES_MS,
        policy_revision: policy_rev,
        max_uses: SINGLE_USE_MAX_USES,
    })
    .unwrap();
    let mut req =
        ApprovalRequest::new(id.clone(), h.run_id.clone(), binding, T0_MS - 1_000).unwrap();
    req.apply_decision(
        &h.owner,
        ApprovalDecisionKind::Approve,
        T0_MS - 500,
        policy_rev,
    )
    .unwrap();
    h.verifier.insert(req, None).unwrap();
    id
}

fn portfolio_proposal(
    call_id: &str,
    evidence_id: &str,
    raw_args: Value,
    approval_id: Option<ApprovalId>,
    owner_id: &PrincipalId,
) -> ProposedToolInvocation {
    ProposedToolInvocation {
        call_id: ToolCallId::parse(call_id).unwrap(),
        evidence_id: EvidenceId::parse(evidence_id).unwrap(),
        tool_id: tool_id(TOOL_ID_PORTFOLIO_INSPECT),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        target_resource_id: ResourceId::parse("res_pf_owner_primary").unwrap(),
        raw_args,
        execution_mode: ExecutionMode::Synthetic,
        requested_destination: ProcessingDestination::local_default(),
        execution_disclosure_audience: DisclosureAudience::PrivateOwner(owner_id.clone()),
        execution_approval_id: approval_id,
        require_approval: false,
        additional_required_capabilities: BTreeSet::new(),
        requested_at: T0_RFC3339.to_owned(),
        requested_at_epoch_ms: T0_MS,
    }
}

#[test]
fn broker_canonicalizes_args_validates_schema_and_sanitizes_secret_bearing_rejections() {
    let h = build_broker_harness();

    // Unsorted keys match the digest computed from sorted keys.
    let sorted_args = json!({
        "include_cash": false,
        "portfolio_id": "pf_owner_primary",
        "symbols": ["NVDA"]
    });
    let unsorted_args = json!({
        "symbols": ["NVDA"],
        "portfolio_id": "pf_owner_primary",
        "include_cash": false
    });
    let expected_digest = compute_canonical_args_digest(&sorted_args).unwrap();
    let target = ResourceId::parse("res_pf_owner_primary").unwrap();
    let appr_id = approve_invocation(
        &h,
        "apr_canon_1",
        TOOL_ID_PORTFOLIO_INSPECT,
        &expected_digest,
        &target,
        DisclosureAudience::PrivateOwner(h.owner.id().clone()),
        rev(1),
    );

    let proposal = portfolio_proposal(
        "tc_canon_1",
        "ev_canon_1",
        unsorted_args,
        Some(appr_id),
        h.owner.id(),
    );

    let queued = match h.broker.queue_invocation(proposal, &h.snapshot) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("expected queue to succeed, got denied: {d}"),
    };
    assert_eq!(queued.canonical_args().digest(), &expected_digest);
    assert!(queued.receipt().is_sanitized());

    let executed = match h
        .broker
        .dispatch_queued(queued, &h.snapshot, T1_RFC3339, T1_MS)
    {
        DispatchOutcome::Executed(exec) => *exec,
        other => panic!("expected dispatch to succeed, got {other:?}"),
    };
    assert_eq!(h.worker.dispatches(), 1);
    assert_eq!(
        serde_json::to_string(&h.worker.observed_inputs()[0]).unwrap(),
        r#"{"include_cash":false,"portfolio_id":"pf_owner_primary","symbols":["NVDA"]}"#
    );
    assert!(executed.receipt().is_sanitized());

    // Malformed proposal carrying secret values and personal paths is rejected
    // fail-closed and produces a completely sanitized denied receipt.
    let secret_proposal = portfolio_proposal(
        "tc_secret_reject",
        "ev_secret_reject",
        json!({
            "portfolio_id": "pf_owner_primary",
            "api_key": "sk-live-secret-999999",
            "home_path": "/home/alice/private.pem"
        }),
        None,
        h.owner.id(),
    );
    let denial = match h.broker.queue_invocation(secret_proposal, &h.snapshot) {
        QueueOutcome::Denied(d) => *d,
        QueueOutcome::Queued(_) => panic!("unknown extra properties must fail closed"),
    };
    assert_eq!(denial.phase, BrokerCheckPhase::Queueing);
    assert_eq!(denial.receipt.status, ToolCallStatus::Denied);
    assert!(denial.receipt.is_sanitized());
    assert!(denial.receipt.evidence_ids.is_empty());
    let serialized = format!("{:?}", denial.receipt);
    assert!(!serialized.contains("sk-live-secret-999999"));
    assert!(!serialized.contains("/home/alice/private.pem"));
    assert!(!serialized.contains("api_key"));
    // Sensitive-marker unknown tool_id (e.g. "api_key_reader") must STILL yield
    // a sanitized denied receipt with tool_id redacted in safe_input_summary.
    let sensitive_tool_proposal = ProposedToolInvocation {
        call_id: ToolCallId::parse("tc_sensitive_tool").unwrap(),
        evidence_id: EvidenceId::parse("ev_sensitive_tool").unwrap(),
        tool_id: tool_id("api_key_reader"),
        tool_version: tool_ver("1.0.0"),
        target_resource_id: ResourceId::parse("res_any").unwrap(),
        raw_args: json!({ "query": "hello" }),
        execution_mode: ExecutionMode::Synthetic,
        requested_destination: ProcessingDestination::local_default(),
        execution_disclosure_audience: DisclosureAudience::Room(h.room_id.clone()),
        execution_approval_id: None,
        require_approval: false,
        additional_required_capabilities: BTreeSet::new(),
        requested_at: T0_RFC3339.to_owned(),
        requested_at_epoch_ms: T0_MS,
    };
    let sensitive_denial = match h
        .broker
        .queue_invocation(sensitive_tool_proposal, &h.snapshot)
    {
        QueueOutcome::Denied(d) => *d,
        QueueOutcome::Queued(_) => panic!("unknown sensitive tool_id must fail closed"),
    };
    assert!(
        sensitive_denial.receipt.is_sanitized(),
        "receipt with sensitive-marker tool_id must pass is_sanitized()"
    );
    assert!(
        sensitive_denial
            .receipt
            .safe_input_summary
            .contains("[redacted]"),
        "sensitive-marker tool_id must be redacted in safe_input_summary"
    );
    assert!(
        !sensitive_denial
            .receipt
            .safe_input_summary
            .contains("api_key")
    );
    assert_eq!(h.worker.dispatches(), 1);
}

#[test]
fn broker_rejects_unknown_unapproved_and_disabled_manifests_fail_closed() {
    let h = build_broker_harness();

    // Stage an unapproved version 2.0.0 of document_retrieve.
    let mut spec_v2 = document_retrieve_manifest_spec();
    spec_v2.version = tool_ver("2.0.0");
    h.registry
        .write()
        .unwrap()
        .register_unapproved(&h.owner, spec_v2, T0_RFC3339)
        .unwrap();

    // Disable an approved version 1.0.0 of deterministic_calculate.
    let calc_key = ToolManifestKey::parse(
        TOOL_ID_DETERMINISTIC_CALCULATE,
        INITIAL_READONLY_TOOL_VERSION,
    )
    .unwrap();
    h.registry
        .write()
        .unwrap()
        .disable(
            &h.operator,
            &calc_key,
            rev(1),
            "operator maintenance window",
            T0_RFC3339,
        )
        .unwrap();

    for (call_id, tid, ver, expected_code) in [
        (
            "tc_unknown",
            "nonexistent_tool",
            "1.0.0",
            "manifest_unknown_tool_version",
        ),
        (
            "tc_unapproved",
            TOOL_ID_DOCUMENT_RETRIEVE,
            "2.0.0",
            "manifest_unapproved_tool_version",
        ),
        (
            "tc_disabled",
            TOOL_ID_DETERMINISTIC_CALCULATE,
            INITIAL_READONLY_TOOL_VERSION,
            "manifest_disabled_tool_version",
        ),
    ] {
        let prop = ProposedToolInvocation {
            call_id: ToolCallId::parse(call_id).unwrap(),
            evidence_id: EvidenceId::parse(format!("ev_{call_id}")).unwrap(),
            tool_id: tool_id(tid),
            tool_version: tool_ver(ver),
            target_resource_id: ResourceId::parse("res_doc_1").unwrap(),
            raw_args: json!({ "document_id": "doc_room_memo" }),
            execution_mode: ExecutionMode::Synthetic,
            requested_destination: ProcessingDestination::local_default(),
            execution_disclosure_audience: DisclosureAudience::Room(h.room_id.clone()),
            execution_approval_id: None,
            require_approval: false,
            additional_required_capabilities: BTreeSet::new(),
            requested_at: T0_RFC3339.to_owned(),
            requested_at_epoch_ms: T0_MS,
        };
        let denial = match h.broker.queue_invocation(prop, &h.snapshot) {
            QueueOutcome::Denied(d) => *d,
            QueueOutcome::Queued(_) => panic!("{call_id} must fail closed"),
        };
        assert_eq!(denial.kind.code(), expected_code);
        assert!(denial.receipt.is_sanitized());
    }
    assert_eq!(h.worker.dispatches(), 0);
}

#[test]
fn pre_execution_recheck_refuses_dispatch_on_membership_policy_service_manifest_or_approval_change()
{
    let target = ResourceId::parse("res_pf_owner_primary").unwrap();
    let args = json!({ "portfolio_id": "pf_owner_primary" });
    let digest = compute_canonical_args_digest(&args).unwrap();

    // Case 1: Initiating user removed from room between queueing and execution.
    {
        let h = build_broker_harness();
        let appr = approve_invocation(
            &h,
            "apr_mem_removed",
            TOOL_ID_PORTFOLIO_INSPECT,
            &digest,
            &target,
            DisclosureAudience::PrivateOwner(h.owner.id().clone()),
            rev(1),
        );
        let queued = match h.broker.queue_invocation(
            portfolio_proposal(
                "tc_mem_1",
                "ev_mem_1",
                args.clone(),
                Some(appr.clone()),
                h.owner.id(),
            ),
            &h.snapshot,
        ) {
            QueueOutcome::Queued(q) => *q,
            QueueOutcome::Denied(d) => panic!("queueing failed unexpectedly: {d}"),
        };

        let mut live = h.snapshot.clone();
        live.room.room = Room::new(
            h.room_id.clone(),
            &h.other_human,
            vec![h.bot_p.id().clone()],
        )
        .unwrap();

        let denial = match h.broker.dispatch_queued(queued, &live, T1_RFC3339, T1_MS) {
            DispatchOutcome::Denied(d) => *d,
            other => panic!("expected PreExecutionRecheck denial, got {other:?}"),
        };
        assert_eq!(denial.phase, BrokerCheckPhase::PreExecutionRecheck);
        assert_eq!(denial.receipt.status, ToolCallStatus::Denied);
        assert_eq!(
            denial.receipt.denial_phase,
            Some(BrokerCheckPhase::PreExecutionRecheck)
        );
        assert_eq!(
            denial.kind.code(),
            AuthorityDenialReason::InitiatingUserNotRoomMember.as_str()
        );
        assert!(denial.receipt.is_sanitized());
        assert_eq!(
            h.worker.dispatches(),
            0,
            "worker must never execute on denied recheck"
        );
        assert_eq!(
            h.verifier.inspect_status(&appr).unwrap(),
            Some((ApprovalStatus::Approved, 0)),
            "failed membership check must not consume the single-use approval"
        );
    }

    // Case 2: Room policy revision changes between queueing and execution.
    {
        let h = build_broker_harness();
        let appr = approve_invocation(
            &h,
            "apr_rev_bump",
            TOOL_ID_PORTFOLIO_INSPECT,
            &digest,
            &target,
            DisclosureAudience::PrivateOwner(h.owner.id().clone()),
            rev(1),
        );
        let queued = match h.broker.queue_invocation(
            portfolio_proposal(
                "tc_rev_1",
                "ev_rev_1",
                args.clone(),
                Some(appr),
                h.owner.id(),
            ),
            &h.snapshot,
        ) {
            QueueOutcome::Queued(q) => *q,
            QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
        };
        let mut live = h.snapshot.clone();
        live.room.policy_revision = rev(2);
        let denial = match h.broker.dispatch_queued(queued, &live, T1_RFC3339, T1_MS) {
            DispatchOutcome::Denied(d) => *d,
            other => panic!("expected policy revision denial, got {other:?}"),
        };
        assert_eq!(denial.phase, BrokerCheckPhase::PreExecutionRecheck);
        assert_eq!(
            denial.kind.code(),
            AuthorityDenialReason::PolicyRevisionMismatch.as_str()
        );
        assert!(denial.receipt.is_sanitized());
        assert_eq!(h.worker.dispatches(), 0);
    }

    // Case 3: Service binding revoked between queueing and execution.
    {
        let h = build_broker_harness();
        let appr = approve_invocation(
            &h,
            "apr_svc_rev",
            TOOL_ID_PORTFOLIO_INSPECT,
            &digest,
            &target,
            DisclosureAudience::PrivateOwner(h.owner.id().clone()),
            rev(1),
        );
        let queued = match h.broker.queue_invocation(
            portfolio_proposal(
                "tc_svc_1",
                "ev_svc_1",
                args.clone(),
                Some(appr),
                h.owner.id(),
            ),
            &h.snapshot,
        ) {
            QueueOutcome::Queued(q) => *q,
            QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
        };
        let mut live = h.snapshot.clone();
        live.service.revoke("local_portfolio");
        let denial = match h.broker.dispatch_queued(queued, &live, T1_RFC3339, T1_MS) {
            DispatchOutcome::Denied(d) => *d,
            other => panic!("expected service revocation denial, got {other:?}"),
        };
        assert_eq!(
            denial.kind.code(),
            AuthorityDenialReason::ServiceBindingRevoked.as_str()
        );
        assert!(denial.receipt.is_sanitized());
        assert_eq!(h.worker.dispatches(), 0);
    }

    // Case 4: Approval cancelled / revoked / expired between queueing and execution.
    for (case_name, invalidate_mode, expected_code) in [
        ("cancelled", 0u8, "approval_cancelled"),
        ("revoked", 1u8, "approval_revoked"),
        ("expired", 2u8, "approval_expired"),
    ] {
        let h = build_broker_harness();
        let appr = approve_invocation(
            &h,
            &format!("apr_{case_name}"),
            TOOL_ID_PORTFOLIO_INSPECT,
            &digest,
            &target,
            DisclosureAudience::PrivateOwner(h.owner.id().clone()),
            rev(1),
        );
        let queued = match h.broker.queue_invocation(
            portfolio_proposal(
                &format!("tc_{case_name}"),
                &format!("ev_{case_name}"),
                args.clone(),
                Some(appr.clone()),
                h.owner.id(),
            ),
            &h.snapshot,
        ) {
            QueueOutcome::Queued(q) => *q,
            QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
        };

        let (dispatch_rfc, dispatch_ms) = match invalidate_mode {
            0 => {
                h.verifier.cancel(&appr).unwrap();
                (T1_RFC3339, T1_MS)
            }
            1 => {
                h.verifier.revoke(&appr).unwrap();
                (T1_RFC3339, T1_MS)
            }
            _ => ("2026-01-10T09:15:01Z", EXPIRES_MS + 1_000),
        };

        let denial = match h
            .broker
            .dispatch_queued(queued, &h.snapshot, dispatch_rfc, dispatch_ms)
        {
            DispatchOutcome::Denied(d) => *d,
            other => panic!("expected approval invalidation denial for {case_name}, got {other:?}"),
        };
        assert_eq!(denial.phase, BrokerCheckPhase::PreExecutionRecheck);
        assert_eq!(denial.kind.code(), expected_code);
        assert!(denial.receipt.is_sanitized());
        assert_eq!(h.worker.dispatches(), 0);
    }

    // Case 5: Operator disables tool manifest between queueing and execution.
    {
        let h = build_broker_harness();
        let appr = approve_invocation(
            &h,
            "apr_manifest_dis",
            TOOL_ID_PORTFOLIO_INSPECT,
            &digest,
            &target,
            DisclosureAudience::PrivateOwner(h.owner.id().clone()),
            rev(1),
        );
        let queued = match h.broker.queue_invocation(
            portfolio_proposal(
                "tc_man_dis",
                "ev_man_dis",
                args.clone(),
                Some(appr),
                h.owner.id(),
            ),
            &h.snapshot,
        ) {
            QueueOutcome::Queued(q) => *q,
            QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
        };

        let key = ToolManifestKey::parse(TOOL_ID_PORTFOLIO_INSPECT, INITIAL_READONLY_TOOL_VERSION)
            .unwrap();
        h.registry
            .write()
            .unwrap()
            .disable(
                &h.operator,
                &key,
                rev(1),
                "operator emergency pause",
                T1_RFC3339,
            )
            .unwrap();

        let denial = match h
            .broker
            .dispatch_queued(queued, &h.snapshot, T1_RFC3339, T1_MS)
        {
            DispatchOutcome::Denied(d) => *d,
            other => panic!("expected disabled manifest denial, got {other:?}"),
        };
        assert_eq!(denial.phase, BrokerCheckPhase::PreExecutionRecheck);
        assert_eq!(denial.kind.code(), "manifest_disabled_tool_version");
        assert!(denial.receipt.is_sanitized());
        assert_eq!(h.worker.dispatches(), 0);
    }

    // Case 6: Stale execution generation, mismatched delegation attribution,
    // RFC 3339 vs epoch_ms mismatch, and backwards clock all fail closed with
    // properly attributed, monotonic sanitized receipts.
    {
        let h = build_broker_harness();
        let appr = approve_invocation(
            &h,
            "apr_gen_stale",
            TOOL_ID_PORTFOLIO_INSPECT,
            &digest,
            &target,
            DisclosureAudience::PrivateOwner(h.owner.id().clone()),
            rev(1),
        );
        let queued = match h.broker.queue_invocation(
            portfolio_proposal(
                "tc_gen_1",
                "ev_gen_1",
                args.clone(),
                Some(appr.clone()),
                h.owner.id(),
            ),
            &h.snapshot,
        ) {
            QueueOutcome::Queued(q) => *q,
            QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
        };
        let mut live = h.snapshot.clone();
        live.active_run_generation = ExecutionGeneration::new(2).unwrap();
        let denial = match h.broker.dispatch_queued(queued, &live, T1_RFC3339, T1_MS) {
            DispatchOutcome::Denied(d) => *d,
            other => panic!("expected stale generation denial, got {other:?}"),
        };
        assert_eq!(
            denial.kind.code(),
            AuthorityDenialReason::StaleExecutionGeneration.as_str()
        );
        assert!(denial.receipt.is_sanitized());
        assert_eq!(h.worker.dispatches(), 0);

        // Mismatched delegation in live_snapshot must attribute the denial
        // receipt to the queued invocation, NOT the mismatched live delegation.
        let queued_mismatch = match h.broker.queue_invocation(
            portfolio_proposal(
                "tc_mismatch_1",
                "ev_mismatch_1",
                args.clone(),
                Some(appr.clone()),
                h.owner.id(),
            ),
            &h.snapshot,
        ) {
            QueueOutcome::Queued(q) => *q,
            QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
        };
        let mut swapped = h.snapshot.clone();
        swapped.delegation = InitiatingDelegation::new(InitiatingDelegationSpec {
            acting_bot_principal: h.bot_p.clone(),
            acting_bot_id: BotId::parse("bot_other").unwrap(),
            acting_bot_version: BotVersion::new(2).unwrap(),
            initiating_user: h.owner.clone(),
            initiating_session_id: "sess_other".to_owned(),
            initiating_role: PrincipalRole::Owner,
            room_id: RoomId::parse("rm_other").unwrap(),
            turn_id: TurnId::parse("trn_other").unwrap(),
            run_id: BotRunId::parse("run_other").unwrap(),
            execution_generation: ExecutionGeneration::new(9).unwrap(),
            delegated_capabilities: h.snapshot.delegation.delegated_capabilities().clone(),
            delegated_tools: h.snapshot.delegation.delegated_tools().clone(),
            delegated_scopes: h.snapshot.delegation.delegated_scopes().clone(),
            processing_policy: ProcessingPolicy::local_default(),
            allow_room_disclosure: false,
            active: true,
        })
        .unwrap();
        let mismatch_denial =
            match h
                .broker
                .dispatch_queued(queued_mismatch, &swapped, T1_RFC3339, T1_MS)
            {
                DispatchOutcome::Denied(d) => *d,
                other => panic!("expected delegation mismatch denial, got {other:?}"),
            };
        assert_eq!(mismatch_denial.receipt.run_id, h.run_id);
        assert_eq!(mismatch_denial.receipt.room_id, h.room_id);
        assert_eq!(
            mismatch_denial.receipt.bot_id,
            BotId::parse("bot_wire").unwrap()
        );
        assert_eq!(mismatch_denial.receipt.bot_version, BotVersion::initial());
        assert_eq!(
            mismatch_denial.receipt.execution_generation,
            ExecutionGeneration::initial()
        );
        assert!(mismatch_denial.receipt.is_sanitized());

        // Backwards clock at dispatch fails closed and keeps completed_at >= requested_at.
        let queued_backwards = match h.broker.queue_invocation(
            portfolio_proposal(
                "tc_backwards_1",
                "ev_backwards_1",
                args.clone(),
                Some(appr.clone()),
                h.owner.id(),
            ),
            &h.snapshot,
        ) {
            QueueOutcome::Queued(q) => *q,
            QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
        };
        let backwards_denial = match h.broker.dispatch_queued(
            queued_backwards,
            &h.snapshot,
            "2026-01-10T08:59:59Z",
            T0_MS - 1_000,
        ) {
            DispatchOutcome::Denied(d) => *d,
            other => panic!("expected backwards clock denial, got {other:?}"),
        };
        assert_eq!(backwards_denial.kind.code(), "invalid_timestamp");
        assert_eq!(
            backwards_denial.receipt.completed_at.as_deref(),
            Some(T0_RFC3339),
            "invalid dispatch timestamp must fall back monotonically to requested_at"
        );
        assert!(backwards_denial.receipt.is_sanitized());

        // RFC 3339 vs epoch_ms disagreement fails closed.
        let queued_ts_skew = match h.broker.queue_invocation(
            portfolio_proposal(
                "tc_ts_skew_1",
                "ev_ts_skew_1",
                args,
                Some(appr),
                h.owner.id(),
            ),
            &h.snapshot,
        ) {
            QueueOutcome::Queued(q) => *q,
            QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
        };
        let skew_denial = match h.broker.dispatch_queued(
            queued_ts_skew,
            &h.snapshot,
            T1_RFC3339,
            T0_MS, // disagrees with T1_RFC3339
        ) {
            DispatchOutcome::Denied(d) => *d,
            other => panic!("expected RFC3339/epoch_ms mismatch denial, got {other:?}"),
        };
        assert_eq!(skew_denial.kind.code(), "invalid_timestamp");
        assert_eq!(
            skew_denial.receipt.completed_at.as_deref(),
            Some(T0_RFC3339)
        );
        assert_eq!(h.worker.dispatches(), 0);
    }
}

#[test]
fn concurrent_dispatch_race_consumes_single_use_approval_at_most_once() {
    let h = Arc::new(build_broker_harness());
    let target = ResourceId::parse("res_pf_owner_primary").unwrap();
    let args = json!({ "portfolio_id": "pf_owner_primary" });
    let digest = compute_canonical_args_digest(&args).unwrap();
    let appr = approve_invocation(
        &h,
        "apr_race_1",
        TOOL_ID_PORTFOLIO_INSPECT,
        &digest,
        &target,
        DisclosureAudience::PrivateOwner(h.owner.id().clone()),
        rev(1),
    );

    let mut queued_items = Vec::new();
    for idx in 0..8 {
        let prop = portfolio_proposal(
            &format!("tc_race_{idx}"),
            &format!("ev_race_{idx}"),
            args.clone(),
            Some(appr.clone()),
            h.owner.id(),
        );
        match h.broker.queue_invocation(prop, &h.snapshot) {
            QueueOutcome::Queued(q) => queued_items.push(*q),
            QueueOutcome::Denied(d) => panic!("queue {idx} should succeed pre-consumption: {d}"),
        }
    }

    let mut handles = Vec::new();
    for queued in queued_items {
        let h_clone = Arc::clone(&h);
        handles.push(thread::spawn(move || {
            h_clone
                .broker
                .dispatch_queued(queued, &h_clone.snapshot, T1_RFC3339, T1_MS)
        }));
    }

    let mut succeeded = 0usize;
    let mut denied = 0usize;
    for handle in handles {
        match handle.join().unwrap() {
            DispatchOutcome::Executed(_) => succeeded += 1,
            DispatchOutcome::Denied(d) => {
                assert_eq!(d.phase, BrokerCheckPhase::PreExecutionRecheck);
                assert_eq!(d.kind.code(), "approval_allowance_exhausted");
                assert!(d.receipt.is_sanitized());
                denied += 1;
            }
            DispatchOutcome::WorkerFailed { error, .. } => {
                panic!("unexpected worker error in race test: {error}")
            }
        }
    }

    assert_eq!(
        succeeded, 1,
        "single-use approval must allow strictly one execution"
    );
    assert_eq!(denied, 7);
    assert_eq!(h.worker.dispatches(), 1);
    assert_eq!(
        h.verifier.inspect_status(&appr).unwrap(),
        Some((ApprovalStatus::Consumed, 1))
    );
}

#[test]
fn pre_disclosure_recheck_prevents_publishing_private_read_to_room_without_separate_authorization()
{
    let mut h = build_broker_harness();
    let target = ResourceId::parse("res_pf_owner_primary").unwrap();
    let args = json!({ "portfolio_id": "pf_owner_primary" });
    let digest = compute_canonical_args_digest(&args).unwrap();
    let exec_appr = approve_invocation(
        &h,
        "apr_pf_read",
        TOOL_ID_PORTFOLIO_INSPECT,
        &digest,
        &target,
        DisclosureAudience::PrivateOwner(h.owner.id().clone()),
        rev(1),
    );

    let queued = match h.broker.queue_invocation(
        portfolio_proposal(
            "tc_pf_priv",
            "ev_pf_priv",
            args,
            Some(exec_appr.clone()),
            h.owner.id(),
        ),
        &h.snapshot,
    ) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("queueing private read failed: {d}"),
    };

    let executed = match h
        .broker
        .dispatch_queued(queued, &h.snapshot, T1_RFC3339, T1_MS)
    {
        DispatchOutcome::Executed(exec) => *exec,
        other => panic!("expected private portfolio execution to succeed, got {other:?}"),
    };
    assert_eq!(executed.visibility(), EvidenceVisibility::PrivateOwner);

    // 1. Attempting to publish private data to the room with read-only permission fails closed.
    let room_denial = match h.broker.authorize_disclosure(
        &executed,
        DisclosureAudience::Room(h.room_id.clone()),
        None,
        &h.snapshot,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Denied(d) => *d,
        DisclosureOutcome::Disclosed(_) => {
            panic!(
                "private read must NEVER publish to a room without separate disclosure authority"
            )
        }
    };
    assert_eq!(room_denial.phase, BrokerCheckPhase::PreDisclosureRecheck);
    assert_eq!(room_denial.receipt.status, ToolCallStatus::Denied);
    assert!(room_denial.receipt.evidence_ids.is_empty());
    assert!(room_denial.receipt.is_sanitized());
    let denial_debug = format!("{:?}", room_denial.receipt);
    assert!(
        !denial_debug.contains("NVDA"),
        "denied room receipt must not leak holdings"
    );
    assert!(matches!(
        room_denial.kind,
        BrokerDenialKind::Disclosure(ref d)
            if d.reason == DisclosureDenialReason::DelegationDisclosureDenied
    ));

    // 2. Owner can still receive their own private result under PrivateOwner audience.
    let owner_result = match h.broker.authorize_disclosure(
        &executed,
        DisclosureAudience::PrivateOwner(h.owner.id().clone()),
        None,
        &h.snapshot,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Disclosed(res) => *res,
        DisclosureOutcome::Denied(d) => panic!("owner private access should succeed: {d}"),
    };
    assert_eq!(
        owner_result.envelope.visibility,
        EvidenceVisibility::PrivateOwner
    );
    assert!(owner_result.envelope.output["holdings"].is_array());
    assert!(owner_result.receipt.is_sanitized());

    // 3. Even after enabling all policy disclosure layers, reusing exec_appr fails closed.
    h.snapshot.delegation.set_allow_room_disclosure(true);
    h.snapshot.room.allow_private_data_disclosure = true;
    h.snapshot.bot.allow_room_disclosure = true;
    h.snapshot
        .tool_grants
        .get_mut(&tool_id(TOOL_ID_PORTFOLIO_INSPECT))
        .unwrap()
        .allow_room_disclosure = true;
    h.snapshot
        .service
        .get_mut("local_portfolio")
        .unwrap()
        .allow_room_disclosure = true;

    let reuse_denial = match h.broker.authorize_disclosure(
        &executed,
        DisclosureAudience::Room(h.room_id.clone()),
        Some(exec_appr),
        &h.snapshot,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Denied(d) => *d,
        DisclosureOutcome::Disclosed(_) => {
            panic!("reusing read approval for room disclosure must fail closed")
        }
    };
    assert_eq!(
        reuse_denial.kind.code(),
        DisclosureDenialReason::DisclosureApprovalMustBeSeparate.as_str()
    );

    // 4. Separate human disclosure approval bound to DisclosureAudience::Room succeeds once.
    let disc_appr = approve_invocation(
        &h,
        "apr_pf_disclose_room",
        TOOL_ID_PORTFOLIO_INSPECT,
        &digest,
        &target,
        DisclosureAudience::Room(h.room_id.clone()),
        rev(1),
    );
    let room_result = match h.broker.authorize_disclosure(
        &executed,
        DisclosureAudience::Room(h.room_id.clone()),
        Some(disc_appr.clone()),
        &h.snapshot,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Disclosed(res) => *res,
        DisclosureOutcome::Denied(d) => {
            panic!("separate disclosure authorization must allow room publication: {d}")
        }
    };
    assert_eq!(
        room_result.disclosure.target_audience,
        DisclosureAudience::Room(h.room_id.clone())
    );
    assert_eq!(
        room_result.receipt.disclosure_approval_id,
        Some(disc_appr.clone())
    );
    assert!(room_result.receipt.is_sanitized());

    // 5. Replaying the single-use disclosure approval fails closed.
    let replay_denial = match h.broker.authorize_disclosure(
        &executed,
        DisclosureAudience::Room(h.room_id.clone()),
        Some(disc_appr),
        &h.snapshot,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Denied(d) => *d,
        DisclosureOutcome::Disclosed(_) => {
            panic!("replaying single-use disclosure approval must fail")
        }
    };
    assert_eq!(replay_denial.kind.code(), "approval_allowance_exhausted");
}

#[test]
fn private_document_and_private_derived_calculation_also_require_separate_room_disclosure() {
    let h = build_broker_harness();

    // 1. document_retrieve has approval_required=false for read, yet returning a
    // PrivateOwner document MUST block room disclosure without separate approval.
    let private_doc_prop = ProposedToolInvocation {
        call_id: ToolCallId::parse("tc_priv_doc").unwrap(),
        evidence_id: EvidenceId::parse("ev_priv_doc").unwrap(),
        tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        target_resource_id: ResourceId::parse("res_doc_private_tax").unwrap(),
        raw_args: json!({ "document_id": "doc_private_tax" }),
        execution_mode: ExecutionMode::Synthetic,
        requested_destination: ProcessingDestination::local_default(),
        execution_disclosure_audience: DisclosureAudience::PrivateOwner(h.owner.id().clone()),
        execution_approval_id: None,
        require_approval: false,
        additional_required_capabilities: BTreeSet::new(),
        requested_at: T0_RFC3339.to_owned(),
        requested_at_epoch_ms: T0_MS,
    };
    let queued = match h.broker.queue_invocation(private_doc_prop, &h.snapshot) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("read-only doc queue failed: {d}"),
    };
    let executed = match h
        .broker
        .dispatch_queued(queued, &h.snapshot, T1_RFC3339, T1_MS)
    {
        DispatchOutcome::Executed(e) => *e,
        other => panic!("expected private doc read to execute, got {other:?}"),
    };
    assert_eq!(executed.visibility(), EvidenceVisibility::PrivateOwner);

    match h.broker.authorize_disclosure(
        &executed,
        DisclosureAudience::Room(h.room_id.clone()),
        None,
        &h.snapshot,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Denied(d) => {
            assert_eq!(d.phase, BrokerCheckPhase::PreDisclosureRecheck);
            assert!(d.receipt.is_sanitized());
        }
        DisclosureOutcome::Disclosed(_) => {
            panic!("PrivateOwner document must not disclose to room without separate authorization")
        }
    }

    // 2. Room-scoped document discloses to the room smoothly when membership holds.
    struct StaticProvider(AuthoritySnapshot);
    impl AuthoritySnapshotProvider for StaticProvider {
        fn snapshot_for(&self, _phase: BrokerCheckPhase) -> AuthoritySnapshot {
            self.0.clone()
        }
    }

    let room_doc_prop = ProposedToolInvocation {
        call_id: ToolCallId::parse("tc_room_doc").unwrap(),
        evidence_id: EvidenceId::parse("ev_room_doc").unwrap(),
        tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        target_resource_id: ResourceId::parse("res_doc_room_memo").unwrap(),
        raw_args: json!({ "document_id": "doc_room_memo" }),
        execution_mode: ExecutionMode::Synthetic,
        requested_destination: ProcessingDestination::local_default(),
        execution_disclosure_audience: DisclosureAudience::Room(h.room_id.clone()),
        execution_approval_id: None,
        require_approval: false,
        additional_required_capabilities: BTreeSet::new(),
        requested_at: T0_RFC3339.to_owned(),
        requested_at_epoch_ms: T0_MS,
    };
    let provider = StaticProvider(h.snapshot.clone());
    match h.broker.execute_and_disclose(
        room_doc_prop,
        DisclosureAudience::Room(h.room_id.clone()),
        None,
        &provider,
        T1_RFC3339,
        T1_MS,
        T2_RFC3339,
        T2_MS,
    ) {
        BrokerExecutionOutcome::Disclosed(res) => {
            assert_eq!(res.envelope.visibility, EvidenceVisibility::Room);
            assert!(res.receipt.is_sanitized());
        }
        other => panic!("room-scoped document should disclose to room, got {other:?}"),
    }

    // 3. deterministic_calculate over PrivateOwner inputs propagates PrivateOwner
    // visibility and blocks room disclosure without separate disclosure authorization.
    let calc_prop = ProposedToolInvocation {
        call_id: ToolCallId::parse("tc_priv_calc").unwrap(),
        evidence_id: EvidenceId::parse("ev_priv_calc").unwrap(),
        tool_id: tool_id(TOOL_ID_DETERMINISTIC_CALCULATE),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        target_resource_id: ResourceId::parse("res_calc_private").unwrap(),
        raw_args: json!({
            "operation": "move_approximation",
            "input_evidence_ids": ["ev_pf_priv"],
            "as_of": "2026-01-10T08:30:00Z",
            "input_visibility": "private_owner",
            "pts_tenths": 15,
            "total_value_cents": 10_000_000
        }),
        execution_mode: ExecutionMode::Synthetic,
        requested_destination: ProcessingDestination::local_default(),
        execution_disclosure_audience: DisclosureAudience::PrivateOwner(h.owner.id().clone()),
        execution_approval_id: None,
        require_approval: false,
        additional_required_capabilities: BTreeSet::new(),
        requested_at: T0_RFC3339.to_owned(),
        requested_at_epoch_ms: T0_MS,
    };
    match h.broker.execute_and_disclose(
        calc_prop,
        DisclosureAudience::Room(h.room_id.clone()),
        None,
        &provider,
        T1_RFC3339,
        T1_MS,
        T2_RFC3339,
        T2_MS,
    ) {
        BrokerExecutionOutcome::Denied(d) => {
            assert_eq!(d.phase, BrokerCheckPhase::PreDisclosureRecheck);
            assert!(d.receipt.is_sanitized());
        }
        other => {
            panic!("derived calculation over private inputs must not auto-disclose: {other:?}")
        }
    }

    // 4. Dynamic snapshot provider removing room membership right before
    // PreDisclosureRecheck blocks even room-scoped evidence from publishing.
    struct PhaseMutatingProvider {
        base: AuthoritySnapshot,
        other_human: Principal,
        bot_p: Principal,
        room_id: RoomId,
    }
    impl AuthoritySnapshotProvider for PhaseMutatingProvider {
        fn snapshot_for(&self, phase: BrokerCheckPhase) -> AuthoritySnapshot {
            let mut snap = self.base.clone();
            if phase == BrokerCheckPhase::PreDisclosureRecheck {
                snap.room.room = Room::new(
                    self.room_id.clone(),
                    &self.other_human,
                    vec![self.bot_p.id().clone()],
                )
                .unwrap();
            }
            snap
        }
    }
    let mutating_provider = PhaseMutatingProvider {
        base: h.snapshot.clone(),
        other_human: h.other_human.clone(),
        bot_p: h.bot_p.clone(),
        room_id: h.room_id.clone(),
    };
    let room_doc_prop_2 = ProposedToolInvocation {
        call_id: ToolCallId::parse("tc_room_doc_2").unwrap(),
        evidence_id: EvidenceId::parse("ev_room_doc_2").unwrap(),
        tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        target_resource_id: ResourceId::parse("res_doc_room_memo").unwrap(),
        raw_args: json!({ "document_id": "doc_room_memo" }),
        execution_mode: ExecutionMode::Synthetic,
        requested_destination: ProcessingDestination::local_default(),
        execution_disclosure_audience: DisclosureAudience::Room(h.room_id.clone()),
        execution_approval_id: None,
        require_approval: false,
        additional_required_capabilities: BTreeSet::new(),
        requested_at: T0_RFC3339.to_owned(),
        requested_at_epoch_ms: T0_MS,
    };
    match h.broker.execute_and_disclose(
        room_doc_prop_2,
        DisclosureAudience::Room(h.room_id.clone()),
        None,
        &mutating_provider,
        T1_RFC3339,
        T1_MS,
        T2_RFC3339,
        T2_MS,
    ) {
        BrokerExecutionOutcome::Denied(d) => {
            assert_eq!(d.phase, BrokerCheckPhase::PreDisclosureRecheck);
            assert_eq!(
                d.kind.code(),
                AuthorityDenialReason::InitiatingUserNotRoomMember.as_str()
            );
            assert!(d.receipt.is_sanitized());
        }
        other => panic!("expected membership removal before disclosure to deny, got {other:?}"),
    }
}

#[test]
fn spoofed_room_input_visibility_on_derived_calculation_cannot_bypass_private_disclosure_gate() {
    let h = build_broker_harness();
    let resolver = Arc::new(InMemoryEvidenceStatusResolver::new());
    resolver.set_status(
        EvidenceId::parse("ev_pf_priv").unwrap(),
        EvidenceRecordStatus::private_owner(h.owner.id().clone()),
    );
    resolver.set_status(
        EvidenceId::parse("ev_room_verified").unwrap(),
        EvidenceRecordStatus::room(h.room_id.clone()),
    );
    resolver.set_status(
        EvidenceId::parse("ev_revoked_input").unwrap(),
        EvidenceRecordStatus::revoked(),
    );

    // 1. Default FailClosedEvidenceStatusResolver clamps spoofed input_visibility="room"
    // to PrivateOwner when input evidence is unverified.
    let spoofed_prop = ProposedToolInvocation {
        call_id: ToolCallId::parse("tc_spoof_calc_1").unwrap(),
        evidence_id: EvidenceId::parse("ev_spoof_calc_1").unwrap(),
        tool_id: tool_id(TOOL_ID_DETERMINISTIC_CALCULATE),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        target_resource_id: ResourceId::parse("res_calc_spoof").unwrap(),
        raw_args: json!({
            "operation": "move_approximation",
            "input_evidence_ids": ["ev_pf_priv"],
            "as_of": "2026-01-10T08:30:00Z",
            "input_visibility": "room",
            "pts_tenths": 15,
            "total_value_cents": 10_000_000
        }),
        execution_mode: ExecutionMode::Synthetic,
        requested_destination: ProcessingDestination::local_default(),
        execution_disclosure_audience: DisclosureAudience::Room(h.room_id.clone()),
        execution_approval_id: None,
        require_approval: false,
        additional_required_capabilities: BTreeSet::new(),
        requested_at: T0_RFC3339.to_owned(),
        requested_at_epoch_ms: T0_MS,
    };
    let queued = match h.broker.queue_invocation(spoofed_prop.clone(), &h.snapshot) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
    };
    let executed = match h
        .broker
        .dispatch_queued(queued, &h.snapshot, T1_RFC3339, T1_MS)
    {
        DispatchOutcome::Executed(e) => *e,
        other => panic!("expected execution to succeed, got {other:?}"),
    };
    assert_eq!(
        executed.visibility(),
        EvidenceVisibility::PrivateOwner,
        "unverified derived calculation inputs must clamp fail-closed to PrivateOwner"
    );
    match h.broker.authorize_disclosure(
        &executed,
        DisclosureAudience::Room(h.room_id.clone()),
        None,
        &h.snapshot,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Denied(d) => {
            assert_eq!(d.phase, BrokerCheckPhase::PreDisclosureRecheck);
            assert!(d.receipt.is_sanitized());
        }
        DisclosureOutcome::Disclosed(_) => {
            panic!("spoofed input_visibility='room' must NEVER bypass private disclosure gate")
        }
    }

    // 2. Broker with authoritative InMemoryEvidenceStatusResolver:
    //    - private input ev_pf_priv with spoofed input_visibility="room" STILL blocks room disclosure
    //    - verified Room input ev_room_verified allows room disclosure
    let resolved_broker = ToolBroker::new(
        Arc::clone(&h.registry),
        Arc::clone(&h.verifier) as Arc<dyn ApprovalVerifier>,
        Arc::clone(&h.worker) as Arc<dyn ToolWorkerDispatcher>,
    )
    .with_evidence_status_resolver(Arc::clone(&resolver) as Arc<dyn EvidenceStatusResolver>);

    let queued_priv = match resolved_broker.queue_invocation(spoofed_prop, &h.snapshot) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
    };
    let exec_priv =
        match resolved_broker.dispatch_queued(queued_priv, &h.snapshot, T1_RFC3339, T1_MS) {
            DispatchOutcome::Executed(e) => *e,
            other => panic!("expected execution, got {other:?}"),
        };
    assert_eq!(exec_priv.visibility(), EvidenceVisibility::PrivateOwner);
    assert!(matches!(
        resolved_broker.authorize_disclosure(
            &exec_priv,
            DisclosureAudience::Room(h.room_id.clone()),
            None,
            &h.snapshot,
            T2_RFC3339,
            T2_MS,
        ),
        DisclosureOutcome::Denied(_)
    ));

    let verified_room_prop = ProposedToolInvocation {
        call_id: ToolCallId::parse("tc_verified_room_calc").unwrap(),
        evidence_id: EvidenceId::parse("ev_verified_room_calc").unwrap(),
        tool_id: tool_id(TOOL_ID_DETERMINISTIC_CALCULATE),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        target_resource_id: ResourceId::parse("res_calc_room").unwrap(),
        raw_args: json!({
            "operation": "move_approximation",
            "input_evidence_ids": ["ev_room_verified"],
            "as_of": "2026-01-10T08:30:00Z",
            "input_visibility": "room",
            "pts_tenths": 15,
            "total_value_cents": 10_000_000
        }),
        execution_mode: ExecutionMode::Synthetic,
        requested_destination: ProcessingDestination::local_default(),
        execution_disclosure_audience: DisclosureAudience::Room(h.room_id.clone()),
        execution_approval_id: None,
        require_approval: false,
        additional_required_capabilities: BTreeSet::new(),
        requested_at: T0_RFC3339.to_owned(),
        requested_at_epoch_ms: T0_MS,
    };
    let queued_room = match resolved_broker.queue_invocation(verified_room_prop, &h.snapshot) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
    };
    let exec_room =
        match resolved_broker.dispatch_queued(queued_room, &h.snapshot, T1_RFC3339, T1_MS) {
            DispatchOutcome::Executed(e) => *e,
            other => panic!("expected execution, got {other:?}"),
        };
    assert_eq!(exec_room.visibility(), EvidenceVisibility::Room);
    match resolved_broker.authorize_disclosure(
        &exec_room,
        DisclosureAudience::Room(h.room_id.clone()),
        None,
        &h.snapshot,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Disclosed(res) => {
            assert_eq!(res.envelope.visibility, EvidenceVisibility::Room);
            assert!(res.receipt.is_sanitized());
        }
        DisclosureOutcome::Denied(d) => {
            panic!("authoritatively verified Room inputs should disclose cleanly: {d}")
        }
    }

    // 3. Two-room isolation over a single shared resolver: ev_room_verified is
    //    bound to room A (rm_desk). A derived calculation in room B (rm_other)
    //    referencing ev_room_verified with input_visibility="room" MUST clamp
    //    fail-closed to PrivateOwner and cannot auto-publish into room B.
    let room_b_id = RoomId::parse("rm_other").unwrap();
    let mut snap_b = h.snapshot.clone();
    snap_b.delegation = InitiatingDelegation::new(InitiatingDelegationSpec {
        acting_bot_principal: h.bot_p.clone(),
        acting_bot_id: BotId::parse("bot_wire").unwrap(),
        acting_bot_version: BotVersion::initial(),
        initiating_user: h.owner.clone(),
        initiating_session_id: "sess_owner_b".to_owned(),
        initiating_role: PrincipalRole::Owner,
        room_id: room_b_id.clone(),
        turn_id: TurnId::parse("trn_b").unwrap(),
        run_id: BotRunId::parse("run_b").unwrap(),
        execution_generation: ExecutionGeneration::initial(),
        delegated_capabilities: h.snapshot.delegation.delegated_capabilities().clone(),
        delegated_tools: h.snapshot.delegation.delegated_tools().clone(),
        delegated_scopes: h.snapshot.delegation.delegated_scopes().clone(),
        processing_policy: ProcessingPolicy::local_default(),
        allow_room_disclosure: false,
        active: true,
    })
    .unwrap();
    snap_b.room.room = Room::new(
        room_b_id.clone(),
        &h.owner,
        vec![h.owner.id().clone(), h.bot_p.id().clone()],
    )
    .unwrap();
    snap_b.bot.room_grants = RoomBotGrants::new(
        room_b_id.clone(),
        rev(1),
        h.snapshot.bot.room_grants.allowed_capabilities().clone(),
        h.snapshot.bot.room_grants.allowed_tools().clone(),
        h.snapshot.bot.room_grants.allowed_output_types().clone(),
        ProcessingPolicy::local_default(),
    );
    let cross_room_prop = ProposedToolInvocation {
        call_id: ToolCallId::parse("tc_cross_room_calc").unwrap(),
        evidence_id: EvidenceId::parse("ev_cross_room_calc").unwrap(),
        tool_id: tool_id(TOOL_ID_DETERMINISTIC_CALCULATE),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        target_resource_id: ResourceId::parse("res_calc_room_b").unwrap(),
        raw_args: json!({
            "operation": "move_approximation",
            "input_evidence_ids": ["ev_room_verified"],
            "as_of": "2026-01-10T08:30:00Z",
            "input_visibility": "room",
            "pts_tenths": 15,
            "total_value_cents": 10_000_000
        }),
        execution_mode: ExecutionMode::Synthetic,
        requested_destination: ProcessingDestination::local_default(),
        execution_disclosure_audience: DisclosureAudience::Room(room_b_id.clone()),
        execution_approval_id: None,
        require_approval: false,
        additional_required_capabilities: BTreeSet::new(),
        requested_at: T0_RFC3339.to_owned(),
        requested_at_epoch_ms: T0_MS,
    };
    let queued_b = match resolved_broker.queue_invocation(cross_room_prop, &snap_b) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("queueing in room B failed: {d}"),
    };
    let exec_b = match resolved_broker.dispatch_queued(queued_b, &snap_b, T1_RFC3339, T1_MS) {
        DispatchOutcome::Executed(e) => *e,
        other => panic!("expected room B execution, got {other:?}"),
    };
    assert!(exec_b.is_revoked());
    assert_eq!(
        exec_b.visibility(),
        EvidenceVisibility::RedactedAfterRevocation,
        "room A evidence must fail closed via redaction inside room B"
    );
    match resolved_broker.authorize_disclosure(
        &exec_b,
        DisclosureAudience::Room(room_b_id),
        None,
        &snap_b,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Denied(d) => {
            assert_eq!(d.phase, BrokerCheckPhase::PreDisclosureRecheck);
            assert_eq!(
                d.kind.code(),
                DisclosureDenialReason::EvidenceRevoked.as_str()
            );
            assert!(d.receipt.is_sanitized());
        }
        DisclosureOutcome::Disclosed(_) => {
            panic!("room A evidence must not auto-publish into room B")
        }
    }
    match resolved_broker.authorize_disclosure(
        &exec_b,
        DisclosureAudience::PrivateOwner(h.owner.id().clone()),
        None,
        &snap_b,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Denied(d) => {
            assert_eq!(
                d.kind.code(),
                DisclosureDenialReason::EvidenceRevoked.as_str()
            );
            assert!(d.receipt.is_sanitized());
        }
        DisclosureOutcome::Disclosed(_) => {
            panic!("cross-room evidence must not disclose privately to a room B caller either")
        }
    }

    // 3b. PrivateOwner evidence with owner_principal_id: None (or mismatched
    //     owner) fails closed via redaction so no caller can read or disclose it.
    resolver.set_status(
        EvidenceId::parse("ev_ownerless_priv").unwrap(),
        EvidenceRecordStatus {
            visibility: EvidenceVisibility::PrivateOwner,
            revoked: false,
            room_id: None,
            owner_principal_id: None,
        },
    );
    let ownerless_prop = ProposedToolInvocation {
        call_id: ToolCallId::parse("tc_ownerless_calc").unwrap(),
        evidence_id: EvidenceId::parse("ev_ownerless_calc").unwrap(),
        tool_id: tool_id(TOOL_ID_DETERMINISTIC_CALCULATE),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        target_resource_id: ResourceId::parse("res_calc_ownerless").unwrap(),
        raw_args: json!({
            "operation": "move_approximation",
            "input_evidence_ids": ["ev_ownerless_priv"],
            "as_of": "2026-01-10T08:30:00Z",
            "input_visibility": "private_owner",
            "pts_tenths": 15,
            "total_value_cents": 10_000_000
        }),
        execution_mode: ExecutionMode::Synthetic,
        requested_destination: ProcessingDestination::local_default(),
        execution_disclosure_audience: DisclosureAudience::PrivateOwner(h.owner.id().clone()),
        execution_approval_id: None,
        require_approval: false,
        additional_required_capabilities: BTreeSet::new(),
        requested_at: T0_RFC3339.to_owned(),
        requested_at_epoch_ms: T0_MS,
    };
    let queued_ownerless = match resolved_broker.queue_invocation(ownerless_prop, &h.snapshot) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
    };
    let exec_ownerless =
        match resolved_broker.dispatch_queued(queued_ownerless, &h.snapshot, T1_RFC3339, T1_MS) {
            DispatchOutcome::Executed(e) => *e,
            other => panic!("expected execution, got {other:?}"),
        };
    assert!(exec_ownerless.is_revoked());
    assert_eq!(
        exec_ownerless.visibility(),
        EvidenceVisibility::RedactedAfterRevocation,
        "PrivateOwner evidence without owner_principal_id must fail closed"
    );
    match resolved_broker.authorize_disclosure(
        &exec_ownerless,
        DisclosureAudience::PrivateOwner(h.owner.id().clone()),
        None,
        &h.snapshot,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Denied(d) => {
            assert_eq!(
                d.kind.code(),
                DisclosureDenialReason::EvidenceRevoked.as_str()
            );
        }
        DisclosureOutcome::Disclosed(_) => {
            panic!("PrivateOwner evidence with owner_principal_id: None must fail closed")
        }
    }

    // 4. Derived calculation referencing a revoked input redacts output at
    //    dispatch via EvidenceEnvelope::redact_after_revocation and blocks disclosure.
    let revoked_input_prop = ProposedToolInvocation {
        call_id: ToolCallId::parse("tc_revoked_calc").unwrap(),
        evidence_id: EvidenceId::parse("ev_revoked_calc").unwrap(),
        tool_id: tool_id(TOOL_ID_DETERMINISTIC_CALCULATE),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        target_resource_id: ResourceId::parse("res_calc_revoked").unwrap(),
        raw_args: json!({
            "operation": "move_approximation",
            "input_evidence_ids": ["ev_revoked_input"],
            "as_of": "2026-01-10T08:30:00Z",
            "input_visibility": "room",
            "pts_tenths": 15,
            "total_value_cents": 10_000_000
        }),
        execution_mode: ExecutionMode::Synthetic,
        requested_destination: ProcessingDestination::local_default(),
        execution_disclosure_audience: DisclosureAudience::Room(h.room_id.clone()),
        execution_approval_id: None,
        require_approval: false,
        additional_required_capabilities: BTreeSet::new(),
        requested_at: T0_RFC3339.to_owned(),
        requested_at_epoch_ms: T0_MS,
    };
    let queued_rev = match resolved_broker.queue_invocation(revoked_input_prop, &h.snapshot) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
    };
    let exec_rev = match resolved_broker.dispatch_queued(queued_rev, &h.snapshot, T1_RFC3339, T1_MS)
    {
        DispatchOutcome::Executed(e) => *e,
        other => panic!("expected execution, got {other:?}"),
    };
    assert!(exec_rev.is_revoked());
    assert_eq!(
        exec_rev.visibility(),
        EvidenceVisibility::RedactedAfterRevocation
    );
    let debug_dump = format!("{exec_rev:?}");
    assert!(
        debug_dump.contains("\"redacted\""),
        "revoked envelope must replace retained output via redact_after_revocation"
    );
    assert!(!debug_dump.contains("\"result\""));
    assert!(!debug_dump.contains("approx_move_dollars"));
    match resolved_broker.authorize_disclosure(
        &exec_rev,
        DisclosureAudience::PrivateOwner(h.owner.id().clone()),
        None,
        &h.snapshot,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Denied(d) => {
            assert_eq!(
                d.kind.code(),
                DisclosureDenialReason::EvidenceRevoked.as_str()
            );
        }
        DisclosureOutcome::Disclosed(_) => panic!("revoked derived evidence must not disclose"),
    }
}

#[test]
fn authorize_disclosure_rechecks_manifest_disablement_tool_grants_and_post_dispatch_revocation() {
    let h = build_broker_harness();
    let resolver = Arc::new(InMemoryEvidenceStatusResolver::new());
    let broker = ToolBroker::new(
        Arc::clone(&h.registry),
        Arc::clone(&h.verifier) as Arc<dyn ApprovalVerifier>,
        Arc::clone(&h.worker) as Arc<dyn ToolWorkerDispatcher>,
    )
    .with_evidence_status_resolver(Arc::clone(&resolver) as Arc<dyn EvidenceStatusResolver>);

    let prop = ProposedToolInvocation {
        call_id: ToolCallId::parse("tc_post_disp").unwrap(),
        evidence_id: EvidenceId::parse("ev_post_disp").unwrap(),
        tool_id: tool_id(TOOL_ID_DOCUMENT_RETRIEVE),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        target_resource_id: ResourceId::parse("res_doc_room_memo").unwrap(),
        raw_args: json!({ "document_id": "doc_room_memo" }),
        execution_mode: ExecutionMode::Synthetic,
        requested_destination: ProcessingDestination::local_default(),
        execution_disclosure_audience: DisclosureAudience::Room(h.room_id.clone()),
        execution_approval_id: None,
        require_approval: false,
        additional_required_capabilities: BTreeSet::new(),
        requested_at: T0_RFC3339.to_owned(),
        requested_at_epoch_ms: T0_MS,
    };
    let queued = match broker.queue_invocation(prop, &h.snapshot) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
    };
    let executed = match broker.dispatch_queued(queued, &h.snapshot, T1_RFC3339, T1_MS) {
        DispatchOutcome::Executed(e) => *e,
        other => panic!("expected execution, got {other:?}"),
    };

    // 1. Backwards clock at disclosure fails closed and preserves completed_at >= executed_at.
    match broker.authorize_disclosure(
        &executed,
        DisclosureAudience::Room(h.room_id.clone()),
        None,
        &h.snapshot,
        T0_RFC3339,
        T0_MS,
    ) {
        DisclosureOutcome::Denied(d) => {
            assert_eq!(d.kind.code(), "invalid_timestamp");
            assert_eq!(d.receipt.completed_at.as_deref(), Some(T1_RFC3339));
            assert!(d.receipt.is_sanitized());
        }
        DisclosureOutcome::Disclosed(_) => panic!("backwards disclosure clock must fail closed"),
    }

    // 2. Removing tool grant before disclosure denies even Room-scoped evidence.
    let mut no_grant = h.snapshot.clone();
    no_grant
        .tool_grants
        .remove(&tool_id(TOOL_ID_DOCUMENT_RETRIEVE));
    match broker.authorize_disclosure(
        &executed,
        DisclosureAudience::Room(h.room_id.clone()),
        None,
        &no_grant,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Denied(d) => {
            assert_eq!(
                d.kind.code(),
                AuthorityDenialReason::ToolGrantMissing.as_str()
            );
            assert!(d.receipt.is_sanitized());
        }
        DisclosureOutcome::Disclosed(_) => panic!("revoked tool grant must block disclosure"),
    }

    // 3. Post-dispatch evidence revocation denies disclosure fail-closed.
    resolver.revoke(executed.evidence_id());
    match broker.authorize_disclosure(
        &executed,
        DisclosureAudience::Room(h.room_id.clone()),
        None,
        &h.snapshot,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Denied(d) => {
            assert_eq!(
                d.kind.code(),
                DisclosureDenialReason::EvidenceRevoked.as_str()
            );
            assert!(d.receipt.is_sanitized());
        }
        DisclosureOutcome::Disclosed(_) => panic!("revoked evidence must never disclose"),
    }

    // Clear revocation, then disable the manifest before disclosure -> denied!
    resolver.set_status(
        executed.evidence_id().clone(),
        EvidenceRecordStatus::room(h.room_id.clone()),
    );
    let doc_key =
        ToolManifestKey::parse(TOOL_ID_DOCUMENT_RETRIEVE, INITIAL_READONLY_TOOL_VERSION).unwrap();
    h.registry
        .write()
        .unwrap()
        .disable(
            &h.operator,
            &doc_key,
            rev(1),
            "post-dispatch pause",
            T2_RFC3339,
        )
        .unwrap();
    match broker.authorize_disclosure(
        &executed,
        DisclosureAudience::Room(h.room_id.clone()),
        None,
        &h.snapshot,
        T2_RFC3339,
        T2_MS,
    ) {
        DisclosureOutcome::Denied(d) => {
            assert_eq!(d.kind.code(), "manifest_disabled_tool_version");
            assert!(d.receipt.is_sanitized());
        }
        DisclosureOutcome::Disclosed(_) => {
            panic!("disabling manifest before disclosure must block disclosure")
        }
    }
}

#[test]
fn broker_does_not_hold_registry_read_lock_across_approval_verifier_or_worker_dispatch() {
    let h = build_broker_harness();

    struct WriteProbingApprovalVerifier {
        inner: Arc<InMemoryApprovalVerifier>,
        registry: Arc<RwLock<ToolManifestRegistry>>,
        write_probes: AtomicUsize,
    }

    impl ApprovalVerifier for WriteProbingApprovalVerifier {
        fn verify_approval(
            &self,
            approval_id: &ApprovalId,
            invocation: &terminalq_domain::approval::ApprovalInvocation,
            expected_owner: &PrincipalId,
        ) -> Result<VerifiedApproval, ApprovalVerificationError> {
            let _guard = self
                .registry
                .try_write()
                .expect("registry read lock must NOT be held during verify_approval");
            self.write_probes.fetch_add(1, Ordering::SeqCst);
            self.inner
                .verify_approval(approval_id, invocation, expected_owner)
        }

        fn verify_and_consume_approval(
            &self,
            approval_id: &ApprovalId,
            invocation: &terminalq_domain::approval::ApprovalInvocation,
            expected_owner: &PrincipalId,
        ) -> Result<VerifiedApproval, ApprovalVerificationError> {
            let _guard = self
                .registry
                .try_write()
                .expect("registry read lock must NOT be held during verify_and_consume_approval");
            self.write_probes.fetch_add(1, Ordering::SeqCst);
            self.inner
                .verify_and_consume_approval(approval_id, invocation, expected_owner)
        }
    }

    struct WriteProbingWorker {
        inner: Arc<CountingWorker>,
        registry: Arc<RwLock<ToolManifestRegistry>>,
        write_probes: AtomicUsize,
    }

    impl ToolWorkerDispatcher for WriteProbingWorker {
        fn dispatch(
            &self,
            manifest: &ToolManifest,
            request: &ToolInvocationRequest,
            effective_authority: &EffectiveAuthority,
        ) -> Result<EvidenceEnvelope, ToolExecutionError> {
            {
                let _guard = self
                    .registry
                    .try_write()
                    .expect("registry read lock must NOT be held during worker dispatch");
                self.write_probes.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.dispatch(manifest, request, effective_authority)
        }
    }

    let probing_verifier = Arc::new(WriteProbingApprovalVerifier {
        inner: Arc::clone(&h.verifier),
        registry: Arc::clone(&h.registry),
        write_probes: AtomicUsize::new(0),
    });
    let probing_worker = Arc::new(WriteProbingWorker {
        inner: Arc::clone(&h.worker),
        registry: Arc::clone(&h.registry),
        write_probes: AtomicUsize::new(0),
    });
    let broker = ToolBroker::new(
        Arc::clone(&h.registry),
        Arc::clone(&probing_verifier) as Arc<dyn ApprovalVerifier>,
        Arc::clone(&probing_worker) as Arc<dyn ToolWorkerDispatcher>,
    );

    let target = ResourceId::parse("res_pf_owner_primary").unwrap();
    let args = json!({ "portfolio_id": "pf_owner_primary" });
    let digest = compute_canonical_args_digest(&args).unwrap();
    let appr = approve_invocation(
        &h,
        "apr_nolock_1",
        TOOL_ID_PORTFOLIO_INSPECT,
        &digest,
        &target,
        DisclosureAudience::PrivateOwner(h.owner.id().clone()),
        rev(1),
    );

    let queued = match broker.queue_invocation(
        portfolio_proposal("tc_nolock", "ev_nolock", args, Some(appr), h.owner.id()),
        &h.snapshot,
    ) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("queueing failed: {d}"),
    };
    let executed = match broker.dispatch_queued(queued, &h.snapshot, T1_RFC3339, T1_MS) {
        DispatchOutcome::Executed(e) => *e,
        other => panic!("expected execution without deadlock, got {other:?}"),
    };
    assert!(executed.receipt().is_sanitized());
    assert!(probing_verifier.write_probes.load(Ordering::SeqCst) >= 3);
    assert_eq!(probing_worker.write_probes.load(Ordering::SeqCst), 1);
}
