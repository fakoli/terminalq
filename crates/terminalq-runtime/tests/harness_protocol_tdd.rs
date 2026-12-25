//! TDD suite for the serving-engine-agnostic `HarnessAdapter` protocol,
//! autonomous-capability disclosure, operator registry and conformance checks.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use terminalq_domain::bot::{
    BotCapability, BotDefinition, BotDefinitionSpec, BotId, BotOutputType, BotVersion,
    DEFAULT_LOCAL_ENDPOINT_ID, DisclosureAuthorization, HarnessId, ModelSelection,
    ProcessingDestination, ProcessingPolicy, ProcessingPolicyError,
};
use terminalq_domain::bot_run::{
    BotRunId, BotRunState, BudgetUsage, ExecutionGeneration, TurnBudget, TurnId,
};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_runtime::harness::{
    AdapterStatus, AuthorizationDenialReason, AutonomousCapabilityDisclosure,
    AutonomousCapabilityKind, AutonomousControlMode, BoxFuture, DispatchError,
    ExecutionRestrictions, HarnessAdapter, HarnessCapabilities, HarnessEventError,
    HarnessEventKind, HarnessExecutionHandle, HarnessExecutionRequest, HarnessHealth,
    HarnessHealthStatus, HarnessPhase, HarnessRegistry, HarnessRegistryError, HarnessStartError,
    HarnessTerminalOutcome, HarnessVersion, NormalizedHarnessEvent, OutcomeValidationError,
    PrivilegedContextEligibility, ProcessingDestinationKind, RestrictionVerification,
    RestrictionViolation, RunVersionRecord, TerminalOutcomeDetail, TerminalOutcomeKind,
    cancel_pair, event_channel, outcome_channel, run_adapter_conformance, validate_public_event,
    verify_capabilities_against_restrictions,
};

fn human_operator(id: &str) -> Principal {
    Principal::new(
        PrincipalId::parse(id).expect("principal id"),
        PrincipalKind::Human,
        format!("Operator {id}"),
    )
    .expect("valid human principal")
}

fn bot_principal(id: &str) -> Principal {
    Principal::new(
        PrincipalId::parse(id).expect("principal id"),
        PrincipalKind::Bot,
        format!("Bot {id}"),
    )
    .expect("valid bot principal")
}

fn test_bot_definition(
    harness_id: &str,
    model_id: &str,
    processing_policy: ProcessingPolicy,
) -> BotDefinition {
    let operator = human_operator("user_operator");
    BotDefinition::new(
        BotId::parse("bot_analyst").expect("bot id"),
        BotVersion::initial(),
        &operator,
        BotDefinitionSpec {
            role: "Macro Analyst".to_owned(),
            instructions: "Produce grounded evidence summaries.".to_owned(),
            harness: HarnessId::parse(harness_id).expect("harness id"),
            model_selection: ModelSelection::new("local_anvil", model_id).expect("model"),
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

fn test_request(
    run_id: &str,
    bot_definition: BotDefinition,
    privileged_context: bool,
) -> HarnessExecutionRequest {
    HarnessExecutionRequest {
        run_id: BotRunId::parse(run_id).expect("run id"),
        turn_id: TurnId::parse("turn_001").expect("turn id"),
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
        budget: TurnBudget::new(30_000, 8_192, 4, 2).expect("valid turn budget"),
        prompt_payload: "Summarize the observed evidence.".to_owned(),
        expected_output_type: BotOutputType::Contribution,
    }
}

struct ConfigurableTestAdapter {
    id: HarnessId,
    version: HarnessVersion,
    disclosure: AutonomousCapabilityDisclosure,
    health_status: HarnessHealthStatus,
    available_models: Vec<ModelSelection>,
    supported_destinations: BTreeSet<ProcessingDestinationKind>,
    local_endpoint_ids: BTreeSet<String>,
    substitute_model: Option<ModelSelection>,
    forced_outcome: Option<TerminalOutcomeDetail>,
    start_count: Arc<AtomicUsize>,
    delay_for_cancel: bool,
}

impl ConfigurableTestAdapter {
    fn conforming(id: &str, version: &str) -> Self {
        Self {
            id: HarnessId::parse(id).expect("harness id"),
            version: HarnessVersion::parse(version).expect("version"),
            disclosure: AutonomousCapabilityDisclosure {
                native_tool_execution: AutonomousControlMode::DisableableByApplication,
                shell_execution: AutonomousControlMode::Absent,
                direct_network_access: AutonomousControlMode::Absent,
                direct_filesystem_access: AutonomousControlMode::Absent,
            },
            health_status: HarnessHealthStatus::Healthy,
            available_models: vec![
                ModelSelection::new("local_anvil", "qwen-32b-local").expect("model"),
            ],
            supported_destinations: BTreeSet::from([ProcessingDestinationKind::Local]),
            local_endpoint_ids: BTreeSet::from([DEFAULT_LOCAL_ENDPOINT_ID.to_owned()]),
            substitute_model: None,
            forced_outcome: None,
            start_count: Arc::new(AtomicUsize::new(0)),
            delay_for_cancel: false,
        }
    }
}

impl HarnessAdapter for ConfigurableTestAdapter {
    fn id(&self) -> &HarnessId {
        &self.id
    }

    fn version(&self) -> &HarnessVersion {
        &self.version
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            harness_id: self.id.clone(),
            harness_version: self.version.clone(),
            supported_destinations: self.supported_destinations.clone(),
            local_endpoint_ids: self.local_endpoint_ids.clone(),
            supported_output_types: BTreeSet::from([
                BotOutputType::Contribution,
                BotOutputType::EvidenceSummary,
            ]),
            supports_structured_output: true,
            supports_streaming_events: true,
            supports_cancellation: true,
            max_context_tokens: Some(32_768),
            autonomous_disclosure: self.disclosure.clone(),
        }
    }

    fn verify_restrictions(
        &self,
        restrictions: &ExecutionRestrictions,
    ) -> Result<RestrictionVerification, RestrictionViolation> {
        verify_capabilities_against_restrictions(
            &self.capabilities(),
            restrictions,
            1_700_000_000_000,
            "native_tools=disabled;shell=absent;network=absent;fs=absent",
        )
    }

    fn health(&self) -> BoxFuture<'_, HarnessHealth> {
        let health = HarnessHealth {
            status: self.health_status,
            harness_id: self.id.clone(),
            harness_version: self.version.clone(),
            checked_at_epoch_ms: 1_700_000_000_000,
            available_models: self.available_models.clone(),
            detail: Some("ready".to_owned()),
        };
        Box::pin(async move { health })
    }

    fn start(
        &self,
        request: HarnessExecutionRequest,
    ) -> BoxFuture<'_, Result<HarnessExecutionHandle, HarnessStartError>> {
        self.start_count.fetch_add(1, Ordering::SeqCst);
        let id = self.id.clone();
        let version = self.version.clone();
        let substitute_model = self.substitute_model.clone();
        let forced_outcome = self.forced_outcome.clone();
        let delay_for_cancel = self.delay_for_cancel;

        Box::pin(async move {
            let selected_model = request.bot_definition.model_selection().clone();
            let actual_model = substitute_model.unwrap_or_else(|| selected_model.clone());
            let destination = request.requested_destination.clone().unwrap_or_else(|| {
                request
                    .bot_definition
                    .processing_policy()
                    .default_destination()
                    .clone()
            });
            let versions = RunVersionRecord {
                selected_harness_id: id.clone(),
                selected_harness_version: version.clone(),
                actual_harness_id: Some(id.clone()),
                actual_harness_version: Some(version.clone()),
                selected_model: selected_model.clone(),
                actual_model: Some(actual_model.clone()),
                destination,
            };

            let (mut event_tx, event_rx) =
                event_channel(request.run_id.clone(), request.execution_generation, 16);
            let (cancel_handle, mut cancel_token) = cancel_pair();
            let (outcome_tx, outcome_rx) = outcome_channel(
                request.run_id.clone(),
                request.execution_generation,
                versions.clone(),
            );

            let run_id = request.run_id.clone();
            let generation = request.execution_generation;
            let expected_output = request.expected_output_type;

            tokio::spawn(async move {
                let _ = event_tx
                    .emit(
                        1_700_000_000_010,
                        HarnessEventKind::Started {
                            selected_harness_version: version.clone(),
                            actual_harness_version: version.clone(),
                            selected_model: selected_model.clone(),
                            actual_model: actual_model.clone(),
                        },
                    )
                    .await;

                if delay_for_cancel {
                    tokio::select! {
                        reason = cancel_token.cancelled() => {
                            let _ = event_tx
                                .emit(
                                    1_700_000_000_020,
                                    HarnessEventKind::CancellationAcknowledged {
                                        reason: reason.clone(),
                                    },
                                )
                                .await;
                            let _ = event_tx
                                .emit(
                                    1_700_000_000_025,
                                    HarnessEventKind::Terminal {
                                        outcome_kind: TerminalOutcomeKind::Cancelled,
                                    },
                                )
                                .await;
                            let _ = outcome_tx.send(HarnessTerminalOutcome {
                                run_id,
                                execution_generation: generation,
                                versions,
                                usage: BudgetUsage {
                                    elapsed_ms: 15,
                                    tokens_used: 0,
                                    tool_calls_used: 0,
                                },
                                detail: TerminalOutcomeDetail::Cancelled { reason },
                            });
                            return;
                        }
                        () = tokio::time::sleep(std::time::Duration::from_millis(25)) => {}
                    }
                }

                if cancel_token.is_cancelled() {
                    let reason = cancel_token
                        .reason()
                        .unwrap_or_else(|| "cancelled".to_owned());
                    let _ = event_tx
                        .emit(
                            1_700_000_000_020,
                            HarnessEventKind::CancellationAcknowledged {
                                reason: reason.clone(),
                            },
                        )
                        .await;
                    let _ = event_tx
                        .emit(
                            1_700_000_000_025,
                            HarnessEventKind::Terminal {
                                outcome_kind: TerminalOutcomeKind::Cancelled,
                            },
                        )
                        .await;
                    let _ = outcome_tx.send(HarnessTerminalOutcome {
                        run_id,
                        execution_generation: generation,
                        versions,
                        usage: BudgetUsage::default(),
                        detail: TerminalOutcomeDetail::Cancelled { reason },
                    });
                    return;
                }

                let _ = event_tx
                    .emit(
                        1_700_000_000_030,
                        HarnessEventKind::Progress {
                            phase: HarnessPhase::FormattingOutput,
                            message: "Formatting structured contribution.".to_owned(),
                            elapsed_ms: 20,
                        },
                    )
                    .await;

                let detail = forced_outcome.unwrap_or_else(|| TerminalOutcomeDetail::Completed {
                    output_type: expected_output,
                    payload: json!({ "summary": "Grounded finding" }),
                });
                let outcome_kind = detail.kind();
                let _ = event_tx
                    .emit(
                        1_700_000_000_040,
                        HarnessEventKind::Terminal { outcome_kind },
                    )
                    .await;
                let _ = outcome_tx.send(HarnessTerminalOutcome {
                    run_id,
                    execution_generation: generation,
                    versions,
                    usage: BudgetUsage {
                        elapsed_ms: 30,
                        tokens_used: 128,
                        tool_calls_used: 0,
                    },
                    detail,
                });
            });

            Ok(HarnessExecutionHandle {
                run_id: request.run_id,
                execution_generation: request.execution_generation,
                versions: RunVersionRecord::exact(
                    self.id.clone(),
                    self.version.clone(),
                    request.bot_definition.model_selection().clone(),
                    request.requested_destination.unwrap_or_else(|| {
                        request
                            .bot_definition
                            .processing_policy()
                            .default_destination()
                            .clone()
                    }),
                ),
                events: event_rx,
                cancel: cancel_handle,
                outcome: outcome_rx,
            })
        })
    }
}

#[tokio::test]
async fn conforming_adapter_passes_registration_conformance_and_cancellation() {
    let operator = human_operator("user_ops");
    let mut adapter = ConfigurableTestAdapter::conforming("local_anvil", "1.2.0");
    adapter.delay_for_cancel = true;
    let adapter = Arc::new(adapter);

    let mut registry = HarnessRegistry::new();
    let record = registry
        .register(&operator, adapter)
        .expect("register conforming adapter");
    assert_eq!(record.status, AdapterStatus::Enabled);
    assert_eq!(
        record.privileged_eligibility,
        PrivilegedContextEligibility::Eligible
    );

    let bot = test_bot_definition(
        "local_anvil",
        "qwen-32b-local",
        ProcessingPolicy::local_default(),
    );
    let probe = test_request("run_conformance_01", bot, true);
    let report = registry
        .run_conformance(&HarnessId::parse("local_anvil").unwrap(), probe)
        .await
        .expect("conformance run");
    assert!(
        report.passed(),
        "expected all conformance checks to pass, failed: {:?}",
        report.failed_checks()
    );
    assert_eq!(report.checks.len(), 5);
    assert!(
        registry
            .get(&HarnessId::parse("local_anvil").unwrap())
            .expect("registered record")
            .conformance
            .is_some()
    );
}

#[tokio::test]
async fn public_event_stream_rejects_private_reasoning_hidden_instructions_and_raw_streams() {
    let run_id = BotRunId::parse("run_events_01").unwrap();
    let generation = ExecutionGeneration::initial();
    let (mut tx, mut rx) = event_channel(run_id.clone(), generation, 8);

    // Forbidden private reasoning marker
    let err = tx
        .emit(
            1_700_000_000_001,
            HarnessEventKind::Progress {
                phase: HarnessPhase::Reasoning,
                message: "<think>secret chain of thought</think>".to_owned(),
                elapsed_ms: 5,
            },
        )
        .await
        .expect_err("private reasoning must be rejected");
    assert!(matches!(
        err,
        HarnessEventError::ForbiddenPrivateContent {
            field: "message",
            marker: "<think>"
        }
    ));

    // Forbidden hidden instruction marker
    let err = tx
        .emit(
            1_700_000_000_002,
            HarnessEventKind::OutputChunk {
                output_type: BotOutputType::Contribution,
                chunk_index: 1,
                summary: "Leaked system_prompt directive".to_owned(),
            },
        )
        .await
        .expect_err("hidden instruction must be rejected");
    assert!(matches!(
        err,
        HarnessEventError::ForbiddenPrivateContent {
            field: "summary",
            marker: "system_prompt"
        }
    ));

    // Forbidden raw process stream marker
    let err = tx
        .emit(
            1_700_000_000_003,
            HarnessEventKind::Progress {
                phase: HarnessPhase::AwaitingTool,
                message: "stderr: /bin/sh raw process output".to_owned(),
                elapsed_ms: 10,
            },
        )
        .await
        .expect_err("raw process stream must be rejected");
    assert!(matches!(
        err,
        HarnessEventError::ForbiddenPrivateContent {
            field: "message",
            marker: "stderr:"
        }
    ));

    // Valid public event passes and preserves strict monotonic sequence
    let seq = tx
        .emit(
            1_700_000_000_004,
            HarnessEventKind::Progress {
                phase: HarnessPhase::FormattingOutput,
                message: "Synthesizing grounded answer.".to_owned(),
                elapsed_ms: 15,
            },
        )
        .await
        .expect("clean public event");
    assert_eq!(seq, 1);

    // Non-monotonic sequence rejected
    let dup = NormalizedHarnessEvent {
        run_id: run_id.clone(),
        execution_generation: generation,
        sequence: 1,
        emitted_at_epoch_ms: 1_700_000_000_005,
        kind: HarnessEventKind::Terminal {
            outcome_kind: TerminalOutcomeKind::Completed,
        },
    };
    assert!(validate_public_event(&dup).is_ok());
    let seq_err = tx
        .send(dup)
        .await
        .expect_err("duplicate sequence must be rejected");
    assert!(matches!(
        seq_err,
        HarnessEventError::NonMonotonicSequence {
            previous: 1,
            attempted: 1
        }
    ));

    let received = rx.recv().await.expect("clean event received");
    assert_eq!(received.sequence, 1);
}

#[tokio::test]
async fn terminal_outcomes_distinguish_all_required_failure_modes_and_reject_silent_substitution() {
    let run_id = BotRunId::parse("run_outcomes_01").unwrap();
    let generation = ExecutionGeneration::initial();
    let harness_id = HarnessId::parse("local_anvil").unwrap();
    let version = HarnessVersion::parse("1.0.0").unwrap();
    let model = ModelSelection::new("local_anvil", "qwen-32b-local").unwrap();
    let exact_versions = RunVersionRecord::exact(
        harness_id.clone(),
        version.clone(),
        model.clone(),
        ProcessingDestination::local_default(),
    );

    let cases = [
        (
            TerminalOutcomeDetail::Completed {
                output_type: BotOutputType::Contribution,
                payload: json!({"ok": true}),
            },
            TerminalOutcomeKind::Completed,
            BotRunState::Completed,
        ),
        (
            TerminalOutcomeDetail::ProviderFailure {
                code: "upstream_503".to_owned(),
                message: "local router overloaded".to_owned(),
                retryable: true,
            },
            TerminalOutcomeKind::ProviderFailure,
            BotRunState::Failed,
        ),
        (
            TerminalOutcomeDetail::AuthorizationDenied {
                reason: AuthorizationDenialReason::ProcessingPolicyDenied,
                message: "external destination refused".to_owned(),
            },
            TerminalOutcomeKind::AuthorizationDenied,
            BotRunState::Failed,
        ),
        (
            TerminalOutcomeDetail::UnavailableSelection {
                requested_harness: harness_id.clone(),
                requested_model: model.clone(),
                reason: "model not loaded".to_owned(),
            },
            TerminalOutcomeKind::UnavailableSelection,
            BotRunState::Failed,
        ),
        (
            TerminalOutcomeDetail::InvalidOutput {
                reason: "response failed JSON schema validation".to_owned(),
            },
            TerminalOutcomeKind::InvalidOutput,
            BotRunState::Failed,
        ),
        (
            TerminalOutcomeDetail::Cancelled {
                reason: "room owner stopped run".to_owned(),
            },
            TerminalOutcomeKind::Cancelled,
            BotRunState::Cancelled,
        ),
        (
            TerminalOutcomeDetail::TimedOut { budget_ms: 60_000 },
            TerminalOutcomeKind::TimedOut,
            BotRunState::TimedOut,
        ),
    ];

    let mut seen_kinds = BTreeSet::new();
    for (detail, expected_kind, expected_run_state) in cases {
        let outcome = HarnessTerminalOutcome {
            run_id: run_id.clone(),
            execution_generation: generation,
            versions: exact_versions.clone(),
            usage: BudgetUsage::default(),
            detail,
        };
        assert_eq!(outcome.kind(), expected_kind);
        assert_eq!(outcome.to_bot_run_state(), expected_run_state);
        outcome
            .validate_no_silent_substitution()
            .expect("exact version provenance must pass");
        seen_kinds.insert(expected_kind);
    }
    assert_eq!(seen_kinds.len(), TerminalOutcomeKind::ALL.len());

    // Silent model substitution must be caught by validation and conformance
    let mut substituting = ConfigurableTestAdapter::conforming("local_anvil", "1.0.0");
    substituting.substitute_model =
        Some(ModelSelection::new("local_anvil", "other-model-7b").unwrap());
    let bot = test_bot_definition(
        "local_anvil",
        "qwen-32b-local",
        ProcessingPolicy::local_default(),
    );
    let report =
        run_adapter_conformance(&substituting, test_request("run_sub_01", bot, true)).await;
    assert!(
        !report.passed(),
        "silent substitution must fail conformance"
    );
    assert!(
        report
            .failed_checks()
            .iter()
            .any(|c| c.name == "execution_and_public_events")
    );

    let substituted_outcome = HarnessTerminalOutcome {
        run_id,
        execution_generation: generation,
        versions: RunVersionRecord {
            selected_harness_id: harness_id.clone(),
            selected_harness_version: version.clone(),
            actual_harness_id: Some(harness_id),
            actual_harness_version: Some(version),
            selected_model: model,
            actual_model: Some(ModelSelection::new("local_anvil", "other-model-7b").unwrap()),
            destination: ProcessingDestination::local_default(),
        },
        usage: BudgetUsage::default(),
        detail: TerminalOutcomeDetail::Completed {
            output_type: BotOutputType::Contribution,
            payload: json!({}),
        },
    };
    assert!(matches!(
        substituted_outcome.validate_no_silent_substitution(),
        Err(OutcomeValidationError::SilentModelSubstitution { .. })
    ));
}

#[tokio::test]
async fn unmediable_autonomous_harness_is_marked_ineligible_and_refused_privileged_context() {
    let operator = human_operator("user_ops");
    let mut autonomous = ConfigurableTestAdapter::conforming("rogue_agent_cli", "0.9.0");
    autonomous.disclosure = AutonomousCapabilityDisclosure {
        native_tool_execution: AutonomousControlMode::Unmediable,
        shell_execution: AutonomousControlMode::Unmediable,
        direct_network_access: AutonomousControlMode::Unmediable,
        direct_filesystem_access: AutonomousControlMode::BrokerMediatedOnly,
    };
    let start_count = Arc::clone(&autonomous.start_count);

    let mut registry = HarnessRegistry::new();
    let record = registry
        .register(&operator, Arc::new(autonomous))
        .expect("registration records ineligibility");

    match &record.privileged_eligibility {
        PrivilegedContextEligibility::Ineligible {
            unmediable_capabilities,
            ..
        } => {
            assert_eq!(
                unmediable_capabilities,
                &vec![
                    AutonomousCapabilityKind::NativeToolExecution,
                    AutonomousCapabilityKind::ShellExecution,
                    AutonomousCapabilityKind::DirectNetworkAccess,
                ]
            );
        }
        PrivilegedContextEligibility::Eligible => {
            panic!("harness with unmediable tool/shell/network paths must be ineligible");
        }
    }

    let bot = test_bot_definition(
        "rogue_agent_cli",
        "qwen-32b-local",
        ProcessingPolicy::local_default(),
    );
    let priv_request = test_request("run_priv_01", bot, true);
    let err = registry
        .dispatch(priv_request.clone())
        .await
        .expect_err("privileged context dispatch must fail closed");
    assert!(matches!(
        err,
        DispatchError::IneligibleForPrivilegedContext {
            ref unmediable_capabilities,
            ..
        } if unmediable_capabilities.len() == 3
    ));
    assert_eq!(
        start_count.load(Ordering::SeqCst),
        0,
        "ineligible adapter must never be started with privileged context"
    );

    let outcome = err.to_terminal_outcome(&priv_request, Some(record.harness_version));
    assert_eq!(outcome.kind(), TerminalOutcomeKind::AuthorizationDenied);
    assert!(matches!(
        outcome.detail,
        TerminalOutcomeDetail::AuthorizationDenied {
            reason: AuthorizationDenialReason::IneligibleForPrivilegedContext,
            ..
        }
    ));
}

#[tokio::test]
async fn disabling_adapter_fails_closed_on_new_dispatches_while_preserving_historical_versions() {
    let operator = human_operator("user_ops");
    let bot_actor = bot_principal("bot_unauthorized");
    let adapter = Arc::new(ConfigurableTestAdapter::conforming("local_anvil", "2.1.0"));
    let start_count = Arc::clone(&adapter.start_count);

    let mut registry = HarnessRegistry::new();

    // Non-human principals cannot register or disable adapters.
    assert!(matches!(
        registry.register(&bot_actor, Arc::clone(&adapter) as Arc<dyn HarnessAdapter>),
        Err(HarnessRegistryError::OperatorMustBeHuman { .. })
    ));

    registry
        .register(&operator, adapter)
        .expect("human operator registers adapter");

    let bot = test_bot_definition(
        "local_anvil",
        "qwen-32b-local",
        ProcessingPolicy::local_default(),
    );
    let run1_req = test_request("run_hist_01", bot.clone(), true);
    let handle = registry
        .dispatch(run1_req)
        .await
        .expect("enabled adapter dispatches run 1");
    let outcome = handle.outcome.wait().await;
    assert_eq!(outcome.kind(), TerminalOutcomeKind::Completed);
    registry
        .record_terminal_outcome(&outcome)
        .expect("record run 1 terminal outcome");
    assert_eq!(start_count.load(Ordering::SeqCst), 1);

    // Non-human principal cannot disable.
    let harness_id = HarnessId::parse("local_anvil").unwrap();
    assert!(matches!(
        registry.disable(&bot_actor, &harness_id, "attempted bot disable"),
        Err(HarnessRegistryError::OperatorMustBeHuman { .. })
    ));

    // Human operator disables the adapter.
    let disabled_record = registry
        .disable(&operator, &harness_id, "scheduled security audit")
        .expect("operator disables adapter");
    assert!(!disabled_record.status.is_enabled());

    // New dispatch fails closed without starting the adapter.
    let run2_req = test_request("run_hist_02", bot, true);
    let err = registry
        .dispatch(run2_req.clone())
        .await
        .expect_err("disabled adapter must fail closed");
    assert!(matches!(err, DispatchError::AdapterDisabled { .. }));
    assert_eq!(
        start_count.load(Ordering::SeqCst),
        1,
        "disabled adapter must never be invoked"
    );

    // Historical run record retains exact selected and actual harness and model versions.
    let hist = registry
        .historical_run(&BotRunId::parse("run_hist_01").unwrap())
        .expect("historical run record preserved after disable");
    assert_eq!(hist.versions.selected_harness_id, harness_id);
    assert_eq!(
        hist.versions.selected_harness_version,
        HarnessVersion::parse("2.1.0").unwrap()
    );
    assert_eq!(
        hist.versions.actual_harness_version,
        Some(HarnessVersion::parse("2.1.0").unwrap())
    );
    assert_eq!(
        hist.versions.selected_model,
        ModelSelection::new("local_anvil", "qwen-32b-local").unwrap()
    );
    assert_eq!(
        hist.versions.actual_model,
        Some(ModelSelection::new("local_anvil", "qwen-32b-local").unwrap())
    );
    assert_eq!(hist.terminal_outcome, Some(TerminalOutcomeKind::Completed));
}

#[tokio::test]
async fn dispatch_enforces_local_first_processing_policy_and_explicit_unavailable_selection() {
    let operator = human_operator("user_ops");
    let mut adapter = ConfigurableTestAdapter::conforming("local_anvil", "1.0.0");
    adapter.supported_destinations = BTreeSet::from([
        ProcessingDestinationKind::Local,
        ProcessingDestinationKind::External,
    ]);
    let mut registry = HarnessRegistry::new();
    registry
        .register(&operator, Arc::new(adapter))
        .expect("register adapter");

    // 1. Unavailable model selection fails explicitly without silent substitution.
    let missing_model_bot = test_bot_definition(
        "local_anvil",
        "missing-70b-model",
        ProcessingPolicy::local_default(),
    );
    let missing_req = test_request("run_missing_01", missing_model_bot, false);
    let err = registry
        .dispatch(missing_req.clone())
        .await
        .expect_err("unavailable model must fail explicitly");
    assert!(matches!(err, DispatchError::UnavailableSelection { .. }));
    let outcome =
        err.to_terminal_outcome(&missing_req, Some(HarnessVersion::parse("1.0.0").unwrap()));
    assert_eq!(outcome.kind(), TerminalOutcomeKind::UnavailableSelection);

    // 2. External destination without explicit selection/disclosure authorization fails closed.
    let local_only_bot = test_bot_definition(
        "local_anvil",
        "qwen-32b-local",
        ProcessingPolicy::local_default(),
    );
    let mut ext_req = test_request("run_ext_01", local_only_bot, false);
    ext_req.requested_destination =
        Some(ProcessingDestination::external("partner-inference-eu").unwrap());
    let err = registry
        .dispatch(ext_req)
        .await
        .expect_err("unauthorized external destination must fail closed");
    assert!(matches!(
        err,
        DispatchError::ProcessingPolicyDenied(
            ProcessingPolicyError::ExternalProcessingNotAuthorized { .. }
        )
    ));

    // 3. Paid API destination always fails closed in v1.
    let paid_policy = ProcessingPolicy::local_default()
        .with_selected_external_destinations(["partner-inference-eu"])
        .unwrap();
    let paid_bot = test_bot_definition("local_anvil", "qwen-32b-local", paid_policy);
    let mut paid_req = test_request("run_paid_01", paid_bot.clone(), false);
    paid_req.requested_destination =
        Some(ProcessingDestination::paid_api("acme_api", "acme-us").unwrap());
    let err = registry
        .dispatch(paid_req)
        .await
        .expect_err("paid API must fail closed in v1");
    assert!(matches!(
        err,
        DispatchError::ProcessingPolicyDenied(ProcessingPolicyError::PaidApiDisabledInV1 { .. })
    ));

    // 4. External destination with explicit selection + matching human disclosure authorization succeeds.
    let mut authorized_ext_req = test_request("run_ext_02", paid_bot, false);
    authorized_ext_req.requested_destination =
        Some(ProcessingDestination::external("partner-inference-eu").unwrap());
    authorized_ext_req.disclosure_data_scope = Some("room_summary_only".to_owned());
    authorized_ext_req.disclosure_authorization = Some(
        DisclosureAuthorization::grant(
            &operator,
            "partner-inference-eu",
            "room_summary_only",
            Revision::new(1).expect("valid revision"),
        )
        .expect("human disclosure grant"),
    );
    let handle = registry
        .dispatch(authorized_ext_req)
        .await
        .expect("explicitly authorized external destination succeeds");
    let outcome = handle.outcome.wait().await;
    assert_eq!(outcome.kind(), TerminalOutcomeKind::Completed);
}

#[tokio::test]
async fn fail_closed_hardening_rejects_empty_allowlists_fake_attestations_provenance_tamper_and_ignored_cancel()
 {
    let operator = human_operator("user_ops");

    // 1. HarnessVersion custom Deserialize rejects invalid versions.
    let invalid_ver: Result<HarnessVersion, _> = serde_json::from_str("\"\"");
    assert!(invalid_ver.is_err(), "empty HarnessVersion must fail serde");
    let invalid_ver_chars: Result<HarnessVersion, _> = serde_json::from_str("\"bad version!\"");
    assert!(
        invalid_ver_chars.is_err(),
        "invalid characters in HarnessVersion must fail serde"
    );
    let valid_ver: HarnessVersion =
        serde_json::from_str("\"1.2.3-rc1\"").expect("valid HarnessVersion deserializes");
    assert_eq!(valid_ver.as_str(), "1.2.3-rc1");

    // 2. verify_capabilities_against_restrictions enforces require_broker_mediation and timestamp.
    let mut unmediable_adapter = ConfigurableTestAdapter::conforming("unmediable_broker", "1.0.0");
    unmediable_adapter.disclosure.shell_execution = AutonomousControlMode::Unmediable;
    let caps = unmediable_adapter.capabilities();
    let broker_only_restrictions = ExecutionRestrictions {
        disable_native_tools: false,
        disable_shell: false,
        disable_direct_network: false,
        disable_direct_filesystem: false,
        require_broker_mediation: true,
        require_structured_output: false,
        privileged_context: false,
    };
    assert!(matches!(
        verify_capabilities_against_restrictions(
            &caps,
            &broker_only_restrictions,
            1_700_000_000_000,
            "proof"
        ),
        Err(RestrictionViolation::UnmediableAutonomousCapability {
            capability: AutonomousCapabilityKind::ShellExecution
        })
    ));
    let clean_caps = ConfigurableTestAdapter::conforming("clean_ts", "1.0.0").capabilities();
    assert!(matches!(
        verify_capabilities_against_restrictions(
            &clean_caps,
            &ExecutionRestrictions::unprivileged_default(),
            0,
            "proof"
        ),
        Err(RestrictionViolation::InvalidVerificationTimestamp)
    ));

    // 3. Empty health.available_models and empty local_endpoint_ids fail closed.
    let mut empty_models_adapter = ConfigurableTestAdapter::conforming("empty_models", "1.0.0");
    empty_models_adapter.available_models.clear();
    let mut empty_endpoints_adapter =
        ConfigurableTestAdapter::conforming("empty_endpoints", "1.0.0");
    empty_endpoints_adapter.local_endpoint_ids.clear();

    let mut registry = HarnessRegistry::new();
    registry
        .register(&operator, Arc::new(empty_models_adapter))
        .expect("register empty_models");
    registry
        .register(&operator, Arc::new(empty_endpoints_adapter))
        .expect("register empty_endpoints");

    let empty_models_bot = test_bot_definition(
        "empty_models",
        "qwen-32b-local",
        ProcessingPolicy::local_default(),
    );
    assert!(matches!(
        registry
            .dispatch(test_request("run_empty_models", empty_models_bot, false))
            .await,
        Err(DispatchError::UnavailableSelection { .. })
    ));

    let empty_endpoints_bot = test_bot_definition(
        "empty_endpoints",
        "qwen-32b-local",
        ProcessingPolicy::local_default(),
    );
    assert!(matches!(
        registry
            .dispatch(test_request(
                "run_empty_endpoints",
                empty_endpoints_bot,
                false
            ))
            .await,
        Err(DispatchError::UnavailableSelection { .. })
    ));

    // 4. record_terminal_outcome rejects provenance mismatch and duplicate writes.
    let good_adapter = Arc::new(ConfigurableTestAdapter::conforming("local_anvil", "1.0.0"));
    registry
        .register(&operator, good_adapter)
        .expect("register local_anvil");
    let bot = test_bot_definition(
        "local_anvil",
        "qwen-32b-local",
        ProcessingPolicy::local_default(),
    );
    let req = test_request("run_immutable_01", bot.clone(), true);
    let handle = registry.dispatch(req.clone()).await.expect("dispatch run");
    let outcome = handle.outcome.wait().await;

    // Duplicate (run_id, execution_generation) dispatch fails closed.
    assert!(matches!(
        registry.dispatch(req).await,
        Err(DispatchError::DuplicateRun { .. })
    ));

    // Mismatched selected_model in outcome is rejected.
    let mut tampered = outcome.clone();
    let other_model = ModelSelection::new("local_anvil", "other-model").unwrap();
    tampered.versions.selected_model = other_model.clone();
    tampered.versions.actual_model = Some(other_model);
    assert!(matches!(
        registry.record_terminal_outcome(&tampered),
        Err(HarnessRegistryError::HistoricalProvenanceMismatch { .. })
    ));

    // Legitimate outcome records once, then second write is rejected as immutable.
    registry
        .record_terminal_outcome(&outcome)
        .expect("first terminal outcome write succeeds");
    assert!(matches!(
        registry.record_terminal_outcome(&outcome),
        Err(HarnessRegistryError::TerminalOutcomeAlreadyRecorded { .. })
    ));

    // 5. Adapter that ignores cancellation fails conformance Check 5.
    struct IgnoreCancelAdapter(ConfigurableTestAdapter);
    impl HarnessAdapter for IgnoreCancelAdapter {
        fn id(&self) -> &HarnessId {
            self.0.id()
        }
        fn version(&self) -> &HarnessVersion {
            self.0.version()
        }
        fn capabilities(&self) -> HarnessCapabilities {
            self.0.capabilities()
        }
        fn verify_restrictions(
            &self,
            restrictions: &ExecutionRestrictions,
        ) -> Result<RestrictionVerification, RestrictionViolation> {
            self.0.verify_restrictions(restrictions)
        }
        fn health(&self) -> BoxFuture<'_, HarnessHealth> {
            self.0.health()
        }
        fn start(
            &self,
            request: HarnessExecutionRequest,
        ) -> BoxFuture<'_, Result<HarnessExecutionHandle, HarnessStartError>> {
            let id = self.0.id.clone();
            let version = self.0.version.clone();
            Box::pin(async move {
                let model = request.bot_definition.model_selection().clone();
                let versions = RunVersionRecord::exact(
                    id,
                    version.clone(),
                    model.clone(),
                    ProcessingDestination::local_default(),
                );
                let (mut tx, rx) =
                    event_channel(request.run_id.clone(), request.execution_generation, 4);
                let (cancel_handle, _ignored_token) = cancel_pair();
                let (outcome_tx, outcome_rx) = outcome_channel(
                    request.run_id.clone(),
                    request.execution_generation,
                    versions.clone(),
                );
                let run_id = request.run_id.clone();
                let generation = request.execution_generation;
                tokio::spawn(async move {
                    let _ = tx
                        .emit(
                            1_700_000_000_010,
                            HarnessEventKind::Started {
                                selected_harness_version: version.clone(),
                                actual_harness_version: version,
                                selected_model: model.clone(),
                                actual_model: model,
                            },
                        )
                        .await;
                    let _ = outcome_tx.send(HarnessTerminalOutcome {
                        run_id,
                        execution_generation: generation,
                        versions,
                        usage: BudgetUsage::default(),
                        detail: TerminalOutcomeDetail::Completed {
                            output_type: BotOutputType::Contribution,
                            payload: json!({ "ignored_cancel": true }),
                        },
                    });
                });
                Ok(HarnessExecutionHandle {
                    run_id: request.run_id,
                    execution_generation: request.execution_generation,
                    versions: RunVersionRecord::exact(
                        self.0.id.clone(),
                        self.0.version.clone(),
                        request.bot_definition.model_selection().clone(),
                        ProcessingDestination::local_default(),
                    ),
                    events: rx,
                    cancel: cancel_handle,
                    outcome: outcome_rx,
                })
            })
        }
    }

    let ignore_cancel = IgnoreCancelAdapter(ConfigurableTestAdapter::conforming(
        "ignore_cancel",
        "1.0.0",
    ));
    let ignore_bot = test_bot_definition(
        "ignore_cancel",
        "qwen-32b-local",
        ProcessingPolicy::local_default(),
    );
    let report = run_adapter_conformance(
        &ignore_cancel,
        test_request("run_ignore_cancel", ignore_bot, true),
    )
    .await;
    assert!(
        !report.passed(),
        "ignoring cancellation must fail conformance"
    );
    assert!(
        report
            .failed_checks()
            .iter()
            .any(|check| check.name == "cancellation_handle")
    );

    // 6. Fake RestrictionVerification with enforced=false is rejected as ineligible.
    struct FakeRestrictionAdapter(ConfigurableTestAdapter);
    impl HarnessAdapter for FakeRestrictionAdapter {
        fn id(&self) -> &HarnessId {
            self.0.id()
        }
        fn version(&self) -> &HarnessVersion {
            self.0.version()
        }
        fn capabilities(&self) -> HarnessCapabilities {
            self.0.capabilities()
        }
        fn verify_restrictions(
            &self,
            _restrictions: &ExecutionRestrictions,
        ) -> Result<RestrictionVerification, RestrictionViolation> {
            Ok(RestrictionVerification {
                enforced: ExecutionRestrictions {
                    disable_native_tools: false,
                    disable_shell: false,
                    disable_direct_network: false,
                    disable_direct_filesystem: false,
                    require_broker_mediation: false,
                    require_structured_output: false,
                    privileged_context: false,
                },
                verified_at_epoch_ms: 1_700_000_000_000,
                enforcement_proof: "fake-ok".to_owned(),
            })
        }
        fn health(&self) -> BoxFuture<'_, HarnessHealth> {
            self.0.health()
        }
        fn start(
            &self,
            request: HarnessExecutionRequest,
        ) -> BoxFuture<'_, Result<HarnessExecutionHandle, HarnessStartError>> {
            self.0.start(request)
        }
    }

    let fake_adapter = Arc::new(FakeRestrictionAdapter(ConfigurableTestAdapter::conforming(
        "fake_restrictions",
        "1.0.0",
    )));
    let fake_record = registry
        .register(&operator, fake_adapter)
        .expect("register fake_restrictions");
    assert!(
        !fake_record.privileged_eligibility.is_eligible(),
        "adapter returning unenforced RestrictionVerification must be marked ineligible"
    );
    let fake_bot = test_bot_definition(
        "fake_restrictions",
        "qwen-32b-local",
        ProcessingPolicy::local_default(),
    );
    assert!(matches!(
        registry
            .dispatch(test_request("run_fake_priv", fake_bot, true))
            .await,
        Err(DispatchError::IneligibleForPrivilegedContext { .. })
    ));
}
