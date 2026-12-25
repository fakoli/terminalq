use std::collections::BTreeSet;
use terminalq_domain::bot::{
    BotId, DEFAULT_LOCAL_ENDPOINT_ID, DisclosureAuthorization, ProcessingDestination,
    ProcessingPolicy, SpendingPolicy,
};
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::{
    AttributionError, BotActionAttribution, CallerIdentity, CallerResolutionInput,
    DestinationCheckRequest, ObjectVisibility, OperationKind, PolicyDenialReason,
    PolicyEvalContext, PolicyMode, PolicyOutcome, PolicyService, PrincipalRole, ProtectedObject,
    ProtectedSurface, RoomPolicyContext, ServiceAuthorizationRequest, ServiceScope,
    contains_sensitive_marker, redact_diagnostic_text,
};
use terminalq_domain::room::{ResourceId, Room, RoomId};

fn human(id: &str, name: &str) -> Principal {
    Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Human, name).unwrap()
}

fn bot(id: &str, name: &str) -> Principal {
    Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Bot, name).unwrap()
}

fn scope_set(items: &[&str]) -> BTreeSet<ServiceScope> {
    items
        .iter()
        .map(|item| ServiceScope::parse(item).unwrap())
        .collect()
}

#[test]
fn resolve_caller_requires_authenticated_session_never_trusting_client_headers() {
    for mode in [PolicyMode::Synthetic, PolicyMode::Live] {
        let policy = PolicyService::new(mode);
        let denial = policy
            .resolve_caller(CallerResolutionInput {
                authenticated_session: None,
                client_supplied_principal_ids: &["prn_owner_human"],
                surface: ProtectedSurface::Rest,
                operation: OperationKind::Read,
                policy_revision: Revision::new(1).unwrap(),
                timestamp_epoch_ms: 1_700_000_000_000,
            })
            .expect_err("unauthenticated request with client user id must fail closed");

        assert_eq!(denial.reason, PolicyDenialReason::Unauthenticated);
        assert_eq!(denial.audit.outcome, PolicyOutcome::Deny);
        assert_eq!(denial.audit.principal_id, None);
        assert_eq!(denial.audit.mode, mode);
    }
}

#[test]
fn resolve_caller_checks_all_client_supplied_principal_assertions() {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let alice = human("prn_alice", "Alice");
    let identity =
        CallerIdentity::authenticated_human(alice, "ses_alice_001", PrincipalRole::Owner).unwrap();

    // First assertion matches, second disagrees -> must still fail closed.
    let denial = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(identity),
            client_supplied_principal_ids: &["prn_alice", "prn_bob"],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Read,
            policy_revision: Revision::new(2).unwrap(),
            timestamp_epoch_ms: 1_700_000_000_001,
        })
        .expect_err("any conflicting client principal assertion must fail closed");

    assert_eq!(denial.reason, PolicyDenialReason::PrincipalSpoofingRejected);
    assert_eq!(
        denial.audit.principal_id.as_ref().map(PrincipalId::as_str),
        Some("prn_alice")
    );
}

#[test]
fn bot_action_records_full_attribution_and_rejects_invalid_principals() {
    let alice = human("prn_alice", "Alice");
    let wire_bot = bot("prn_bot_wire", "Wire Bot");
    let bot_id = BotId::parse("bot_wire").unwrap();
    let room_id = RoomId::parse("rm_desk-alpha").unwrap();
    let run_id = BotRunId::parse("run_0001").unwrap();

    assert_eq!(
        BotActionAttribution::new(
            alice.clone(),
            bot_id.clone(),
            alice.clone(),
            "ses_1",
            PrincipalRole::Owner,
            room_id.clone(),
            run_id.clone(),
        ),
        Err(AttributionError::ExpectedBotPrincipal)
    );
    assert_eq!(
        BotActionAttribution::new(
            wire_bot.clone(),
            bot_id.clone(),
            wire_bot.clone(),
            "ses_1",
            PrincipalRole::Owner,
            room_id.clone(),
            run_id.clone(),
        ),
        Err(AttributionError::ExpectedHumanPrincipal)
    );
    assert_eq!(
        BotActionAttribution::new(
            wire_bot.clone(),
            bot_id.clone(),
            alice.clone(),
            "   ",
            PrincipalRole::Owner,
            room_id.clone(),
            run_id.clone(),
        ),
        Err(AttributionError::EmptySessionId)
    );

    let attribution = BotActionAttribution::new(
        wire_bot,
        bot_id.clone(),
        alice,
        "ses_alice_42",
        PrincipalRole::Owner,
        room_id.clone(),
        run_id.clone(),
    )
    .expect("valid bot attribution");

    let policy = PolicyService::new(PolicyMode::Synthetic);
    let (resolved, audit) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(CallerIdentity::bot_action(attribution)),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::ToolResult,
            operation: OperationKind::ExecuteService,
            policy_revision: Revision::new(3).unwrap(),
            timestamp_epoch_ms: 1_700_000_000_002,
        })
        .expect("bot action resolves with full attribution");

    assert!(resolved.is_bot_action());
    assert_eq!(resolved.initiating_user_id().as_str(), "prn_alice");
    assert_eq!(audit.acting_bot_id.as_ref(), Some(&bot_id));
    assert_eq!(audit.room_id.as_ref(), Some(&room_id));
    assert_eq!(audit.originating_execution.as_ref(), Some(&run_id));
    assert_eq!(audit.outcome, PolicyOutcome::Allow);
    assert!(audit.is_free_of_sensitive_markers());
}

#[test]
fn cross_principal_access_is_denied_across_all_ten_surfaces_without_leaking_previews() {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let alice = human("prn_alice", "Alice");
    let bob = human("prn_bob", "Bob");

    let (alice_caller, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(
                CallerIdentity::authenticated_human(
                    alice.clone(),
                    "ses_alice",
                    PrincipalRole::Owner,
                )
                .unwrap(),
            ),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Read,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: 100,
        })
        .unwrap();

    let (bob_caller, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(
                CallerIdentity::authenticated_human(bob, "ses_bob", PrincipalRole::Owner).unwrap(),
            ),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Read,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: 100,
        })
        .unwrap();

    for surface in ProtectedSurface::ALL {
        let obj = ProtectedObject::private(
            ResourceId::parse(format!("obj_{}", surface.as_str())).unwrap(),
            surface,
            alice.id().clone(),
        );

        let allow = policy
            .authorize_object_access(
                &alice_caller,
                &obj,
                None,
                OperationKind::Read,
                Revision::new(1).unwrap(),
                200,
            )
            .expect("owner may read own object");
        assert_eq!(allow.outcome, PolicyOutcome::Allow);

        let denial = policy
            .authorize_object_access(
                &bob_caller,
                &obj,
                None,
                OperationKind::Read,
                Revision::new(1).unwrap(),
                200,
            )
            .expect_err("other principal must be denied");
        assert_eq!(
            denial.reason,
            PolicyDenialReason::CrossPrincipalAccessDenied
        );
        let serialized = denial.audit.to_redacted_json();
        let parsed: serde_json::Value =
            serde_json::from_str(&serialized).expect("audit JSON must be valid");
        assert_eq!(parsed["outcome"], "deny");
        assert_eq!(parsed["surface"], surface.as_str());
        assert!(!contains_sensitive_marker(&serialized));
        assert!(!serialized.contains("holdings"));
        assert!(!serialized.contains("preview"));
    }
}

#[test]
fn private_and_shared_grant_objects_require_explicit_bot_grants_and_roles() {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let alice = human("prn_alice", "Alice");
    let bob = human("prn_bob", "Bob");
    let wire_bot = bot("prn_bot_wire", "Wire Bot");
    let bot_id = BotId::parse("bot_wire").unwrap();
    let other_bot_id = BotId::parse("bot_other").unwrap();

    let bot_attr = BotActionAttribution::new(
        wire_bot,
        bot_id.clone(),
        alice.clone(),
        "ses_alice",
        PrincipalRole::Owner,
        RoomId::parse("rm_alpha").unwrap(),
        BotRunId::parse("run_priv_1").unwrap(),
    )
    .unwrap();
    let (bot_caller, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(CallerIdentity::bot_action(bot_attr)),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Memory,
            operation: OperationKind::Read,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: 100,
        })
        .unwrap();

    // Private object without bot grant denies bot read.
    let private_no_grant = ProtectedObject::private(
        ResourceId::parse("mem_priv_1").unwrap(),
        ProtectedSurface::Memory,
        alice.id().clone(),
    );
    assert_eq!(
        policy
            .authorize_object_access(
                &bot_caller,
                &private_no_grant,
                None,
                OperationKind::Read,
                Revision::new(1).unwrap(),
                101,
            )
            .expect_err("private object must require explicit bot grant")
            .reason,
        PolicyDenialReason::BotGrantRequired
    );

    // Private object with a different bot granted still denies wire_bot.
    let private_other_bot = private_no_grant.clone().with_allowed_bot(other_bot_id);
    assert_eq!(
        policy
            .authorize_object_access(
                &bot_caller,
                &private_other_bot,
                None,
                OperationKind::Read,
                Revision::new(1).unwrap(),
                102,
            )
            .expect_err("unlisted bot must be denied")
            .reason,
        PolicyDenialReason::BotGrantRequired
    );

    // Private object with explicit grant allows read but still denies mutation.
    let private_with_grant = private_no_grant.with_allowed_bot(bot_id.clone());
    assert!(
        policy
            .authorize_object_access(
                &bot_caller,
                &private_with_grant,
                None,
                OperationKind::Read,
                Revision::new(1).unwrap(),
                103,
            )
            .is_ok()
    );
    assert_eq!(
        policy
            .authorize_object_access(
                &bot_caller,
                &private_with_grant,
                None,
                OperationKind::Write,
                Revision::new(1).unwrap(),
                104,
            )
            .expect_err("bot cannot mutate private object even with read grant")
            .reason,
        PolicyDenialReason::BotMutationDenied
    );

    // SharedGrant enforces both explicit bot grants and required_read_role.
    let mut shared = ProtectedObject::shared_grant(
        ResourceId::parse("doc_shared_1").unwrap(),
        ProtectedSurface::Artifact,
        alice.id().clone(),
        BTreeSet::from([bob.id().clone()]),
    );
    shared.required_read_role = PrincipalRole::Member;

    assert_eq!(
        policy
            .authorize_object_access(
                &bot_caller,
                &shared,
                None,
                OperationKind::Read,
                Revision::new(1).unwrap(),
                105,
            )
            .expect_err("shared grant must require explicit bot grant")
            .reason,
        PolicyDenialReason::BotGrantRequired
    );
    let shared_with_bot = shared.clone().with_allowed_bot(bot_id);
    assert!(
        policy
            .authorize_object_access(
                &bot_caller,
                &shared_with_bot,
                None,
                OperationKind::Read,
                Revision::new(1).unwrap(),
                106,
            )
            .is_ok()
    );

    // Allowlisted Reader on a SharedGrant requiring Member is denied with InsufficientRole.
    let (bob_reader, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(
                CallerIdentity::authenticated_human(bob, "ses_bob", PrincipalRole::Reader).unwrap(),
            ),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Artifact,
            operation: OperationKind::Read,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: 107,
        })
        .unwrap();
    assert_eq!(
        policy
            .authorize_object_access(
                &bob_reader,
                &shared,
                None,
                OperationKind::Read,
                Revision::new(1).unwrap(),
                108,
            )
            .expect_err("Reader must be denied on SharedGrant requiring Member")
            .reason,
        PolicyDenialReason::InsufficientRole
    );
}

#[test]
fn room_visibility_enforces_revision_downgraded_owner_role_and_bot_isolation() {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let alice = human("prn_alice", "Alice");
    let bob = human("prn_bob", "Bob");
    let wire_bot = bot("prn_bot_wire", "Wire Bot");
    let bot_id = BotId::parse("bot_wire").unwrap();

    let room_a = Room::new(
        RoomId::parse("rm_alpha").unwrap(),
        &alice,
        vec![alice.id().clone()],
    )
    .unwrap();
    let room_a_ctx = RoomPolicyContext::new(room_a.clone(), Revision::new(2).unwrap())
        .with_allowed_bot(bot_id.clone());

    let room_b = Room::new(
        RoomId::parse("rm_beta").unwrap(),
        &alice,
        vec![alice.id().clone()],
    )
    .unwrap();
    let room_b_ctx =
        RoomPolicyContext::new(room_b, Revision::new(2).unwrap()).with_allowed_bot(bot_id.clone());

    let bot_in_room_a = BotActionAttribution::new(
        wire_bot,
        bot_id,
        alice.clone(),
        "ses_alice",
        PrincipalRole::Owner,
        RoomId::parse("rm_alpha").unwrap(),
        BotRunId::parse("run_alpha_1").unwrap(),
    )
    .unwrap();
    let (bot_caller, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(CallerIdentity::bot_action(bot_in_room_a)),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Memory,
            operation: OperationKind::Read,
            policy_revision: Revision::new(2).unwrap(),
            timestamp_epoch_ms: 100,
        })
        .unwrap();

    let room_a_obj = ProtectedObject::room_scoped(
        ResourceId::parse("mem_alpha_1").unwrap(),
        ProtectedSurface::Memory,
        RoomId::parse("rm_alpha").unwrap(),
        alice.id().clone(),
    );
    let room_b_obj = ProtectedObject::room_scoped(
        ResourceId::parse("mem_beta_1").unwrap(),
        ProtectedSurface::Memory,
        RoomId::parse("rm_beta").unwrap(),
        alice.id().clone(),
    );

    // Stale room policy context (rev 2 vs active rev 3) fails closed in both direct & batch paths.
    let stale_err = policy
        .authorize_object_access(
            &bot_caller,
            &room_a_obj,
            Some(&room_a_ctx),
            OperationKind::Read,
            Revision::new(3).unwrap(),
            200,
        )
        .expect_err("stale room context must fail closed");
    assert_eq!(stale_err.reason, PolicyDenialReason::PolicyRevisionMismatch);

    let stale_batch = policy.filter_authorized(
        &bot_caller,
        vec![("alpha", room_a_obj.clone())],
        PolicyEvalContext {
            room_context: Some(&room_a_ctx),
            operation: OperationKind::Read,
            policy_revision: Revision::new(3).unwrap(),
            timestamp_epoch_ms: 200,
        },
        |(_, obj)| obj.clone(),
    );
    assert!(stale_batch.is_empty());

    // Current revision succeeds for bot in room A, denied for room B.
    assert!(
        policy
            .authorize_object_access(
                &bot_caller,
                &room_a_obj,
                Some(&room_a_ctx),
                OperationKind::Read,
                Revision::new(2).unwrap(),
                200,
            )
            .is_ok()
    );
    assert_eq!(
        policy
            .authorize_object_access(
                &bot_caller,
                &room_b_obj,
                Some(&room_b_ctx),
                OperationKind::Read,
                Revision::new(2).unwrap(),
                200,
            )
            .expect_err("bot scoped to rm_alpha must not read rm_beta")
            .reason,
        PolicyDenialReason::BotCrossRoomAccessDenied
    );

    // Owner whose room role was reduced to Reader cannot perform Member-only Write.
    let (alice_caller, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(
                CallerIdentity::authenticated_human(
                    alice.clone(),
                    "ses_alice",
                    PrincipalRole::Owner,
                )
                .unwrap(),
            ),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Write,
            policy_revision: Revision::new(2).unwrap(),
            timestamp_epoch_ms: 201,
        })
        .unwrap();
    let downgraded_ctx = RoomPolicyContext::new(room_a, Revision::new(2).unwrap())
        .with_member_role(alice.id().clone(), PrincipalRole::Reader);
    assert_eq!(
        policy
            .authorize_object_access(
                &alice_caller,
                &room_a_obj,
                Some(&downgraded_ctx),
                OperationKind::Write,
                Revision::new(2).unwrap(),
                202,
            )
            .expect_err("owner downgraded to Reader in room must not write Member-only object")
            .reason,
        PolicyDenialReason::InsufficientRole
    );

    // Batch filter omits cross-principal and deleted items.
    let (bob_caller, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(
                CallerIdentity::authenticated_human(bob.clone(), "ses_bob", PrincipalRole::Member)
                    .unwrap(),
            ),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Search,
            operation: OperationKind::Read,
            policy_revision: Revision::new(2).unwrap(),
            timestamp_epoch_ms: 200,
        })
        .unwrap();

    let items = vec![
        (
            "secret_alice_holding",
            ProtectedObject::private(
                ResourceId::parse("mem_alice").unwrap(),
                ProtectedSurface::Search,
                alice.id().clone(),
            ),
        ),
        (
            "bob_own_note",
            ProtectedObject::private(
                ResourceId::parse("mem_bob").unwrap(),
                ProtectedSurface::Search,
                bob.id().clone(),
            ),
        ),
        (
            "deleted_bob_note",
            ProtectedObject {
                object_id: ResourceId::parse("mem_bob_del").unwrap(),
                surface: ProtectedSurface::Search,
                visibility: ObjectVisibility::DeletedOrRevoked,
                required_read_role: PrincipalRole::Reader,
                required_write_role: PrincipalRole::Owner,
            },
        ),
    ];

    let visible = policy.filter_authorized(
        &bob_caller,
        items,
        PolicyEvalContext {
            room_context: None,
            operation: OperationKind::Read,
            policy_revision: Revision::new(2).unwrap(),
            timestamp_epoch_ms: 250,
        },
        |(_, obj)| obj.clone(),
    );
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].0, "bob_own_note");
}

#[test]
fn intersectional_service_authorization_strictly_intersects_approved_read_only_scopes() {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let alice = human("prn_alice", "Alice");
    let wire_bot = bot("prn_bot_wire", "Wire Bot");
    let attribution = BotActionAttribution::new(
        wire_bot,
        BotId::parse("bot_wire").unwrap(),
        alice.clone(),
        "ses_alice",
        PrincipalRole::Owner,
        RoomId::parse("rm_alpha").unwrap(),
        BotRunId::parse("run_svc_1").unwrap(),
    )
    .unwrap();
    let (caller, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(CallerIdentity::bot_action(attribution)),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::ToolResult,
            operation: OperationKind::ExecuteService,
            policy_revision: Revision::new(4).unwrap(),
            timestamp_epoch_ms: 300,
        })
        .unwrap();

    let base_request = ServiceAuthorizationRequest {
        caller,
        binding_owner: alice.id().clone(),
        binding_revoked: false,
        initiating_user_scopes: scope_set(&[
            "portfolio.read",
            "watchlist.read",
            "market_data.read",
        ]),
        room_policy_scopes: scope_set(&["portfolio.read", "watchlist.read"]),
        bot_grant_scopes: scope_set(&["portfolio.read", "market_data.read"]),
        binding_scopes: scope_set(&["portfolio.read", "watchlist.read"]),
        approval_scopes: scope_set(&["portfolio.read"]),
        requested_scopes: scope_set(&["portfolio.read"]),
        approval_granted_by_human: true,
        approval_expired: false,
        policy_revision_matches: true,
        room_id: Some(RoomId::parse("rm_alpha").unwrap()),
        object_id: Some(ResourceId::parse("svc_portfolio").unwrap()),
        policy_revision: Revision::new(4).unwrap(),
        timestamp_epoch_ms: 301,
    };

    let grant = policy
        .evaluate_service_authorization(&base_request)
        .expect("strict 5-way intersection must succeed");
    assert_eq!(grant.effective_scopes, scope_set(&["portfolio.read"]));
    assert_eq!(grant.granted_scopes, scope_set(&["portfolio.read"]));
    assert_eq!(
        grant.audit.room_id.as_ref().map(RoomId::as_str),
        Some("rm_alpha")
    );

    // Conflicting bot execution room fails closed and preserves bot room in audit.
    let mut conflicting_room = base_request.clone();
    conflicting_room.room_id = Some(RoomId::parse("rm_beta").unwrap());
    let room_err = policy
        .evaluate_service_authorization(&conflicting_room)
        .expect_err("conflicting bot room must fail closed");
    assert_eq!(
        room_err.reason,
        PolicyDenialReason::BotCrossRoomAccessDenied
    );
    assert_eq!(
        room_err.audit.room_id.as_ref().map(RoomId::as_str),
        Some("rm_alpha")
    );

    // Requesting a scope missing from even one factor (e.g. approval) must fail closed.
    let mut expanded = base_request.clone();
    expanded.requested_scopes = scope_set(&["watchlist.read"]);
    assert_eq!(
        policy
            .evaluate_service_authorization(&expanded)
            .expect_err("delegation expansion must fail closed")
            .reason,
        PolicyDenialReason::ScopeIntersectionDenied
    );

    // Unknown/unapproved non-D003 capability fails closed even if present in all 5 sets.
    let mut unsupported = base_request.clone();
    unsupported.requested_scopes = scope_set(&["broker.export"]);
    unsupported.initiating_user_scopes = scope_set(&["broker.export"]);
    unsupported.room_policy_scopes = scope_set(&["broker.export"]);
    unsupported.bot_grant_scopes = scope_set(&["broker.export"]);
    unsupported.binding_scopes = scope_set(&["broker.export"]);
    unsupported.approval_scopes = scope_set(&["broker.export"]);
    assert_eq!(
        policy
            .evaluate_service_authorization(&unsupported)
            .expect_err("unapproved capability outside D003 allowlist must fail closed")
            .reason,
        PolicyDenialReason::UnsupportedServiceScope
    );

    // Model output / non-human approval must fail closed.
    let mut bot_self_approved = base_request.clone();
    bot_self_approved.approval_granted_by_human = false;
    assert_eq!(
        policy
            .evaluate_service_authorization(&bot_self_approved)
            .expect_err("bot self-approval must fail closed")
            .reason,
        PolicyDenialReason::HumanApprovalRequired
    );

    // Revoked binding must fail closed.
    let mut revoked = base_request.clone();
    revoked.binding_revoked = true;
    assert_eq!(
        policy
            .evaluate_service_authorization(&revoked)
            .expect_err("revoked binding must fail closed")
            .reason,
        PolicyDenialReason::BindingRevoked
    );

    // Cross-principal binding owner must fail closed.
    let mut other_owner = base_request.clone();
    other_owner.binding_owner = PrincipalId::parse("prn_bob").unwrap();
    assert_eq!(
        policy
            .evaluate_service_authorization(&other_owner)
            .expect_err("cross-principal binding must fail closed")
            .reason,
        PolicyDenialReason::CrossPrincipalAccessDenied
    );

    // Trading/write scopes must always fail closed.
    let mut trade_scope = base_request;
    trade_scope.requested_scopes = scope_set(&["trade.execute"]);
    trade_scope.initiating_user_scopes = scope_set(&["trade.execute"]);
    trade_scope.room_policy_scopes = scope_set(&["trade.execute"]);
    trade_scope.bot_grant_scopes = scope_set(&["trade.execute"]);
    trade_scope.binding_scopes = scope_set(&["trade.execute"]);
    trade_scope.approval_scopes = scope_set(&["trade.execute"]);
    assert_eq!(
        policy
            .evaluate_service_authorization(&trade_scope)
            .expect_err("trading/write scope must fail closed")
            .reason,
        PolicyDenialReason::ForbiddenWriteScope
    );
}

#[test]
fn processing_destination_delegates_policy_and_preserves_bot_room() {
    let policy = PolicyService::new(PolicyMode::Live);
    let alice = human("prn_alice", "Alice");
    let bob = human("prn_bob", "Bob");
    let wire_bot = bot("prn_bot_wire", "Wire Bot");
    let (caller, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(
                CallerIdentity::authenticated_human(
                    alice.clone(),
                    "ses_alice",
                    PrincipalRole::Owner,
                )
                .unwrap(),
            ),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::ProcessDestination,
            policy_revision: Revision::new(7).unwrap(),
            timestamp_epoch_ms: 400,
        })
        .unwrap();

    // 1. Local Anvil router is permitted by default.
    let local_grant = policy
        .evaluate_destination(&DestinationCheckRequest {
            caller: caller.clone(),
            destination: PolicyService::default_local_destination(),
            policy: ProcessingPolicy::local_default(),
            requested_data_scope: "room_summary".to_owned(),
            disclosure_authorization: None,
            active_policy_revision: Revision::new(7).unwrap(),
            room_id: None,
            object_id: None,
            timestamp_epoch_ms: 401,
        })
        .expect("local_anvil must be permitted by default");
    assert_eq!(
        local_grant.destination,
        ProcessingDestination::local(DEFAULT_LOCAL_ENDPOINT_ID).unwrap()
    );
    assert_eq!(local_grant.audit.destination_kind, Some("local"));

    // 2. Paid AI services fail closed even with opt-in and spending cap.
    let paid_policy = ProcessingPolicy::local_default()
        .with_paid_api_opt_in(SpendingPolicy::new(10_000, "USD").unwrap());
    let paid_denial = policy
        .evaluate_destination(&DestinationCheckRequest {
            caller: caller.clone(),
            destination: ProcessingDestination::paid_api("openai", "ext_paid").unwrap(),
            policy: paid_policy,
            requested_data_scope: "room_summary".to_owned(),
            disclosure_authorization: None,
            active_policy_revision: Revision::new(7).unwrap(),
            room_id: None,
            object_id: None,
            timestamp_epoch_ms: 402,
        })
        .expect_err("paid AI must remain disabled by default");
    assert_eq!(paid_denial.reason, PolicyDenialReason::PaidAiDisabled);

    // 3. Unselected external destination fails closed.
    let ext_unselected = policy
        .evaluate_destination(&DestinationCheckRequest {
            caller: caller.clone(),
            destination: ProcessingDestination::external("partner_relay").unwrap(),
            policy: ProcessingPolicy::local_default(),
            requested_data_scope: "redacted_summary".to_owned(),
            disclosure_authorization: None,
            active_policy_revision: Revision::new(7).unwrap(),
            room_id: None,
            object_id: None,
            timestamp_epoch_ms: 403,
        })
        .expect_err("unselected external destination must fail closed");
    assert_eq!(
        ext_unselected.reason,
        PolicyDenialReason::ExternalDestinationNotSelected
    );

    // 4. Selected external destination without disclosure authorization fails closed.
    let ext_policy = ProcessingPolicy::local_default()
        .with_selected_external_destinations(["partner_relay"])
        .unwrap();
    let ext_no_auth = policy
        .evaluate_destination(&DestinationCheckRequest {
            caller: caller.clone(),
            destination: ProcessingDestination::external("partner_relay").unwrap(),
            policy: ext_policy.clone(),
            requested_data_scope: "redacted_summary".to_owned(),
            disclosure_authorization: None,
            active_policy_revision: Revision::new(7).unwrap(),
            room_id: None,
            object_id: None,
            timestamp_epoch_ms: 404,
        })
        .expect_err("missing disclosure authorization must fail closed");
    assert_eq!(
        ext_no_auth.reason,
        PolicyDenialReason::DisclosureAuthorizationRequired
    );

    // 5. Disclosure authorization from another principal fails closed.
    let bob_auth = DisclosureAuthorization::grant(
        &bob,
        "partner_relay",
        "redacted_summary",
        Revision::new(7).unwrap(),
    )
    .unwrap();
    let wrong_authorizer = policy
        .evaluate_destination(&DestinationCheckRequest {
            caller: caller.clone(),
            destination: ProcessingDestination::external("partner_relay").unwrap(),
            policy: ext_policy.clone(),
            requested_data_scope: "redacted_summary".to_owned(),
            disclosure_authorization: Some(bob_auth),
            active_policy_revision: Revision::new(7).unwrap(),
            room_id: None,
            object_id: None,
            timestamp_epoch_ms: 405,
        })
        .expect_err("disclosure authorization by non-owner must fail closed");
    assert_eq!(
        wrong_authorizer.reason,
        PolicyDenialReason::DisclosureAuthorizerMismatch
    );

    // 6. Explicitly selected destination + owner disclosure authorization succeeds.
    let alice_auth = DisclosureAuthorization::grant(
        &alice,
        "partner_relay",
        "redacted_summary",
        Revision::new(7).unwrap(),
    )
    .unwrap();
    let ext_ok = policy
        .evaluate_destination(&DestinationCheckRequest {
            caller,
            destination: ProcessingDestination::external("partner_relay").unwrap(),
            policy: ext_policy,
            requested_data_scope: "redacted_summary".to_owned(),
            disclosure_authorization: Some(alice_auth),
            active_policy_revision: Revision::new(7).unwrap(),
            room_id: None,
            object_id: None,
            timestamp_epoch_ms: 406,
        })
        .expect("explicitly selected and owner-authorized external destination succeeds");
    assert_eq!(ext_ok.audit.destination_kind, Some("external"));

    // 7. Bot destination check rejects conflicting room_id and preserves bot room in audit.
    let bot_attr = BotActionAttribution::new(
        wire_bot,
        BotId::parse("bot_wire").unwrap(),
        alice,
        "ses_alice",
        PrincipalRole::Owner,
        RoomId::parse("rm_alpha").unwrap(),
        BotRunId::parse("run_dst_1").unwrap(),
    )
    .unwrap();
    let (bot_caller, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(CallerIdentity::bot_action(bot_attr)),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::ProcessDestination,
            policy_revision: Revision::new(7).unwrap(),
            timestamp_epoch_ms: 407,
        })
        .unwrap();
    let dst_room_err = policy
        .evaluate_destination(&DestinationCheckRequest {
            caller: bot_caller,
            destination: PolicyService::default_local_destination(),
            policy: ProcessingPolicy::local_default(),
            requested_data_scope: "room_summary".to_owned(),
            disclosure_authorization: None,
            active_policy_revision: Revision::new(7).unwrap(),
            room_id: Some(RoomId::parse("rm_beta").unwrap()),
            object_id: None,
            timestamp_epoch_ms: 408,
        })
        .expect_err("conflicting bot room on destination check must fail closed");
    assert_eq!(
        dst_room_err.reason,
        PolicyDenialReason::BotCrossRoomAccessDenied
    );
    assert_eq!(
        dst_room_err.audit.room_id.as_ref().map(RoomId::as_str),
        Some("rm_alpha")
    );
}

#[test]
fn diagnostic_redaction_strips_credentials_without_false_positives_on_identifiers() {
    assert_eq!(
        redact_diagnostic_text("Authorization: Bearer sk-1234567890"),
        "[redacted]"
    );
    assert_eq!(
        redact_diagnostic_text("Cookie: tq_session=deadbeef"),
        "[redacted]"
    );
    assert_eq!(
        redact_diagnostic_text("room=rm_desk-alpha object=obj_task-1 outcome=allow"),
        "room=rm_desk-alpha object=obj_task-1 outcome=allow"
    );
}
