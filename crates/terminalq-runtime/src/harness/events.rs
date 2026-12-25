//! Normalized public harness events and typed terminal outcomes.
//!
//! Public harness events are strictly separated from private reasoning, hidden
//! instructions and raw process streams. Terminal outcomes distinguish provider
//! failures, authorization denials, unavailable selections and invalid outputs
//! while preserving exact selected vs. actual harness and model provenance.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use terminalq_domain::approval::CanonicalArgsDigest;
use terminalq_domain::bot::{
    BotOutputType, HarnessId, ModelSelection, ProcessingDestination, ToolId, ToolVersion,
};
use terminalq_domain::bot_run::{BotRunId, BotRunState, BudgetUsage, ExecutionGeneration};
use tokio::sync::{mpsc, oneshot};

use crate::harness::HarnessVersion;

/// Maximum byte length allowed for a single public event message or summary.
pub const MAX_PUBLIC_EVENT_TEXT_BYTES: usize = 2048;

/// Substrings that indicate leaked private reasoning, hidden instructions or
/// raw process streams and are forbidden on the normalized public event stream.
const FORBIDDEN_PUBLIC_EVENT_MARKERS: &[&str] = &[
    "<think>",
    "</think>",
    "<reasoning>",
    "</reasoning>",
    "chain_of_thought",
    "private_reasoning",
    "hidden_instruction",
    "system_prompt",
    "<<sys>>",
    "<|/sys|>",
    "raw_process_stream",
    "stdout:",
    "stderr:",
];

/// Coarse public execution phase emitted by a harness adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessPhase {
    Preparing,
    Reasoning,
    AwaitingTool,
    FormattingOutput,
    Finalizing,
}

impl HarnessPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Preparing => "preparing",
            Self::Reasoning => "reasoning",
            Self::AwaitingTool => "awaiting_tool",
            Self::FormattingOutput => "formatting_output",
            Self::Finalizing => "finalizing",
        }
    }
}

impl fmt::Display for HarnessPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// High-level category of a [`HarnessTerminalOutcome`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalOutcomeKind {
    Completed,
    ProviderFailure,
    AuthorizationDenied,
    UnavailableSelection,
    InvalidOutput,
    Cancelled,
    TimedOut,
}

impl TerminalOutcomeKind {
    /// All distinct terminal outcome kinds required by the harness protocol.
    pub const ALL: [Self; 7] = [
        Self::Completed,
        Self::ProviderFailure,
        Self::AuthorizationDenied,
        Self::UnavailableSelection,
        Self::InvalidOutput,
        Self::Cancelled,
        Self::TimedOut,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::ProviderFailure => "provider_failure",
            Self::AuthorizationDenied => "authorization_denied",
            Self::UnavailableSelection => "unavailable_selection",
            Self::InvalidOutput => "invalid_output",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
        }
    }

    pub const fn to_bot_run_state(self) -> BotRunState {
        match self {
            Self::Completed => BotRunState::Completed,
            Self::ProviderFailure
            | Self::AuthorizationDenied
            | Self::UnavailableSelection
            | Self::InvalidOutput => BotRunState::Failed,
            Self::Cancelled => BotRunState::Cancelled,
            Self::TimedOut => BotRunState::TimedOut,
        }
    }
}

impl fmt::Display for TerminalOutcomeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Reason why a harness dispatch or execution was denied authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorizationDenialReason {
    ProcessingPolicyDenied,
    IneligibleForPrivilegedContext,
    RestrictionVerificationFailed,
    AdapterDisabled,
    ApprovalRequired,
}

impl AuthorizationDenialReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProcessingPolicyDenied => "processing_policy_denied",
            Self::IneligibleForPrivilegedContext => "ineligible_for_privileged_context",
            Self::RestrictionVerificationFailed => "restriction_verification_failed",
            Self::AdapterDisabled => "adapter_disabled",
            Self::ApprovalRequired => "approval_required",
        }
    }
}

impl fmt::Display for AuthorizationDenialReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Normalized public event payload emitted by a [`crate::harness::HarnessAdapter`].
///
/// This enum intentionally omits variants for private reasoning traces, hidden
/// system instructions and raw process stdout/stderr streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessEventKind {
    Started {
        selected_harness_version: HarnessVersion,
        actual_harness_version: HarnessVersion,
        selected_model: ModelSelection,
        actual_model: ModelSelection,
    },
    Progress {
        phase: HarnessPhase,
        message: String,
        elapsed_ms: u64,
    },
    ToolCallRequested {
        tool_id: ToolId,
        tool_version: ToolVersion,
        canonical_args_digest: CanonicalArgsDigest,
    },
    OutputChunk {
        output_type: BotOutputType,
        chunk_index: u64,
        summary: String,
    },
    CancellationAcknowledged {
        reason: String,
    },
    Terminal {
        outcome_kind: TerminalOutcomeKind,
    },
}

/// Envelope for a single normalized public event emitted during a bot run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedHarnessEvent {
    pub run_id: BotRunId,
    pub execution_generation: ExecutionGeneration,
    pub sequence: u64,
    pub emitted_at_epoch_ms: u64,
    pub kind: HarnessEventKind,
}

/// Error returned when a harness attempts to emit an invalid or unsafe public event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessEventError {
    RunIdMismatch {
        expected: BotRunId,
        actual: BotRunId,
    },
    ExecutionGenerationMismatch {
        expected: ExecutionGeneration,
        actual: ExecutionGeneration,
    },
    NonMonotonicSequence {
        previous: u64,
        attempted: u64,
    },
    InvalidTimestamp,
    BlankPublicText {
        field: &'static str,
    },
    PublicTextTooLarge {
        field: &'static str,
        len: usize,
        max: usize,
    },
    ControlCharactersForbidden {
        field: &'static str,
    },
    ForbiddenPrivateContent {
        field: &'static str,
        marker: &'static str,
    },
    ChannelClosed,
}

impl fmt::Display for HarnessEventError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RunIdMismatch { expected, actual } => {
                write!(
                    f,
                    "event run_id {actual} does not match handle run_id {expected}"
                )
            }
            Self::ExecutionGenerationMismatch { expected, actual } => write!(
                f,
                "event execution_generation {actual} does not match handle generation {expected}"
            ),
            Self::NonMonotonicSequence {
                previous,
                attempted,
            } => write!(
                f,
                "event sequence {attempted} must be strictly greater than previous sequence {previous}"
            ),
            Self::InvalidTimestamp => {
                f.write_str("event emitted_at_epoch_ms must be positive and SQLite-compatible")
            }
            Self::BlankPublicText { field } => {
                write!(f, "public event field {field} must not be blank")
            }
            Self::PublicTextTooLarge { field, len, max } => {
                write!(
                    f,
                    "public event field {field} length {len} exceeds limit {max}"
                )
            }
            Self::ControlCharactersForbidden { field } => {
                write!(
                    f,
                    "public event field {field} contains forbidden control characters"
                )
            }
            Self::ForbiddenPrivateContent { field, marker } => write!(
                f,
                "public event field {field} contains forbidden private content marker {marker:?}"
            ),
            Self::ChannelClosed => f.write_str("harness public event stream receiver was closed"),
        }
    }
}

impl std::error::Error for HarnessEventError {}

/// Validates that a public event text field excludes private reasoning, hidden
/// instructions, raw process streams and control characters.
pub fn validate_public_text(field: &'static str, value: &str) -> Result<(), HarnessEventError> {
    if value.trim().is_empty() {
        return Err(HarnessEventError::BlankPublicText { field });
    }
    if value.len() > MAX_PUBLIC_EVENT_TEXT_BYTES {
        return Err(HarnessEventError::PublicTextTooLarge {
            field,
            len: value.len(),
            max: MAX_PUBLIC_EVENT_TEXT_BYTES,
        });
    }
    if value
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    {
        return Err(HarnessEventError::ControlCharactersForbidden { field });
    }
    let lowered = value.to_ascii_lowercase();
    for marker in FORBIDDEN_PUBLIC_EVENT_MARKERS {
        if lowered.contains(marker) {
            return Err(HarnessEventError::ForbiddenPrivateContent { field, marker });
        }
    }
    Ok(())
}

/// Validates a [`NormalizedHarnessEvent`] against the public-safe event contract.
pub fn validate_public_event(event: &NormalizedHarnessEvent) -> Result<(), HarnessEventError> {
    if event.sequence == 0 {
        return Err(HarnessEventError::NonMonotonicSequence {
            previous: 0,
            attempted: 0,
        });
    }
    if event.emitted_at_epoch_ms == 0 || event.emitted_at_epoch_ms > i64::MAX as u64 {
        return Err(HarnessEventError::InvalidTimestamp);
    }
    match &event.kind {
        HarnessEventKind::Started { .. } => Ok(()),
        HarnessEventKind::Progress { message, .. } => validate_public_text("message", message),
        HarnessEventKind::ToolCallRequested { .. } => Ok(()),
        HarnessEventKind::OutputChunk { summary, .. } => validate_public_text("summary", summary),
        HarnessEventKind::CancellationAcknowledged { reason } => {
            validate_public_text("reason", reason)
        }
        HarnessEventKind::Terminal { .. } => Ok(()),
    }
}

/// Bounded sender that validates every normalized public event before delivery.
#[derive(Debug)]
pub struct HarnessEventSender {
    run_id: BotRunId,
    execution_generation: ExecutionGeneration,
    last_sequence: u64,
    tx: mpsc::Sender<NormalizedHarnessEvent>,
}

impl HarnessEventSender {
    /// Validates and sends a normalized public event onto the stream.
    pub async fn send(&mut self, event: NormalizedHarnessEvent) -> Result<(), HarnessEventError> {
        if event.run_id != self.run_id {
            return Err(HarnessEventError::RunIdMismatch {
                expected: self.run_id.clone(),
                actual: event.run_id,
            });
        }
        if event.execution_generation != self.execution_generation {
            return Err(HarnessEventError::ExecutionGenerationMismatch {
                expected: self.execution_generation,
                actual: event.execution_generation,
            });
        }
        if event.sequence <= self.last_sequence {
            return Err(HarnessEventError::NonMonotonicSequence {
                previous: self.last_sequence,
                attempted: event.sequence,
            });
        }
        validate_public_event(&event)?;
        let seq = event.sequence;
        self.tx
            .send(event)
            .await
            .map_err(|_| HarnessEventError::ChannelClosed)?;
        self.last_sequence = seq;
        Ok(())
    }

    /// Convenience helper that constructs and emits the next monotonic event.
    pub async fn emit(
        &mut self,
        emitted_at_epoch_ms: u64,
        kind: HarnessEventKind,
    ) -> Result<u64, HarnessEventError> {
        let next_sequence = self.last_sequence.saturating_add(1);
        let event = NormalizedHarnessEvent {
            run_id: self.run_id.clone(),
            execution_generation: self.execution_generation,
            sequence: next_sequence,
            emitted_at_epoch_ms,
            kind,
        };
        self.send(event).await?;
        Ok(next_sequence)
    }
}

/// Consumer side of a normalized public harness event stream.
#[derive(Debug)]
pub struct HarnessEventStream {
    rx: mpsc::Receiver<NormalizedHarnessEvent>,
}

impl HarnessEventStream {
    /// Receives the next normalized public event, or `None` once the stream closes.
    pub async fn recv(&mut self) -> Option<NormalizedHarnessEvent> {
        self.rx.recv().await
    }

    /// Attempts to receive the next queued event without awaiting.
    pub fn try_recv(&mut self) -> Result<NormalizedHarnessEvent, mpsc::error::TryRecvError> {
        self.rx.try_recv()
    }
}

/// Creates a bounded validated public event stream pair for a single bot run.
pub fn event_channel(
    run_id: BotRunId,
    execution_generation: ExecutionGeneration,
    capacity: usize,
) -> (HarnessEventSender, HarnessEventStream) {
    let bounded_capacity = capacity.max(1);
    let (tx, rx) = mpsc::channel(bounded_capacity);
    (
        HarnessEventSender {
            run_id,
            execution_generation,
            last_sequence: 0,
            tx,
        },
        HarnessEventStream { rx },
    )
}

/// Immutable selected vs. actual harness and model provenance recorded per run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunVersionRecord {
    pub selected_harness_id: HarnessId,
    pub selected_harness_version: HarnessVersion,
    pub actual_harness_id: Option<HarnessId>,
    pub actual_harness_version: Option<HarnessVersion>,
    pub selected_model: ModelSelection,
    pub actual_model: Option<ModelSelection>,
    pub destination: ProcessingDestination,
}

impl RunVersionRecord {
    /// Creates a provenance record when the selected harness and model executed directly.
    pub fn exact(
        harness_id: HarnessId,
        harness_version: HarnessVersion,
        model: ModelSelection,
        destination: ProcessingDestination,
    ) -> Self {
        Self {
            selected_harness_id: harness_id.clone(),
            selected_harness_version: harness_version.clone(),
            actual_harness_id: Some(harness_id),
            actual_harness_version: Some(harness_version),
            selected_model: model.clone(),
            actual_model: Some(model),
            destination,
        }
    }

    /// Creates a provenance record for a run that failed before any backend executed.
    pub fn unexecuted(
        selected_harness_id: HarnessId,
        selected_harness_version: HarnessVersion,
        selected_model: ModelSelection,
        destination: ProcessingDestination,
    ) -> Self {
        Self {
            selected_harness_id,
            selected_harness_version,
            actual_harness_id: None,
            actual_harness_version: None,
            selected_model,
            actual_model: None,
            destination,
        }
    }
}

/// Typed terminal outcome payload distinguishing every failure mode required by R002/R003.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalOutcomeDetail {
    Completed {
        output_type: BotOutputType,
        payload: Value,
    },
    ProviderFailure {
        code: String,
        message: String,
        retryable: bool,
    },
    AuthorizationDenied {
        reason: AuthorizationDenialReason,
        message: String,
    },
    UnavailableSelection {
        requested_harness: HarnessId,
        requested_model: ModelSelection,
        reason: String,
    },
    InvalidOutput {
        reason: String,
    },
    Cancelled {
        reason: String,
    },
    TimedOut {
        budget_ms: u64,
    },
}

impl TerminalOutcomeDetail {
    pub const fn kind(&self) -> TerminalOutcomeKind {
        match self {
            Self::Completed { .. } => TerminalOutcomeKind::Completed,
            Self::ProviderFailure { .. } => TerminalOutcomeKind::ProviderFailure,
            Self::AuthorizationDenied { .. } => TerminalOutcomeKind::AuthorizationDenied,
            Self::UnavailableSelection { .. } => TerminalOutcomeKind::UnavailableSelection,
            Self::InvalidOutput { .. } => TerminalOutcomeKind::InvalidOutput,
            Self::Cancelled { .. } => TerminalOutcomeKind::Cancelled,
            Self::TimedOut { .. } => TerminalOutcomeKind::TimedOut,
        }
    }
}

/// Validation errors returned when a terminal outcome violates R003 no-substitution rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutcomeValidationError {
    MissingActualHarnessForCompletedRun,
    MissingActualModelForCompletedRun,
    SilentHarnessSubstitution {
        selected: HarnessId,
        actual: HarnessId,
    },
    SilentHarnessVersionSubstitution {
        selected: HarnessVersion,
        actual: HarnessVersion,
    },
    SilentModelSubstitution {
        selected: ModelSelection,
        actual: ModelSelection,
    },
}

impl fmt::Display for OutcomeValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingActualHarnessForCompletedRun => {
                f.write_str("completed run must record actual harness id and version")
            }
            Self::MissingActualModelForCompletedRun => {
                f.write_str("completed run must record actual model selection")
            }
            Self::SilentHarnessSubstitution { selected, actual } => write!(
                f,
                "silent harness substitution detected: selected {selected}, actual {actual}"
            ),
            Self::SilentHarnessVersionSubstitution { selected, actual } => write!(
                f,
                "silent harness version substitution detected: selected {selected}, actual {actual}"
            ),
            Self::SilentModelSubstitution { selected, actual } => write!(
                f,
                "silent model substitution detected: selected {}:{}, actual {}:{}",
                selected.provider_alias(),
                selected.model_id(),
                actual.provider_alias(),
                actual.model_id()
            ),
        }
    }
}

impl std::error::Error for OutcomeValidationError {}

/// Typed terminal outcome returned by every [`crate::harness::HarnessAdapter`] run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessTerminalOutcome {
    pub run_id: BotRunId,
    pub execution_generation: ExecutionGeneration,
    pub versions: RunVersionRecord,
    pub usage: BudgetUsage,
    pub detail: TerminalOutcomeDetail,
}

impl HarnessTerminalOutcome {
    pub const fn kind(&self) -> TerminalOutcomeKind {
        self.detail.kind()
    }

    pub const fn to_bot_run_state(&self) -> BotRunState {
        self.kind().to_bot_run_state()
    }

    /// Verifies R003: an unavailable selection must never be satisfied by silently
    /// substituting a different harness, harness version, or model.
    pub fn validate_no_silent_substitution(&self) -> Result<(), OutcomeValidationError> {
        if let Some(actual_id) = &self.versions.actual_harness_id {
            if actual_id != &self.versions.selected_harness_id {
                return Err(OutcomeValidationError::SilentHarnessSubstitution {
                    selected: self.versions.selected_harness_id.clone(),
                    actual: actual_id.clone(),
                });
            }
        }
        if let Some(actual_version) = &self.versions.actual_harness_version {
            if actual_version != &self.versions.selected_harness_version {
                return Err(OutcomeValidationError::SilentHarnessVersionSubstitution {
                    selected: self.versions.selected_harness_version.clone(),
                    actual: actual_version.clone(),
                });
            }
        }
        if let Some(actual_model) = &self.versions.actual_model {
            if actual_model != &self.versions.selected_model {
                return Err(OutcomeValidationError::SilentModelSubstitution {
                    selected: self.versions.selected_model.clone(),
                    actual: actual_model.clone(),
                });
            }
        }
        if matches!(self.detail, TerminalOutcomeDetail::Completed { .. }) {
            if self.versions.actual_harness_id.is_none()
                || self.versions.actual_harness_version.is_none()
            {
                return Err(OutcomeValidationError::MissingActualHarnessForCompletedRun);
            }
            if self.versions.actual_model.is_none() {
                return Err(OutcomeValidationError::MissingActualModelForCompletedRun);
            }
        }
        Ok(())
    }
}

/// Sender half for resolving a run's [`HarnessTerminalOutcome`].
#[derive(Debug)]
pub struct HarnessOutcomeSender {
    tx: oneshot::Sender<HarnessTerminalOutcome>,
}

impl HarnessOutcomeSender {
    pub fn send(self, outcome: HarnessTerminalOutcome) -> Result<(), Box<HarnessTerminalOutcome>> {
        self.tx.send(outcome).map_err(Box::new)
    }
}

/// Receiver handle awaiting a run's typed [`HarnessTerminalOutcome`].
#[derive(Debug)]
pub struct HarnessOutcomeHandle {
    run_id: BotRunId,
    execution_generation: ExecutionGeneration,
    versions: RunVersionRecord,
    rx: oneshot::Receiver<HarnessTerminalOutcome>,
}

impl HarnessOutcomeHandle {
    /// Awaits the terminal outcome, converting a dropped adapter task into an
    /// explicit [`TerminalOutcomeDetail::ProviderFailure`] rather than panicking.
    pub async fn wait(self) -> HarnessTerminalOutcome {
        match self.rx.await {
            Ok(outcome) => outcome,
            Err(_) => HarnessTerminalOutcome {
                run_id: self.run_id,
                execution_generation: self.execution_generation,
                versions: self.versions,
                usage: BudgetUsage::default(),
                detail: TerminalOutcomeDetail::ProviderFailure {
                    code: "outcome_channel_dropped".to_owned(),
                    message: "harness execution ended without emitting a terminal outcome"
                        .to_owned(),
                    retryable: false,
                },
            },
        }
    }
}

/// Creates a paired sender/receiver for a single run's terminal outcome.
pub fn outcome_channel(
    run_id: BotRunId,
    execution_generation: ExecutionGeneration,
    fallback_versions: RunVersionRecord,
) -> (HarnessOutcomeSender, HarnessOutcomeHandle) {
    let (tx, rx) = oneshot::channel();
    (
        HarnessOutcomeSender { tx },
        HarnessOutcomeHandle {
            run_id,
            execution_generation,
            versions: fallback_versions,
            rx,
        },
    )
}
