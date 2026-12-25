//! TDD suite for the upgraded deterministic `SyntheticHarnessAdapter` over the
//! common `HarnessAdapter` protocol and `DestinationGuard`.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use terminalq_domain::bot::{
    BotCapability, BotDefinition, BotDefinitionSpec, BotId, BotOutputType, BotVersion,
    DisclosureAuthorization, HarnessId, ModelSelection, ProcessingDestination, ProcessingPolicy,
    SpendingPolicy,
};
use terminalq_domain::bot_run::{BotRunId, BudgetUsage, ExecutionGeneration, TurnBudget, TurnId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_runtime::harness::{
    AdapterStatus, AuthorizationDenialReason, AutonomousCapabilityDisclosure,
    DEFAULT_SYNTHETIC_ENDPOINT_ID, DispatchError, ExecutionRestrictions, HarnessAdapter,
    HarnessEventKind, HarnessExecutionRequest, HarnessHealthStatus, HarnessPhase, HarnessRegistry,
    HarnessStartError, HarnessVersion, NormalizedHarnessEvent, PrivilegedContextEligibility,
    SyntheticCitation, SyntheticClock, SyntheticForcedOutcome, SyntheticHarnessAdapter,
    SyntheticHarnessConfig, SyntheticHarnessError, SyntheticIdGenerator, SyntheticProgressStep,
    SyntheticReceipt, SyntheticScenarioKey, SyntheticScriptedResponse, TerminalOutcomeDetail,
    TerminalOutcomeKind, default_synthetic_model,
};
use tokio::sync::Notify;
use tokio::time::timeout;

fn human_operator(id: &str) -> Principal {
    Principal::new(
        PrincipalId::parse(id).expect("valid principal id"),
        PrincipalKind::Human,
        format!("Operator {id}"),
    )
    .expect("valid human principal")
}

fn synthetic_bot_definition(
    model: ModelSelection,
    processing_policy: ProcessingPolicy,
) -> BotDefinition {
    let operator = human_operator("user_operator");
    BotDefinition::new(
        BotId::parse("bot_synthetic_analyst").expect("valid bot id"),
        BotVersion::initial(),
        &operator,
        BotDefinitionSpec {
            role: "Synthetic Macro Analyst".to_owned(),
            instructions: "Produce deterministic grounded observations.".to_owned(),
            harness: HarnessId::parse("synthetic").expect("valid harness id"),
            model_selection: model,
            declared_capabilities: BTreeSet::from([
                BotCapability::ReadRoomContext,
                BotCapability::PublishContribution,
            ]),
            required_tools: BTreeSet::new(),
            supported_output_types: BTreeSet::from([
                BotOutputType::Contribution,
                BotOutputType::EvidenceSummary,
            ]),
            processing_policy,
        },
    )
    .expect("valid bot definition")
}

fn synthetic_request(
    run_id: &str,
    bot_definition: BotDefinition,
    privileged_context: bool,
) -> HarnessExecutionRequest {
    HarnessExecutionRequest {
        run_id: BotRunId::parse(run_id).expect("valid run id"),
        turn_id: TurnId::parse("turn_synth_001").expect("valid turn id"),
        execution_generation: ExecutionGeneration::initial(),
        bot_definition,
        requested_destination: None,
        disclosure_authorization: None,
        disclosure_data_scope: None,
        active_policy_revision: Revision::new(1).expect("valid revision"),
        approval_bindings: Vec::new(),
        restrictions: if privileged_context {
            ExecutionRestrictions::privileged_default()
        } else {
            ExecutionRestrictions::unprivileged_default()
        },
        budget: TurnBudget::new(30_000, 8_192, 4, 2).expect("valid budget"),
        prompt_payload: "Summarize the deterministic macro filing.".to_owned(),
        expected_output_type: BotOutputType::Contribution,
    }
}

fn build_deterministic_adapter() -> SyntheticHarnessAdapter {
    let clock = SyntheticClock::from_rfc3339([
        "2026-04-01T12:00:00.000Z",
        "2026-04-01T12:00:00.100Z",
        "2026-04-01T12:00:00.200Z",
        "2026-04-01T12:00:00.300Z",
        "2026-04-01T12:00:00.400Z",
        "2026-04-01T12:00:00.500Z",
        "2026-04-01T12:00:00.600Z",
        "2026-04-01T12:00:00.700Z",
        "2026-04-01T12:00:00.800Z",
        "2026-04-01T12:00:00.900Z",
    ])
    .expect("valid RFC 3339 clock");
    let ids = SyntheticIdGenerator::from_lists(["rcpt_det_0001"], ["cit_det_0001", "cit_det_0002"])
        .expect("valid scripted ids");

    let response = SyntheticScriptedResponse::completed(json!({
        "summary": "Treasury 10Y yield rose 6 bps following payroll surprise.",
        "observations": ["10Y yield moved from 4.18% to 4.24%"],
        "interpretations": ["Front-end rate cuts repriced later"]
    }))
    .expect("valid scripted response")
    .with_progress_steps(vec![
        SyntheticProgressStep {
            phase: HarnessPhase::Preparing,
            message: "Loading deterministic synthetic fixture.".to_owned(),
            elapsed_ms: 5,
        },
        SyntheticProgressStep {
            phase: HarnessPhase::FormattingOutput,
            message: "Assembling grounded citations and receipt.".to_owned(),
            elapsed_ms: 15,
        },
    ])
    .expect("valid progress steps")
    .with_output_chunks(vec![
        "Drafted structured macro contribution with 2 citations.".to_owned(),
    ])
    .expect("valid output chunks")
    .with_citations(vec![
        SyntheticCitation {
            citation_id: None,
            evidence_id: "ev_bls_001".to_owned(),
            source_ref: "doc:bls-2026-04#p1".to_owned(),
            excerpt: "Nonfarm payrolls increased by 245,000.".to_owned(),
        },
        SyntheticCitation {
            citation_id: None,
            evidence_id: "ev_ust_002".to_owned(),
            source_ref: "doc:ust-curve-2026-04#10y".to_owned(),
            excerpt: "10-year constant maturity yield printed 4.24%.".to_owned(),
        },
    ])
    .with_usage(BudgetUsage {
        elapsed_ms: 25,
        tokens_used: 180,
        tool_calls_used: 0,
    });

    let config = SyntheticHarnessConfig::new(clock, ids)
        .with_harness_version(HarnessVersion::parse("1.2.3").expect("valid version"))
        .with_default_response(response);

    SyntheticHarnessAdapter::new(config).expect("valid synthetic harness adapter")
}

async fn run_single_deterministic_scenario() -> (
    Vec<NormalizedHarnessEvent>,
    terminalq_runtime::harness::HarnessTerminalOutcome,
    Vec<SyntheticReceipt>,
) {
    let operator = human_operator("user_ops");
    let adapter = Arc::new(build_deterministic_adapter());
    let mut registry = HarnessRegistry::new();
    let registered = registry
        .register(&operator, Arc::clone(&adapter) as Arc<dyn HarnessAdapter>)
        .expect("register synthetic adapter");
    assert_eq!(
        registered.privileged_eligibility,
        PrivilegedContextEligibility::Eligible
    );
    assert_eq!(
        registered.capabilities.autonomous_disclosure,
        AutonomousCapabilityDisclosure::none()
    );

    let bot = synthetic_bot_definition(
        default_synthetic_model(),
        ProcessingPolicy::local_only(DEFAULT_SYNTHETIC_ENDPOINT_ID)
            .expect("local synthetic policy"),
    );
    let request = synthetic_request("run_det_001", bot, true);

    let mut handle = registry
        .dispatch(request)
        .await
        .expect("dispatch synthetic run");

    let mut events = Vec::new();
    while let Some(ev) = handle.events.recv().await {
        events.push(ev);
    }
    let outcome = handle.outcome.wait().await;
    outcome
        .validate_no_silent_substitution()
        .expect("no silent substitution");
    registry
        .record_terminal_outcome(&outcome)
        .expect("record immutable terminal outcome");

    let receipts = adapter.recorded_receipts();
    (events, outcome, receipts)
}

#[tokio::test]
async fn synthetic_adapter_passes_registry_registration_and_conformance() {
    let operator = human_operator("user_ops");
    let adapter = Arc::new(build_deterministic_adapter());
    let mut registry = HarnessRegistry::new();

    let record = registry
        .register(&operator, adapter)
        .expect("register synthetic adapter");
    assert_eq!(record.status, AdapterStatus::Enabled);
    assert_eq!(
        record.privileged_eligibility,
        PrivilegedContextEligibility::Eligible
    );

    let bot = synthetic_bot_definition(
        default_synthetic_model(),
        ProcessingPolicy::local_only(DEFAULT_SYNTHETIC_ENDPOINT_ID).expect("local policy"),
    );
    let probe = synthetic_request("run_conformance_synth", bot, true);
    let report = registry
        .run_conformance(&HarnessId::parse("synthetic").unwrap(), probe)
        .await
        .expect("run conformance");
    assert!(
        report.passed(),
        "synthetic conformance failed: {:?}",
        report.failed_checks()
    );
    assert_eq!(report.checks.len(), 5);
}

#[tokio::test]
async fn repeated_synthetic_scenario_produces_identical_events_receipts_citations_and_outcomes() {
    let (events_a, outcome_a, receipts_a) = run_single_deterministic_scenario().await;
    let (events_b, outcome_b, receipts_b) = run_single_deterministic_scenario().await;

    // Exact replay equality across events, outcomes, receipts, citations and SHA-256 digests.
    assert_eq!(events_a, events_b);
    assert_eq!(outcome_a, outcome_b);
    assert_eq!(receipts_a, receipts_b);

    assert_eq!(receipts_a.len(), 1);
    let receipt = &receipts_a[0];
    assert_eq!(receipt.receipt_id, "rcpt_det_0001");
    assert_eq!(receipt.selected_harness_id, "synthetic");
    assert_eq!(receipt.actual_harness_id.as_deref(), Some("synthetic"));
    assert_eq!(receipt.selected_harness_version, "1.2.3");
    assert_eq!(receipt.actual_harness_version.as_deref(), Some("1.2.3"));
    assert_eq!(receipt.selected_model_id, "synthetic-v1");
    assert_eq!(receipt.actual_model_id.as_deref(), Some("synthetic-v1"));
    assert_eq!(receipt.citations.len(), 2);
    assert_eq!(receipt.citations[0].citation_id, "cit_det_0001");
    assert_eq!(receipt.citations[1].citation_id, "cit_det_0002");
    assert!(
        receipt
            .output_digest_sha256
            .as_ref()
            .is_some_and(|d| d.len() == 64)
    );

    assert_eq!(
        outcome_a.versions.selected_harness_version.as_str(),
        "1.2.3"
    );
    assert_eq!(
        outcome_a
            .versions
            .actual_harness_version
            .as_ref()
            .map(HarnessVersion::as_str),
        Some("1.2.3")
    );
    assert_eq!(
        outcome_a.versions.actual_model.as_ref(),
        Some(&default_synthetic_model())
    );

    match &outcome_a.detail {
        TerminalOutcomeDetail::Completed {
            output_type,
            payload,
        } => {
            assert_eq!(*output_type, BotOutputType::Contribution);
            assert_eq!(payload["receipt_id"], "rcpt_det_0001");
            assert_eq!(payload["citations"][0]["citation_id"], "cit_det_0001");
            assert_eq!(payload["citations"][1]["citation_id"], "cit_det_0002");
        }
        other => panic!("expected Completed outcome, got {other:?}"),
    }

    // Verify monotonic sequences and public event structure.
    assert!(matches!(
        events_a.first().map(|e| &e.kind),
        Some(HarnessEventKind::Started { .. })
    ));
    assert!(matches!(
        events_a.last().map(|e| &e.kind),
        Some(HarnessEventKind::Terminal {
            outcome_kind: TerminalOutcomeKind::Completed
        })
    ));
}

#[tokio::test]
async fn synthetic_adapter_rejects_unavailable_model_without_silent_substitution() {
    let operator = human_operator("user_ops");
    let adapter = Arc::new(build_deterministic_adapter());
    let mut registry = HarnessRegistry::new();
    registry
        .register(&operator, Arc::clone(&adapter) as Arc<dyn HarnessAdapter>)
        .expect("register");

    let missing_model = ModelSelection::new("synthetic", "nonexistent-model").expect("valid model");
    let bot = synthetic_bot_definition(
        missing_model.clone(),
        ProcessingPolicy::local_only(DEFAULT_SYNTHETIC_ENDPOINT_ID).expect("local policy"),
    );

    // Via HarnessRegistry::dispatch -> explicit UnavailableSelection
    let req_reg = synthetic_request("run_unavail_01", bot.clone(), true);
    let err = registry
        .dispatch(req_reg.clone())
        .await
        .expect_err("unavailable model must be rejected");
    assert!(matches!(
        err,
        DispatchError::UnavailableSelection {
            ref requested_model,
            ..
        } if *requested_model == missing_model
    ));

    // Direct adapter.start() also refuses without silently substituting synthetic-v1
    let direct_err = adapter
        .start(req_reg)
        .await
        .expect_err("direct start must reject unavailable model");
    assert!(matches!(
        direct_err,
        HarnessStartError::UnavailableSelection {
            ref requested_model,
            ..
        } if *requested_model == missing_model
    ));

    // Unhealthy/unavailable adapter refuses even a configured model
    let unavailable_adapter = SyntheticHarnessAdapter::new(
        SyntheticHarnessConfig::new(
            SyntheticClock::fixed(1_700_000_000_000).unwrap(),
            SyntheticIdGenerator::default(),
        )
        .with_health_status(
            HarnessHealthStatus::Unavailable,
            Some("maintenance window".to_owned()),
        )
        .with_default_response(
            SyntheticScriptedResponse::completed(json!({"summary": "unused"})).unwrap(),
        ),
    )
    .expect("valid adapter");

    let valid_bot = synthetic_bot_definition(
        default_synthetic_model(),
        ProcessingPolicy::local_only(DEFAULT_SYNTHETIC_ENDPOINT_ID).expect("local policy"),
    );
    let err = unavailable_adapter
        .start(synthetic_request("run_unavail_02", valid_bot.clone(), true))
        .await
        .expect_err("unavailable adapter must fail closed");
    assert!(matches!(
        err,
        HarnessStartError::UnavailableSelection { .. }
    ));

    // Unscripted scenario fails closed instead of fabricating output
    let unscripted_adapter = SyntheticHarnessAdapter::new(SyntheticHarnessConfig::new(
        SyntheticClock::fixed(1_700_000_000_000).unwrap(),
        SyntheticIdGenerator::default(),
    ))
    .expect("valid adapter");
    let err = unscripted_adapter
        .start(synthetic_request("run_unscripted_01", valid_bot, true))
        .await
        .expect_err("missing script must fail closed");
    assert!(matches!(
        err,
        HarnessStartError::UnavailableSelection { .. }
    ));
}

#[tokio::test]
async fn synthetic_adapter_and_destination_guard_refuse_external_and_paid_destinations() {
    let adapter = build_deterministic_adapter();
    let human = human_operator("user_approver");

    // 1. External destination without consent
    let bot_local = synthetic_bot_definition(
        default_synthetic_model(),
        ProcessingPolicy::local_only(DEFAULT_SYNTHETIC_ENDPOINT_ID).expect("local policy"),
    );
    let mut ext_req = synthetic_request("run_ext_no_consent", bot_local, true);
    ext_req.requested_destination =
        Some(ProcessingDestination::external("https://external.example.test").unwrap());
    let err = adapter
        .start(ext_req)
        .await
        .expect_err("external destination without consent must fail closed");
    assert!(matches!(
        err,
        HarnessStartError::AuthorizationDenied {
            reason: AuthorizationDenialReason::ProcessingPolicyDenied,
            ..
        }
    ));

    // 2. External destination even WITH human disclosure authorization is still blocked in v1
    let policy_with_ext = ProcessingPolicy::local_only(DEFAULT_SYNTHETIC_ENDPOINT_ID)
        .unwrap()
        .with_selected_external_destinations(["ext_vendor_a"])
        .unwrap();
    let bot_ext = synthetic_bot_definition(default_synthetic_model(), policy_with_ext);
    let mut ext_consented = synthetic_request("run_ext_v1_blocked", bot_ext, true);
    ext_consented.requested_destination =
        Some(ProcessingDestination::external("ext_vendor_a").unwrap());
    ext_consented.disclosure_data_scope = Some("room:summary".to_owned());
    ext_consented.disclosure_authorization = Some(
        DisclosureAuthorization::grant(
            &human,
            "ext_vendor_a",
            "room:summary",
            Revision::new(1).unwrap(),
        )
        .unwrap(),
    );
    let err = adapter
        .start(ext_consented)
        .await
        .expect_err("v1 local-only DestinationGuard must block external destination");
    assert!(matches!(
        err,
        HarnessStartError::AuthorizationDenied {
            reason: AuthorizationDenialReason::ProcessingPolicyDenied,
            ..
        }
    ));

    // 3. Paid API destination with opt-in and spending policy is still blocked in v1
    let policy_with_paid = ProcessingPolicy::local_only(DEFAULT_SYNTHETIC_ENDPOINT_ID)
        .unwrap()
        .with_paid_api_opt_in(SpendingPolicy::new(500_000, "USD").unwrap());
    let bot_paid = synthetic_bot_definition(default_synthetic_model(), policy_with_paid);
    let mut paid_req = synthetic_request("run_paid_blocked", bot_paid, true);
    paid_req.requested_destination =
        Some(ProcessingDestination::paid_api("openai", "api.openai.com").unwrap());
    let err = adapter
        .start(paid_req)
        .await
        .expect_err("paid API must be blocked in v1");
    assert!(matches!(
        err,
        HarnessStartError::AuthorizationDenied {
            reason: AuthorizationDenialReason::ProcessingPolicyDenied,
            ..
        }
    ));
}

#[tokio::test]
async fn synthetic_adapter_propagates_mid_flight_cancellation_deterministically() {
    let gate = Arc::new(Notify::new());
    let waiting_script = SyntheticScriptedResponse::completed(json!({"summary": "never"}))
        .unwrap()
        .with_forced_outcome(SyntheticForcedOutcome::AwaitCancellation);

    let config = SyntheticHarnessConfig::new(
        SyntheticClock::stepped(1_700_000_000_000, 10).unwrap(),
        SyntheticIdGenerator::prefixed("rcpt_cancel", "cit_cancel").unwrap(),
    )
    .with_scenario(
        SyntheticScenarioKey::RunId(BotRunId::parse("run_cancel_mid").unwrap()),
        waiting_script,
    );

    let adapter = SyntheticHarnessAdapter::new(config)
        .unwrap()
        .with_cancel_gate(Arc::clone(&gate));

    let bot = synthetic_bot_definition(
        default_synthetic_model(),
        ProcessingPolicy::local_only(DEFAULT_SYNTHETIC_ENDPOINT_ID).unwrap(),
    );
    let mut handle = adapter
        .start(synthetic_request("run_cancel_mid", bot, true))
        .await
        .expect("start waiting synthetic run");

    timeout(Duration::from_secs(2), gate.notified())
        .await
        .expect("synthetic task reached cancellation gate");

    assert!(handle.cancel.cancel("operator_cancelled"));

    let mut events = Vec::new();
    while let Some(ev) = timeout(Duration::from_secs(2), handle.events.recv())
        .await
        .expect("event receive within timeout")
    {
        events.push(ev);
    }

    assert!(events.iter().any(|ev| matches!(
        &ev.kind,
        HarnessEventKind::CancellationAcknowledged { reason } if reason == "operator_cancelled"
    )));
    assert!(matches!(
        events.last().map(|ev| &ev.kind),
        Some(HarnessEventKind::Terminal {
            outcome_kind: TerminalOutcomeKind::Cancelled
        })
    ));

    let outcome = timeout(Duration::from_secs(2), handle.outcome.wait())
        .await
        .expect("outcome within timeout");
    assert_eq!(outcome.kind(), TerminalOutcomeKind::Cancelled);
    assert!(outcome.versions.actual_model.is_none());
    outcome
        .validate_no_silent_substitution()
        .expect("cancelled outcome passes no-substitution check");
    assert_eq!(adapter.recorded_receipts().len(), 1);
    assert_eq!(
        adapter.recorded_receipts()[0].outcome_kind,
        TerminalOutcomeKind::Cancelled
    );
}

#[tokio::test]
async fn synthetic_adapter_rejects_unsafe_private_script_text_and_preserves_disabled_history() {
    // Reject private reasoning markers in scripted progress text at construction time.
    let err = SyntheticScriptedResponse::completed(json!({"summary": "ok"}))
        .unwrap()
        .with_progress_steps(vec![SyntheticProgressStep {
            phase: HarnessPhase::Reasoning,
            message: "<think>hidden chain of thought</think>".to_owned(),
            elapsed_ms: 5,
        }])
        .expect_err("private reasoning markers must be rejected");
    assert!(matches!(
        err,
        SyntheticHarnessError::InvalidPublicEventText { .. }
    ));

    // Disable adapter in registry after a completed run and verify history is retained.
    let operator = human_operator("user_ops");
    let adapter = Arc::new(build_deterministic_adapter());
    let mut registry = HarnessRegistry::new();
    registry.register(&operator, adapter).unwrap();

    let bot = synthetic_bot_definition(
        default_synthetic_model(),
        ProcessingPolicy::local_only(DEFAULT_SYNTHETIC_ENDPOINT_ID).unwrap(),
    );
    let handle = registry
        .dispatch(synthetic_request("run_before_disable", bot.clone(), true))
        .await
        .unwrap();
    let outcome = handle.outcome.wait().await;
    registry.record_terminal_outcome(&outcome).unwrap();

    registry
        .disable(&operator, &HarnessId::parse("synthetic").unwrap(), "paused")
        .unwrap();

    let err = registry
        .dispatch(synthetic_request("run_after_disable", bot, true))
        .await
        .expect_err("disabled adapter must fail closed");
    assert!(matches!(err, DispatchError::AdapterDisabled { .. }));
    assert!(
        registry
            .historical_run(&BotRunId::parse("run_before_disable").unwrap())
            .is_some()
    );
}

#[tokio::test]
async fn synthetic_adapter_rejects_blank_endpoints_reserved_payload_keys_and_unexecuted_handle_versions()
 {
    // F003: Blank or malformed allowed_local_endpoints fail closed at construction time.
    for bad_endpoints in [vec![""], vec!["   "], vec!["Invalid Endpoint"]] {
        let cfg = SyntheticHarnessConfig::new(
            SyntheticClock::fixed(1_700_000_000_000).unwrap(),
            SyntheticIdGenerator::default(),
        )
        .with_allowed_local_endpoints(bad_endpoints);
        assert!(
            matches!(
                SyntheticHarnessAdapter::new(cfg),
                Err(SyntheticHarnessError::InvalidIdentifier { .. })
            ),
            "blank or invalid local endpoint must fail closed at construction"
        );
    }

    // F008: Scripted payload must not pre-populate runtime-controlled receipt_id or duplicate citations.
    let dup_receipt_cfg = SyntheticHarnessConfig::new(
        SyntheticClock::fixed(1_700_000_000_000).unwrap(),
        SyntheticIdGenerator::default(),
    )
    .with_default_response(
        SyntheticScriptedResponse::completed(json!({
            "summary": "ok",
            "receipt_id": "forged_receipt"
        }))
        .unwrap(),
    );
    assert!(matches!(
        SyntheticHarnessAdapter::new(dup_receipt_cfg),
        Err(SyntheticHarnessError::InvalidScriptedPayload { .. })
    ));

    let dup_cit_cfg = SyntheticHarnessConfig::new(
        SyntheticClock::fixed(1_700_000_000_000).unwrap(),
        SyntheticIdGenerator::default(),
    )
    .with_default_response(
        SyntheticScriptedResponse::completed(json!({
            "summary": "ok",
            "citations": ["forged"]
        }))
        .unwrap()
        .with_citations(vec![SyntheticCitation {
            citation_id: None,
            evidence_id: "ev_1".to_owned(),
            source_ref: "doc:1".to_owned(),
            excerpt: "fact".to_owned(),
        }]),
    );
    assert!(matches!(
        SyntheticHarnessAdapter::new(dup_cit_cfg),
        Err(SyntheticHarnessError::InvalidScriptedPayload { .. })
    ));

    // F007: Returned handle.versions does not claim actual_* execution before the run completes.
    let adapter = build_deterministic_adapter();
    let bot = synthetic_bot_definition(
        default_synthetic_model(),
        ProcessingPolicy::local_only(DEFAULT_SYNTHETIC_ENDPOINT_ID).unwrap(),
    );
    let handle = adapter
        .start(synthetic_request("run_handle_versions", bot, true))
        .await
        .expect("start");
    assert!(handle.versions.actual_harness_id.is_none());
    assert!(handle.versions.actual_harness_version.is_none());
    assert!(handle.versions.actual_model.is_none());
    let outcome = handle.outcome.wait().await;
    assert_eq!(
        outcome.versions.actual_model.as_ref(),
        Some(&default_synthetic_model())
    );
}
