//! Operator-managed harness adapter registry, fail-closed dispatch gating and
//! protocol conformance checks.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use terminalq_domain::bot::{
    BotId, BotOutputType, BotVersion, HarnessId, ModelSelection, ProcessingDestination,
    ProcessingPolicyError,
};
use terminalq_domain::bot_run::{BotRunId, BudgetUsage, ExecutionGeneration, TurnId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use tokio::time::timeout;

use crate::harness::events::{
    AuthorizationDenialReason, HarnessTerminalOutcome, OutcomeValidationError, RunVersionRecord,
    TerminalOutcomeDetail, TerminalOutcomeKind, validate_public_event,
};
use crate::harness::{
    AutonomousCapabilityKind, ExecutionRestrictions, HarnessAdapter, HarnessCapabilities,
    HarnessExecutionHandle, HarnessExecutionRequest, HarnessHealthStatus, HarnessStartError,
    HarnessVersion, ProcessingDestinationKind, RestrictionViolation,
};

/// Maximum time a conformance check waits for a single event or terminal outcome.
pub const CONFORMANCE_STEP_TIMEOUT: Duration = Duration::from_secs(5);

/// Operator enablement status of a registered harness adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterStatus {
    Enabled,
    Disabled {
        disabled_by: PrincipalId,
        reason: String,
    },
}

impl AdapterStatus {
    pub const fn is_enabled(&self) -> bool {
        matches!(self, Self::Enabled)
    }
}

/// Whether a registered adapter is eligible to receive privileged context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivilegedContextEligibility {
    Eligible,
    Ineligible {
        unmediable_capabilities: Vec<AutonomousCapabilityKind>,
        reason: String,
    },
}

impl PrivilegedContextEligibility {
    pub const fn is_eligible(&self) -> bool {
        matches!(self, Self::Eligible)
    }
}

/// Individual check result inside a [`ConformanceReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConformanceCheckResult {
    pub name: &'static str,
    pub passed: bool,
    pub detail: String,
}

/// Aggregate result of running protocol conformance checks against a [`HarnessAdapter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConformanceReport {
    pub harness_id: HarnessId,
    pub harness_version: HarnessVersion,
    pub privileged_eligibility: PrivilegedContextEligibility,
    pub checks: Vec<ConformanceCheckResult>,
}

impl ConformanceReport {
    pub fn passed(&self) -> bool {
        self.checks.iter().all(|check| check.passed)
    }

    pub fn failed_checks(&self) -> Vec<&ConformanceCheckResult> {
        self.checks.iter().filter(|check| !check.passed).collect()
    }
}

/// Public snapshot of a registered harness adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredHarnessRecord {
    pub harness_id: HarnessId,
    pub harness_version: HarnessVersion,
    pub registered_by: PrincipalId,
    pub status: AdapterStatus,
    pub privileged_eligibility: PrivilegedContextEligibility,
    pub capabilities: HarnessCapabilities,
    pub conformance: Option<ConformanceReport>,
}

/// Immutable historical record retained for every dispatched run, preserved even
/// after an operator disables the adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoricalRunRecord {
    pub run_id: BotRunId,
    pub turn_id: TurnId,
    pub execution_generation: ExecutionGeneration,
    pub bot_id: BotId,
    pub bot_version: BotVersion,
    pub versions: RunVersionRecord,
    pub privileged_context: bool,
    pub terminal_outcome: Option<TerminalOutcomeKind>,
}

/// Errors returned by operator registry mutations and conformance queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessRegistryError {
    OperatorMustBeHuman {
        principal: PrincipalId,
    },
    DuplicateHarnessId {
        harness_id: HarnessId,
    },
    UnknownHarnessId {
        harness_id: HarnessId,
    },
    BlankDisableReason,
    CapabilityIdentityMismatch {
        adapter_id: HarnessId,
        capability_id: HarnessId,
    },
    CapabilityVersionMismatch {
        adapter_version: HarnessVersion,
        capability_version: HarnessVersion,
    },
    EmptySupportedDestinations {
        harness_id: HarnessId,
    },
    EmptySupportedOutputTypes {
        harness_id: HarnessId,
    },
    UnknownHistoricalRun {
        run_id: BotRunId,
    },
    TerminalOutcomeAlreadyRecorded {
        run_id: BotRunId,
        execution_generation: ExecutionGeneration,
    },
    HistoricalProvenanceMismatch {
        run_id: BotRunId,
        reason: String,
    },
    OutcomeValidationFailed(OutcomeValidationError),
}

impl fmt::Display for HarnessRegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OperatorMustBeHuman { principal } => {
                write!(f, "harness registry operator {principal} must be human")
            }
            Self::DuplicateHarnessId { harness_id } => {
                write!(f, "harness adapter {harness_id} is already registered")
            }
            Self::UnknownHarnessId { harness_id } => {
                write!(f, "harness adapter {harness_id} is not registered")
            }
            Self::BlankDisableReason => {
                f.write_str("disabling a harness adapter requires a non-blank reason")
            }
            Self::CapabilityIdentityMismatch {
                adapter_id,
                capability_id,
            } => write!(
                f,
                "adapter id {adapter_id} does not match capabilities harness_id {capability_id}"
            ),
            Self::CapabilityVersionMismatch {
                adapter_version,
                capability_version,
            } => write!(
                f,
                "adapter version {adapter_version} does not match capabilities harness_version {capability_version}"
            ),
            Self::EmptySupportedDestinations { harness_id } => write!(
                f,
                "harness adapter {harness_id} must declare at least one supported processing destination"
            ),
            Self::EmptySupportedOutputTypes { harness_id } => write!(
                f,
                "harness adapter {harness_id} must declare at least one supported output type"
            ),
            Self::UnknownHistoricalRun { run_id } => {
                write!(f, "no historical run record exists for {run_id}")
            }
            Self::TerminalOutcomeAlreadyRecorded {
                run_id,
                execution_generation,
            } => write!(
                f,
                "terminal outcome for {run_id} (generation {execution_generation}) is already recorded and immutable"
            ),
            Self::HistoricalProvenanceMismatch { run_id, reason } => {
                write!(
                    f,
                    "terminal outcome provenance for {run_id} does not match recorded selection: {reason}"
                )
            }
            Self::OutcomeValidationFailed(err) => write!(f, "outcome validation failed: {err}"),
        }
    }
}

impl std::error::Error for HarnessRegistryError {}

/// Fail-closed errors returned when [`HarnessRegistry::dispatch`] refuses or fails a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchError {
    DuplicateRun {
        run_id: BotRunId,
        execution_generation: ExecutionGeneration,
    },
    UnavailableSelection {
        requested_harness: HarnessId,
        requested_model: ModelSelection,
        reason: String,
    },
    AdapterDisabled {
        harness_id: HarnessId,
        harness_version: HarnessVersion,
        reason: String,
    },
    ProcessingPolicyDenied(ProcessingPolicyError),
    IneligibleForPrivilegedContext {
        harness_id: HarnessId,
        unmediable_capabilities: Vec<AutonomousCapabilityKind>,
        reason: String,
    },
    RestrictionVerificationFailed(RestrictionViolation),
    UnsupportedOutputType {
        harness_id: HarnessId,
        output_type: BotOutputType,
    },
    StartFailed(HarnessStartError),
}

impl DispatchError {
    /// Converts a fail-closed dispatch error into a typed [`HarnessTerminalOutcome`]
    /// so callers can record uniform run outcomes without silent fallback.
    pub fn to_terminal_outcome(
        &self,
        request: &HarnessExecutionRequest,
        selected_harness_version: Option<HarnessVersion>,
    ) -> HarnessTerminalOutcome {
        let harness_version = selected_harness_version
            .unwrap_or_else(|| HarnessVersion::parse("0.0.0").expect("valid fallback version"));
        let destination = request.requested_destination.clone().unwrap_or_else(|| {
            request
                .bot_definition
                .processing_policy()
                .default_destination()
                .clone()
        });
        let versions = RunVersionRecord::unexecuted(
            request.bot_definition.harness().clone(),
            harness_version,
            request.bot_definition.model_selection().clone(),
            destination,
        );
        let detail = match self {
            Self::DuplicateRun {
                run_id,
                execution_generation,
            } => TerminalOutcomeDetail::InvalidOutput {
                reason: format!(
                    "duplicate dispatch for run {run_id} generation {execution_generation}"
                ),
            },
            Self::UnavailableSelection {
                requested_harness,
                requested_model,
                reason,
            } => TerminalOutcomeDetail::UnavailableSelection {
                requested_harness: requested_harness.clone(),
                requested_model: requested_model.clone(),
                reason: reason.clone(),
            },
            Self::AdapterDisabled { reason, .. } => TerminalOutcomeDetail::AuthorizationDenied {
                reason: AuthorizationDenialReason::AdapterDisabled,
                message: reason.clone(),
            },
            Self::ProcessingPolicyDenied(err) => TerminalOutcomeDetail::AuthorizationDenied {
                reason: AuthorizationDenialReason::ProcessingPolicyDenied,
                message: err.to_string(),
            },
            Self::IneligibleForPrivilegedContext { reason, .. } => {
                TerminalOutcomeDetail::AuthorizationDenied {
                    reason: AuthorizationDenialReason::IneligibleForPrivilegedContext,
                    message: reason.clone(),
                }
            }
            Self::RestrictionVerificationFailed(err) => {
                TerminalOutcomeDetail::AuthorizationDenied {
                    reason: AuthorizationDenialReason::RestrictionVerificationFailed,
                    message: err.to_string(),
                }
            }
            Self::UnsupportedOutputType {
                harness_id,
                output_type,
            } => TerminalOutcomeDetail::UnavailableSelection {
                requested_harness: harness_id.clone(),
                requested_model: request.bot_definition.model_selection().clone(),
                reason: format!("harness {harness_id} does not support output type {output_type}"),
            },
            Self::StartFailed(err) => match err {
                HarnessStartError::UnavailableSelection {
                    requested_harness,
                    requested_model,
                    reason,
                } => TerminalOutcomeDetail::UnavailableSelection {
                    requested_harness: requested_harness.clone(),
                    requested_model: requested_model.clone(),
                    reason: reason.clone(),
                },
                HarnessStartError::AuthorizationDenied { reason, message } => {
                    TerminalOutcomeDetail::AuthorizationDenied {
                        reason: *reason,
                        message: message.clone(),
                    }
                }
                HarnessStartError::ProviderFailure {
                    code,
                    message,
                    retryable,
                } => TerminalOutcomeDetail::ProviderFailure {
                    code: code.clone(),
                    message: message.clone(),
                    retryable: *retryable,
                },
                HarnessStartError::InvalidRequest { reason } => {
                    TerminalOutcomeDetail::InvalidOutput {
                        reason: reason.clone(),
                    }
                }
            },
        };
        HarnessTerminalOutcome {
            run_id: request.run_id.clone(),
            execution_generation: request.execution_generation,
            versions,
            usage: BudgetUsage::default(),
            detail,
        }
    }
}

impl fmt::Display for DispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateRun {
                run_id,
                execution_generation,
            } => write!(
                f,
                "duplicate dispatch for run {run_id} generation {execution_generation}"
            ),
            Self::UnavailableSelection {
                requested_harness,
                requested_model,
                reason,
            } => write!(
                f,
                "unavailable harness selection {requested_harness} ({}:{}): {reason}",
                requested_model.provider_alias(),
                requested_model.model_id()
            ),
            Self::AdapterDisabled {
                harness_id,
                harness_version,
                reason,
            } => write!(
                f,
                "harness adapter {harness_id}@{harness_version} is disabled by operator: {reason}"
            ),
            Self::ProcessingPolicyDenied(err) => write!(f, "processing policy denied: {err}"),
            Self::IneligibleForPrivilegedContext {
                harness_id, reason, ..
            } => write!(
                f,
                "harness adapter {harness_id} is ineligible for privileged context: {reason}"
            ),
            Self::RestrictionVerificationFailed(err) => {
                write!(f, "harness restriction verification failed: {err}")
            }
            Self::UnsupportedOutputType {
                harness_id,
                output_type,
            } => write!(
                f,
                "harness adapter {harness_id} does not support output type {output_type}"
            ),
            Self::StartFailed(err) => write!(f, "harness start failed: {err}"),
        }
    }
}

impl std::error::Error for DispatchError {}

struct RegisteredHarnessEntry {
    adapter: Arc<dyn HarnessAdapter>,
    registered_by: PrincipalId,
    status: AdapterStatus,
    privileged_eligibility: PrivilegedContextEligibility,
    capabilities: HarnessCapabilities,
    conformance: Option<ConformanceReport>,
}

impl RegisteredHarnessEntry {
    fn to_record(&self) -> RegisteredHarnessRecord {
        RegisteredHarnessRecord {
            harness_id: self.adapter.id().clone(),
            harness_version: self.adapter.version().clone(),
            registered_by: self.registered_by.clone(),
            status: self.status.clone(),
            privileged_eligibility: self.privileged_eligibility.clone(),
            capabilities: self.capabilities.clone(),
            conformance: self.conformance.clone(),
        }
    }
}

/// Evaluates whether an adapter is eligible to receive privileged context based
/// on its autonomous-capability disclosure and restriction verification.
pub fn evaluate_privileged_eligibility(
    adapter: &dyn HarnessAdapter,
    capabilities: &HarnessCapabilities,
) -> PrivilegedContextEligibility {
    let unmediable = capabilities.autonomous_disclosure.unmediable_capabilities();
    let privileged_restrictions = ExecutionRestrictions::privileged_default();
    let verification = adapter.verify_restrictions(&privileged_restrictions);
    derive_privileged_eligibility(unmediable, &privileged_restrictions, verification).0
}

fn derive_privileged_eligibility(
    unmediable: Vec<AutonomousCapabilityKind>,
    privileged_restrictions: &ExecutionRestrictions,
    verification: Result<crate::harness::RestrictionVerification, RestrictionViolation>,
) -> (PrivilegedContextEligibility, bool) {
    if !unmediable.is_empty() {
        let names = unmediable
            .iter()
            .map(|cap| cap.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        // A harness disclosing unmediable autonomous paths must reject privileged restrictions.
        let consistent = verification.is_err();
        return (
            PrivilegedContextEligibility::Ineligible {
                unmediable_capabilities: unmediable,
                reason: format!(
                    "harness declares unmediable autonomous execution path(s): {names}"
                ),
            },
            consistent,
        );
    }

    match verification {
        Ok(attestation) => match attestation.satisfies(privileged_restrictions) {
            Ok(()) => (PrivilegedContextEligibility::Eligible, true),
            Err(violation) => (
                PrivilegedContextEligibility::Ineligible {
                    unmediable_capabilities: Vec::new(),
                    reason: violation.to_string(),
                },
                false,
            ),
        },
        Err(violation) => (
            PrivilegedContextEligibility::Ineligible {
                unmediable_capabilities: match violation {
                    RestrictionViolation::UnmediableAutonomousCapability { capability } => {
                        vec![capability]
                    }
                    _ => Vec::new(),
                },
                reason: violation.to_string(),
            },
            false,
        ),
    }
}

/// Operator-managed registry of [`HarnessAdapter`] implementations with
/// fail-closed dispatch gating and preserved historical run provenance.
#[derive(Default)]
pub struct HarnessRegistry {
    entries: BTreeMap<HarnessId, RegisteredHarnessEntry>,
    historical_runs: Vec<HistoricalRunRecord>,
}

impl HarnessRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a harness adapter under a human operator and evaluates its
    /// privileged-context eligibility immediately.
    pub fn register(
        &mut self,
        operator: &Principal,
        adapter: Arc<dyn HarnessAdapter>,
    ) -> Result<RegisteredHarnessRecord, HarnessRegistryError> {
        if operator.kind() != PrincipalKind::Human {
            return Err(HarnessRegistryError::OperatorMustBeHuman {
                principal: operator.id().clone(),
            });
        }
        let harness_id = adapter.id().clone();
        if self.entries.contains_key(&harness_id) {
            return Err(HarnessRegistryError::DuplicateHarnessId { harness_id });
        }
        let capabilities = adapter.capabilities();
        if capabilities.harness_id != harness_id {
            return Err(HarnessRegistryError::CapabilityIdentityMismatch {
                adapter_id: harness_id,
                capability_id: capabilities.harness_id,
            });
        }
        if capabilities.harness_version != *adapter.version() {
            return Err(HarnessRegistryError::CapabilityVersionMismatch {
                adapter_version: adapter.version().clone(),
                capability_version: capabilities.harness_version,
            });
        }
        if capabilities.supported_destinations.is_empty() {
            return Err(HarnessRegistryError::EmptySupportedDestinations { harness_id });
        }
        if capabilities.supported_output_types.is_empty() {
            return Err(HarnessRegistryError::EmptySupportedOutputTypes { harness_id });
        }

        let privileged_eligibility =
            evaluate_privileged_eligibility(adapter.as_ref(), &capabilities);
        let entry = RegisteredHarnessEntry {
            adapter,
            registered_by: operator.id().clone(),
            status: AdapterStatus::Enabled,
            privileged_eligibility,
            capabilities,
            conformance: None,
        };
        let record = entry.to_record();
        self.entries.insert(harness_id, entry);
        Ok(record)
    }

    /// Disables a registered adapter so all new dispatches fail closed while
    /// preserving all historical run records.
    pub fn disable(
        &mut self,
        operator: &Principal,
        harness_id: &HarnessId,
        reason: impl Into<String>,
    ) -> Result<RegisteredHarnessRecord, HarnessRegistryError> {
        if operator.kind() != PrincipalKind::Human {
            return Err(HarnessRegistryError::OperatorMustBeHuman {
                principal: operator.id().clone(),
            });
        }
        let reason = reason.into();
        if reason.trim().is_empty() {
            return Err(HarnessRegistryError::BlankDisableReason);
        }
        let entry = self.entries.get_mut(harness_id).ok_or_else(|| {
            HarnessRegistryError::UnknownHarnessId {
                harness_id: harness_id.clone(),
            }
        })?;
        entry.status = AdapterStatus::Disabled {
            disabled_by: operator.id().clone(),
            reason,
        };
        Ok(entry.to_record())
    }

    /// Re-enables a previously disabled adapter under human operator authority.
    pub fn enable(
        &mut self,
        operator: &Principal,
        harness_id: &HarnessId,
    ) -> Result<RegisteredHarnessRecord, HarnessRegistryError> {
        if operator.kind() != PrincipalKind::Human {
            return Err(HarnessRegistryError::OperatorMustBeHuman {
                principal: operator.id().clone(),
            });
        }
        let entry = self.entries.get_mut(harness_id).ok_or_else(|| {
            HarnessRegistryError::UnknownHarnessId {
                harness_id: harness_id.clone(),
            }
        })?;
        entry.status = AdapterStatus::Enabled;
        Ok(entry.to_record())
    }

    /// Returns a snapshot of a single registered harness adapter.
    pub fn get(&self, harness_id: &HarnessId) -> Option<RegisteredHarnessRecord> {
        self.entries
            .get(harness_id)
            .map(RegisteredHarnessEntry::to_record)
    }

    /// Lists all registered harness adapters in deterministic identifier order.
    pub fn list(&self) -> Vec<RegisteredHarnessRecord> {
        self.entries
            .values()
            .map(RegisteredHarnessEntry::to_record)
            .collect()
    }

    /// Returns all retained historical run records (preserved across disablement).
    pub fn historical_runs(&self) -> &[HistoricalRunRecord] {
        &self.historical_runs
    }

    /// Looks up a single retained historical run record by `BotRunId`.
    pub fn historical_run(&self, run_id: &BotRunId) -> Option<&HistoricalRunRecord> {
        self.historical_runs
            .iter()
            .find(|record| &record.run_id == run_id)
    }

    /// Records the final validated terminal outcome for a previously dispatched run
    /// without altering its selected harness or model versions or allowing overwrites.
    pub fn record_terminal_outcome(
        &mut self,
        outcome: &HarnessTerminalOutcome,
    ) -> Result<&HistoricalRunRecord, HarnessRegistryError> {
        outcome
            .validate_no_silent_substitution()
            .map_err(HarnessRegistryError::OutcomeValidationFailed)?;
        let record = self
            .historical_runs
            .iter_mut()
            .find(|record| {
                record.run_id == outcome.run_id
                    && record.execution_generation == outcome.execution_generation
            })
            .ok_or_else(|| HarnessRegistryError::UnknownHistoricalRun {
                run_id: outcome.run_id.clone(),
            })?;
        if record.terminal_outcome.is_some() {
            return Err(HarnessRegistryError::TerminalOutcomeAlreadyRecorded {
                run_id: outcome.run_id.clone(),
                execution_generation: outcome.execution_generation,
            });
        }
        if outcome.versions.selected_harness_id != record.versions.selected_harness_id {
            return Err(HarnessRegistryError::HistoricalProvenanceMismatch {
                run_id: outcome.run_id.clone(),
                reason: format!(
                    "selected_harness_id {} != recorded {}",
                    outcome.versions.selected_harness_id, record.versions.selected_harness_id
                ),
            });
        }
        if outcome.versions.selected_harness_version != record.versions.selected_harness_version {
            return Err(HarnessRegistryError::HistoricalProvenanceMismatch {
                run_id: outcome.run_id.clone(),
                reason: format!(
                    "selected_harness_version {} != recorded {}",
                    outcome.versions.selected_harness_version,
                    record.versions.selected_harness_version
                ),
            });
        }
        if outcome.versions.selected_model != record.versions.selected_model {
            return Err(HarnessRegistryError::HistoricalProvenanceMismatch {
                run_id: outcome.run_id.clone(),
                reason: format!(
                    "selected_model {}:{} != recorded {}:{}",
                    outcome.versions.selected_model.provider_alias(),
                    outcome.versions.selected_model.model_id(),
                    record.versions.selected_model.provider_alias(),
                    record.versions.selected_model.model_id()
                ),
            });
        }
        if outcome.versions.destination != record.versions.destination {
            return Err(HarnessRegistryError::HistoricalProvenanceMismatch {
                run_id: outcome.run_id.clone(),
                reason: "destination does not match recorded authorized destination".to_owned(),
            });
        }
        record.versions.actual_harness_id = outcome.versions.actual_harness_id.clone();
        record.versions.actual_harness_version = outcome.versions.actual_harness_version.clone();
        record.versions.actual_model = outcome.versions.actual_model.clone();
        record.terminal_outcome = Some(outcome.kind());
        Ok(record)
    }

    /// Runs protocol conformance checks against a registered adapter and records
    /// the resulting [`ConformanceReport`] on the registry entry.
    pub async fn run_conformance(
        &mut self,
        harness_id: &HarnessId,
        probe_request: HarnessExecutionRequest,
    ) -> Result<ConformanceReport, HarnessRegistryError> {
        let adapter = self
            .entries
            .get(harness_id)
            .map(|entry| Arc::clone(&entry.adapter))
            .ok_or_else(|| HarnessRegistryError::UnknownHarnessId {
                harness_id: harness_id.clone(),
            })?;
        let report = run_adapter_conformance(adapter.as_ref(), probe_request).await;
        if let Some(entry) = self.entries.get_mut(harness_id) {
            entry.privileged_eligibility = report.privileged_eligibility.clone();
            entry.conformance = Some(report.clone());
        }
        Ok(report)
    }

    /// Dispatches a bot run through the registered adapter after enforcing all
    /// fail-closed policy, enablement, autonomous-capability, restriction, health
    /// and model-availability checks.
    pub async fn dispatch(
        &mut self,
        request: HarnessExecutionRequest,
    ) -> Result<HarnessExecutionHandle, DispatchError> {
        if self.historical_runs.iter().any(|record| {
            record.run_id == request.run_id
                && record.execution_generation == request.execution_generation
        }) {
            return Err(DispatchError::DuplicateRun {
                run_id: request.run_id,
                execution_generation: request.execution_generation,
            });
        }

        let requested_harness = request.bot_definition.harness().clone();
        let requested_model = request.bot_definition.model_selection().clone();

        let (adapter, harness_version, capabilities, privileged_eligibility) = {
            let entry = self.entries.get(&requested_harness).ok_or_else(|| {
                DispatchError::UnavailableSelection {
                    requested_harness: requested_harness.clone(),
                    requested_model: requested_model.clone(),
                    reason: format!("harness adapter {requested_harness} is not registered"),
                }
            })?;
            if let AdapterStatus::Disabled { reason, .. } = &entry.status {
                return Err(DispatchError::AdapterDisabled {
                    harness_id: requested_harness,
                    harness_version: entry.adapter.version().clone(),
                    reason: reason.clone(),
                });
            }
            (
                Arc::clone(&entry.adapter),
                entry.adapter.version().clone(),
                entry.capabilities.clone(),
                entry.privileged_eligibility.clone(),
            )
        };

        // 1. Enforce local-first processing policy, external disclosure consent and v1 paid-API refusal.
        let authorized_destination = request
            .bot_definition
            .processing_policy()
            .authorize_destination(
                request.requested_destination.as_ref(),
                request.disclosure_authorization.as_ref(),
                request.disclosure_data_scope.as_deref(),
                request.active_policy_revision,
            )
            .map_err(DispatchError::ProcessingPolicyDenied)?;

        let destination_kind = ProcessingDestinationKind::from_destination(&authorized_destination);
        if !capabilities
            .supported_destinations
            .contains(&destination_kind)
        {
            return Err(DispatchError::UnavailableSelection {
                requested_harness,
                requested_model,
                reason: format!(
                    "harness does not support authorized processing destination {destination_kind}"
                ),
            });
        }
        if let ProcessingDestination::Local { endpoint_id } = &authorized_destination {
            if !capabilities.local_endpoint_ids.contains(endpoint_id) {
                return Err(DispatchError::UnavailableSelection {
                    requested_harness,
                    requested_model,
                    reason: format!("harness does not serve local endpoint {endpoint_id}"),
                });
            }
        }

        // 2. Enforce privileged-context eligibility before any privileged context reaches the adapter.
        if request.is_privileged_context() {
            if let PrivilegedContextEligibility::Ineligible {
                unmediable_capabilities,
                reason,
            } = privileged_eligibility
            {
                return Err(DispatchError::IneligibleForPrivilegedContext {
                    harness_id: requested_harness,
                    unmediable_capabilities,
                    reason,
                });
            }
            if !request.restrictions.disable_native_tools
                || !request.restrictions.disable_shell
                || !request.restrictions.disable_direct_network
                || !request.restrictions.disable_direct_filesystem
                || !request.restrictions.require_broker_mediation
            {
                return Err(DispatchError::RestrictionVerificationFailed(
                    RestrictionViolation::UnsupportedRestriction {
                        restriction: "privileged context requires all autonomous paths disabled or broker-mediated".to_owned(),
                    },
                ));
            }
        }

        // 3. Verify application-enforced restrictions on the adapter and validate the returned attestation.
        let verification = adapter
            .verify_restrictions(&request.restrictions)
            .map_err(DispatchError::RestrictionVerificationFailed)?;
        verification
            .satisfies(&request.restrictions)
            .map_err(DispatchError::RestrictionVerificationFailed)?;

        // 4. Verify output type compatibility.
        if !capabilities
            .supported_output_types
            .contains(&request.expected_output_type)
            || !request
                .bot_definition
                .supported_output_types()
                .contains(&request.expected_output_type)
        {
            return Err(DispatchError::UnsupportedOutputType {
                harness_id: requested_harness,
                output_type: request.expected_output_type,
            });
        }

        // 5. Verify live health identity/timestamp and explicit model availability (never silent substitution).
        let health = adapter.health().await;
        if health.harness_id != requested_harness
            || health.harness_version != harness_version
            || health.checked_at_epoch_ms == 0
            || health.checked_at_epoch_ms > i64::MAX as u64
        {
            return Err(DispatchError::StartFailed(
                HarnessStartError::ProviderFailure {
                    code: "invalid_health_response".to_owned(),
                    message: "harness health response failed identity, version or timestamp checks"
                        .to_owned(),
                    retryable: false,
                },
            ));
        }
        if health.status == HarnessHealthStatus::Unavailable {
            return Err(DispatchError::UnavailableSelection {
                requested_harness,
                requested_model,
                reason: health
                    .detail
                    .unwrap_or_else(|| "harness adapter reported unavailable health".to_owned()),
            });
        }
        if !health.available_models.contains(&requested_model) {
            return Err(DispatchError::UnavailableSelection {
                requested_harness,
                requested_model: requested_model.clone(),
                reason: format!(
                    "selected model {}:{} is not available on harness",
                    requested_model.provider_alias(),
                    requested_model.model_id()
                ),
            });
        }

        let expected_run_id = request.run_id.clone();
        let expected_generation = request.execution_generation;
        let historical_record = HistoricalRunRecord {
            run_id: expected_run_id.clone(),
            turn_id: request.turn_id.clone(),
            execution_generation: expected_generation,
            bot_id: request.bot_definition.bot_id().clone(),
            bot_version: request.bot_definition.version(),
            versions: RunVersionRecord::unexecuted(
                requested_harness.clone(),
                harness_version.clone(),
                requested_model.clone(),
                authorized_destination,
            ),
            privileged_context: request.is_privileged_context(),
            terminal_outcome: None,
        };

        let handle = adapter
            .start(request)
            .await
            .map_err(DispatchError::StartFailed)?;
        if handle.run_id != expected_run_id
            || handle.execution_generation != expected_generation
            || handle.versions.selected_harness_id != requested_harness
            || handle.versions.selected_harness_version != harness_version
            || handle.versions.selected_model != requested_model
        {
            let _ = handle.cancel.cancel("mismatched_execution_handle");
            return Err(DispatchError::StartFailed(
                HarnessStartError::ProviderFailure {
                    code: "mismatched_execution_handle".to_owned(),
                    message: "adapter returned an execution handle whose identity or selected versions did not match the request".to_owned(),
                    retryable: false,
                },
            ));
        }
        self.historical_runs.push(historical_record);
        Ok(handle)
    }
}

/// Runs the full protocol conformance check suite against any [`HarnessAdapter`].
pub async fn run_adapter_conformance(
    adapter: &dyn HarnessAdapter,
    probe_request: HarnessExecutionRequest,
) -> ConformanceReport {
    let harness_id = adapter.id().clone();
    let harness_version = adapter.version().clone();
    let capabilities = adapter.capabilities();
    let mut checks = Vec::new();

    // Check 1: Capability discovery consistency & required protocol features.
    let capability_ok = capabilities.harness_id == harness_id
        && capabilities.harness_version == harness_version
        && !capabilities.supported_destinations.is_empty()
        && !capabilities.supported_output_types.is_empty()
        && capabilities.supports_cancellation;
    checks.push(ConformanceCheckResult {
        name: "capability_discovery",
        passed: capability_ok,
        detail: if capability_ok {
            "capabilities match adapter identity, declare destinations/outputs and support cancellation"
                .to_owned()
        } else {
            "capabilities failed identity consistency, destination/output coverage or cancellation support"
                .to_owned()
        },
    });

    // Check 2: Single evaluation of autonomous-capability disclosure & restriction verification.
    let unmediable = capabilities.autonomous_disclosure.unmediable_capabilities();
    let had_unmediable = !unmediable.is_empty();
    let privileged_restrictions = ExecutionRestrictions::privileged_default();
    let privileged_verification = adapter.verify_restrictions(&privileged_restrictions);
    let (privileged_eligibility, restriction_consistent) = derive_privileged_eligibility(
        unmediable,
        &privileged_restrictions,
        privileged_verification,
    );
    checks.push(ConformanceCheckResult {
        name: "autonomous_disclosure_and_restrictions",
        passed: restriction_consistent,
        detail: if restriction_consistent {
            if !had_unmediable {
                "adapter verified privileged restriction enforcement with valid attestation"
                    .to_owned()
            } else {
                "adapter disclosed unmediable autonomous capability and rejected privileged restrictions"
                    .to_owned()
            }
        } else {
            "autonomous disclosure contradicted verify_restrictions(privileged_default) or failed attestation validation"
                .to_owned()
        },
    });

    // Check 3: Health endpoint responsiveness & identity alignment.
    let health = adapter.health().await;
    let health_ok = health.harness_id == harness_id
        && health.harness_version == harness_version
        && health.checked_at_epoch_ms > 0
        && health.checked_at_epoch_ms <= i64::MAX as u64;
    checks.push(ConformanceCheckResult {
        name: "health_check",
        passed: health_ok,
        detail: if health_ok {
            format!("health reported status {}", health.status)
        } else {
            "health response had mismatched identity/version or invalid timestamp".to_owned()
        },
    });

    // Prepare distinct identity for the cancellation probe so Check 5 never collides with Check 4.
    let mut cancel_probe_request = probe_request.clone();
    if let Ok(next_gen) = cancel_probe_request.execution_generation.checked_next() {
        cancel_probe_request.execution_generation = next_gen;
    } else if let Ok(cancel_run_id) = BotRunId::parse(format!("{}_cancel", probe_request.run_id)) {
        cancel_probe_request.run_id = cancel_run_id;
    }

    // Check 4: Execution start, normalized public events and typed terminal outcome without silent substitution.
    let probe_run_id = probe_request.run_id.clone();
    let probe_gen = probe_request.execution_generation;
    let probe_model = probe_request.bot_definition.model_selection().clone();
    match adapter.start(probe_request).await {
        Ok(mut handle) => {
            let mut prev_seq = 0u64;
            let mut event_error: Option<String> = None;
            if handle.run_id != probe_run_id || handle.execution_generation != probe_gen {
                event_error = Some(
                    "handle run_id or execution_generation did not match probe request".to_owned(),
                );
            } else if handle.versions.selected_harness_id != harness_id
                || handle.versions.selected_harness_version != harness_version
                || handle.versions.selected_model != probe_model
            {
                event_error =
                    Some("handle selected versions did not match probe request".to_owned());
            } else {
                loop {
                    match timeout(CONFORMANCE_STEP_TIMEOUT, handle.events.recv()).await {
                        Ok(Some(event)) => {
                            if event.run_id != probe_run_id {
                                event_error = Some(format!(
                                    "event run_id {} did not match probe {}",
                                    event.run_id, probe_run_id
                                ));
                                break;
                            }
                            if event.execution_generation != probe_gen {
                                event_error = Some(format!(
                                    "event generation {} did not match probe {}",
                                    event.execution_generation, probe_gen
                                ));
                                break;
                            }
                            if event.sequence <= prev_seq {
                                event_error = Some(format!(
                                    "non-monotonic event sequence {} after {}",
                                    event.sequence, prev_seq
                                ));
                                break;
                            }
                            if let Err(err) = validate_public_event(&event) {
                                event_error = Some(err.to_string());
                                break;
                            }
                            prev_seq = event.sequence;
                        }
                        Ok(None) => break,
                        Err(_) => {
                            event_error = Some("timed out awaiting public event stream".to_owned());
                            break;
                        }
                    }
                }
            }

            match timeout(CONFORMANCE_STEP_TIMEOUT, handle.outcome.wait()).await {
                Ok(outcome) => {
                    let outcome_validation = outcome.validate_no_silent_substitution();
                    let identity_ok = outcome.run_id == probe_run_id
                        && outcome.execution_generation == probe_gen
                        && outcome.versions.selected_harness_id == harness_id
                        && outcome.versions.selected_harness_version == harness_version
                        && outcome.versions.selected_model == probe_model;
                    let run_ok = event_error.is_none()
                        && prev_seq > 0
                        && identity_ok
                        && outcome_validation.is_ok();
                    checks.push(ConformanceCheckResult {
                        name: "execution_and_public_events",
                        passed: run_ok,
                        detail: if run_ok {
                            format!(
                                "received {prev_seq} validated public event(s) and typed outcome {}",
                                outcome.kind()
                            )
                        } else if let Some(err) = event_error {
                            format!("public event contract violation: {err}")
                        } else if prev_seq == 0 {
                            "adapter emitted zero normalized public events during conformance probe"
                                .to_owned()
                        } else if let Err(err) = outcome_validation {
                            format!("outcome provenance violation: {err}")
                        } else {
                            "outcome identity or selected versions did not match probe request"
                                .to_owned()
                        },
                    });
                }
                Err(_) => {
                    checks.push(ConformanceCheckResult {
                        name: "execution_and_public_events",
                        passed: false,
                        detail: "timed out awaiting terminal outcome".to_owned(),
                    });
                }
            }
        }
        Err(err) => {
            checks.push(ConformanceCheckResult {
                name: "execution_and_public_events",
                passed: false,
                detail: format!("conformance probe start failed: {err}"),
            });
        }
    }

    // Check 5: Cancellation handle contract (must settle as Cancelled within timeout).
    let cancel_run_id = cancel_probe_request.run_id.clone();
    let cancel_gen = cancel_probe_request.execution_generation;
    match adapter.start(cancel_probe_request).await {
        Ok(mut handle) => {
            let signaled = handle.cancel.cancel("conformance_cancellation_probe");
            let cancelled_flag = handle.cancel.is_cancelled();
            let mut prev_seq = 0u64;
            let mut event_error: Option<String> = None;
            if handle.run_id != cancel_run_id || handle.execution_generation != cancel_gen {
                event_error =
                    Some("cancellation probe handle identity did not match request".to_owned());
            } else {
                loop {
                    match timeout(CONFORMANCE_STEP_TIMEOUT, handle.events.recv()).await {
                        Ok(Some(event)) => {
                            if event.run_id != cancel_run_id
                                || event.execution_generation != cancel_gen
                                || event.sequence <= prev_seq
                                || validate_public_event(&event).is_err()
                            {
                                event_error = Some(
                                    "cancellation probe emitted invalid or mismatched public event"
                                        .to_owned(),
                                );
                                break;
                            }
                            prev_seq = event.sequence;
                        }
                        Ok(None) => break,
                        Err(_) => {
                            event_error =
                                Some("timed out awaiting cancellation event stream".to_owned());
                            break;
                        }
                    }
                }
            }
            match timeout(CONFORMANCE_STEP_TIMEOUT, handle.outcome.wait()).await {
                Ok(outcome) => {
                    let cancel_ok = signaled
                        && cancelled_flag
                        && event_error.is_none()
                        && outcome.run_id == cancel_run_id
                        && outcome.execution_generation == cancel_gen
                        && outcome.kind() == TerminalOutcomeKind::Cancelled
                        && outcome.validate_no_silent_substitution().is_ok();
                    checks.push(ConformanceCheckResult {
                        name: "cancellation_handle",
                        passed: cancel_ok,
                        detail: if cancel_ok {
                            "cancellation probe settled with typed Cancelled outcome".to_owned()
                        } else if let Some(err) = event_error {
                            err
                        } else {
                            format!(
                                "cancellation probe did not settle as Cancelled (got {})",
                                outcome.kind()
                            )
                        },
                    });
                }
                Err(_) => {
                    checks.push(ConformanceCheckResult {
                        name: "cancellation_handle",
                        passed: false,
                        detail: "timed out awaiting cancelled terminal outcome".to_owned(),
                    });
                }
            }
        }
        Err(err) => {
            checks.push(ConformanceCheckResult {
                name: "cancellation_handle",
                passed: false,
                detail: format!("cancellation probe start failed: {err}"),
            });
        }
    }

    ConformanceReport {
        harness_id,
        harness_version,
        privileged_eligibility,
        checks,
    }
}
