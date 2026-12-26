//! Unit and integration TDD suite covering deterministic argument
//! canonicalization, strict 6-layer intersection authority evaluation,
//! injectable `ApprovalVerifier` semantics and pre-disclosure authorization
//! checks (T308, R006, R007, D005).

use std::collections::BTreeSet;

use serde_json::json;
use terminalq_domain::approval::{
    ApprovalBinding, ApprovalBindingSpec, ApprovalDecisionKind, ApprovalId, ApprovalInvocation,
    ApprovalRequest, ApprovalStatus, CanonicalArgsDigest, DisclosureAudience, SINGLE_USE_MAX_USES,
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
use terminalq_runtime::harness::sha256_canonical_json;
use terminalq_runtime::tools::{
    ApprovalVerifier, AuthorityDenialReason, AuthoritySnapshot, BotAuthority, CanonicalArgsError,
    DenyAllApprovalVerifier, DisclosureAuthorityCheck, DisclosureDenialReason, EvidenceVisibility,
    ExecutionAuthorityCheck, INITIAL_READONLY_TOOL_VERSION, InMemoryApprovalVerifier,
    InitiatingDelegation, InitiatingDelegationSpec, MAX_CANONICAL_ARGS_BYTES,
    MAX_SAFE_INPUT_SUMMARY_LEN, RoomAuthority, ServiceAuthority, ServiceBindingGrant,
    TOOL_ID_DETERMINISTIC_CALCULATE, TOOL_ID_DOCUMENT_RETRIEVE, TOOL_ID_PORTFOLIO_INSPECT,
    ToolGrant, ToolGrantSet, ToolManifest, ToolManifestKey, ToolManifestRegistry,
    canonicalize_and_validate_args, canonicalize_value, compute_canonical_args_digest,
    evaluate_disclosure_authority, evaluate_execution_authority,
    register_initial_readonly_manifests,
};

const NOW_RFC3339: &str = "2026-01-10T09:00:00Z";
const NOW_EPOCH_MS: u64 = 1_768_035_600_000;
const EXPIRES_EPOCH_MS: u64 = 1_768_036_500_000;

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

struct AuthFixture {
    owner: Principal,
    other_human: Principal,
    bot_p: Principal,
    room_id: RoomId,
    run_id: BotRunId,
    target: ResourceId,
    registry: ToolManifestRegistry,
    snapshot: AuthoritySnapshot,
    verifier: InMemoryApprovalVerifier,
}

fn build_fixture() -> AuthFixture {
    let operator = human("prn_operator", "Workspace Operator");
    let owner = human("prn_owner", "Portfolio Owner");
    let other_human = human("prn_guest", "Room Guest");
    let bot_p = bot_principal("prn_bot_analyst", "Desk Analyst Bot");
    let bot_id = BotId::parse("bot_analyst").unwrap();
    let room_id = RoomId::parse("rm_desk").unwrap();
    let turn_id = TurnId::parse("trn_1").unwrap();
    let run_id = BotRunId::parse("run_1").unwrap();
    let target = ResourceId::parse("res_portfolio_main").unwrap();
    let policy_rev = rev(1);

    let mut registry = ToolManifestRegistry::new();
    register_initial_readonly_manifests(&mut registry, &operator, NOW_RFC3339).unwrap();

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
        initiating_session_id: "sess_owner_1".to_owned(),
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
            role: "Portfolio analyst".to_owned(),
            instructions: "Inspect authorized holdings and report grounded facts.".to_owned(),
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

    AuthFixture {
        owner,
        other_human,
        bot_p,
        room_id,
        run_id,
        target,
        registry,
        snapshot,
        verifier: InMemoryApprovalVerifier::new(),
    }
}

fn portfolio_manifest(registry: &ToolManifestRegistry) -> &ToolManifest {
    let key =
        ToolManifestKey::parse(TOOL_ID_PORTFOLIO_INSPECT, INITIAL_READONLY_TOOL_VERSION).unwrap();
    registry.resolve_for_dispatch(&key).unwrap()
}

struct ApprovedRequestInput<'a> {
    approval_id: &'a str,
    run_id: &'a BotRunId,
    tool: &'a str,
    digest: &'a CanonicalArgsDigest,
    target: &'a ResourceId,
    authorizer: &'a Principal,
    acting_principal: &'a PrincipalId,
    audience: DisclosureAudience,
    policy_rev: Revision,
    granted_scopes: Option<BTreeSet<ServiceScope>>,
}

fn insert_approved_request(
    verifier: &InMemoryApprovalVerifier,
    input: ApprovedRequestInput<'_>,
) -> ApprovalId {
    let id = ApprovalId::parse(input.approval_id).unwrap();
    let binding = ApprovalBinding::new(ApprovalBindingSpec {
        tool_id: tool_id(input.tool),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        canonical_args_digest: input.digest.clone(),
        target: input.target.clone(),
        acting_principal: input.acting_principal.clone(),
        disclosure_audience: input.audience,
        destination: ProcessingDestination::local_default(),
        expires_at_epoch_ms: EXPIRES_EPOCH_MS,
        policy_revision: input.policy_rev,
        max_uses: SINGLE_USE_MAX_USES,
    })
    .unwrap();
    let mut req = ApprovalRequest::new(
        id.clone(),
        input.run_id.clone(),
        binding,
        NOW_EPOCH_MS - 1_000,
    )
    .unwrap();
    req.apply_decision(
        input.authorizer,
        ApprovalDecisionKind::Approve,
        NOW_EPOCH_MS - 500,
        input.policy_rev,
    )
    .unwrap();
    verifier.insert(req, input.granted_scopes).unwrap();
    id
}

#[test]
fn canonical_args_sorts_keys_matches_harness_digest_validates_schema_and_sanitizes_summary() {
    let fx = build_fixture();
    let manifest = portfolio_manifest(&fx.registry);

    let args_a = json!({
        "symbols": ["NVDA", "MSFT"],
        "include_cash": true,
        "portfolio_id": "pf_alpha"
    });
    let args_b = json!({
        "portfolio_id": "pf_alpha",
        "include_cash": true,
        "symbols": ["NVDA", "MSFT"]
    });

    let canon_a = canonicalize_and_validate_args(manifest, &args_a).unwrap();
    let canon_b = canonicalize_and_validate_args(manifest, &args_b).unwrap();
    assert_eq!(canon_a.canonical_json(), canon_b.canonical_json());
    assert_eq!(canon_a.digest(), canon_b.digest());
    assert_eq!(
        canon_a.canonical_json(),
        r#"{"include_cash":true,"portfolio_id":"pf_alpha","symbols":["NVDA","MSFT"]}"#
    );
    assert_eq!(
        canon_a.digest().as_str(),
        sha256_canonical_json(&args_a).as_str(),
        "canonical digest must match harness sha256_canonical_json"
    );

    // Safe summary contains structural keys + digest prefix, never raw values.
    assert!(canon_a.safe_input_summary().len() <= MAX_SAFE_INPUT_SUMMARY_LEN);
    assert!(
        canon_a
            .safe_input_summary()
            .contains("portfolio_inspect@1.0.0")
    );
    assert!(canon_a.safe_input_summary().contains("portfolio_id:str"));
    assert!(!canon_a.safe_input_summary().contains("pf_alpha"));
    assert!(!canon_a.safe_input_summary().contains("NVDA"));

    // Key-sorting and numeric parity with harness::sha256_canonical_json
    // (including -0.0) so approval digests always agree across runtime layers.
    let neg_zero_a = json!({ "b": -0.0, "a": { "z": 1, "m": -0.0 } });
    let neg_zero_b = json!({ "a": { "m": -0.0, "z": 1 }, "b": -0.0 });
    assert_eq!(
        compute_canonical_args_digest(&neg_zero_a).unwrap(),
        compute_canonical_args_digest(&neg_zero_b).unwrap()
    );
    assert_eq!(
        compute_canonical_args_digest(&neg_zero_a).unwrap().as_str(),
        sha256_canonical_json(&neg_zero_a).as_str(),
        "canonical digest must match harness::sha256_canonical_json even on -0.0"
    );
    assert_eq!(
        canonicalize_value(&neg_zero_a).unwrap(),
        canonicalize_value(&neg_zero_b).unwrap()
    );

    // Fail-closed rejections: non-object root, schema violation, control chars,
    // depth exceeded, and payload too large.
    assert!(matches!(
        canonicalize_and_validate_args(manifest, &json!(["not_an_object"])),
        Err(CanonicalArgsError::NonObjectRoot)
    ));
    assert!(matches!(
        canonicalize_and_validate_args(
            manifest,
            &json!({ "portfolio_id": "pf_alpha", "unexpected": 1 })
        ),
        Err(CanonicalArgsError::SchemaViolation { .. })
    ));
    assert!(matches!(
        canonicalize_and_validate_args(manifest, &json!({ "portfolio_id": "pf_\u{0000}alpha" })),
        Err(CanonicalArgsError::ControlCharacterInKeyOrValue { .. })
    ));
    assert!(matches!(
        canonicalize_and_validate_args(manifest, &json!({ "portfolio_id": "pf_\u{001b}alpha" })),
        Err(CanonicalArgsError::ControlCharacterInKeyOrValue { .. })
    ));

    // Nesting beyond MAX_SCHEMA_DEPTH fails closed.
    let mut nested = json!("leaf");
    for _ in 0..20 {
        nested = json!({ "n": nested });
    }
    assert!(matches!(
        canonicalize_and_validate_args(manifest, &nested),
        Err(CanonicalArgsError::DepthExceeded { .. })
    ));

    // Oversized payload fails closed.
    let huge = "a".repeat(MAX_CANONICAL_ARGS_BYTES + 128);
    assert!(matches!(
        canonicalize_and_validate_args(manifest, &json!({ "portfolio_id": huge })),
        Err(CanonicalArgsError::PayloadTooLarge { .. })
    ));
}

#[test]
fn six_layer_intersection_denies_when_any_single_layer_lacks_authority() {
    let fx = build_fixture();
    let manifest = portfolio_manifest(&fx.registry);
    let canon =
        canonicalize_and_validate_args(manifest, &json!({ "portfolio_id": "pf_1" })).unwrap();
    let approval_id = insert_approved_request(
        &fx.verifier,
        ApprovedRequestInput {
            approval_id: "apr_exec_1",
            run_id: &fx.run_id,
            tool: TOOL_ID_PORTFOLIO_INSPECT,
            digest: canon.digest(),
            target: &fx.target,
            authorizer: &fx.owner,
            acting_principal: fx.owner.id(),
            audience: DisclosureAudience::PrivateOwner(fx.owner.id().clone()),
            policy_rev: rev(1),
            granted_scopes: Some(BTreeSet::from([scope("portfolio.read")])),
        },
    );

    let dest = ProcessingDestination::local_default();
    let audience = DisclosureAudience::PrivateOwner(fx.owner.id().clone());
    let extra_caps = BTreeSet::new();

    let base_check = ExecutionAuthorityCheck {
        manifest,
        canonical_args_digest: canon.digest(),
        target_resource_id: &fx.target,
        requested_destination: &dest,
        execution_disclosure_audience: &audience,
        execution_approval_id: None,
        require_approval: false,
        additional_required_capabilities: &extra_caps,
        expected_policy_revision: Some(rev(1)),
        now_epoch_ms: NOW_EPOCH_MS,
        consume_approval: false,
    };
    let eval_with = |appr: Option<&ApprovalId>,
                     consume: bool,
                     snap: &AuthoritySnapshot,
                     verifier: &dyn ApprovalVerifier| {
        let mut c = base_check.clone();
        c.execution_approval_id = appr;
        c.consume_approval = consume;
        evaluate_execution_authority(&c, snap, verifier)
    };

    // Baseline: all 6 layers authorized (non-consuming).
    let effective = eval_with(Some(&approval_id), false, &fx.snapshot, &fx.verifier)
        .expect("full 6-layer intersection must succeed");
    assert!(
        effective
            .effective_scopes
            .contains(&scope("portfolio.read"))
    );
    assert!(
        effective
            .effective_tools
            .contains(&tool_id(TOOL_ID_PORTFOLIO_INSPECT))
    );
    assert!(
        effective
            .effective_capabilities
            .contains(&BotCapability::InspectPortfolio)
    );
    assert!(effective.verified_approval.is_some());

    // Layer 1 (Delegation) omissions.
    let mut s = fx.snapshot.clone();
    s.delegation.deactivate();
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::DelegationInactive
    );

    let mut s = fx.snapshot.clone();
    s.active_run_generation = ExecutionGeneration::new(2).unwrap();
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::StaleExecutionGeneration
    );

    let mut s = fx.snapshot.clone();
    s.delegation
        .remove_delegated_tool(&tool_id(TOOL_ID_PORTFOLIO_INSPECT));
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::DelegationToolDenied
    );

    let mut s = fx.snapshot.clone();
    s.delegation
        .remove_delegated_capability(BotCapability::InspectPortfolio);
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::DelegationCapabilityDenied
    );

    let mut s = fx.snapshot.clone();
    s.delegation
        .remove_delegated_scope(&scope("portfolio.read"));
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::DelegationScopeDenied
    );

    // Layer 2 (Service ownership & scopes) omissions.
    let mut s = fx.snapshot.clone();
    s.service = ServiceAuthority::new();
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::ServiceBindingMissing
    );

    let mut s = fx.snapshot.clone();
    s.service.revoke("local_portfolio");
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::ServiceBindingRevoked
    );

    let mut s = fx.snapshot.clone();
    s.service
        .get_mut("local_portfolio")
        .unwrap()
        .owner_principal_id = fx.other_human.id().clone();
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::ServiceOwnershipMismatch
    );

    let mut s = fx.snapshot.clone();
    s.service
        .get_mut("local_portfolio")
        .unwrap()
        .granted_scopes
        .clear();
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::ServiceScopeDenied
    );

    // Layer 3 (Room policy & membership) omissions.
    let mut s = fx.snapshot.clone();
    s.room.status = RoomStatus::Archived;
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::RoomNotActive
    );

    let mut s = fx.snapshot.clone();
    s.room.status = RoomStatus::Expired;
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::RoomNotActive
    );

    let mut s = fx.snapshot.clone();
    s.room.room = Room::new(
        fx.room_id.clone(),
        &fx.other_human,
        vec![fx.bot_p.id().clone()],
    )
    .unwrap();
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::InitiatingUserNotRoomMember
    );

    let mut s = fx.snapshot.clone();
    s.room.bot_member_active = false;
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::BotNotRoomMember
    );

    let mut s = fx.snapshot.clone();
    s.room.policy_revision = rev(2);
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::PolicyRevisionMismatch
    );

    let mut s = fx.snapshot.clone();
    s.room
        .allowed_tools
        .remove(&tool_id(TOOL_ID_PORTFOLIO_INSPECT));
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::RoomPolicyToolDenied
    );

    let mut s = fx.snapshot.clone();
    s.room
        .allowed_capabilities
        .remove(&BotCapability::InspectPortfolio);
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::RoomPolicyCapabilityDenied
    );

    let mut s = fx.snapshot.clone();
    s.room.allowed_scopes.remove(&scope("portfolio.read"));
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::RoomPolicyScopeDenied
    );

    // Layer 4 (Bot capabilities & room grants) omissions.
    let mut s = fx.snapshot.clone();
    s.bot.enabled = false;
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::BotDisabled
    );

    let mut s = fx.snapshot.clone();
    let mut narrowed_caps = s.bot.room_grants.allowed_capabilities().clone();
    narrowed_caps.remove(&BotCapability::InspectPortfolio);
    s.bot.room_grants = RoomBotGrants::new(
        fx.room_id.clone(),
        rev(1),
        narrowed_caps,
        s.bot.room_grants.allowed_tools().clone(),
        s.bot.room_grants.allowed_output_types().clone(),
        ProcessingPolicy::local_default(),
    );
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::BotCapabilityDenied
    );

    let mut s = fx.snapshot.clone();
    let mut narrowed_tools = s.bot.room_grants.allowed_tools().clone();
    narrowed_tools.remove(&tool_id(TOOL_ID_PORTFOLIO_INSPECT));
    s.bot.room_grants = RoomBotGrants::new(
        fx.room_id.clone(),
        rev(1),
        s.bot.room_grants.allowed_capabilities().clone(),
        narrowed_tools,
        s.bot.room_grants.allowed_output_types().clone(),
        ProcessingPolicy::local_default(),
    );
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::BotToolDenied
    );

    let mut s = fx.snapshot.clone();
    s.bot.allowed_scopes.remove(&scope("portfolio.read"));
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::BotScopeDenied
    );

    // Layer 5 (Tool grants & destination allowlist) omissions.
    let mut s = fx.snapshot.clone();
    s.tool_grants.remove(&tool_id(TOOL_ID_PORTFOLIO_INSPECT));
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::ToolGrantMissing
    );

    let mut s = fx.snapshot.clone();
    s.tool_grants
        .get_mut(&tool_id(TOOL_ID_PORTFOLIO_INSPECT))
        .unwrap()
        .allowed_versions = BTreeSet::from([tool_ver("2.0.0")]);
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::ToolVersionNotGranted
    );

    let mut s = fx.snapshot.clone();
    s.tool_grants
        .get_mut(&tool_id(TOOL_ID_PORTFOLIO_INSPECT))
        .unwrap()
        .granted_scopes
        .clear();
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::ToolGrantScopeDenied
    );

    let mut s = fx.snapshot.clone();
    s.tool_grants
        .get_mut(&tool_id(TOOL_ID_PORTFOLIO_INSPECT))
        .unwrap()
        .allowed_destinations = BTreeSet::from(["synthetic".to_owned()]);
    assert_eq!(
        eval_with(Some(&approval_id), false, &s, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::DestinationDenied
    );

    // External and PaidApi destinations always fail closed in v1.
    let ext_dest = ProcessingDestination::external("external_cloud").unwrap();
    let mut ext_check = base_check.clone();
    ext_check.execution_approval_id = Some(&approval_id);
    ext_check.requested_destination = &ext_dest;
    assert_eq!(
        evaluate_execution_authority(&ext_check, &fx.snapshot, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::DestinationDenied
    );

    // Layer 6 (Approvals via ApprovalVerifier) omissions & mismatches.
    assert_eq!(
        eval_with(None, false, &fx.snapshot, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::ApprovalRequired
    );
    assert_eq!(
        eval_with(
            Some(&approval_id),
            false,
            &fx.snapshot,
            &DenyAllApprovalVerifier
        )
        .unwrap_err()
        .reason,
        AuthorityDenialReason::ApprovalInvalid
    );

    // Approval granted by wrong human principal (not the resource owner) fails closed.
    let wrong_owner_appr = insert_approved_request(
        &fx.verifier,
        ApprovedRequestInput {
            approval_id: "apr_wrong_owner",
            run_id: &fx.run_id,
            tool: TOOL_ID_PORTFOLIO_INSPECT,
            digest: canon.digest(),
            target: &fx.target,
            authorizer: &fx.other_human,
            acting_principal: fx.owner.id(),
            audience: DisclosureAudience::PrivateOwner(fx.owner.id().clone()),
            policy_rev: rev(1),
            granted_scopes: Some(BTreeSet::from([scope("portfolio.read")])),
        },
    );
    assert_eq!(
        eval_with(Some(&wrong_owner_appr), false, &fx.snapshot, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::ApprovalInvalid
    );

    // Approval with insufficient granted_scopes fails closed WITHOUT consuming it.
    let narrow_scope_appr = insert_approved_request(
        &fx.verifier,
        ApprovedRequestInput {
            approval_id: "apr_narrow_scope",
            run_id: &fx.run_id,
            tool: TOOL_ID_PORTFOLIO_INSPECT,
            digest: canon.digest(),
            target: &fx.target,
            authorizer: &fx.owner,
            acting_principal: fx.owner.id(),
            audience: DisclosureAudience::PrivateOwner(fx.owner.id().clone()),
            policy_rev: rev(1),
            granted_scopes: Some(BTreeSet::from([scope("watchlist.read")])),
        },
    );
    assert_eq!(
        eval_with(Some(&narrow_scope_appr), true, &fx.snapshot, &fx.verifier)
            .unwrap_err()
            .reason,
        AuthorityDenialReason::ApprovalScopeDenied
    );
    assert_eq!(
        fx.verifier.inspect_status(&narrow_scope_appr).unwrap(),
        Some((ApprovalStatus::Approved, 0)),
        "scope-mismatched approval must not be burned"
    );

    // Consuming valid approval succeeds once, then replay fails closed.
    let consumed = eval_with(Some(&approval_id), true, &fx.snapshot, &fx.verifier)
        .expect("single-use consumption must succeed once");
    assert!(consumed.verified_approval.unwrap().consumed);
    assert_eq!(
        fx.verifier.inspect_status(&approval_id).unwrap(),
        Some((ApprovalStatus::Consumed, 1))
    );
    let replay_err = eval_with(Some(&approval_id), true, &fx.snapshot, &fx.verifier).unwrap_err();
    assert_eq!(replay_err.reason, AuthorityDenialReason::ApprovalInvalid);
    assert_eq!(replay_err.detail_code, "approval_allowance_exhausted");
}

#[test]
fn pre_disclosure_recheck_blocks_private_read_from_room_without_separate_disclosure_authority() {
    let mut fx = build_fixture();
    let manifest = portfolio_manifest(&fx.registry);
    let canon =
        canonicalize_and_validate_args(manifest, &json!({ "portfolio_id": "pf_private" })).unwrap();
    let exec_approval_id = insert_approved_request(
        &fx.verifier,
        ApprovedRequestInput {
            approval_id: "apr_read_only",
            run_id: &fx.run_id,
            tool: TOOL_ID_PORTFOLIO_INSPECT,
            digest: canon.digest(),
            target: &fx.target,
            authorizer: &fx.owner,
            acting_principal: fx.owner.id(),
            audience: DisclosureAudience::PrivateOwner(fx.owner.id().clone()),
            policy_rev: rev(1),
            granted_scopes: Some(BTreeSet::from([scope("portfolio.read")])),
        },
    );

    let dest = ProcessingDestination::local_default();
    let required_scopes = manifest.required_scopes().clone();
    let deps = manifest.service_dependencies().clone();
    let key = manifest.key();
    let room_audience = DisclosureAudience::Room(fx.room_id.clone());
    let owner_audience = DisclosureAudience::PrivateOwner(fx.owner.id().clone());
    let guest_audience = DisclosureAudience::PrivateOwner(fx.other_human.id().clone());

    let eval_disclosure = |audience: &DisclosureAudience,
                           disc_appr: Option<&ApprovalId>,
                           visibility: EvidenceVisibility,
                           revoked: bool,
                           snapshot: &AuthoritySnapshot| {
        let check = DisclosureAuthorityCheck {
            run_id: &fx.run_id,
            room_id: &fx.room_id,
            bot_id: fx.snapshot.bot.definition.bot_id(),
            bot_version: fx.snapshot.bot.definition.version(),
            initiating_user_id: fx.owner.id(),
            execution_generation: ExecutionGeneration::initial(),
            expected_policy_revision: rev(1),
            tool_key: &key,
            required_scopes: &required_scopes,
            service_dependencies: &deps,
            canonical_args_digest: canon.digest(),
            target_resource_id: &fx.target,
            effective_destination: &dest,
            envelope_visibility: visibility,
            envelope_revoked: revoked,
            execution_approval_id: Some(&exec_approval_id),
            target_audience: audience,
            disclosure_approval_id: disc_appr,
            now_epoch_ms: NOW_EPOCH_MS + 100,
        };
        evaluate_disclosure_authority(&check, snapshot, &fx.verifier)
    };

    // Private owner may view their own private read result.
    assert!(
        eval_disclosure(
            &owner_audience,
            None,
            EvidenceVisibility::PrivateOwner,
            false,
            &fx.snapshot,
        )
        .is_ok()
    );

    // Different human owner fails closed.
    assert_eq!(
        eval_disclosure(
            &guest_audience,
            None,
            EvidenceVisibility::PrivateOwner,
            false,
            &fx.snapshot,
        )
        .unwrap_err()
        .reason,
        DisclosureDenialReason::DisclosureOwnerMismatch
    );

    // Read-only permissions cannot publish private data to the room.
    assert_eq!(
        eval_disclosure(
            &room_audience,
            None,
            EvidenceVisibility::PrivateOwner,
            false,
            &fx.snapshot,
        )
        .unwrap_err()
        .reason,
        DisclosureDenialReason::DelegationDisclosureDenied
    );

    // Enable disclosure layer by layer and verify each remaining missing layer fails closed.
    fx.snapshot.delegation.set_allow_room_disclosure(true);
    assert_eq!(
        eval_disclosure(
            &room_audience,
            None,
            EvidenceVisibility::PrivateOwner,
            false,
            &fx.snapshot,
        )
        .unwrap_err()
        .reason,
        DisclosureDenialReason::RoomDisclosurePolicyDenied
    );

    fx.snapshot.room.allow_private_data_disclosure = true;
    assert_eq!(
        eval_disclosure(
            &room_audience,
            None,
            EvidenceVisibility::PrivateOwner,
            false,
            &fx.snapshot,
        )
        .unwrap_err()
        .reason,
        DisclosureDenialReason::BotDisclosureDenied
    );

    fx.snapshot.bot.allow_room_disclosure = true;
    assert_eq!(
        eval_disclosure(
            &room_audience,
            None,
            EvidenceVisibility::PrivateOwner,
            false,
            &fx.snapshot,
        )
        .unwrap_err()
        .reason,
        DisclosureDenialReason::ToolGrantDisclosureDenied
    );

    fx.snapshot
        .tool_grants
        .get_mut(&tool_id(TOOL_ID_PORTFOLIO_INSPECT))
        .unwrap()
        .allow_room_disclosure = true;
    assert_eq!(
        eval_disclosure(
            &room_audience,
            None,
            EvidenceVisibility::PrivateOwner,
            false,
            &fx.snapshot,
        )
        .unwrap_err()
        .reason,
        DisclosureDenialReason::ServiceDisclosureDenied
    );

    fx.snapshot
        .service
        .get_mut("local_portfolio")
        .unwrap()
        .allow_room_disclosure = true;
    assert_eq!(
        eval_disclosure(
            &room_audience,
            None,
            EvidenceVisibility::PrivateOwner,
            false,
            &fx.snapshot,
        )
        .unwrap_err()
        .reason,
        DisclosureDenialReason::DisclosureApprovalRequired
    );

    // Reusing the execution approval id for disclosure fails closed.
    assert_eq!(
        eval_disclosure(
            &room_audience,
            Some(&exec_approval_id),
            EvidenceVisibility::PrivateOwner,
            false,
            &fx.snapshot,
        )
        .unwrap_err()
        .reason,
        DisclosureDenialReason::DisclosureApprovalMustBeSeparate
    );

    // Disclosure approval carrying explicit granted_scopes that omit required
    // portfolio.read must fail closed WITHOUT consuming its single-use allowance.
    let narrow_disc_approval_id = insert_approved_request(
        &fx.verifier,
        ApprovedRequestInput {
            approval_id: "apr_disclose_narrow_scope",
            run_id: &fx.run_id,
            tool: TOOL_ID_PORTFOLIO_INSPECT,
            digest: canon.digest(),
            target: &fx.target,
            authorizer: &fx.owner,
            acting_principal: fx.owner.id(),
            audience: DisclosureAudience::Room(fx.room_id.clone()),
            policy_rev: rev(1),
            granted_scopes: Some(BTreeSet::from([scope("watchlist.read")])),
        },
    );
    assert_eq!(
        eval_disclosure(
            &room_audience,
            Some(&narrow_disc_approval_id),
            EvidenceVisibility::PrivateOwner,
            false,
            &fx.snapshot,
        )
        .unwrap_err()
        .reason,
        DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::ApprovalScopeDenied)
    );
    assert_eq!(
        fx.verifier
            .inspect_status(&narrow_disc_approval_id)
            .unwrap(),
        Some((ApprovalStatus::Approved, 0)),
        "scope-mismatched disclosure approval must not be burned"
    );

    // Separate single-use disclosure approval bound to DisclosureAudience::Room succeeds once.
    let disc_approval_id = insert_approved_request(
        &fx.verifier,
        ApprovedRequestInput {
            approval_id: "apr_disclose_room",
            run_id: &fx.run_id,
            tool: TOOL_ID_PORTFOLIO_INSPECT,
            digest: canon.digest(),
            target: &fx.target,
            authorizer: &fx.owner,
            acting_principal: fx.owner.id(),
            audience: DisclosureAudience::Room(fx.room_id.clone()),
            policy_rev: rev(1),
            granted_scopes: None,
        },
    );
    let verified = eval_disclosure(
        &room_audience,
        Some(&disc_approval_id),
        EvidenceVisibility::PrivateOwner,
        false,
        &fx.snapshot,
    )
    .expect("separate disclosure approval + full layer authorization must succeed");
    assert_eq!(verified.target_audience, room_audience);
    assert!(verified.disclosure_approval.unwrap().consumed);

    // Replaying the single-use disclosure approval fails closed.
    assert_eq!(
        eval_disclosure(
            &room_audience,
            Some(&disc_approval_id),
            EvidenceVisibility::PrivateOwner,
            false,
            &fx.snapshot,
        )
        .unwrap_err()
        .detail_code,
        "approval_allowance_exhausted"
    );

    // Revoked evidence always fails closed regardless of approvals or policy.
    assert_eq!(
        eval_disclosure(
            &owner_audience,
            None,
            EvidenceVisibility::RedactedAfterRevocation,
            true,
            &fx.snapshot,
        )
        .unwrap_err()
        .reason,
        DisclosureDenialReason::EvidenceRevoked
    );

    // Swapping an active delegation from another run, room, or bot (same user
    // and execution generation) must fail closed in evaluate_disclosure_authority.
    {
        let mut wrong_run_snap = fx.snapshot.clone();
        wrong_run_snap.delegation = InitiatingDelegation::new(InitiatingDelegationSpec {
            acting_bot_principal: fx.bot_p.clone(),
            acting_bot_id: BotId::parse("bot_analyst").unwrap(),
            acting_bot_version: BotVersion::initial(),
            initiating_user: fx.owner.clone(),
            initiating_session_id: "sess_other".to_owned(),
            initiating_role: PrincipalRole::Owner,
            room_id: fx.room_id.clone(),
            turn_id: TurnId::parse("trn_other").unwrap(),
            run_id: BotRunId::parse("run_other").unwrap(),
            execution_generation: ExecutionGeneration::initial(),
            delegated_capabilities: fx.snapshot.delegation.delegated_capabilities().clone(),
            delegated_tools: fx.snapshot.delegation.delegated_tools().clone(),
            delegated_scopes: fx.snapshot.delegation.delegated_scopes().clone(),
            processing_policy: ProcessingPolicy::local_default(),
            allow_room_disclosure: true,
            active: true,
        })
        .unwrap();
        assert_eq!(
            eval_disclosure(
                &room_audience,
                None,
                EvidenceVisibility::Room,
                false,
                &wrong_run_snap,
            )
            .unwrap_err()
            .reason,
            DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::DelegationInactive)
        );

        let mut wrong_room_snap = fx.snapshot.clone();
        wrong_room_snap.delegation = InitiatingDelegation::new(InitiatingDelegationSpec {
            acting_bot_principal: fx.bot_p.clone(),
            acting_bot_id: BotId::parse("bot_analyst").unwrap(),
            acting_bot_version: BotVersion::initial(),
            initiating_user: fx.owner.clone(),
            initiating_session_id: "sess_other".to_owned(),
            initiating_role: PrincipalRole::Owner,
            room_id: RoomId::parse("rm_other").unwrap(),
            turn_id: TurnId::parse("trn_1").unwrap(),
            run_id: fx.run_id.clone(),
            execution_generation: ExecutionGeneration::initial(),
            delegated_capabilities: fx.snapshot.delegation.delegated_capabilities().clone(),
            delegated_tools: fx.snapshot.delegation.delegated_tools().clone(),
            delegated_scopes: fx.snapshot.delegation.delegated_scopes().clone(),
            processing_policy: ProcessingPolicy::local_default(),
            allow_room_disclosure: true,
            active: true,
        })
        .unwrap();
        assert_eq!(
            eval_disclosure(
                &room_audience,
                None,
                EvidenceVisibility::Room,
                false,
                &wrong_room_snap,
            )
            .unwrap_err()
            .reason,
            DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::RoomMismatch)
        );

        let mut wrong_bot_snap = fx.snapshot.clone();
        wrong_bot_snap.delegation = InitiatingDelegation::new(InitiatingDelegationSpec {
            acting_bot_principal: fx.bot_p.clone(),
            acting_bot_id: BotId::parse("bot_imposter").unwrap(),
            acting_bot_version: BotVersion::initial(),
            initiating_user: fx.owner.clone(),
            initiating_session_id: "sess_other".to_owned(),
            initiating_role: PrincipalRole::Owner,
            room_id: fx.room_id.clone(),
            turn_id: TurnId::parse("trn_1").unwrap(),
            run_id: fx.run_id.clone(),
            execution_generation: ExecutionGeneration::initial(),
            delegated_capabilities: fx.snapshot.delegation.delegated_capabilities().clone(),
            delegated_tools: fx.snapshot.delegation.delegated_tools().clone(),
            delegated_scopes: fx.snapshot.delegation.delegated_scopes().clone(),
            processing_policy: ProcessingPolicy::local_default(),
            allow_room_disclosure: true,
            active: true,
        })
        .unwrap();
        assert_eq!(
            eval_disclosure(
                &room_audience,
                None,
                EvidenceVisibility::Room,
                false,
                &wrong_bot_snap,
            )
            .unwrap_err()
            .reason,
            DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::BotIdentityMismatch)
        );
    }

    // Revoking a required scope or tool grant before disclosure fails closed even on Room visibility.
    {
        let mut scope_removed = fx.snapshot.clone();
        scope_removed.room.allowed_scopes.clear();
        assert_eq!(
            eval_disclosure(
                &room_audience,
                None,
                EvidenceVisibility::Room,
                false,
                &scope_removed,
            )
            .unwrap_err()
            .reason,
            DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::RoomPolicyScopeDenied)
        );

        let mut grant_removed = fx.snapshot.clone();
        grant_removed
            .tool_grants
            .remove(&tool_id(TOOL_ID_PORTFOLIO_INSPECT));
        assert_eq!(
            eval_disclosure(
                &room_audience,
                None,
                EvidenceVisibility::Room,
                false,
                &grant_removed,
            )
            .unwrap_err()
            .reason,
            DisclosureDenialReason::AuthorityChanged(AuthorityDenialReason::ToolGrantMissing)
        );
    }

    // Verify InMemoryApprovalVerifier directly enforces owner mismatch.
    let check_inv = ApprovalInvocation {
        run_id: fx.run_id.clone(),
        tool_id: tool_id(TOOL_ID_PORTFOLIO_INSPECT),
        tool_version: tool_ver(INITIAL_READONLY_TOOL_VERSION),
        canonical_args_digest: canon.digest().clone(),
        target: fx.target.clone(),
        acting_principal: fx.owner.id().clone(),
        disclosure_audience: DisclosureAudience::PrivateOwner(fx.owner.id().clone()),
        destination: dest,
        invoked_at_epoch_ms: NOW_EPOCH_MS,
        policy_revision: rev(1),
    };
    assert!(
        fx.verifier
            .verify_approval(&exec_approval_id, &check_inv, fx.other_human.id())
            .is_err()
    );
}
