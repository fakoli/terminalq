//! Upgraded deterministic `SyntheticHarnessAdapter` implementing the common
//! [`HarnessAdapter`] protocol with injected clocks, identifiers and scripted
//! responses (zero network access, zero ambient credentials).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex};

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use terminalq_domain::bot::{
    BotId, BotOutputType, HarnessId, ModelSelection, ProcessingDestination,
};
use terminalq_domain::bot_run::{BotRunId, BudgetUsage, ExecutionGeneration};
use tokio::sync::Notify;

use crate::harness::destination_guard::DestinationGuard;
use crate::harness::events::{
    AuthorizationDenialReason, HarnessEventKind, HarnessPhase, HarnessTerminalOutcome,
    RunVersionRecord, TerminalOutcomeDetail, TerminalOutcomeKind, event_channel, outcome_channel,
    validate_public_text,
};
use crate::harness::{
    AutonomousCapabilityDisclosure, BoxFuture, ExecutionRestrictions, HarnessAdapter,
    HarnessCapabilities, HarnessExecutionHandle, HarnessExecutionRequest, HarnessHealth,
    HarnessHealthStatus, HarnessStartError, HarnessVersion, ProcessingDestinationKind,
    RestrictionVerification, RestrictionViolation, cancel_pair,
    verify_capabilities_against_restrictions,
};

/// Default local endpoint identifier served by [`SyntheticHarnessAdapter`].
pub const DEFAULT_SYNTHETIC_ENDPOINT_ID: &str = "synthetic";

/// Default harness identifier for [`SyntheticHarnessAdapter`].
pub const DEFAULT_SYNTHETIC_HARNESS_ID: &str = "synthetic";

/// Default version string for [`SyntheticHarnessAdapter`].
pub const DEFAULT_SYNTHETIC_HARNESS_VERSION: &str = "1.0.0";

/// Default model selection exposed by [`SyntheticHarnessAdapter`].
pub fn default_synthetic_model() -> ModelSelection {
    ModelSelection::new(DEFAULT_SYNTHETIC_ENDPOINT_ID, "synthetic-v1")
        .expect("default synthetic model selection is valid")
}

/// Errors returned while constructing a deterministic synthetic harness adapter
/// or its injected clock/ID scripts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyntheticHarnessError {
    InvalidTimestamp { reason: String },
    EmptyClockSequence,
    InvalidIdentifier { reason: String },
    EmptyAvailableModels,
    EmptyAllowedEndpoints,
    EmptySupportedOutputTypes,
    InvalidPublicEventText { reason: String },
    InvalidScriptedPayload { reason: String },
}

impl fmt::Display for SyntheticHarnessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTimestamp { reason } => write!(f, "invalid synthetic clock: {reason}"),
            Self::EmptyClockSequence => {
                f.write_str("synthetic clock sequence must contain at least one timestamp")
            }
            Self::InvalidIdentifier { reason } => {
                write!(f, "invalid synthetic identifier script: {reason}")
            }
            Self::EmptyAvailableModels => {
                f.write_str("synthetic harness adapter requires at least one available model")
            }
            Self::EmptyAllowedEndpoints => f.write_str(
                "synthetic harness adapter requires at least one allowed local endpoint",
            ),
            Self::EmptySupportedOutputTypes => {
                f.write_str("synthetic harness adapter requires at least one supported output type")
            }
            Self::InvalidPublicEventText { reason } => {
                write!(f, "invalid scripted public event text: {reason}")
            }
            Self::InvalidScriptedPayload { reason } => {
                write!(f, "invalid scripted payload: {reason}")
            }
        }
    }
}

impl std::error::Error for SyntheticHarnessError {}

#[derive(Debug, Clone)]
enum SyntheticClockMode {
    Stepped {
        next_epoch_ms: u64,
        step_ms: u64,
    },
    Sequence {
        remaining: VecDeque<u64>,
        last_epoch_ms: u64,
    },
}

/// Deterministic injected clock producing positive SQLite-compatible epoch-ms
/// timestamps without reading the OS wall clock.
#[derive(Debug, Clone)]
pub struct SyntheticClock {
    mode: SyntheticClockMode,
}

impl SyntheticClock {
    /// Produces a deterministic monotonic sequence starting at `start_epoch_ms`
    /// and advancing by `step_ms` on every tick.
    pub fn stepped(start_epoch_ms: u64, step_ms: u64) -> Result<Self, SyntheticHarnessError> {
        validate_epoch_ms(start_epoch_ms)?;
        if step_ms > i64::MAX as u64 {
            return Err(SyntheticHarnessError::InvalidTimestamp {
                reason: "step_ms exceeds SQLite integer range".to_owned(),
            });
        }
        Ok(Self {
            mode: SyntheticClockMode::Stepped {
                next_epoch_ms: start_epoch_ms,
                step_ms,
            },
        })
    }

    /// Produces a fixed epoch-ms timestamp on every tick.
    pub fn fixed(epoch_ms: u64) -> Result<Self, SyntheticHarnessError> {
        Self::stepped(epoch_ms, 0)
    }

    /// Replays an explicit sequence of epoch-ms timestamps, holding the final
    /// value once the scripted queue has been consumed.
    pub fn from_sequence(
        timestamps: impl IntoIterator<Item = u64>,
    ) -> Result<Self, SyntheticHarnessError> {
        let mut queue = VecDeque::new();
        for ts in timestamps {
            validate_epoch_ms(ts)?;
            queue.push_back(ts);
        }
        let last_epoch_ms = *queue
            .back()
            .ok_or(SyntheticHarnessError::EmptyClockSequence)?;
        Ok(Self {
            mode: SyntheticClockMode::Sequence {
                remaining: queue,
                last_epoch_ms,
            },
        })
    }

    /// Parses canonical RFC 3339 UTC timestamps into an injected epoch-ms clock.
    pub fn from_rfc3339<I, S>(timestamps: I) -> Result<Self, SyntheticHarnessError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut parsed_ms = Vec::new();
        for raw in timestamps {
            let dt = DateTime::parse_from_rfc3339(raw.as_ref()).map_err(|err| {
                SyntheticHarnessError::InvalidTimestamp {
                    reason: format!("invalid RFC 3339 timestamp {:?}: {err}", raw.as_ref()),
                }
            })?;
            if dt.offset().local_minus_utc() != 0 {
                return Err(SyntheticHarnessError::InvalidTimestamp {
                    reason: format!("timestamp {:?} must be UTC", raw.as_ref()),
                });
            }
            let ms = u64::try_from(dt.timestamp_millis()).map_err(|_| {
                SyntheticHarnessError::InvalidTimestamp {
                    reason: format!("timestamp {:?} must be positive epoch ms", raw.as_ref()),
                }
            })?;
            validate_epoch_ms(ms)?;
            parsed_ms.push(ms);
        }
        Self::from_sequence(parsed_ms)
    }

    /// Advances and returns the next deterministic timestamp.
    pub fn tick(&mut self) -> u64 {
        match &mut self.mode {
            SyntheticClockMode::Stepped {
                next_epoch_ms,
                step_ms,
            } => {
                let current = *next_epoch_ms;
                *next_epoch_ms = current.saturating_add(*step_ms).min(i64::MAX as u64);
                current
            }
            SyntheticClockMode::Sequence {
                remaining,
                last_epoch_ms,
            } => remaining.pop_front().unwrap_or(*last_epoch_ms),
        }
    }
}

#[derive(Debug, Clone)]
enum IdStream {
    Prefixed {
        prefix: String,
        next_counter: u64,
    },
    Scripted {
        remaining: VecDeque<String>,
        fallback_prefix: String,
        fallback_counter: u64,
    },
}

impl IdStream {
    fn next_id(&mut self) -> String {
        match self {
            Self::Prefixed {
                prefix,
                next_counter,
            } => {
                let id = format!("{prefix}_{next_counter:04}");
                *next_counter = next_counter.saturating_add(1);
                id
            }
            Self::Scripted {
                remaining,
                fallback_prefix,
                fallback_counter,
            } => {
                if let Some(id) = remaining.pop_front() {
                    id
                } else {
                    let id = format!("{fallback_prefix}_{fallback_counter:04}");
                    *fallback_counter = fallback_counter.saturating_add(1);
                    id
                }
            }
        }
    }
}

/// Deterministic injected identifier generator for synthetic receipts and citations.
#[derive(Debug, Clone)]
pub struct SyntheticIdGenerator {
    receipts: IdStream,
    citations: IdStream,
}

impl SyntheticIdGenerator {
    /// Generates deterministic zero-padded receipt and citation IDs (`rcpt_0001`, `cit_0001`, ...).
    pub fn prefixed(
        receipt_prefix: impl Into<String>,
        citation_prefix: impl Into<String>,
    ) -> Result<Self, SyntheticHarnessError> {
        let receipt_prefix = receipt_prefix.into();
        let citation_prefix = citation_prefix.into();
        if receipt_prefix.trim().is_empty() || citation_prefix.trim().is_empty() {
            return Err(SyntheticHarnessError::InvalidIdentifier {
                reason: "identifier prefixes must not be blank".to_owned(),
            });
        }
        Ok(Self {
            receipts: IdStream::Prefixed {
                prefix: receipt_prefix,
                next_counter: 1,
            },
            citations: IdStream::Prefixed {
                prefix: citation_prefix,
                next_counter: 1,
            },
        })
    }

    /// Replays explicit caller-supplied receipt and citation identifier queues.
    pub fn from_lists<IR, IC, SR, SC>(
        receipt_ids: IR,
        citation_ids: IC,
    ) -> Result<Self, SyntheticHarnessError>
    where
        IR: IntoIterator<Item = SR>,
        IC: IntoIterator<Item = SC>,
        SR: Into<String>,
        SC: Into<String>,
    {
        let mut receipts = VecDeque::new();
        for id in receipt_ids {
            let id = id.into();
            if id.trim().is_empty() {
                return Err(SyntheticHarnessError::InvalidIdentifier {
                    reason: "scripted receipt identifier must not be blank".to_owned(),
                });
            }
            receipts.push_back(id);
        }
        let mut citations = VecDeque::new();
        for id in citation_ids {
            let id = id.into();
            if id.trim().is_empty() {
                return Err(SyntheticHarnessError::InvalidIdentifier {
                    reason: "scripted citation identifier must not be blank".to_owned(),
                });
            }
            citations.push_back(id);
        }
        Ok(Self {
            receipts: IdStream::Scripted {
                remaining: receipts,
                fallback_prefix: "rcpt_synth".to_owned(),
                fallback_counter: 1,
            },
            citations: IdStream::Scripted {
                remaining: citations,
                fallback_prefix: "cit_synth".to_owned(),
                fallback_counter: 1,
            },
        })
    }

    pub fn next_receipt_id(&mut self) -> String {
        self.receipts.next_id()
    }

    pub fn next_citation_id(&mut self) -> String {
        self.citations.next_id()
    }
}

impl Default for SyntheticIdGenerator {
    fn default() -> Self {
        Self::prefixed("rcpt_synth", "cit_synth").expect("default prefixes are valid")
    }
}

/// Deterministic public progress step emitted by a scripted synthetic response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntheticProgressStep {
    pub phase: HarnessPhase,
    pub message: String,
    pub elapsed_ms: u64,
}

/// Scripted evidence citation attached to a synthetic run's output and receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyntheticCitation {
    pub citation_id: Option<String>,
    pub evidence_id: String,
    pub source_ref: String,
    pub excerpt: String,
}

/// Materialized citation with deterministic identifier assigned by [`SyntheticIdGenerator`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializedCitation {
    pub citation_id: String,
    pub evidence_id: String,
    pub source_ref: String,
    pub excerpt: String,
}

/// Optional deterministic non-completed terminal outcome for scripted scenarios.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyntheticForcedOutcome {
    ProviderFailure {
        code: String,
        message: String,
        retryable: bool,
    },
    InvalidOutput {
        reason: String,
    },
    TimedOut {
        budget_ms: u64,
    },
    /// Suspends until the run's cancellation handle is triggered so tests can
    /// verify mid-flight cancellation deterministically without wall-clock sleeps.
    AwaitCancellation,
}

/// Complete deterministic scripted response for a synthetic harness run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntheticScriptedResponse {
    pub progress_steps: Vec<SyntheticProgressStep>,
    pub output_chunks: Vec<String>,
    pub citations: Vec<SyntheticCitation>,
    pub payload: Value,
    pub usage: BudgetUsage,
    pub forced_outcome: Option<SyntheticForcedOutcome>,
}

impl SyntheticScriptedResponse {
    /// Creates a completed scripted response with a JSON object payload.
    pub fn completed(payload: Value) -> Result<Self, SyntheticHarnessError> {
        if !payload.is_object() {
            return Err(SyntheticHarnessError::InvalidScriptedPayload {
                reason: "scripted synthetic payload must be a JSON object".to_owned(),
            });
        }
        Ok(Self {
            progress_steps: vec![SyntheticProgressStep {
                phase: HarnessPhase::FormattingOutput,
                message: "Formatting deterministic synthetic output.".to_owned(),
                elapsed_ms: 10,
            }],
            output_chunks: Vec::new(),
            citations: Vec::new(),
            payload,
            usage: BudgetUsage {
                elapsed_ms: 20,
                tokens_used: 64,
                tool_calls_used: 0,
            },
            forced_outcome: None,
        })
    }

    pub fn with_progress_steps(
        mut self,
        steps: Vec<SyntheticProgressStep>,
    ) -> Result<Self, SyntheticHarnessError> {
        for step in &steps {
            validate_public_text("message", &step.message).map_err(|err| {
                SyntheticHarnessError::InvalidPublicEventText {
                    reason: err.to_string(),
                }
            })?;
        }
        self.progress_steps = steps;
        Ok(self)
    }

    pub fn with_output_chunks(
        mut self,
        chunks: Vec<String>,
    ) -> Result<Self, SyntheticHarnessError> {
        for chunk in &chunks {
            validate_public_text("summary", chunk).map_err(|err| {
                SyntheticHarnessError::InvalidPublicEventText {
                    reason: err.to_string(),
                }
            })?;
        }
        self.output_chunks = chunks;
        Ok(self)
    }

    pub fn with_citations(mut self, citations: Vec<SyntheticCitation>) -> Self {
        self.citations = citations;
        self
    }

    pub fn with_usage(mut self, usage: BudgetUsage) -> Self {
        self.usage = usage;
        self
    }

    pub fn with_forced_outcome(mut self, outcome: SyntheticForcedOutcome) -> Self {
        self.forced_outcome = Some(outcome);
        self
    }
}

/// Deterministic execution receipt recorded by [`SyntheticHarnessAdapter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyntheticReceipt {
    pub receipt_id: String,
    pub run_id: String,
    pub execution_generation: u64,
    pub selected_harness_id: String,
    pub selected_harness_version: String,
    pub actual_harness_id: Option<String>,
    pub actual_harness_version: Option<String>,
    pub selected_model_provider: String,
    pub selected_model_id: String,
    pub actual_model_provider: Option<String>,
    pub actual_model_id: Option<String>,
    pub destination_endpoint: String,
    pub recorded_at_epoch_ms: u64,
    pub citations: Vec<MaterializedCitation>,
    pub output_digest_sha256: Option<String>,
    pub outcome_kind: TerminalOutcomeKind,
}

/// Key used to match an incoming [`HarnessExecutionRequest`] to a scripted response.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SyntheticScenarioKey {
    RunAndGeneration {
        run_id: BotRunId,
        generation: ExecutionGeneration,
    },
    RunId(BotRunId),
    BotId(BotId),
    ModelId(String),
}

/// Configuration for [`SyntheticHarnessAdapter`].
#[derive(Debug, Clone)]
pub struct SyntheticHarnessConfig {
    pub harness_id: HarnessId,
    pub harness_version: HarnessVersion,
    pub allowed_local_endpoints: BTreeSet<String>,
    pub available_models: Vec<ModelSelection>,
    pub supported_output_types: BTreeSet<BotOutputType>,
    pub health_status: HarnessHealthStatus,
    pub health_detail: Option<String>,
    pub max_context_tokens: Option<u64>,
    pub clock: SyntheticClock,
    pub ids: SyntheticIdGenerator,
    pub scenarios: BTreeMap<SyntheticScenarioKey, SyntheticScriptedResponse>,
    pub default_response: Option<SyntheticScriptedResponse>,
}

impl SyntheticHarnessConfig {
    /// Creates a minimal valid configuration with an injected clock and ID generator.
    pub fn new(clock: SyntheticClock, ids: SyntheticIdGenerator) -> Self {
        Self {
            harness_id: HarnessId::parse(DEFAULT_SYNTHETIC_HARNESS_ID)
                .expect("default synthetic harness id is valid"),
            harness_version: HarnessVersion::parse(DEFAULT_SYNTHETIC_HARNESS_VERSION)
                .expect("default synthetic harness version is valid"),
            allowed_local_endpoints: BTreeSet::from([DEFAULT_SYNTHETIC_ENDPOINT_ID.to_owned()]),
            available_models: vec![default_synthetic_model()],
            supported_output_types: all_output_types(),
            health_status: HarnessHealthStatus::Healthy,
            health_detail: Some("synthetic deterministic adapter ready".to_owned()),
            max_context_tokens: Some(32_768),
            clock,
            ids,
            scenarios: BTreeMap::new(),
            default_response: None,
        }
    }

    pub fn with_harness_id(mut self, harness_id: HarnessId) -> Self {
        self.harness_id = harness_id;
        self
    }

    pub fn with_harness_version(mut self, harness_version: HarnessVersion) -> Self {
        self.harness_version = harness_version;
        self
    }

    pub fn with_allowed_local_endpoints<I, S>(mut self, endpoints: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowed_local_endpoints = endpoints.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_available_models(mut self, models: Vec<ModelSelection>) -> Self {
        self.available_models = models;
        self
    }

    pub fn with_health_status(
        mut self,
        status: HarnessHealthStatus,
        detail: Option<String>,
    ) -> Self {
        self.health_status = status;
        self.health_detail = detail;
        self
    }

    pub fn with_scenario(
        mut self,
        key: SyntheticScenarioKey,
        response: SyntheticScriptedResponse,
    ) -> Self {
        self.scenarios.insert(key, response);
        self
    }

    pub fn with_default_response(mut self, response: SyntheticScriptedResponse) -> Self {
        self.default_response = Some(response);
        self
    }
}

struct SyntheticAdapterState {
    clock: SyntheticClock,
    ids: SyntheticIdGenerator,
    receipts: Vec<SyntheticReceipt>,
}

/// Deterministic offline [`HarnessAdapter`] backed solely by injected clocks,
/// identifiers and scripted responses (zero network sockets or credentials).
pub struct SyntheticHarnessAdapter {
    harness_id: HarnessId,
    harness_version: HarnessVersion,
    guard: DestinationGuard,
    available_models: Vec<ModelSelection>,
    supported_output_types: BTreeSet<BotOutputType>,
    health_status: HarnessHealthStatus,
    health_detail: Option<String>,
    max_context_tokens: Option<u64>,
    scenarios: BTreeMap<SyntheticScenarioKey, SyntheticScriptedResponse>,
    default_response: Option<SyntheticScriptedResponse>,
    state: Arc<Mutex<SyntheticAdapterState>>,
    cancel_gate: Option<Arc<Notify>>,
}

impl fmt::Debug for SyntheticHarnessAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyntheticHarnessAdapter")
            .field("harness_id", &self.harness_id)
            .field("harness_version", &self.harness_version)
            .field(
                "allowed_local_endpoints",
                self.guard.allowed_local_endpoints(),
            )
            .field("available_models", &self.available_models)
            .field("health_status", &self.health_status)
            .finish()
    }
}

impl SyntheticHarnessAdapter {
    /// Builds a validated deterministic synthetic adapter.
    pub fn new(config: SyntheticHarnessConfig) -> Result<Self, SyntheticHarnessError> {
        if config.allowed_local_endpoints.is_empty() {
            return Err(SyntheticHarnessError::EmptyAllowedEndpoints);
        }
        if config.available_models.is_empty() {
            return Err(SyntheticHarnessError::EmptyAvailableModels);
        }
        if config.supported_output_types.is_empty() {
            return Err(SyntheticHarnessError::EmptySupportedOutputTypes);
        }
        for scenario in config.scenarios.values() {
            validate_scripted_response(scenario)?;
        }
        if let Some(default_response) = &config.default_response {
            validate_scripted_response(default_response)?;
        }
        let guard = DestinationGuard::v1_local_only(config.allowed_local_endpoints);
        Ok(Self {
            harness_id: config.harness_id,
            harness_version: config.harness_version,
            guard,
            available_models: config.available_models,
            supported_output_types: config.supported_output_types,
            health_status: config.health_status,
            health_detail: config.health_detail,
            max_context_tokens: config.max_context_tokens,
            scenarios: config.scenarios,
            default_response: config.default_response,
            state: Arc::new(Mutex::new(SyntheticAdapterState {
                clock: config.clock,
                ids: config.ids,
                receipts: Vec::new(),
            })),
            cancel_gate: None,
        })
    }

    /// Attaches an optional deterministic synchronization gate notified when a
    /// `AwaitCancellation` scenario has started and is awaiting cancellation.
    pub fn with_cancel_gate(mut self, gate: Arc<Notify>) -> Self {
        self.cancel_gate = Some(gate);
        self
    }

    /// Returns an immutable snapshot of all deterministic receipts recorded so far.
    pub fn recorded_receipts(&self) -> Vec<SyntheticReceipt> {
        self.state
            .lock()
            .expect("synthetic adapter state lock")
            .receipts
            .clone()
    }

    fn next_timestamp(&self) -> u64 {
        self.state
            .lock()
            .expect("synthetic adapter state lock")
            .clock
            .tick()
    }

    fn resolve_scenario(
        &self,
        request: &HarnessExecutionRequest,
    ) -> Option<SyntheticScriptedResponse> {
        let keys = [
            SyntheticScenarioKey::RunAndGeneration {
                run_id: request.run_id.clone(),
                generation: request.execution_generation,
            },
            SyntheticScenarioKey::RunId(request.run_id.clone()),
            SyntheticScenarioKey::BotId(request.bot_definition.bot_id().clone()),
            SyntheticScenarioKey::ModelId(
                request
                    .bot_definition
                    .model_selection()
                    .model_id()
                    .to_owned(),
            ),
        ];
        for key in keys {
            if let Some(response) = self.scenarios.get(&key) {
                return Some(response.clone());
            }
        }
        self.default_response.clone()
    }
}

impl HarnessAdapter for SyntheticHarnessAdapter {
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
            local_endpoint_ids: self.guard.allowed_local_endpoints().clone(),
            supported_output_types: self.supported_output_types.clone(),
            supports_structured_output: true,
            supports_streaming_events: true,
            supports_cancellation: true,
            max_context_tokens: self.max_context_tokens,
            autonomous_disclosure: AutonomousCapabilityDisclosure::none(),
        }
    }

    fn verify_restrictions(
        &self,
        restrictions: &ExecutionRestrictions,
    ) -> Result<RestrictionVerification, RestrictionViolation> {
        let verified_at = self.next_timestamp();
        verify_capabilities_against_restrictions(
            &self.capabilities(),
            restrictions,
            verified_at,
            "synthetic_offline=true;network=absent;credentials=absent;native_tools=absent;shell=absent;fs=absent",
        )
    }

    fn health(&self) -> BoxFuture<'_, HarnessHealth> {
        let checked_at_epoch_ms = self.next_timestamp();
        let health = HarnessHealth {
            status: self.health_status,
            harness_id: self.harness_id.clone(),
            harness_version: self.harness_version.clone(),
            checked_at_epoch_ms,
            available_models: if self.health_status == HarnessHealthStatus::Unavailable {
                Vec::new()
            } else {
                self.available_models.clone()
            },
            detail: self.health_detail.clone(),
        };
        Box::pin(async move { health })
    }

    fn start(
        &self,
        request: HarnessExecutionRequest,
    ) -> BoxFuture<'_, Result<HarnessExecutionHandle, HarnessStartError>> {
        let requested_harness = request.bot_definition.harness().clone();
        let selected_model = request.bot_definition.model_selection().clone();

        // 1. Refuse silent harness mismatch.
        if let Err(err) =
            DestinationGuard::verify_no_harness_substitution(&requested_harness, &self.harness_id)
        {
            return Box::pin(
                async move { Err(err.to_start_error(requested_harness, selected_model)) },
            );
        }

        // 2. Enforce destination guard (local-only v1, explicit consent, no paid APIs).
        let authorized_destination = match self.guard.authorize_request(&request) {
            Ok(dest) => dest,
            Err(err) => {
                return Box::pin(async move {
                    Err(err.to_start_error(requested_harness, selected_model))
                });
            }
        };

        // 3. Enforce application restrictions before accepting context.
        if let Err(err) = self.verify_restrictions(&request.restrictions) {
            return Box::pin(async move {
                Err(HarnessStartError::AuthorizationDenied {
                    reason: AuthorizationDenialReason::RestrictionVerificationFailed,
                    message: err.to_string(),
                })
            });
        }

        // 4. Verify output type compatibility.
        if !self
            .supported_output_types
            .contains(&request.expected_output_type)
        {
            return Box::pin(async move {
                Err(HarnessStartError::UnavailableSelection {
                    requested_harness,
                    requested_model: selected_model,
                    reason: format!(
                        "synthetic harness does not support output type {}",
                        request.expected_output_type
                    ),
                })
            });
        }

        // 5. Verify availability without silent model substitution.
        if self.health_status == HarnessHealthStatus::Unavailable {
            let reason = self
                .health_detail
                .clone()
                .unwrap_or_else(|| "synthetic harness adapter is unavailable".to_owned());
            return Box::pin(async move {
                Err(HarnessStartError::UnavailableSelection {
                    requested_harness,
                    requested_model: selected_model,
                    reason,
                })
            });
        }
        if !self.available_models.contains(&selected_model) {
            return Box::pin(async move {
                Err(HarnessStartError::UnavailableSelection {
                    requested_harness,
                    requested_model: selected_model.clone(),
                    reason: format!(
                        "selected model {}:{} is unavailable on synthetic adapter (no substitution allowed)",
                        selected_model.provider_alias(),
                        selected_model.model_id()
                    ),
                })
            });
        }

        // 6. Resolve explicit scripted scenario (never fabricate unscripted output).
        let Some(script) = self.resolve_scenario(&request) else {
            return Box::pin(async move {
                Err(HarnessStartError::UnavailableSelection {
                    requested_harness,
                    requested_model: selected_model,
                    reason: format!(
                        "no scripted synthetic scenario registered for run {}",
                        request.run_id
                    ),
                })
            });
        };

        let versions = RunVersionRecord::exact(
            self.harness_id.clone(),
            self.harness_version.clone(),
            selected_model.clone(),
            authorized_destination.clone(),
        );
        let unexecuted_versions = RunVersionRecord::unexecuted(
            self.harness_id.clone(),
            self.harness_version.clone(),
            selected_model.clone(),
            authorized_destination.clone(),
        );

        let (mut event_tx, event_rx) =
            event_channel(request.run_id.clone(), request.execution_generation, 32);
        let (cancel_handle, mut cancel_token) = cancel_pair();
        let (outcome_tx, outcome_rx) = outcome_channel(
            request.run_id.clone(),
            request.execution_generation,
            unexecuted_versions.clone(),
        );

        let state = Arc::clone(&self.state);
        let cancel_gate = self.cancel_gate.clone();
        let harness_id = self.harness_id.clone();
        let harness_version = self.harness_version.clone();
        let run_id = request.run_id.clone();
        let execution_generation = request.execution_generation;
        let expected_output_type = request.expected_output_type;
        let handle_versions = versions.clone();
        let destination_endpoint = match &authorized_destination {
            ProcessingDestination::Local { endpoint_id } => endpoint_id.clone(),
            ProcessingDestination::External { destination_id } => destination_id.clone(),
            ProcessingDestination::PaidApi { destination_id, .. } => destination_id.clone(),
        };

        tokio::spawn(async move {
            let tick = || -> u64 {
                state
                    .lock()
                    .expect("synthetic adapter state lock")
                    .clock
                    .tick()
            };

            // Honor immediate cancellation (including conformance cancellation probes).
            if cancel_token.is_cancelled() {
                let reason = cancel_token
                    .reason()
                    .unwrap_or_else(|| "cancelled".to_owned());
                emit_cancelled(
                    &mut event_tx,
                    outcome_tx,
                    &state,
                    &run_id,
                    execution_generation,
                    &harness_id,
                    &harness_version,
                    &selected_model,
                    &destination_endpoint,
                    unexecuted_versions,
                    reason,
                )
                .await;
                return;
            }

            let started_at = tick();
            let _ = event_tx
                .emit(
                    started_at,
                    HarnessEventKind::Started {
                        selected_harness_version: harness_version.clone(),
                        actual_harness_version: harness_version.clone(),
                        selected_model: selected_model.clone(),
                        actual_model: selected_model.clone(),
                    },
                )
                .await;

            for step in &script.progress_steps {
                if cancel_token.is_cancelled() {
                    let reason = cancel_token
                        .reason()
                        .unwrap_or_else(|| "cancelled".to_owned());
                    emit_cancelled(
                        &mut event_tx,
                        outcome_tx,
                        &state,
                        &run_id,
                        execution_generation,
                        &harness_id,
                        &harness_version,
                        &selected_model,
                        &destination_endpoint,
                        unexecuted_versions,
                        reason,
                    )
                    .await;
                    return;
                }
                let step_ts = tick();
                let _ = event_tx
                    .emit(
                        step_ts,
                        HarnessEventKind::Progress {
                            phase: step.phase,
                            message: step.message.clone(),
                            elapsed_ms: step.elapsed_ms,
                        },
                    )
                    .await;
            }

            if matches!(
                script.forced_outcome,
                Some(SyntheticForcedOutcome::AwaitCancellation)
            ) {
                if let Some(gate) = cancel_gate {
                    gate.notify_waiters();
                }
                let reason = cancel_token.cancelled().await;
                emit_cancelled(
                    &mut event_tx,
                    outcome_tx,
                    &state,
                    &run_id,
                    execution_generation,
                    &harness_id,
                    &harness_version,
                    &selected_model,
                    &destination_endpoint,
                    unexecuted_versions,
                    reason,
                )
                .await;
                return;
            }

            for (idx, summary) in script.output_chunks.iter().enumerate() {
                if cancel_token.is_cancelled() {
                    let reason = cancel_token
                        .reason()
                        .unwrap_or_else(|| "cancelled".to_owned());
                    emit_cancelled(
                        &mut event_tx,
                        outcome_tx,
                        &state,
                        &run_id,
                        execution_generation,
                        &harness_id,
                        &harness_version,
                        &selected_model,
                        &destination_endpoint,
                        unexecuted_versions,
                        reason,
                    )
                    .await;
                    return;
                }
                let chunk_ts = tick();
                let _ = event_tx
                    .emit(
                        chunk_ts,
                        HarnessEventKind::OutputChunk {
                            output_type: expected_output_type,
                            chunk_index: idx as u64,
                            summary: summary.clone(),
                        },
                    )
                    .await;
            }

            if cancel_token.is_cancelled() {
                let reason = cancel_token
                    .reason()
                    .unwrap_or_else(|| "cancelled".to_owned());
                emit_cancelled(
                    &mut event_tx,
                    outcome_tx,
                    &state,
                    &run_id,
                    execution_generation,
                    &harness_id,
                    &harness_version,
                    &selected_model,
                    &destination_endpoint,
                    unexecuted_versions,
                    reason,
                )
                .await;
                return;
            }

            if let Some(forced) = script.forced_outcome {
                let detail = match forced {
                    SyntheticForcedOutcome::ProviderFailure {
                        code,
                        message,
                        retryable,
                    } => TerminalOutcomeDetail::ProviderFailure {
                        code,
                        message,
                        retryable,
                    },
                    SyntheticForcedOutcome::InvalidOutput { reason } => {
                        TerminalOutcomeDetail::InvalidOutput { reason }
                    }
                    SyntheticForcedOutcome::TimedOut { budget_ms } => {
                        TerminalOutcomeDetail::TimedOut { budget_ms }
                    }
                    SyntheticForcedOutcome::AwaitCancellation => unreachable!(),
                };
                let outcome_kind = detail.kind();
                let terminal_ts = {
                    let mut guard = state.lock().expect("synthetic adapter state lock");
                    let receipt_id = guard.ids.next_receipt_id();
                    let ts = guard.clock.tick();
                    guard.receipts.push(SyntheticReceipt {
                        receipt_id,
                        run_id: run_id.to_string(),
                        execution_generation: execution_generation.get(),
                        selected_harness_id: harness_id.to_string(),
                        selected_harness_version: harness_version.to_string(),
                        actual_harness_id: Some(harness_id.to_string()),
                        actual_harness_version: Some(harness_version.to_string()),
                        selected_model_provider: selected_model.provider_alias().to_owned(),
                        selected_model_id: selected_model.model_id().to_owned(),
                        actual_model_provider: Some(selected_model.provider_alias().to_owned()),
                        actual_model_id: Some(selected_model.model_id().to_owned()),
                        destination_endpoint: destination_endpoint.clone(),
                        recorded_at_epoch_ms: ts,
                        citations: Vec::new(),
                        output_digest_sha256: None,
                        outcome_kind,
                    });
                    ts
                };
                let _ = event_tx
                    .emit(terminal_ts, HarnessEventKind::Terminal { outcome_kind })
                    .await;
                let _ = outcome_tx.send(HarnessTerminalOutcome {
                    run_id,
                    execution_generation,
                    versions,
                    usage: script.usage,
                    detail,
                });
                return;
            }

            // Materialize deterministic receipt ID, citation IDs, enriched payload & SHA-256 digest.
            let (enriched_payload, terminal_ts) = {
                let mut guard = state.lock().expect("synthetic adapter state lock");
                let receipt_id = guard.ids.next_receipt_id();
                let mut materialized_citations = Vec::with_capacity(script.citations.len());
                for citation in &script.citations {
                    let citation_id = match &citation.citation_id {
                        Some(explicit) if !explicit.trim().is_empty() => explicit.clone(),
                        _ => guard.ids.next_citation_id(),
                    };
                    materialized_citations.push(MaterializedCitation {
                        citation_id,
                        evidence_id: citation.evidence_id.clone(),
                        source_ref: citation.source_ref.clone(),
                        excerpt: citation.excerpt.clone(),
                    });
                }

                let mut payload_map = match script.payload {
                    Value::Object(map) => map,
                    _ => Map::new(),
                };
                payload_map
                    .entry("receipt_id".to_owned())
                    .or_insert_with(|| Value::String(receipt_id.clone()));
                if !materialized_citations.is_empty() && !payload_map.contains_key("citations") {
                    payload_map.insert(
                        "citations".to_owned(),
                        serde_json::to_value(&materialized_citations).unwrap_or_else(|_| json!([])),
                    );
                }
                let enriched = Value::Object(payload_map);
                let digest = sha256_canonical_json(&enriched);
                let ts = guard.clock.tick();

                guard.receipts.push(SyntheticReceipt {
                    receipt_id,
                    run_id: run_id.to_string(),
                    execution_generation: execution_generation.get(),
                    selected_harness_id: harness_id.to_string(),
                    selected_harness_version: harness_version.to_string(),
                    actual_harness_id: Some(harness_id.to_string()),
                    actual_harness_version: Some(harness_version.to_string()),
                    selected_model_provider: selected_model.provider_alias().to_owned(),
                    selected_model_id: selected_model.model_id().to_owned(),
                    actual_model_provider: Some(selected_model.provider_alias().to_owned()),
                    actual_model_id: Some(selected_model.model_id().to_owned()),
                    destination_endpoint: destination_endpoint.clone(),
                    recorded_at_epoch_ms: ts,
                    citations: materialized_citations,
                    output_digest_sha256: Some(digest),
                    outcome_kind: TerminalOutcomeKind::Completed,
                });
                (enriched, ts)
            };

            let _ = event_tx
                .emit(
                    terminal_ts,
                    HarnessEventKind::Terminal {
                        outcome_kind: TerminalOutcomeKind::Completed,
                    },
                )
                .await;
            let _ = outcome_tx.send(HarnessTerminalOutcome {
                run_id,
                execution_generation,
                versions,
                usage: script.usage,
                detail: TerminalOutcomeDetail::Completed {
                    output_type: expected_output_type,
                    payload: enriched_payload,
                },
            });
        });

        let handle = HarnessExecutionHandle {
            run_id: request.run_id,
            execution_generation: request.execution_generation,
            versions: handle_versions,
            events: event_rx,
            cancel: cancel_handle,
            outcome: outcome_rx,
        };
        Box::pin(async move { Ok(handle) })
    }
}

#[allow(clippy::too_many_arguments)]
async fn emit_cancelled(
    event_tx: &mut crate::harness::events::HarnessEventSender,
    outcome_tx: crate::harness::events::HarnessOutcomeSender,
    state: &Arc<Mutex<SyntheticAdapterState>>,
    run_id: &BotRunId,
    execution_generation: ExecutionGeneration,
    harness_id: &HarnessId,
    harness_version: &HarnessVersion,
    selected_model: &ModelSelection,
    destination_endpoint: &str,
    versions: RunVersionRecord,
    reason: String,
) {
    let (ack_ts, terminal_ts) = {
        let mut guard = state.lock().expect("synthetic adapter state lock");
        let ack = guard.clock.tick();
        let term = guard.clock.tick();
        let receipt_id = guard.ids.next_receipt_id();
        guard.receipts.push(SyntheticReceipt {
            receipt_id,
            run_id: run_id.to_string(),
            execution_generation: execution_generation.get(),
            selected_harness_id: harness_id.to_string(),
            selected_harness_version: harness_version.to_string(),
            actual_harness_id: None,
            actual_harness_version: None,
            selected_model_provider: selected_model.provider_alias().to_owned(),
            selected_model_id: selected_model.model_id().to_owned(),
            actual_model_provider: None,
            actual_model_id: None,
            destination_endpoint: destination_endpoint.to_owned(),
            recorded_at_epoch_ms: term,
            citations: Vec::new(),
            output_digest_sha256: None,
            outcome_kind: TerminalOutcomeKind::Cancelled,
        });
        (ack, term)
    };
    let safe_reason = if validate_public_text("reason", &reason).is_ok() {
        reason.clone()
    } else {
        "cancelled".to_owned()
    };
    let _ = event_tx
        .emit(
            ack_ts,
            HarnessEventKind::CancellationAcknowledged {
                reason: safe_reason,
            },
        )
        .await;
    let _ = event_tx
        .emit(
            terminal_ts,
            HarnessEventKind::Terminal {
                outcome_kind: TerminalOutcomeKind::Cancelled,
            },
        )
        .await;
    let _ = outcome_tx.send(HarnessTerminalOutcome {
        run_id: run_id.clone(),
        execution_generation,
        versions,
        usage: BudgetUsage::default(),
        detail: TerminalOutcomeDetail::Cancelled { reason },
    });
}

fn validate_epoch_ms(epoch_ms: u64) -> Result<(), SyntheticHarnessError> {
    if epoch_ms == 0 || epoch_ms > i64::MAX as u64 {
        return Err(SyntheticHarnessError::InvalidTimestamp {
            reason: "epoch_ms must be positive and SQLite-compatible".to_owned(),
        });
    }
    Ok(())
}

fn validate_scripted_response(
    response: &SyntheticScriptedResponse,
) -> Result<(), SyntheticHarnessError> {
    if !response.payload.is_object() {
        return Err(SyntheticHarnessError::InvalidScriptedPayload {
            reason: "scripted synthetic payload must be a JSON object".to_owned(),
        });
    }
    for step in &response.progress_steps {
        validate_public_text("message", &step.message).map_err(|err| {
            SyntheticHarnessError::InvalidPublicEventText {
                reason: err.to_string(),
            }
        })?;
    }
    for chunk in &response.output_chunks {
        validate_public_text("summary", chunk).map_err(|err| {
            SyntheticHarnessError::InvalidPublicEventText {
                reason: err.to_string(),
            }
        })?;
    }
    Ok(())
}

fn all_output_types() -> BTreeSet<BotOutputType> {
    BTreeSet::from([
        BotOutputType::Contribution,
        BotOutputType::EvidenceSummary,
        BotOutputType::Dissent,
        BotOutputType::CalculationReport,
        BotOutputType::HandoffRequest,
    ])
}

/// Computes a deterministic SHA-256 hex digest of a canonicalized JSON value
/// (sorted object keys recursively).
pub fn sha256_canonical_json(value: &Value) -> String {
    let canonical = canonicalize_json(value);
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted: Vec<(&String, &Value)> = map.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(b.0));
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k.clone(), canonicalize_json(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}
