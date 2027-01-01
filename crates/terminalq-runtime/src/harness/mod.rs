//! Serving-engine-agnostic `HarnessAdapter` protocol, autonomous-capability
//! disclosure, application-enforced restriction verification and cancellation.

pub mod destination_guard;
pub mod events;
pub mod local_anvil;
pub mod prompt_layers;
pub mod registry;
pub mod response_hygiene;
pub mod synthetic;

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use terminalq_domain::approval::ApprovalBinding;
use terminalq_domain::bot::{
    BotDefinition, BotOutputType, DisclosureAuthorization, HarnessId, ModelSelection,
    ProcessingDestination,
};
use terminalq_domain::bot_run::{BotRunId, ExecutionGeneration, TurnBudget, TurnId};
use terminalq_domain::ids::Revision;
use tokio::sync::watch;

pub use destination_guard::{
    DestinationGuard, DestinationGuardError, FORBIDDEN_PAID_API_ENV_VARS, LoopbackEndpoint,
};
pub use events::{
    AuthorizationDenialReason, HarnessEventError, HarnessEventKind, HarnessEventSender,
    HarnessEventStream, HarnessOutcomeHandle, HarnessOutcomeSender, HarnessPhase,
    HarnessTerminalOutcome, MAX_PUBLIC_EVENT_TEXT_BYTES, NormalizedHarnessEvent,
    OutcomeValidationError, RunVersionRecord, TerminalOutcomeDetail, TerminalOutcomeKind,
    event_channel, outcome_channel, validate_public_event, validate_public_text,
};
pub use local_anvil::{
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_HEALTH_TIMEOUT, DEFAULT_LOCAL_ANVIL_HARNESS_ID,
    DEFAULT_LOCAL_ANVIL_HARNESS_VERSION, DEFAULT_MAX_PROMPT_BYTES, DEFAULT_MAX_RESPONSE_BODY_BYTES,
    DEFAULT_MAX_RESPONSE_HEADER_BYTES, DEFAULT_REQUEST_TIMEOUT, LocalAnvilAdapter,
    LocalAnvilConfig, LocalAnvilConfigError, estimate_chat_prompt_tokens, structured_output_schema,
};
pub use prompt_layers::{
    AssembledPromptLayers, DEFAULT_CONTEXT_WINDOW_TOKENS, MANDATED_LAYER_HEADER,
    MAX_CONTEXT_WINDOW_TOKENS, MIN_CONTEXT_WINDOW_TOKENS, PLATFORM_LAYER_HEADER,
    PromptBudgetSummary, PromptLayerCategory, PromptLayerRecord, PromptSkillLayer,
    SKILLS_LAYER_HEADER, SPECIALTY_LAYER_HEADER, StructuredPromptInput, USER_LAYER_HEADER,
    assemble_prompt_layers, clamp_context_window_tokens, format_layered_system_prompt,
    mandated_layer_content, platform_layer_content,
};
pub use registry::{
    AdapterStatus, ConformanceCheckResult, ConformanceReport, DispatchError, HarnessRegistry,
    HarnessRegistryError, HistoricalRunRecord, PrivilegedContextEligibility,
    RegisteredHarnessRecord, run_adapter_conformance,
};
pub use synthetic::{
    DEFAULT_SYNTHETIC_ENDPOINT_ID, DEFAULT_SYNTHETIC_HARNESS_ID, DEFAULT_SYNTHETIC_HARNESS_VERSION,
    MaterializedCitation, SyntheticCitation, SyntheticClock, SyntheticForcedOutcome,
    SyntheticHarnessAdapter, SyntheticHarnessConfig, SyntheticHarnessError, SyntheticIdGenerator,
    SyntheticProgressStep, SyntheticReceipt, SyntheticScenarioKey, SyntheticScriptedResponse,
    default_synthetic_model, sha256_canonical_json,
};

/// Object-safe boxed future type used by [`HarnessAdapter`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const MAX_HARNESS_VERSION_LEN: usize = 64;

/// Exact version string of a registered harness adapter.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct HarnessVersion(String);

impl<'de> Deserialize<'de> for HarnessVersion {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Error returned when a harness version string is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidHarnessVersion;

impl fmt::Display for InvalidHarnessVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "harness versions must be 1-64 ASCII characters starting with alphanumeric and using . _ + -",
        )
    }
}

impl std::error::Error for InvalidHarnessVersion {}

impl HarnessVersion {
    /// Parses a validated harness version string (for example `1.0.0`).
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidHarnessVersion> {
        let value = value.as_ref();
        if value.is_empty() || value.len() > MAX_HARNESS_VERSION_LEN {
            return Err(InvalidHarnessVersion);
        }
        let mut chars = value.chars();
        let first = chars.next().ok_or(InvalidHarnessVersion)?;
        if !first.is_ascii_alphanumeric() {
            return Err(InvalidHarnessVersion);
        }
        if !chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '+' | '-')) {
            return Err(InvalidHarnessVersion);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for HarnessVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Processing destination class supported by a harness adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessingDestinationKind {
    Local,
    External,
    PaidApi,
}

impl ProcessingDestinationKind {
    pub const fn from_destination(destination: &ProcessingDestination) -> Self {
        match destination {
            ProcessingDestination::Local { .. } => Self::Local,
            ProcessingDestination::External { .. } => Self::External,
            ProcessingDestination::PaidApi { .. } => Self::PaidApi,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::External => "external",
            Self::PaidApi => "paid_api",
        }
    }
}

impl fmt::Display for ProcessingDestinationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Built-in autonomous execution path that a harness adapter must disclose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutonomousCapabilityKind {
    /// Built-in autonomous tool execution outside the centralized broker.
    NativeToolExecution,
    /// Built-in local shell or subprocess execution.
    ShellExecution,
    /// Built-in direct outbound network access outside broker mediation.
    DirectNetworkAccess,
    /// Built-in direct filesystem access outside broker mediation.
    DirectFilesystemAccess,
}

impl AutonomousCapabilityKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NativeToolExecution => "native_tool_execution",
            Self::ShellExecution => "shell_execution",
            Self::DirectNetworkAccess => "direct_network_access",
            Self::DirectFilesystemAccess => "direct_filesystem_access",
        }
    }
}

impl fmt::Display for AutonomousCapabilityKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether a disclosed autonomous execution path can be disabled or mediated by
/// the application and centralized broker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutonomousControlMode {
    /// The harness does not possess this autonomous execution path.
    Absent,
    /// Present in the underlying harness, but deterministically disableable by the application.
    DisableableByApplication,
    /// Present, but strictly mediated through the centralized broker.
    BrokerMediatedOnly,
    /// Present and cannot be disabled or mediated by the application or broker.
    Unmediable,
}

impl AutonomousControlMode {
    pub const fn is_unmediable(self) -> bool {
        matches!(self, Self::Unmediable)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::DisableableByApplication => "disableable_by_application",
            Self::BrokerMediatedOnly => "broker_mediated_only",
            Self::Unmediable => "unmediable",
        }
    }
}

impl fmt::Display for AutonomousControlMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Complete disclosure of a harness adapter's built-in autonomous capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutonomousCapabilityDisclosure {
    pub native_tool_execution: AutonomousControlMode,
    pub shell_execution: AutonomousControlMode,
    pub direct_network_access: AutonomousControlMode,
    pub direct_filesystem_access: AutonomousControlMode,
}

impl AutonomousCapabilityDisclosure {
    /// Disclosure for a harness with no built-in autonomous execution paths.
    pub const fn none() -> Self {
        Self {
            native_tool_execution: AutonomousControlMode::Absent,
            shell_execution: AutonomousControlMode::Absent,
            direct_network_access: AutonomousControlMode::Absent,
            direct_filesystem_access: AutonomousControlMode::Absent,
        }
    }

    /// Returns every autonomous capability that cannot be disabled or mediated.
    pub fn unmediable_capabilities(&self) -> Vec<AutonomousCapabilityKind> {
        let mut out = Vec::new();
        if self.native_tool_execution.is_unmediable() {
            out.push(AutonomousCapabilityKind::NativeToolExecution);
        }
        if self.shell_execution.is_unmediable() {
            out.push(AutonomousCapabilityKind::ShellExecution);
        }
        if self.direct_network_access.is_unmediable() {
            out.push(AutonomousCapabilityKind::DirectNetworkAccess);
        }
        if self.direct_filesystem_access.is_unmediable() {
            out.push(AutonomousCapabilityKind::DirectFilesystemAccess);
        }
        out
    }

    /// True only when no built-in autonomous execution path is unmediable.
    pub fn is_eligible_for_privileged_context(&self) -> bool {
        self.unmediable_capabilities().is_empty()
    }
}

/// Serving-engine-agnostic capabilities exposed by a [`HarnessAdapter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessCapabilities {
    pub harness_id: HarnessId,
    pub harness_version: HarnessVersion,
    pub supported_destinations: BTreeSet<ProcessingDestinationKind>,
    pub local_endpoint_ids: BTreeSet<String>,
    pub supported_output_types: BTreeSet<BotOutputType>,
    pub supports_structured_output: bool,
    pub supports_streaming_events: bool,
    pub supports_cancellation: bool,
    pub max_context_tokens: Option<u64>,
    pub autonomous_disclosure: AutonomousCapabilityDisclosure,
}

/// Application-enforced execution restrictions that an adapter must verify
/// before receiving context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionRestrictions {
    pub disable_native_tools: bool,
    pub disable_shell: bool,
    pub disable_direct_network: bool,
    pub disable_direct_filesystem: bool,
    pub require_broker_mediation: bool,
    pub require_structured_output: bool,
    pub privileged_context: bool,
}

impl ExecutionRestrictions {
    /// Strictest restriction set required for any privileged context dispatch.
    pub const fn privileged_default() -> Self {
        Self {
            disable_native_tools: true,
            disable_shell: true,
            disable_direct_network: true,
            disable_direct_filesystem: true,
            require_broker_mediation: true,
            require_structured_output: true,
            privileged_context: true,
        }
    }

    /// Default restrictions for unprivileged room context dispatches.
    pub const fn unprivileged_default() -> Self {
        Self {
            disable_native_tools: true,
            disable_shell: true,
            disable_direct_network: true,
            disable_direct_filesystem: true,
            require_broker_mediation: true,
            require_structured_output: false,
            privileged_context: false,
        }
    }
}

/// Attestation returned by [`HarnessAdapter::verify_restrictions`] proving that
/// the requested restrictions are enforceable by the adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestrictionVerification {
    pub enforced: ExecutionRestrictions,
    pub verified_at_epoch_ms: u64,
    pub enforcement_proof: String,
}

impl RestrictionVerification {
    /// Verifies that this attestation actually enforces every restriction requested,
    /// carries a valid SQLite-compatible timestamp, and provides a non-blank proof.
    pub fn satisfies(&self, requested: &ExecutionRestrictions) -> Result<(), RestrictionViolation> {
        if self.verified_at_epoch_ms == 0 || self.verified_at_epoch_ms > i64::MAX as u64 {
            return Err(RestrictionViolation::InvalidVerificationTimestamp);
        }
        if self.enforcement_proof.trim().is_empty() {
            return Err(RestrictionViolation::EmptyEnforcementProof);
        }
        let checks = [
            (
                requested.disable_native_tools,
                self.enforced.disable_native_tools,
                "disable_native_tools",
            ),
            (
                requested.disable_shell,
                self.enforced.disable_shell,
                "disable_shell",
            ),
            (
                requested.disable_direct_network,
                self.enforced.disable_direct_network,
                "disable_direct_network",
            ),
            (
                requested.disable_direct_filesystem,
                self.enforced.disable_direct_filesystem,
                "disable_direct_filesystem",
            ),
            (
                requested.require_broker_mediation,
                self.enforced.require_broker_mediation,
                "require_broker_mediation",
            ),
            (
                requested.require_structured_output,
                self.enforced.require_structured_output,
                "require_structured_output",
            ),
            (
                requested.privileged_context,
                self.enforced.privileged_context,
                "privileged_context",
            ),
        ];
        for (required, actual, name) in checks {
            if required && !actual {
                return Err(RestrictionViolation::UnenforcedRestriction { restriction: name });
            }
        }
        Ok(())
    }
}

/// Error returned when an adapter cannot enforce requested restrictions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestrictionViolation {
    UnmediableAutonomousCapability {
        capability: AutonomousCapabilityKind,
    },
    StructuredOutputUnsupported,
    UnsupportedRestriction {
        restriction: String,
    },
    UnenforcedRestriction {
        restriction: &'static str,
    },
    InvalidVerificationTimestamp,
    EmptyEnforcementProof,
}

impl fmt::Display for RestrictionViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnmediableAutonomousCapability { capability } => write!(
                f,
                "harness autonomous capability {capability} cannot be disabled or broker-mediated"
            ),
            Self::StructuredOutputUnsupported => {
                f.write_str("harness does not support required structured output")
            }
            Self::UnsupportedRestriction { restriction } => {
                write!(f, "harness cannot enforce restriction {restriction}")
            }
            Self::UnenforcedRestriction { restriction } => {
                write!(
                    f,
                    "restriction verification did not confirm enforcement of {restriction}"
                )
            }
            Self::InvalidVerificationTimestamp => f.write_str(
                "restriction verification timestamp must be positive and SQLite-compatible",
            ),
            Self::EmptyEnforcementProof => {
                f.write_str("restriction verification must include a non-blank enforcement proof")
            }
        }
    }
}

impl std::error::Error for RestrictionViolation {}

/// Health status reported by [`HarnessAdapter::health`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessHealthStatus {
    Healthy,
    Degraded,
    Unavailable,
}

impl HarnessHealthStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Unavailable => "unavailable",
        }
    }
}

impl fmt::Display for HarnessHealthStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Snapshot returned by [`HarnessAdapter::health`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessHealth {
    pub status: HarnessHealthStatus,
    pub harness_id: HarnessId,
    pub harness_version: HarnessVersion,
    pub checked_at_epoch_ms: u64,
    pub available_models: Vec<ModelSelection>,
    pub detail: Option<String>,
}

/// Typed execution request passed to [`HarnessAdapter::start`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessExecutionRequest {
    pub run_id: BotRunId,
    pub turn_id: TurnId,
    pub execution_generation: ExecutionGeneration,
    pub bot_definition: BotDefinition,
    pub requested_destination: Option<ProcessingDestination>,
    pub disclosure_authorization: Option<DisclosureAuthorization>,
    pub disclosure_data_scope: Option<String>,
    pub active_policy_revision: Revision,
    pub approval_bindings: Vec<ApprovalBinding>,
    pub restrictions: ExecutionRestrictions,
    pub budget: TurnBudget,
    pub prompt_payload: String,
    pub expected_output_type: BotOutputType,
}

impl HarnessExecutionRequest {
    /// Returns whether this request carries privileged context.
    pub const fn is_privileged_context(&self) -> bool {
        self.restrictions.privileged_context
    }
}

/// Error returned if [`HarnessAdapter::start`] fails before a handle is created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessStartError {
    UnavailableSelection {
        requested_harness: HarnessId,
        requested_model: ModelSelection,
        reason: String,
    },
    AuthorizationDenied {
        reason: AuthorizationDenialReason,
        message: String,
    },
    ProviderFailure {
        code: String,
        message: String,
        retryable: bool,
    },
    InvalidRequest {
        reason: String,
    },
}

impl fmt::Display for HarnessStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnavailableSelection {
                requested_harness,
                requested_model,
                reason,
            } => write!(
                f,
                "harness {requested_harness} model {}:{} unavailable: {reason}",
                requested_model.provider_alias(),
                requested_model.model_id()
            ),
            Self::AuthorizationDenied { reason, message } => {
                write!(f, "harness start denied ({reason}): {message}")
            }
            Self::ProviderFailure { code, message, .. } => {
                write!(f, "harness provider failure ({code}): {message}")
            }
            Self::InvalidRequest { reason } => write!(f, "invalid harness request: {reason}"),
        }
    }
}

impl std::error::Error for HarnessStartError {}

/// Cloneable cancellation handle returned to the runtime scheduler for an active run.
#[derive(Debug, Clone)]
pub struct HarnessCancelHandle {
    tx: watch::Sender<Option<String>>,
    linked: Arc<Mutex<Vec<HarnessCancelHandle>>>,
}

impl HarnessCancelHandle {
    /// Links a downstream [`HarnessCancelHandle`] so cancelling this handle
    /// synchronously cancels the child handle on the same thread without
    /// waiting on any background task. If this handle is already cancelled,
    /// `child` is cancelled immediately.
    pub fn link_child(&self, child: HarnessCancelHandle) {
        let already_cancelled = {
            let mut guard = self
                .linked
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let existing_reason = self.tx.borrow().clone();
            if existing_reason.is_none() {
                guard.push(child.clone());
            }
            existing_reason
        };
        if let Some(reason) = already_cancelled {
            child.cancel(reason);
        }
    }

    /// Signals cancellation with a reason. Returns `true` if this call transitioned
    /// the handle from active to cancelled; subsequent calls preserve the first reason.
    pub fn cancel(&self, reason: impl Into<String>) -> bool {
        let reason = reason.into();
        let normalized = if reason.trim().is_empty() {
            "cancelled".to_owned()
        } else {
            reason
        };
        let transitioned = self.tx.send_if_modified(|slot| {
            if slot.is_none() {
                *slot = Some(normalized.clone());
                true
            } else {
                false
            }
        });
        let effective_reason = self.tx.borrow().clone().unwrap_or(normalized);
        let children = {
            let mut guard = self
                .linked
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        for child in children {
            child.cancel(effective_reason.clone());
        }
        transitioned
    }

    pub fn is_cancelled(&self) -> bool {
        self.tx.borrow().is_some()
    }

    pub fn reason(&self) -> Option<String> {
        self.tx.borrow().clone()
    }
}

/// Adapter-side cancellation token paired with [`HarnessCancelHandle`].
#[derive(Debug, Clone)]
pub struct HarnessCancelToken {
    rx: watch::Receiver<Option<String>>,
}

impl HarnessCancelToken {
    pub fn is_cancelled(&self) -> bool {
        self.rx.borrow().is_some()
    }

    pub fn reason(&self) -> Option<String> {
        self.rx.borrow().clone()
    }

    /// Resolves once cancellation has been signaled, returning the cancellation reason.
    pub async fn cancelled(&mut self) -> String {
        if let Some(reason) = self.rx.borrow().clone() {
            return reason;
        }
        match self.rx.wait_for(|slot| slot.is_some()).await {
            Ok(guard) => guard.clone().unwrap_or_else(|| "cancelled".to_owned()),
            Err(_) => "cancelled".to_owned(),
        }
    }
}

/// Creates a paired cancellation handle and adapter-side cancellation token.
pub fn cancel_pair() -> (HarnessCancelHandle, HarnessCancelToken) {
    let (tx, rx) = watch::channel(None);
    (
        HarnessCancelHandle {
            tx,
            linked: Arc::new(Mutex::new(Vec::new())),
        },
        HarnessCancelToken { rx },
    )
}

/// Active execution handle returned by [`HarnessAdapter::start`].
#[derive(Debug)]
pub struct HarnessExecutionHandle {
    pub run_id: BotRunId,
    pub execution_generation: ExecutionGeneration,
    pub versions: RunVersionRecord,
    pub events: HarnessEventStream,
    pub cancel: HarnessCancelHandle,
    pub outcome: HarnessOutcomeHandle,
}

/// Serving-engine-agnostic contract implemented by every TerminalQ harness adapter.
pub trait HarnessAdapter: Send + Sync {
    /// Stable identifier of this harness adapter (for example `synthetic` or `local_anvil`).
    fn id(&self) -> &HarnessId;

    /// Exact version of this harness adapter implementation.
    fn version(&self) -> &HarnessVersion;

    /// Static capability and autonomous-execution disclosure for this adapter.
    fn capabilities(&self) -> HarnessCapabilities;

    /// Verifies that the adapter can enforce the requested application restrictions
    /// before receiving context.
    fn verify_restrictions(
        &self,
        restrictions: &ExecutionRestrictions,
    ) -> Result<RestrictionVerification, RestrictionViolation>;

    /// Reports live readiness and currently available model selections.
    fn health(&self) -> BoxFuture<'_, HarnessHealth>;

    /// Starts a single bounded bot run and returns its normalized public event
    /// stream, cancellation handle and typed terminal outcome future.
    fn start(
        &self,
        request: HarnessExecutionRequest,
    ) -> BoxFuture<'_, Result<HarnessExecutionHandle, HarnessStartError>>;
}

/// Default helper for verifying [`ExecutionRestrictions`] against a harness's
/// [`HarnessCapabilities`]. Adapters may call this and attach their enforcement proof.
pub fn verify_capabilities_against_restrictions(
    capabilities: &HarnessCapabilities,
    restrictions: &ExecutionRestrictions,
    verified_at_epoch_ms: u64,
    enforcement_proof: impl Into<String>,
) -> Result<RestrictionVerification, RestrictionViolation> {
    if verified_at_epoch_ms == 0 || verified_at_epoch_ms > i64::MAX as u64 {
        return Err(RestrictionViolation::InvalidVerificationTimestamp);
    }
    let disclosure = &capabilities.autonomous_disclosure;
    if restrictions.disable_native_tools && disclosure.native_tool_execution.is_unmediable() {
        return Err(RestrictionViolation::UnmediableAutonomousCapability {
            capability: AutonomousCapabilityKind::NativeToolExecution,
        });
    }
    if restrictions.disable_shell && disclosure.shell_execution.is_unmediable() {
        return Err(RestrictionViolation::UnmediableAutonomousCapability {
            capability: AutonomousCapabilityKind::ShellExecution,
        });
    }
    if restrictions.disable_direct_network && disclosure.direct_network_access.is_unmediable() {
        return Err(RestrictionViolation::UnmediableAutonomousCapability {
            capability: AutonomousCapabilityKind::DirectNetworkAccess,
        });
    }
    if restrictions.disable_direct_filesystem && disclosure.direct_filesystem_access.is_unmediable()
    {
        return Err(RestrictionViolation::UnmediableAutonomousCapability {
            capability: AutonomousCapabilityKind::DirectFilesystemAccess,
        });
    }
    if restrictions.privileged_context || restrictions.require_broker_mediation {
        if let Some(capability) = disclosure.unmediable_capabilities().into_iter().next() {
            return Err(RestrictionViolation::UnmediableAutonomousCapability { capability });
        }
    }
    if restrictions.require_structured_output && !capabilities.supports_structured_output {
        return Err(RestrictionViolation::StructuredOutputUnsupported);
    }
    let enforcement_proof = enforcement_proof.into();
    if enforcement_proof.trim().is_empty() {
        return Err(RestrictionViolation::EmptyEnforcementProof);
    }
    Ok(RestrictionVerification {
        enforced: restrictions.clone(),
        verified_at_epoch_ms,
        enforcement_proof,
    })
}

/// Complete set of [`BotOutputType`] variants shared by adapters that support all output kinds.
pub(super) fn all_output_types() -> BTreeSet<BotOutputType> {
    BTreeSet::from([
        BotOutputType::Contribution,
        BotOutputType::EvidenceSummary,
        BotOutputType::Dissent,
        BotOutputType::CalculationReport,
        BotOutputType::HandoffRequest,
    ])
}
