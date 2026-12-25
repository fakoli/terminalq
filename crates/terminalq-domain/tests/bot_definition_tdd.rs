use std::collections::BTreeSet;
use terminalq_domain::bot::{
    BotCapability, BotDefinition, BotDefinitionError, BotDefinitionSpec, BotId, BotOutputType,
    BotVersion, DEFAULT_LOCAL_ENDPOINT_ID, DisclosureAuthorization, EffectiveBotPermissions,
    HarnessId, ModelSelection, ProcessingDestination, ProcessingPolicy, ProcessingPolicyError,
    RoomBotGrants, SpendingPolicy, ToolId, ToolVersion,
};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::room::RoomId;

fn human(id: &str) -> Principal {
    Principal::new(
        PrincipalId::parse(id).expect("valid principal id"),
        PrincipalKind::Human,
        "Human Operator",
    )
    .expect("valid human principal")
}

fn bot_principal(id: &str) -> Principal {
    Principal::new(
        PrincipalId::parse(id).expect("valid principal id"),
        PrincipalKind::Bot,
        "Specialist Bot",
    )
    .expect("valid bot principal")
}

fn sample_spec(policy: ProcessingPolicy) -> BotDefinitionSpec {
    BotDefinitionSpec {
        role: "Macro research specialist".to_owned(),
        instructions: "Cite verified documents and separate observations from interpretations."
            .to_owned(),
        harness: HarnessId::parse("local_anvil").expect("harness id"),
        model_selection: ModelSelection::new("anvil", "llm.primary").expect("model selection"),
        declared_capabilities: BTreeSet::from([
            BotCapability::ReadRoomContext,
            BotCapability::ReadDocuments,
            BotCapability::InspectPortfolio,
            BotCapability::DelegateHandoff,
            BotCapability::PublishContribution,
        ]),
        required_tools: BTreeSet::from([
            ToolId::parse("doc_retrieve").expect("tool id"),
            ToolId::parse("portfolio_inspect").expect("tool id"),
        ]),
        supported_output_types: BTreeSet::from([
            BotOutputType::Contribution,
            BotOutputType::EvidenceSummary,
            BotOutputType::Dissent,
        ]),
        processing_policy: policy,
    }
}

#[test]
fn bot_identifiers_and_immutable_versions_validate_strictly() {
    assert!(BotId::parse("bot_macro_analyst").is_ok());
    assert!(BotId::parse("").is_err());
    assert!(BotId::parse("BadUpper").is_err());
    assert!(BotId::parse("1starts_with_digit").is_err());
    assert!(BotId::parse("a".repeat(129)).is_err());

    assert!(BotVersion::new(0).is_err());
    assert_eq!(BotVersion::initial().get(), 1);
    assert_eq!(BotVersion::initial().checked_next().unwrap().get(), 2);

    assert!(HarnessId::parse("synthetic").is_ok());
    assert!(HarnessId::parse("Bad Harness").is_err());
    assert!(ToolId::parse("doc_retrieve").is_ok());
    assert!(ToolId::parse("DocRetrieve").is_err());
    assert!(ToolVersion::parse("1.2.0-rc.1").is_ok());
    assert!(ToolVersion::parse("").is_err());
    assert!(ToolVersion::parse("1.0 with space").is_err());
    assert!(ModelSelection::new(" ", "llm.primary").is_err());
    assert!(ModelSelection::new("anvil", "\u{000B}").is_err());

    let operator = human("prn_operator");
    let bot_actor = bot_principal("prn_bot_wire");

    let bot_op_err = BotDefinition::new(
        BotId::parse("bot_macro").unwrap(),
        BotVersion::initial(),
        &bot_actor,
        sample_spec(ProcessingPolicy::local_default()),
    )
    .expect_err("bot cannot operate a bot definition");
    assert_eq!(
        bot_op_err,
        BotDefinitionError::BotOperatorMustBeHuman {
            principal: bot_actor.id().clone(),
        }
    );

    let mut blank_role = sample_spec(ProcessingPolicy::local_default());
    blank_role.role = "   ".to_owned();
    assert_eq!(
        BotDefinition::new(
            BotId::parse("bot_macro").unwrap(),
            BotVersion::initial(),
            &operator,
            blank_role,
        ),
        Err(BotDefinitionError::EmptyRole)
    );

    let mut empty_outputs = sample_spec(ProcessingPolicy::local_default());
    empty_outputs.supported_output_types.clear();
    assert_eq!(
        BotDefinition::new(
            BotId::parse("bot_macro").unwrap(),
            BotVersion::initial(),
            &operator,
            empty_outputs,
        ),
        Err(BotDefinitionError::EmptySupportedOutputTypes)
    );

    let v1 = BotDefinition::new(
        BotId::parse("bot_macro").unwrap(),
        BotVersion::initial(),
        &operator,
        sample_spec(ProcessingPolicy::local_default()),
    )
    .expect("v1 definition");

    let mut v2_spec = sample_spec(ProcessingPolicy::local_default());
    v2_spec.role = "Updated macro research specialist".to_owned();
    let v2 = v1.next_version(&operator, v2_spec).expect("v2 definition");

    assert_eq!(v1.bot_id(), v2.bot_id());
    assert_eq!(v1.version().get(), 1);
    assert_eq!(v2.version().get(), 2);
    assert_eq!(v1.role(), "Macro research specialist");
    assert_eq!(v2.role(), "Updated macro research specialist");
}

#[test]
fn narrower_room_grants_keep_declared_and_effective_permissions_distinguishable() {
    let operator = human("prn_operator");
    let definition = BotDefinition::new(
        BotId::parse("bot_macro").unwrap(),
        BotVersion::initial(),
        &operator,
        sample_spec(ProcessingPolicy::local_default()),
    )
    .expect("bot definition");

    // Room grants fewer capabilities/tools than the bot declared, plus an extra
    // capability (`ReadMemory`) that the bot never declared (must NOT widen!).
    let room_grants = RoomBotGrants::new(
        RoomId::parse("room_night_wire").unwrap(),
        Revision::new(3).unwrap(),
        BTreeSet::from([
            BotCapability::ReadRoomContext,
            BotCapability::ReadDocuments,
            BotCapability::PublishContribution,
            BotCapability::ReadMemory,
        ]),
        BTreeSet::from([ToolId::parse("doc_retrieve").unwrap()]),
        BTreeSet::from([BotOutputType::Contribution, BotOutputType::Dissent]),
        ProcessingPolicy::local_default(),
    );

    let effective = EffectiveBotPermissions::resolve(&definition, &room_grants);

    assert_eq!(effective.bot_id(), definition.bot_id());
    assert_eq!(effective.bot_version(), definition.version());
    assert_eq!(effective.room_id().as_str(), "room_night_wire");
    assert_eq!(effective.policy_revision().get(), 3);

    // Declared capabilities remain intact and distinct from effective capabilities.
    assert!(effective.has_declared_capability(BotCapability::InspectPortfolio));
    assert!(!effective.has_effective_capability(BotCapability::InspectPortfolio));
    assert!(effective.has_declared_capability(BotCapability::DelegateHandoff));
    assert!(!effective.has_effective_capability(BotCapability::DelegateHandoff));

    // Room cannot grant capabilities the bot did not declare.
    assert!(!effective.has_declared_capability(BotCapability::ReadMemory));
    assert!(!effective.has_effective_capability(BotCapability::ReadMemory));

    assert_eq!(
        effective.effective_capabilities(),
        &BTreeSet::from([
            BotCapability::ReadRoomContext,
            BotCapability::ReadDocuments,
            BotCapability::PublishContribution,
        ])
    );
    assert_eq!(
        effective.denied_capabilities(),
        &BTreeSet::from([
            BotCapability::InspectPortfolio,
            BotCapability::DelegateHandoff,
        ])
    );

    // Required tools vs effective tools remain distinguishable.
    assert!(effective.can_use_tool(&ToolId::parse("doc_retrieve").unwrap()));
    assert!(!effective.can_use_tool(&ToolId::parse("portfolio_inspect").unwrap()));
    assert!(!effective.all_required_tools_granted());
    assert_eq!(
        effective.missing_required_tools(),
        &BTreeSet::from([ToolId::parse("portfolio_inspect").unwrap()])
    );

    // Local processing is chosen by default.
    let chosen = effective
        .authorize_processing(None, None, None)
        .expect("default local processing must succeed");
    assert_eq!(
        chosen,
        ProcessingDestination::Local {
            endpoint_id: DEFAULT_LOCAL_ENDPOINT_ID.to_owned()
        }
    );
    assert!(chosen.is_local());
}

#[test]
fn processing_policy_defaults_local_blocks_unauthorized_external_and_disables_paid_apis_in_v1() {
    let operator = human("prn_operator");
    let bot_actor = bot_principal("prn_bot_wire");
    let rev = Revision::new(5).unwrap();

    // Default policy blocks external, unpinned local, and paid destinations fail-closed.
    let default_policy = ProcessingPolicy::local_default();
    assert_eq!(
        default_policy.authorize_destination(None, None, None, rev),
        Ok(ProcessingDestination::local_default())
    );

    // Local endpoint identifier validation & policy pinning (F004).
    assert_eq!(
        ProcessingDestination::local("https://external.example"),
        Err(ProcessingPolicyError::InvalidLocalEndpointIdentifier {
            endpoint_id: "https://external.example".to_owned(),
        })
    );
    let smuggled_local = ProcessingDestination::Local {
        endpoint_id: "https://external.example".to_owned(),
    };
    assert_eq!(
        default_policy.authorize_destination(Some(&smuggled_local), None, None, rev),
        Err(ProcessingPolicyError::InvalidLocalEndpointIdentifier {
            endpoint_id: "https://external.example".to_owned(),
        })
    );
    let unpinned_local = ProcessingDestination::local("other_local_router").unwrap();
    assert_eq!(
        default_policy.authorize_destination(Some(&unpinned_local), None, None, rev),
        Err(ProcessingPolicyError::LocalEndpointNotAllowed {
            endpoint_id: "other_local_router".to_owned(),
        })
    );

    // Intersecting disjoint local endpoint policies fails closed.
    let custom_local_policy = ProcessingPolicy::local_only("local_custom").unwrap();
    let disjoint = default_policy.intersect(&custom_local_policy);
    assert_eq!(
        disjoint.authorize_destination(None, None, None, rev),
        Err(ProcessingPolicyError::LocalEndpointNotAllowed {
            endpoint_id: DEFAULT_LOCAL_ENDPOINT_ID.to_owned(),
        })
    );

    let external_dest = ProcessingDestination::external("partner_eu_cluster").unwrap();
    assert_eq!(
        default_policy.authorize_destination(Some(&external_dest), None, Some("room_summary"), rev),
        Err(ProcessingPolicyError::ExternalProcessingNotAuthorized {
            destination_id: "partner_eu_cluster".to_owned(),
        })
    );

    let paid_dest = ProcessingDestination::paid_api("vendor_api", "vendor_us_east").unwrap();
    assert_eq!(
        default_policy.authorize_destination(Some(&paid_dest), None, Some("room_summary"), rev),
        Err(ProcessingPolicyError::PaidApiDisabledInV1 {
            provider_id: "vendor_api".to_owned(),
        })
    );

    // SpendingPolicy enforces positive SQLite i64::MAX bounds (F008).
    let spending = SpendingPolicy::new(500_000, "USD").expect("valid spending cap");
    assert_eq!(
        SpendingPolicy::new(0, "USD"),
        Err(ProcessingPolicyError::InvalidSpendingCap)
    );
    assert_eq!(
        SpendingPolicy::new((i64::MAX as u64) + 1, "USD"),
        Err(ProcessingPolicyError::InvalidSpendingCap)
    );
    let opted_in = ProcessingPolicy::local_default()
        .with_selected_external_destinations(["partner_eu_cluster"])
        .expect("selected external destination")
        .with_paid_api_opt_in(spending);

    // Bot principal cannot grant disclosure authorization.
    assert_eq!(
        DisclosureAuthorization::grant(&bot_actor, "partner_eu_cluster", "room_summary", rev),
        Err(ProcessingPolicyError::BotDisclosureAuthorizationForbidden {
            principal: bot_actor.id().clone(),
        })
    );

    let disclosure =
        DisclosureAuthorization::grant(&operator, "partner_eu_cluster", "room_summary", rev)
            .expect("human disclosure authorization");

    // External destination fails if not selected, missing disclosure, mismatched destination,
    // missing/mismatched data scope (F005), or mismatched policy revision.
    let unselected_dest = ProcessingDestination::external("other_cluster").unwrap();
    assert_eq!(
        opted_in.authorize_destination(
            Some(&unselected_dest),
            Some(&disclosure),
            Some("room_summary"),
            rev,
        ),
        Err(ProcessingPolicyError::ExternalDestinationNotSelected {
            destination_id: "other_cluster".to_owned(),
        })
    );
    assert_eq!(
        opted_in.authorize_destination(Some(&external_dest), None, Some("room_summary"), rev),
        Err(ProcessingPolicyError::DisclosureAuthorizationRequired {
            destination_id: "partner_eu_cluster".to_owned(),
        })
    );
    let wrong_dest_disclosure =
        DisclosureAuthorization::grant(&operator, "other_cluster", "room_summary", rev).unwrap();
    assert_eq!(
        opted_in.authorize_destination(
            Some(&external_dest),
            Some(&wrong_dest_disclosure),
            Some("room_summary"),
            rev,
        ),
        Err(ProcessingPolicyError::DisclosureDestinationMismatch {
            expected: "partner_eu_cluster".to_owned(),
            actual: "other_cluster".to_owned(),
        })
    );
    assert_eq!(
        opted_in.authorize_destination(Some(&external_dest), Some(&disclosure), None, rev),
        Err(ProcessingPolicyError::EmptyDisclosureScope)
    );
    assert_eq!(
        opted_in.authorize_destination(
            Some(&external_dest),
            Some(&disclosure),
            Some("private_portfolio"),
            rev,
        ),
        Err(ProcessingPolicyError::DisclosureScopeMismatch {
            expected: "private_portfolio".to_owned(),
            actual: "room_summary".to_owned(),
        })
    );
    assert_eq!(
        opted_in.authorize_destination(
            Some(&external_dest),
            Some(&disclosure),
            Some("room_summary"),
            Revision::new(6).unwrap(),
        ),
        Err(ProcessingPolicyError::PolicyRevisionMismatch {
            expected: Revision::new(6).unwrap(),
            actual: rev,
        })
    );

    // Authorized non-paid external destination succeeds when explicitly selected,
    // scope-matched, and consented.
    assert_eq!(
        opted_in.authorize_destination(
            Some(&external_dest),
            Some(&disclosure),
            Some("room_summary"),
            rev,
        ),
        Ok(external_dest.clone())
    );

    // Paid API still fails closed in v1 even after opt-in and valid disclosure.
    assert_eq!(
        opted_in.authorize_destination(
            Some(&paid_dest),
            Some(&disclosure),
            Some("room_summary"),
            rev,
        ),
        Err(ProcessingPolicyError::PaidApiDisabledInV1 {
            provider_id: "vendor_api".to_owned(),
        })
    );

    // Room-level local-only policy narrows away a bot's external allowlist.
    let bot_with_external = BotDefinition::new(
        BotId::parse("bot_external_capable").unwrap(),
        BotVersion::initial(),
        &operator,
        sample_spec(opted_in),
    )
    .expect("bot definition");
    let local_only_room = RoomBotGrants::new(
        RoomId::parse("room_private_desk").unwrap(),
        rev,
        BTreeSet::from([BotCapability::ReadRoomContext]),
        BTreeSet::new(),
        BTreeSet::from([BotOutputType::Contribution]),
        ProcessingPolicy::local_default(),
    );
    let narrowed = EffectiveBotPermissions::resolve(&bot_with_external, &local_only_room);
    assert_eq!(
        narrowed.authorize_processing(
            Some(&external_dest),
            Some(&disclosure),
            Some("room_summary"),
        ),
        Err(ProcessingPolicyError::ExternalProcessingNotAuthorized {
            destination_id: "partner_eu_cluster".to_owned(),
        })
    );
}
