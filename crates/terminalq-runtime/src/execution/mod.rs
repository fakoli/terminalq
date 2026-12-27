//! Grounded output validation, strict/permissive completion policy, and
//! integrated end-to-end `RunExecutor` pipeline wiring `ContextAssembler`,
//! `HarnessAdapter`, `ToolBroker`, `ContainerWorkerBackend`, `ApprovalStore`,
//! `BotRunStore`, `ToolCallStore`, and `RuntimeAuditStore` with monotonic
//! `execution_generation` fencing and scoped cancellation (R011, R015, R016, R017).

#![forbid(unsafe_code)]

pub mod completion_policy;
pub mod output_validator;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use chrono::DateTime;
use terminalq_domain::approval::{
    ApprovalError, ApprovalId, ApprovalInvocation, ApprovalStatus, DisclosureAudience,
};
use terminalq_domain::bot::{
    BotDefinition, BotId, BotOutputType, DisclosureAuthorization, HarnessId, ProcessingDestination,
    RoomBotGrants,
};
use terminalq_domain::bot_run::{
    BotRunError, BotRunId, BotRunState, BudgetDimension, BudgetUsage, CancellationScope,
    ExecutionGeneration, TurnBudget, TurnId,
};
use terminalq_domain::identity::{Principal, PrincipalId};
use terminalq_domain::ids::{EventId, Revision};
use terminalq_domain::membership::RoomMember;
use terminalq_domain::memory::RoomMemoryCapturePolicy;
use terminalq_domain::policy::{PrincipalRole, RoomPolicyContext};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_domain::room_policy::RoomStatus;
use terminalq_store::approvals::{
    ApprovalRejectionReason, ApprovalStore, ApprovalStoreError, ConsumeApprovalCommand,
    VerifyApprovalCommand,
};
use terminalq_store::bot_runs::{
    AcquireLeaseCommand, BotRunRecord, BotRunStore, BotRunStoreError, CancelRunsReceipt,
    CancelScopeCommand, CompletionOutcome, ConsumeRunBudgetCommand, EventCauseKind,
    RecordFencedOutputCommand, ReleaseLeaseCommand, TransitionBotRunCommand,
};
use terminalq_store::runtime_audit::{
    RecordRuntimeAuditCommand, RuntimeAuditActionKind, RuntimeAuditStore, RuntimeAuditStoreError,
    RuntimePolicyDecision, sanitize_audit_summary,
};
use terminalq_store::runtime_bots::RuntimeConflictCode;
use terminalq_store::tool_calls::{
    CalculationLineageRecord, CreateToolCallCommand, ToolCallCostSummaryRecord,
    ToolCallReceiptRecord, ToolCallStatus as StoreToolCallStatus, ToolCallStore,
    ToolCallStoreError, TransitionToolCallCommand, WorkerIsolationReceiptRecord,
};

use crate::context::fence::{
    FencedEvidenceInput, UntrustedEvidenceKind, fence_untrusted_evidence, verify_prompt_fencing,
};
use crate::context::truncation::{
    estimate_quarter_tokens, estimate_tokens, truncate_fenced_block_to_budget,
};
use crate::context::{
    AssembledContext, ContextAssembler, ContextAssemblyError, ContextAssemblyRequest,
    ContextTruncationReceipt, DelegationContext, RoomArtifactInput, RoomMessageInput,
    SupplementalEvidenceInput, ToolEvidenceInput,
};
use crate::harness::{
    DEFAULT_MAX_PROMPT_BYTES, ExecutionRestrictions, HarnessAdapter, HarnessCancelHandle,
    HarnessExecutionRequest, HarnessStartError, NormalizedHarnessEvent, RestrictionViolation,
    TerminalOutcomeDetail, estimate_chat_prompt_tokens,
};
use crate::tools::authority::{
    ApprovalVerificationError, ApprovalVerifier, EvidenceStatusResolver, VerifiedApproval,
};
use crate::tools::broker::{
    AuthoritySnapshotProvider, BrokerExecutionOutcome, ProposedToolInvocation, ToolBroker,
    ToolCallStatus as BrokerToolStatus,
};
use crate::tools::evidence::{CalculationLineage, EvidenceEnvelope, ExecutionMode};
use crate::tools::manifest::ToolManifestRegistry;
use crate::tools::worker_isolation::WorkerCancellationToken;

pub use completion_policy::{
    CompletionDecision, CompletionPolicy, CompletionPolicyConfig, EvidenceFreshnessLabel,
    ExecutionPlan, PartialCoverageReport, PlannedSource, RoomCompletionProfile, RunTerminalFailure,
    SourceCoverageGap, SourceOutcome,
};
pub use output_validator::{
    AuthorizedEvidence, ConflictRecord, DEFAULT_MAX_CORRECTION_RETRIES, DISSENT_PREFIX,
    DissentLinkDraft, GroundingContext, InterpretationNote, KnownConflict, KnownContribution,
    MAX_CALLSIGN_CHARS, MAX_CLAIM_TEXT_CHARS, MAX_CORRECTION_RETRIES,
    MAX_SAFE_CORRECTION_FEEDBACK_BYTES, NumericalClaim, ObservationClaim, OutputValidator,
    ParsedDissentLine, StructuredBotDraft, ValidatedConflict, ValidatedContribution,
    ValidatedDissentLink, ValidatedInterpretation, ValidatedNumericalValue, ValidatedObservation,
    ValidationAttemptOutcome, ValidationFailure, ValidationIssue, ValidationIssueCode,
    ValidationPolicy, is_valid_callsign, parse_structured_dissent_line, parse_structured_draft,
};

/// Maximum total UTF-8 bytes allowed for a fenced validation-retry block
/// appended to a retry prompt.
pub const MAX_VALIDATION_RETRY_BLOCK_BYTES: usize = 2_048;

/// Minimum preserved escaped feedback bytes inside a fenced validation-retry block.
const MIN_VALIDATION_RETRY_BODY_BYTES: usize = 16;

/// Appends validation retry feedback strictly inside a budgeted, escaped
/// `<untrusted_evidence kind="validation_retry" ...>` fence and re-verifies
/// structural prompt fencing and remaining byte/token budgets before dispatch.
pub fn append_fenced_validation_retry(
    prompt_payload: &mut String,
    attempt_index: u32,
    feedback: &str,
    max_prompt_bytes: usize,
    max_prompt_tokens: u64,
) -> Result<(), RunTerminalFailure> {
    const SEPARATOR: &str = "\n\n";

    let effective_max_bytes = max_prompt_bytes.min(DEFAULT_MAX_PROMPT_BYTES);
    let max_quarter_tokens = max_prompt_tokens.saturating_mul(4);
    let base_bytes = prompt_payload.len();
    let base_quarter_tokens = estimate_quarter_tokens(prompt_payload);
    let sep_bytes = SEPARATOR.len();
    let sep_quarter_tokens = estimate_quarter_tokens(SEPARATOR);

    let overhead_bytes = base_bytes.saturating_add(sep_bytes);
    let overhead_quarter_tokens = base_quarter_tokens.saturating_add(sep_quarter_tokens);
    if overhead_bytes >= effective_max_bytes || overhead_quarter_tokens >= max_quarter_tokens {
        return Err(RunTerminalFailure::AuthorizationDenied {
            code: "budget_exceeded".to_owned(),
            detail: "remaining prompt budget exhausted before fenced validation retry".to_owned(),
        });
    }

    let avail_bytes = (effective_max_bytes - overhead_bytes).min(MAX_VALIDATION_RETRY_BLOCK_BYTES);
    let avail_quarter_tokens = max_quarter_tokens - overhead_quarter_tokens;

    let input = FencedEvidenceInput {
        ref_id: format!("validation_retry:attempt_{attempt_index}"),
        kind: UntrustedEvidenceKind::ValidationRetry,
        metadata: BTreeMap::from([
            ("attempt".to_owned(), attempt_index.to_string()),
            ("section".to_owned(), "validation_retry".to_owned()),
        ]),
        body: feedback.to_owned(),
    };

    let full_block = fence_untrusted_evidence(&input).map_err(|err| {
        RunTerminalFailure::AuthorizationDenied {
            code: "prompt_fencing_failed".to_owned(),
            detail: err.to_string(),
        }
    })?;

    let (fenced_block, _) = truncate_fenced_block_to_budget(
        &full_block,
        avail_bytes,
        avail_quarter_tokens,
        MIN_VALIDATION_RETRY_BODY_BYTES,
    )
    .ok_or_else(|| RunTerminalFailure::AuthorizationDenied {
        code: "budget_exceeded".to_owned(),
        detail: "fenced validation retry exceeds remaining prompt byte or token budget".to_owned(),
    })?;

    let mut candidate =
        String::with_capacity(overhead_bytes.saturating_add(fenced_block.rendered.len()));
    candidate.push_str(prompt_payload);
    candidate.push_str(SEPARATOR);
    candidate.push_str(&fenced_block.rendered);

    if candidate.len() > effective_max_bytes || estimate_tokens(&candidate) > max_prompt_tokens {
        return Err(RunTerminalFailure::AuthorizationDenied {
            code: "budget_exceeded".to_owned(),
            detail: "fenced validation retry exceeded prompt budget bounds".to_owned(),
        });
    }

    verify_prompt_fencing(&candidate).map_err(|err| RunTerminalFailure::AuthorizationDenied {
        code: "prompt_fencing_failed".to_owned(),
        detail: err.to_string(),
    })?;

    *prompt_payload = candidate;
    Ok(())
}

// ---------------------------------------------------------------------------
// Store-Backed ApprovalVerifier Adapter (SQLite BEGIN IMMEDIATE single-use)
// ---------------------------------------------------------------------------

/// Synchronous [`ApprovalVerifier`] adapter delegating directly to the durable
/// SQLite [`ApprovalStore`] (enforcing `BEGIN IMMEDIATE` single-use allowance
/// consumption, policy revision binding, and owner/bot invariants).
///
/// Must be invoked from a blocking thread (`tokio::task::spawn_blocking`) when
/// running inside a Tokio async runtime.
#[derive(Debug, Clone)]
pub struct StoreApprovalVerifier {
    store: ApprovalStore,
    handle: tokio::runtime::Handle,
    expected_execution_generation: Option<ExecutionGeneration>,
    expected_service_binding_id: Option<String>,
}

impl StoreApprovalVerifier {
    pub fn new(store: ApprovalStore, handle: tokio::runtime::Handle) -> Self {
        Self {
            store,
            handle,
            expected_execution_generation: None,
            expected_service_binding_id: None,
        }
    }

    pub const fn with_execution_generation(mut self, generation: ExecutionGeneration) -> Self {
        self.expected_execution_generation = Some(generation);
        self
    }

    pub fn with_service_binding_id(mut self, binding_id: impl Into<String>) -> Self {
        self.expected_service_binding_id = Some(binding_id.into());
        self
    }
}

impl ApprovalVerifier for StoreApprovalVerifier {
    fn verify_approval(
        &self,
        approval_id: &ApprovalId,
        invocation: &ApprovalInvocation,
        expected_owner: &PrincipalId,
    ) -> Result<VerifiedApproval, ApprovalVerificationError> {
        let occurred_at = epoch_ms_to_rfc3339(invocation.invoked_at_epoch_ms).ok_or_else(|| {
            ApprovalVerificationError::VerifierUnavailable {
                reason: "invalid invocation timestamp".to_owned(),
            }
        })?;
        let cmd = VerifyApprovalCommand {
            approval_id: approval_id.clone(),
            invocation: invocation.clone(),
            expected_owner: expected_owner.clone(),
            expected_execution_generation: self.expected_execution_generation,
            expected_service_binding_id: self.expected_service_binding_id.clone(),
            occurred_at,
        };
        self.handle
            .block_on(self.store.verify_approval(cmd))
            .map(map_verified_approval_record)
            .map_err(|err| map_approval_store_error(approval_id, err))
    }

    fn verify_and_consume_approval(
        &self,
        approval_id: &ApprovalId,
        invocation: &ApprovalInvocation,
        expected_owner: &PrincipalId,
    ) -> Result<VerifiedApproval, ApprovalVerificationError> {
        let occurred_at = epoch_ms_to_rfc3339(invocation.invoked_at_epoch_ms).ok_or_else(|| {
            ApprovalVerificationError::VerifierUnavailable {
                reason: "invalid invocation timestamp".to_owned(),
            }
        })?;
        let cmd = ConsumeApprovalCommand {
            approval_id: approval_id.clone(),
            invocation: invocation.clone(),
            expected_owner: expected_owner.clone(),
            expected_execution_generation: self.expected_execution_generation,
            expected_service_binding_id: self.expected_service_binding_id.clone(),
            occurred_at,
        };
        self.handle
            .block_on(self.store.verify_and_consume_approval(cmd))
            .map(map_verified_approval_record)
            .map_err(|err| map_approval_store_error(approval_id, err))
    }
}

fn map_verified_approval_record(
    record: terminalq_store::approvals::VerifiedApprovalRecord,
) -> VerifiedApproval {
    VerifiedApproval {
        approval_id: record.approval_id,
        authorizer_principal_id: record.authorizer_principal_id,
        status: record.status,
        disclosure_audience: record.disclosure_audience,
        granted_scopes: None,
        policy_revision: record.policy_revision,
        consumed: record.consumed,
    }
}

fn map_approval_store_error(
    approval_id: &ApprovalId,
    err: ApprovalStoreError,
) -> ApprovalVerificationError {
    match err {
        ApprovalStoreError::NotFound(_) => ApprovalVerificationError::NotFound {
            approval_id: approval_id.clone(),
        },
        ApprovalStoreError::Forbidden { reason, .. } => match reason {
            ApprovalRejectionReason::BotSelfApprovalForbidden => {
                ApprovalVerificationError::DomainError {
                    approval_id: approval_id.clone(),
                    error: ApprovalError::NotApproved {
                        status: ApprovalStatus::Denied,
                    },
                }
            }
            _ => ApprovalVerificationError::Revoked {
                approval_id: approval_id.clone(),
            },
        },
        ApprovalStoreError::Conflict { reason, .. } => match reason {
            ApprovalRejectionReason::AllowanceExhausted => ApprovalVerificationError::DomainError {
                approval_id: approval_id.clone(),
                error: ApprovalError::AllowanceExhausted {
                    uses_consumed: 1,
                    max_uses: 1,
                },
            },
            ApprovalRejectionReason::Expired => ApprovalVerificationError::DomainError {
                approval_id: approval_id.clone(),
                error: ApprovalError::NotApproved {
                    status: ApprovalStatus::Expired,
                },
            },
            ApprovalRejectionReason::Cancelled => ApprovalVerificationError::DomainError {
                approval_id: approval_id.clone(),
                error: ApprovalError::NotApproved {
                    status: ApprovalStatus::Cancelled,
                },
            },
            ApprovalRejectionReason::Revoked
            | ApprovalRejectionReason::MembershipRevoked
            | ApprovalRejectionReason::ServiceRevoked
            | ApprovalRejectionReason::BotDisabled => ApprovalVerificationError::Revoked {
                approval_id: approval_id.clone(),
            },
            ApprovalRejectionReason::AlreadyDenied => ApprovalVerificationError::DomainError {
                approval_id: approval_id.clone(),
                error: ApprovalError::NotApproved {
                    status: ApprovalStatus::Denied,
                },
            },
            ApprovalRejectionReason::NotPending => ApprovalVerificationError::DomainError {
                approval_id: approval_id.clone(),
                error: ApprovalError::NotApproved {
                    status: ApprovalStatus::Pending,
                },
            },
            ApprovalRejectionReason::StalePolicyRevision => {
                ApprovalVerificationError::DomainError {
                    approval_id: approval_id.clone(),
                    error: ApprovalError::PolicyRevisionMismatch {
                        expected: Revision::new(1).expect("1 is valid revision"),
                        actual: Revision::new(1).expect("1 is valid revision"),
                    },
                }
            }
            _ => ApprovalVerificationError::VerifierUnavailable {
                reason: format!("approval conflict: {reason:?}"),
            },
        },
        ApprovalStoreError::Validation(_)
        | ApprovalStoreError::Storage(_)
        | ApprovalStoreError::CorruptData(_) => ApprovalVerificationError::VerifierUnavailable {
            reason: err.to_string(),
        },
    }
}

// ---------------------------------------------------------------------------
// Active Run Cancellation Registry
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct ActiveRunEntry {
    run_id: BotRunId,
    turn_id: TurnId,
    root_run_id: BotRunId,
    room_id: RoomId,
    bot_id: BotId,
    execution_generation: ExecutionGeneration,
    cancelled: AtomicBool,
    cancel_reason: Mutex<Option<String>>,
    harness_cancel: Mutex<Option<HarnessCancelHandle>>,
    worker_cancel: WorkerCancellationToken,
}

impl ActiveRunEntry {
    fn new(
        run_id: BotRunId,
        turn_id: TurnId,
        root_run_id: BotRunId,
        room_id: RoomId,
        bot_id: BotId,
        execution_generation: ExecutionGeneration,
        worker_cancel: WorkerCancellationToken,
    ) -> Self {
        Self {
            run_id,
            turn_id,
            root_run_id,
            room_id,
            bot_id,
            execution_generation,
            cancelled: AtomicBool::new(false),
            cancel_reason: Mutex::new(None),
            harness_cancel: Mutex::new(None),
            worker_cancel,
        }
    }

    fn matches_scope(&self, scope: &CancellationScope) -> bool {
        match scope {
            CancellationScope::Run(run_id) => &self.run_id == run_id,
            CancellationScope::Branch { root_run_id } => &self.root_run_id == root_run_id,
            CancellationScope::Bot { room_id, bot_id } => {
                &self.room_id == room_id && &self.bot_id == bot_id
            }
            CancellationScope::Turn(turn_id) => &self.turn_id == turn_id,
        }
    }

    fn signal_cancel(&self, reason: &str) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Ok(mut slot) = self.cancel_reason.lock() {
            if slot.is_none() {
                *slot = Some(reason.to_owned());
            }
        }
        self.worker_cancel.cancel();
        if let Ok(guard) = self.harness_cancel.lock() {
            if let Some(handle) = guard.as_ref() {
                handle.cancel(reason);
            }
        }
    }

    fn bind_harness_cancel(&self, handle: HarnessCancelHandle) {
        // Store the handle while holding `harness_cancel` BEFORE checking
        // `self.cancelled` so a concurrent `signal_cancel` (which sets
        // `self.cancelled = true` before locking `harness_cancel`) can never
        // miss the newly bound handle.
        let cancel_now = if let Ok(mut guard) = self.harness_cancel.lock() {
            *guard = Some(handle.clone());
            self.cancelled.load(Ordering::SeqCst)
        } else {
            self.cancelled.load(Ordering::SeqCst)
        };
        if cancel_now {
            let reason = self
                .cancel_reason
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .unwrap_or_else(|| "cancelled".to_owned());
            handle.cancel(reason);
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst) || self.worker_cancel.is_cancelled()
    }

    fn cancellation_reason(&self) -> String {
        self.cancel_reason
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_else(|| "cancelled_by_scope".to_owned())
    }
}

#[derive(Debug, Default)]
struct ActiveRunRegistry {
    runs: Mutex<BTreeMap<BotRunId, Arc<ActiveRunEntry>>>,
}

impl ActiveRunRegistry {
    fn register(&self, entry: Arc<ActiveRunEntry>) {
        if let Ok(mut map) = self.runs.lock() {
            map.insert(entry.run_id.clone(), entry);
        }
    }

    fn deregister(&self, run_id: &BotRunId, generation: ExecutionGeneration) {
        if let Ok(mut map) = self.runs.lock() {
            if map
                .get(run_id)
                .is_some_and(|e| e.execution_generation == generation)
            {
                map.remove(run_id);
            }
        }
    }

    fn signal_scope(&self, scope: &CancellationScope, reason: &str) -> Vec<BotRunId> {
        let matched: Vec<Arc<ActiveRunEntry>> = self
            .runs
            .lock()
            .map(|map| {
                map.values()
                    .filter(|entry| entry.matches_scope(scope))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let mut ids = Vec::with_capacity(matched.len());
        for entry in matched {
            entry.signal_cancel(reason);
            ids.push(entry.run_id.clone());
        }
        ids
    }
}

struct ActiveRunGuard {
    registry: Arc<ActiveRunRegistry>,
    run_id: BotRunId,
    generation: ExecutionGeneration,
}

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        self.registry.deregister(&self.run_id, self.generation);
    }
}

// ---------------------------------------------------------------------------
// Store Bundle & Request / Result Types
// ---------------------------------------------------------------------------

/// Durable SQLite store bundle wired into [`RunExecutor`].
#[derive(Debug, Clone)]
pub struct RunExecutionStores {
    pub bot_runs: BotRunStore,
    pub tool_calls: ToolCallStore,
    pub approvals: ApprovalStore,
    pub audit: RuntimeAuditStore,
}

impl RunExecutionStores {
    pub fn new(
        bot_runs: BotRunStore,
        tool_calls: ToolCallStore,
        approvals: ApprovalStore,
        audit: RuntimeAuditStore,
    ) -> Self {
        Self {
            bot_runs,
            tool_calls,
            approvals,
            audit,
        }
    }
}

/// One brokered tool invocation scheduled inside a [`RunExecutionRequest`].
pub struct PlannedToolStep {
    pub source_id: String,
    pub proposal: ProposedToolInvocation,
    pub target_disclosure_audience: DisclosureAudience,
    pub disclosure_approval_id: Option<ApprovalId>,
    pub snapshots: Arc<dyn AuthoritySnapshotProvider>,
    pub isolation_receipt: WorkerIsolationReceiptRecord,
    pub cost_summary: ToolCallCostSummaryRecord,
    pub dispatch_at: String,
    pub dispatch_at_epoch_ms: u64,
    pub disclose_at: String,
    pub disclose_at_epoch_ms: u64,
}

/// Full deterministic input packet for executing one durable `BotRun` end-to-end.
pub struct RunExecutionRequest {
    pub run_id: BotRunId,
    pub turn_id: TurnId,
    pub root_run_id: BotRunId,
    pub execution_generation: ExecutionGeneration,
    pub lease_owner: String,
    pub lease_acquired_at: String,
    pub lease_expires_at: String,
    pub completed_at: String,
    pub room_id: RoomId,
    pub room_status: RoomStatus,
    pub input_cutoff_seq: u64,
    pub policy_revision: Revision,
    pub enqueued_revocation_epoch: u64,
    pub initiating_user: Principal,
    pub initiating_session_id: String,
    pub initiating_role: PrincipalRole,
    pub initiating_member: RoomMember,
    pub acting_bot_principal: Principal,
    pub bot_member: RoomMember,
    pub bot_definition: BotDefinition,
    pub room_bot_grants: RoomBotGrants,
    pub room_context: RoomPolicyContext,
    pub room_capture_policy: Option<RoomMemoryCapturePolicy>,
    pub requested_destination: Option<ProcessingDestination>,
    pub disclosure_authorization: Option<DisclosureAuthorization>,
    pub disclosure_data_scope: Option<String>,
    pub target_audience: DisclosureAudience,
    pub restrictions: ExecutionRestrictions,
    pub expected_output_type: BotOutputType,
    pub budget: TurnBudget,
    pub byte_budget_override: Option<usize>,
    pub allow_partial_truncation: bool,
    pub max_memory_items: usize,
    pub delegation: Option<DelegationContext>,
    pub messages: Vec<RoomMessageInput>,
    pub artifacts: Vec<RoomArtifactInput>,
    pub preloaded_tool_evidence: Vec<ToolEvidenceInput>,
    pub supplemental_evidence: Vec<SupplementalEvidenceInput>,
    pub planned_tools: Vec<PlannedToolStep>,
    /// Pre-observed source outcomes (e.g. from external/prior sources or simulated
    /// timeouts/stale caches evaluated by [`CompletionPolicy`]).
    pub pre_observed_sources: BTreeMap<String, SourceOutcome>,
    /// Pre-authorized evidence envelopes already available to the bot run.
    pub pre_authorized_evidence: Vec<AuthorizedEvidence>,
    pub known_contributions: Vec<KnownContribution>,
    pub required_conflicts: Vec<KnownConflict>,
    pub required_dissent_contribution_ids: BTreeSet<String>,
    pub execution_plan: ExecutionPlan,
    pub synthesis_completed: bool,
    pub contribution_id: ResourceId,
    pub worker_cancel_token: Option<WorkerCancellationToken>,
}

/// Complete deterministic outcome returned by [`RunExecutor::execute_run`].
#[derive(Debug)]
pub struct RunExecutionResult {
    pub run: BotRunRecord,
    pub terminal_event_id: Option<EventId>,
    pub context_receipt: Option<ContextTruncationReceipt>,
    pub harness_events: Vec<NormalizedHarnessEvent>,
    pub tool_receipts: Vec<ToolCallReceiptRecord>,
    pub disclosed_envelopes: Vec<EvidenceEnvelope>,
    pub validated_contribution: Option<ValidatedContribution>,
    pub validation_attempts: u32,
    pub completion: CompletionDecision,
    pub audit_event_ids: Vec<String>,
}

/// Errors returned when durable store coordination or generation fencing rejects execution.
#[derive(Debug)]
pub enum RunExecutionError {
    StaleExecutionGeneration {
        run_id: BotRunId,
        expected: ExecutionGeneration,
        detail: String,
    },
    BotRunStore(BotRunStoreError),
    ToolCallStore(ToolCallStoreError),
    AuditStore(RuntimeAuditStoreError),
    InvalidTimestamp {
        field: &'static str,
        value: String,
    },
    RestrictionVerification(RestrictionViolation),
}

impl fmt::Display for RunExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaleExecutionGeneration {
                run_id,
                expected,
                detail,
            } => write!(
                f,
                "stale execution generation {expected} for run {run_id}: {detail}"
            ),
            Self::BotRunStore(err) => err.fmt(f),
            Self::ToolCallStore(err) => err.fmt(f),
            Self::AuditStore(err) => err.fmt(f),
            Self::InvalidTimestamp { field, value } => {
                write!(f, "invalid UTC timestamp in {field}: {value:?}")
            }
            Self::RestrictionVerification(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for RunExecutionError {}

impl From<BotRunStoreError> for RunExecutionError {
    fn from(value: BotRunStoreError) -> Self {
        Self::BotRunStore(value)
    }
}

impl From<ToolCallStoreError> for RunExecutionError {
    fn from(value: ToolCallStoreError) -> Self {
        Self::ToolCallStore(value)
    }
}

impl From<RuntimeAuditStoreError> for RunExecutionError {
    fn from(value: RuntimeAuditStoreError) -> Self {
        Self::AuditStore(value)
    }
}

// ---------------------------------------------------------------------------
// Integrated RunExecutor
// ---------------------------------------------------------------------------

/// End-to-end grounded execution pipeline wiring context assembly, harness
/// execution, centralized tool brokering (with container worker isolation and
/// durable single-use approvals), grounded output validation with bounded
/// repair retries, strict/permissive completion policy, redacted audit logging,
/// monotonic `execution_generation` fencing, and scoped cancellation.
pub struct RunExecutor {
    context_assembler: Arc<ContextAssembler>,
    tool_registry: Arc<RwLock<ToolManifestRegistry>>,
    tool_broker: Arc<ToolBroker>,
    harness: Arc<dyn HarnessAdapter>,
    validator: OutputValidator,
    completion_policy: CompletionPolicy,
    stores: RunExecutionStores,
    evidence_status_resolver: Option<Arc<dyn EvidenceStatusResolver>>,
    active_runs: Arc<ActiveRunRegistry>,
}

impl RunExecutor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        context_assembler: Arc<ContextAssembler>,
        tool_registry: Arc<RwLock<ToolManifestRegistry>>,
        tool_broker: Arc<ToolBroker>,
        harness: Arc<dyn HarnessAdapter>,
        validator: OutputValidator,
        completion_policy: CompletionPolicy,
        stores: RunExecutionStores,
    ) -> Self {
        Self {
            context_assembler,
            tool_registry,
            tool_broker,
            harness,
            validator,
            completion_policy,
            stores,
            evidence_status_resolver: None,
            active_runs: Arc::new(ActiveRunRegistry::default()),
        }
    }

    pub fn with_evidence_status_resolver(
        mut self,
        resolver: Arc<dyn EvidenceStatusResolver>,
    ) -> Self {
        self.evidence_status_resolver = Some(resolver);
        self
    }

    pub fn stores(&self) -> &RunExecutionStores {
        &self.stores
    }

    /// Propagates scoped cancellation across durable SQLite runs, pending
    /// approvals, and active tool calls AND active in-flight harness/worker
    /// handles without disrupting unrelated branches, bots or turns.
    pub async fn cancel_scope(
        &self,
        cmd: CancelScopeCommand,
    ) -> Result<CancelRunsReceipt, RunExecutionError> {
        let scope = cmd.scope.clone();
        let reason = cmd
            .failure_detail
            .clone()
            .unwrap_or_else(|| "cancelled_by_scope".to_owned());
        // Persist durable cancellation first so waking in-flight workers observe
        // the committed `Cancelled` state without racing a stale transition.
        let receipt = self.stores.bot_runs.cancel_scope(cmd).await?;
        let _signalled = self.active_runs.signal_scope(&scope, &reason);
        Ok(receipt)
    }

    /// Executes one durable `BotRun` end-to-end with generation fencing,
    /// budget enforcement, tool brokering, grounded output validation, bounded
    /// correction retries, completion policy evaluation, and redacted audits.
    pub async fn execute_run(
        &self,
        request: RunExecutionRequest,
    ) -> Result<RunExecutionResult, RunExecutionError> {
        let now_dt = DateTime::parse_from_rfc3339(&request.lease_acquired_at)
            .map_err(|_| RunExecutionError::InvalidTimestamp {
                field: "lease_acquired_at",
                value: request.lease_acquired_at.clone(),
            })?
            .with_timezone(&chrono::Utc);

        // 1. Acquire durable lease fenced to `expected_generation`.
        let lease = self
            .stores
            .bot_runs
            .acquire_lease(AcquireLeaseCommand {
                run_id: request.run_id.clone(),
                lease_owner: request.lease_owner.clone(),
                expected_generation: Some(request.execution_generation),
                take_over_expired: false,
                now: request.lease_acquired_at.clone(),
                expires_at: request.lease_expires_at.clone(),
            })
            .await
            .map_err(|err| {
                map_generation_conflict(&request.run_id, request.execution_generation, err)
            })?;

        let worker_cancel = request.worker_cancel_token.clone().unwrap_or_default();
        let active_entry = Arc::new(ActiveRunEntry::new(
            request.run_id.clone(),
            request.turn_id.clone(),
            request.root_run_id.clone(),
            request.room_id.clone(),
            request.bot_definition.bot_id().clone(),
            lease.execution_generation,
            worker_cancel,
        ));
        self.active_runs.register(Arc::clone(&active_entry));
        let _active_guard = ActiveRunGuard {
            registry: Arc::clone(&self.active_runs),
            run_id: request.run_id.clone(),
            generation: lease.execution_generation,
        };

        let mut audit_event_ids = Vec::new();
        let mut harness_events = Vec::new();
        let mut tool_receipts = Vec::new();
        let mut disclosed_envelopes = Vec::new();
        let mut observed_sources = request.pre_observed_sources.clone();
        let mut cumulative_usage = BudgetUsage::default();
        let mut validation_attempts = 0u32;

        // 2. Transition `Queued -> Running` with generation & lease fencing.
        let running_receipt = self
            .stores
            .bot_runs
            .transition_run(TransitionBotRunCommand {
                run_id: request.run_id.clone(),
                target_state: BotRunState::Running,
                expected_generation: request.execution_generation,
                expected_revision: None,
                lease_owner: Some(request.lease_owner.clone()),
                budget_usage: BudgetUsage::default(),
                actual_harness_id: None,
                actual_model_id: None,
                context_receipt_json: None,
                contribution_id: None,
                completion_outcome: None,
                failure_code: None,
                failure_detail: None,
                has_uncertain_external_effect: None,
                actor_principal_id: Some(request.initiating_user.id().clone()),
                cause_kind: EventCauseKind::System,
                occurred_at: request.lease_acquired_at.clone(),
            })
            .await
            .map_err(|err| {
                map_generation_conflict(&request.run_id, request.execution_generation, err)
            })?;

        let mut remaining_tool_calls = running_receipt.run.budget.remaining_tool_calls;

        // 3. Build GroundingContext populated with pre-authorized evidence and known contributions.
        let mut grounding = GroundingContext::new(
            request.room_id.clone(),
            request.run_id.clone(),
            request.bot_definition.bot_id().clone(),
            request.bot_definition.version(),
            request.execution_generation,
            request.target_audience.clone(),
        );
        for ev in &request.pre_authorized_evidence {
            grounding.add_evidence(ev.clone());
        }
        for contrib in &request.known_contributions {
            grounding = grounding.with_known_contribution(contrib.clone());
        }
        for conflict in &request.required_conflicts {
            grounding = grounding.with_required_conflict(conflict.clone());
        }
        for req_dissent in &request.required_dissent_contribution_ids {
            grounding = grounding.with_required_dissent(req_dissent.clone());
        }

        // 4. Execute planned brokered tool steps with pre-execution + pre-disclosure checks.
        let mut assembled_tool_evidence = request.preloaded_tool_evidence.clone();
        let mut terminal_failure: Option<RunTerminalFailure> = None;

        for (step_idx, step) in request.planned_tools.iter().enumerate() {
            if active_entry.is_cancelled() || self.is_run_cancelled_or_stale(&request).await? {
                terminal_failure = Some(RunTerminalFailure::Cancelled {
                    reason: active_entry.cancellation_reason(),
                });
                break;
            }
            if remaining_tool_calls == 0 {
                observed_sources.insert(
                    step.source_id.clone(),
                    SourceOutcome::Failed {
                        reason_code: "tool_call_budget_exceeded".to_owned(),
                        detail: "turn remaining_tool_calls budget exhausted".to_owned(),
                    },
                );
                terminal_failure = Some(RunTerminalFailure::AuthorizationDenied {
                    code: "budget_exceeded".to_owned(),
                    detail: "remaining_tool_calls budget exhausted before tool dispatch".to_owned(),
                });
                break;
            }

            let broker = Arc::clone(&self.tool_broker);
            let proposal = step.proposal.clone();
            let target_audience = step.target_disclosure_audience.clone();
            let disclosure_approval_id = step.disclosure_approval_id.clone();
            let snapshots = Arc::clone(&step.snapshots);
            let dispatch_at = step.dispatch_at.clone();
            let dispatch_at_epoch_ms = step.dispatch_at_epoch_ms;
            let disclose_at = step.disclose_at.clone();
            let disclose_at_epoch_ms = step.disclose_at_epoch_ms;

            let broker_outcome = tokio::task::spawn_blocking(move || {
                broker.execute_and_disclose(
                    proposal,
                    target_audience,
                    disclosure_approval_id,
                    snapshots.as_ref(),
                    &dispatch_at,
                    dispatch_at_epoch_ms,
                    &disclose_at,
                    disclose_at_epoch_ms,
                )
            })
            .await
            .map_err(|_| {
                RunExecutionError::BotRunStore(BotRunStoreError::CorruptData(
                    "tool broker worker task panicked",
                ))
            })?;

            let persisted_receipt = self
                .persist_broker_outcome(&request, step, &broker_outcome)
                .await?;
            tool_receipts.push(persisted_receipt);

            // Deduct 1 tool call from durable turn budget (ignoring stale/cancelled race).
            remaining_tool_calls = remaining_tool_calls.saturating_sub(1);
            let tool_step_usage = BudgetUsage {
                elapsed_ms: step.cost_summary.duration_ms,
                tokens_used: step.cost_summary.tokens_used,
                tool_calls_used: 1,
            };
            cumulative_usage.elapsed_ms = cumulative_usage
                .elapsed_ms
                .saturating_add(tool_step_usage.elapsed_ms);
            cumulative_usage.tokens_used = cumulative_usage
                .tokens_used
                .saturating_add(tool_step_usage.tokens_used);
            cumulative_usage.tool_calls_used = cumulative_usage.tool_calls_used.saturating_add(1);

            let _ = self
                .stores
                .bot_runs
                .consume_budget(ConsumeRunBudgetCommand {
                    run_id: request.run_id.clone(),
                    expected_generation: request.execution_generation,
                    expected_revision: None,
                    usage: tool_step_usage,
                    actor_principal_id: Some(request.initiating_user.id().clone()),
                    occurred_at: step.disclose_at.clone(),
                })
                .await;

            match broker_outcome {
                BrokerExecutionOutcome::Disclosed(disclosed) => {
                    let max_age = request
                        .execution_plan
                        .sources
                        .iter()
                        .find(|s| s.source_id == step.source_id)
                        .and_then(|s| s.max_age_secs)
                        .or(request.execution_plan.default_max_evidence_age_secs);

                    let source_outcome = SourceOutcome::from_envelope(
                        &disclosed.envelope,
                        &step.disclose_at,
                        max_age,
                    );
                    observed_sources.insert(step.source_id.clone(), source_outcome);

                    // Preserve the exact audience verified by `ToolBroker::authorize_disclosure`
                    // rather than relabeling to `request.target_audience`, so `OutputValidator`
                    // enforces cross-room and private-owner boundaries fail-closed.
                    let disclosed_audience = &disclosed.disclosure.target_audience;
                    let authorized_for_audience = disclosed_audience == &request.target_audience;
                    let auth_entry = match disclosed_audience {
                        DisclosureAudience::Room(room_id) => AuthorizedEvidence {
                            envelope: disclosed.envelope.clone(),
                            authorized_for_audience,
                            origin_room_id: Some(room_id.clone()),
                            owner_principal_id: None,
                        },
                        DisclosureAudience::PrivateOwner(owner_id) => AuthorizedEvidence {
                            envelope: disclosed.envelope.clone(),
                            authorized_for_audience,
                            origin_room_id: None,
                            owner_principal_id: Some(owner_id.clone()),
                        },
                    };
                    grounding.add_evidence(auth_entry);

                    assembled_tool_evidence.push(ToolEvidenceInput {
                        envelope: disclosed.envelope.clone(),
                        owner_principal_id: request.initiating_user.id().clone(),
                        room_id: Some(request.room_id.clone()),
                        allowed_bots: BTreeSet::from([request.bot_definition.bot_id().clone()]),
                        source_binding_id: None,
                        source_account_ref: None,
                        source_grant_id: None,
                        required_scopes: BTreeSet::new(),
                        source_disclosure_id: None,
                        expected_disclosure_content_sha256: None,
                        expected_disclosure_audience_scope: None,
                        policy_version: Some(request.policy_revision.get()),
                        mandatory_marker: None,
                        recency_seq: request
                            .input_cutoff_seq
                            .saturating_add(u64::try_from(step_idx + 1).unwrap_or(1)),
                    });
                    disclosed_envelopes.push(disclosed.envelope);
                }
                BrokerExecutionOutcome::Denied(denial) => {
                    observed_sources.insert(
                        step.source_id.clone(),
                        SourceOutcome::AuthorizationDenied {
                            reason_code: denial.kind.code().to_owned(),
                        },
                    );
                }
                BrokerExecutionOutcome::WorkerFailed { error, .. } => {
                    let outcome = if error.to_string().contains("timed_out") {
                        SourceOutcome::TimedOut {
                            budget_ms: request.budget.remaining_time_ms(),
                        }
                    } else {
                        SourceOutcome::Failed {
                            reason_code: "tool_worker_failed".to_owned(),
                            detail: sanitize_audit_summary(
                                &error.to_string(),
                                "tool_worker_failed",
                            ),
                        }
                    };
                    observed_sources.insert(step.source_id.clone(), outcome);
                }
            }
        }

        // 5. Authorized Context Assembly (`ContextAssembler`).
        let mut context_receipt: Option<ContextTruncationReceipt> = None;
        let mut context_receipt_json: Option<String> = None;
        let mut assembled_opt: Option<AssembledContext> = None;

        if terminal_failure.is_none() {
            if active_entry.is_cancelled() || self.is_run_cancelled_or_stale(&request).await? {
                terminal_failure = Some(RunTerminalFailure::Cancelled {
                    reason: active_entry.cancellation_reason(),
                });
            } else {
                let registry_snapshot = self
                    .tool_registry
                    .read()
                    .map_err(|_| {
                        RunExecutionError::BotRunStore(BotRunStoreError::CorruptData(
                            "tool manifest registry lock poisoned",
                        ))
                    })?
                    .clone();
                let ctx_req = ContextAssemblyRequest {
                    run_id: request.run_id.clone(),
                    turn_id: request.turn_id.clone(),
                    execution_generation: request.execution_generation,
                    room_id: request.room_id.clone(),
                    room_status: request.room_status,
                    input_cutoff_seq: request.input_cutoff_seq,
                    policy_revision: request.policy_revision,
                    now: now_dt,
                    enqueued_revocation_epoch: request.enqueued_revocation_epoch,
                    initiating_user: request.initiating_user.clone(),
                    initiating_session_id: request.initiating_session_id.clone(),
                    initiating_role: request.initiating_role,
                    initiating_member: &request.initiating_member,
                    acting_bot_principal: request.acting_bot_principal.clone(),
                    bot_member: &request.bot_member,
                    bot_definition: &request.bot_definition,
                    room_bot_grants: &request.room_bot_grants,
                    room_context: &request.room_context,
                    room_capture_policy: request.room_capture_policy.as_ref(),
                    requested_destination: request.requested_destination.clone(),
                    disclosure_authorization: request.disclosure_authorization.as_ref(),
                    disclosure_data_scope: request.disclosure_data_scope.as_deref(),
                    budget: request.budget,
                    byte_budget_override: request.byte_budget_override,
                    allow_partial_truncation: request.allow_partial_truncation,
                    max_memory_items: request.max_memory_items,
                    delegation: request.delegation.as_ref(),
                    messages: request.messages.clone(),
                    artifacts: request.artifacts.clone(),
                    tool_evidence: assembled_tool_evidence,
                    supplemental_evidence: request.supplemental_evidence.clone(),
                };

                match self
                    .context_assembler
                    .assemble(&registry_snapshot, &ctx_req)
                {
                    Ok(assembled) => {
                        let receipt_json = serde_json::to_string(
                            &assembled.receipt.to_openapi_json(),
                        )
                        .map_err(|_| {
                            RunExecutionError::BotRunStore(BotRunStoreError::CorruptData(
                                "serialize context_receipt_json",
                            ))
                        })?;
                        context_receipt = Some(assembled.receipt.clone());
                        context_receipt_json = Some(receipt_json);
                        assembled_opt = Some(assembled);
                    }
                    Err(err) => {
                        let audit = self
                            .append_run_audit(
                                &request,
                                RuntimeAuditActionKind::RunTransitioned,
                                RuntimePolicyDecision::FailClosed,
                                "context_assembly_denied",
                                &format!("Context assembly denied: {err}"),
                                &request.completed_at,
                            )
                            .await?;
                        audit_event_ids.push(audit);
                        terminal_failure = Some(map_context_error_to_failure(err));
                    }
                }
            }
        }

        // 6. Harness Execution + Grounded Output Validation + Policy-Bounded Correction Retries.
        let mut validated_contribution: Option<ValidatedContribution> = None;
        let mut actual_harness_id: Option<HarnessId> = None;
        let mut actual_model_id: Option<String> = None;

        if terminal_failure.is_none() {
            if let Some(assembled) = assembled_opt.as_ref() {
                // Verify adapter restrictions before delivering any context payload.
                if let Err(violation) = self.harness.verify_restrictions(&request.restrictions) {
                    let audit = self
                        .append_run_audit(
                            &request,
                            RuntimeAuditActionKind::RunTransitioned,
                            RuntimePolicyDecision::FailClosed,
                            "restriction_verification_failed",
                            &format!("Harness restriction verification failed: {violation}"),
                            &request.completed_at,
                        )
                        .await?;
                    audit_event_ids.push(audit);
                    terminal_failure = Some(RunTerminalFailure::AuthorizationDenied {
                        code: "restriction_verification_failed".to_owned(),
                        detail: violation.to_string(),
                    });
                } else {
                    let max_retries = self.validator.policy().max_correction_retries;
                    let mut correction_feedback: Option<String> = None;

                    for attempt_index in 0..=max_retries {
                        if active_entry.is_cancelled()
                            || self.is_run_cancelled_or_stale(&request).await?
                        {
                            terminal_failure = Some(RunTerminalFailure::Cancelled {
                                reason: active_entry.cancellation_reason(),
                            });
                            break;
                        }

                        // Enforce turn token, time, and tool-call budgets before each attempt
                        // and subtract cumulative usage from `effective_budget` before dispatch.
                        let effective_budget = assembled.effective_budget;
                        let remaining_budget = match effective_budget.consume(cumulative_usage) {
                            Ok(budget) => budget,
                            Err(BotRunError::BudgetExhausted {
                                dimension: BudgetDimension::TimeMs,
                                ..
                            }) => {
                                terminal_failure = Some(RunTerminalFailure::TimedOut {
                                    budget_ms: effective_budget.remaining_time_ms(),
                                });
                                break;
                            }
                            Err(err) => {
                                terminal_failure = Some(RunTerminalFailure::AuthorizationDenied {
                                    code: "budget_exceeded".to_owned(),
                                    detail: err.to_string(),
                                });
                                break;
                            }
                        };
                        if remaining_budget.remaining_tokens() == 0 {
                            terminal_failure = Some(RunTerminalFailure::AuthorizationDenied {
                                code: "budget_exceeded".to_owned(),
                                detail: "token budget exhausted before harness dispatch".to_owned(),
                            });
                            break;
                        }
                        if remaining_budget.remaining_time_ms() == 0 {
                            terminal_failure = Some(RunTerminalFailure::TimedOut {
                                budget_ms: effective_budget.remaining_time_ms(),
                            });
                            break;
                        }

                        let mut harness_req: HarnessExecutionRequest = assembled
                            .to_harness_request(
                                request.bot_definition.clone(),
                                request.disclosure_authorization.clone(),
                                request.disclosure_data_scope.clone(),
                                Vec::new(),
                                request.restrictions.clone(),
                                request.expected_output_type,
                            );
                        harness_req.budget = remaining_budget;
                        if let Some(feedback) = &correction_feedback {
                            let max_prompt_bytes =
                                assembled.receipt.byte_budget.min(DEFAULT_MAX_PROMPT_BYTES);
                            let system_prompt_tokens = estimate_chat_prompt_tokens(
                                request.bot_definition.instructions(),
                                "",
                                request.expected_output_type,
                            );
                            let remaining_turn_tokens = remaining_budget
                                .remaining_tokens()
                                .saturating_sub(system_prompt_tokens)
                                .saturating_sub(1);
                            let max_prompt_tokens =
                                assembled.receipt.token_budget.min(remaining_turn_tokens);
                            if let Err(failure) = append_fenced_validation_retry(
                                &mut harness_req.prompt_payload,
                                attempt_index,
                                feedback,
                                max_prompt_bytes,
                                max_prompt_tokens,
                            ) {
                                let audit = self
                                    .append_run_audit(
                                        &request,
                                        RuntimeAuditActionKind::RunTransitioned,
                                        RuntimePolicyDecision::FailClosed,
                                        "validation_retry_fence_or_budget_denied",
                                        "Refused validation retry that could not fit safely inside fenced prompt budget.",
                                        &request.completed_at,
                                    )
                                    .await?;
                                audit_event_ids.push(audit);
                                terminal_failure = Some(failure);
                                break;
                            }
                        }

                        let mut handle = match self.harness.start(harness_req).await {
                            Ok(handle) => handle,
                            Err(err) => {
                                terminal_failure = Some(map_harness_start_error(err));
                                break;
                            }
                        };
                        active_entry.bind_harness_cancel(handle.cancel.clone());

                        while let Some(ev) = handle.events.recv().await {
                            harness_events.push(ev);
                        }
                        let outcome = handle.outcome.wait().await;

                        cumulative_usage.elapsed_ms = cumulative_usage
                            .elapsed_ms
                            .saturating_add(outcome.usage.elapsed_ms);
                        cumulative_usage.tokens_used = cumulative_usage
                            .tokens_used
                            .saturating_add(outcome.usage.tokens_used);
                        cumulative_usage.tool_calls_used = cumulative_usage
                            .tool_calls_used
                            .saturating_add(outcome.usage.tool_calls_used);

                        if let Err(sub_err) = outcome.validate_no_silent_substitution() {
                            terminal_failure = Some(RunTerminalFailure::UnavailableSelection {
                                code: "silent_substitution_detected".to_owned(),
                                detail: sub_err.to_string(),
                            });
                            break;
                        }

                        if let Some(hid) = outcome.versions.actual_harness_id.clone() {
                            actual_harness_id = Some(hid);
                        }
                        if let Some(model) = outcome.versions.actual_model.as_ref() {
                            actual_model_id = Some(model.model_id().to_owned());
                        }

                        match outcome.detail {
                            TerminalOutcomeDetail::Completed {
                                output_type,
                                payload,
                            } => {
                                if cumulative_usage.tokens_used
                                    > effective_budget.remaining_tokens()
                                {
                                    terminal_failure =
                                        Some(RunTerminalFailure::AuthorizationDenied {
                                            code: "budget_exceeded".to_owned(),
                                            detail: format!(
                                                "run consumed {} tokens, exceeding budget {}",
                                                cumulative_usage.tokens_used,
                                                effective_budget.remaining_tokens()
                                            ),
                                        });
                                    break;
                                }
                                if cumulative_usage.elapsed_ms
                                    > effective_budget.remaining_time_ms()
                                {
                                    terminal_failure = Some(RunTerminalFailure::TimedOut {
                                        budget_ms: effective_budget.remaining_time_ms(),
                                    });
                                    break;
                                }

                                validation_attempts = attempt_index.saturating_add(1);
                                let eval = self.validator.evaluate_attempt(
                                    attempt_index,
                                    output_type,
                                    &payload,
                                    &grounding,
                                    self.evidence_status_resolver.as_deref(),
                                );
                                match eval {
                                    ValidationAttemptOutcome::Committed(validated) => {
                                        let audit_id = self
                                        .append_run_audit(
                                            &request,
                                            RuntimeAuditActionKind::OutputValidated,
                                            RuntimePolicyDecision::Allow,
                                            "output_validated",
                                            &format!(
                                                "Validated grounded output on attempt {} with {} observation(s) and {} citation(s).",
                                                validation_attempts,
                                                validated.observations.len(),
                                                validated.cited_evidence_ids.len()
                                            ),
                                            &request.completed_at,
                                        )
                                        .await?;
                                        audit_event_ids.push(audit_id);
                                        validated_contribution = Some(*validated);
                                        break;
                                    }
                                    ValidationAttemptOutcome::RetryRequired {
                                        remaining_retries,
                                        failure,
                                        correction_feedback: feedback,
                                        ..
                                    } => {
                                        let audit_id = self
                                        .append_run_audit(
                                            &request,
                                            RuntimeAuditActionKind::OutputRejected,
                                            RuntimePolicyDecision::Deny,
                                            "output_validation_retry",
                                            &format!(
                                                "Withheld output on attempt {} ({}); {} bounded retry remaining.",
                                                validation_attempts,
                                                failure
                                                    .issues
                                                    .first()
                                                    .map_or("validation_error", |i| i.code.as_str()),
                                                remaining_retries
                                            ),
                                            &request.completed_at,
                                        )
                                        .await?;
                                        audit_event_ids.push(audit_id);
                                        correction_feedback = Some(feedback);
                                    }
                                    ValidationAttemptOutcome::FailedExplicitly {
                                        attempts_made,
                                        failure,
                                    } => {
                                        let primary_code = failure
                                            .issues
                                            .first()
                                            .map_or("output_validation_failed", |i| {
                                                i.code.as_str()
                                            });
                                        let audit_id = self
                                        .append_run_audit(
                                            &request,
                                            RuntimeAuditActionKind::OutputRejected,
                                            RuntimePolicyDecision::FailClosed,
                                            "output_validation_failed",
                                            &format!(
                                                "Explicitly failed output after {attempts_made} attempt(s): {primary_code}."
                                            ),
                                            &request.completed_at,
                                        )
                                        .await?;
                                        audit_event_ids.push(audit_id);
                                        terminal_failure =
                                            Some(RunTerminalFailure::InvalidOutput {
                                                code: primary_code.to_owned(),
                                                detail: failure.to_string(),
                                            });
                                        break;
                                    }
                                }
                            }
                            TerminalOutcomeDetail::Cancelled { reason } => {
                                terminal_failure = Some(RunTerminalFailure::Cancelled { reason });
                                break;
                            }
                            TerminalOutcomeDetail::TimedOut { budget_ms } => {
                                terminal_failure = Some(RunTerminalFailure::TimedOut { budget_ms });
                                break;
                            }
                            TerminalOutcomeDetail::ProviderFailure { code, message, .. } => {
                                terminal_failure = Some(RunTerminalFailure::ProviderFailure {
                                    code: sanitize_dotted_code(&code, "provider_failure"),
                                    detail: message,
                                });
                                break;
                            }
                            TerminalOutcomeDetail::AuthorizationDenied { reason, message } => {
                                terminal_failure = Some(RunTerminalFailure::AuthorizationDenied {
                                    code: reason.as_str().to_owned(),
                                    detail: message,
                                });
                                break;
                            }
                            TerminalOutcomeDetail::UnavailableSelection { reason, .. } => {
                                terminal_failure = Some(RunTerminalFailure::UnavailableSelection {
                                    code: "unavailable_selection".to_owned(),
                                    detail: reason,
                                });
                                break;
                            }
                            TerminalOutcomeDetail::InvalidOutput { reason } => {
                                terminal_failure = Some(RunTerminalFailure::InvalidOutput {
                                    code: "invalid_output".to_owned(),
                                    detail: reason,
                                });
                                break;
                            }
                        }
                    }
                }
            }
        }

        // 7. Re-check cancellation before completion evaluation so late results never publish.
        if terminal_failure.is_none() && active_entry.is_cancelled() {
            terminal_failure = Some(RunTerminalFailure::Cancelled {
                reason: active_entry.cancellation_reason(),
            });
            validated_contribution = None;
        }

        // 8. Evaluate `CompletionPolicy` against the recorded execution plan.
        let validated_slice: Vec<ValidatedContribution> =
            validated_contribution.iter().cloned().collect();
        let completion = self.completion_policy.evaluate(
            &request.execution_plan,
            &observed_sources,
            &validated_slice,
            request.synthesis_completed,
            terminal_failure.as_ref(),
        );

        // Withhold contribution if completion policy denied publication (e.g. strict room missing source).
        if !completion.publishable {
            validated_contribution = None;
        }

        // 9. Generation-fenced durable commit to `BotRunStore`.
        // Compute remaining delta not already recorded via tool-step `consume_budget` calls.
        let current_persisted = self.stores.bot_runs.get_run(&request.run_id).await?;
        let unrecorded_usage = BudgetUsage {
            elapsed_ms: cumulative_usage
                .elapsed_ms
                .saturating_sub(current_persisted.budget.elapsed_ms),
            tokens_used: cumulative_usage
                .tokens_used
                .saturating_sub(current_persisted.budget.tokens_used),
            tool_calls_used: cumulative_usage
                .tool_calls_used
                .saturating_sub(current_persisted.budget.tool_calls_used),
        };

        // If external `cancel_scope` already moved this run to `Cancelled`
        // (which also advances `execution_generation` to fence late writes) AND
        // this worker observed cancellation, honor the cancellation cleanly
        // without overwriting or publishing any contribution.
        let (final_run, terminal_event_id) = if current_persisted.status == BotRunState::Cancelled
            && completion.outcome == CompletionOutcome::Cancelled
        {
            validated_contribution = None;
            (current_persisted, None)
        } else if completion.publishable {
            let receipt = self
                .stores
                .bot_runs
                .record_fenced_output(RecordFencedOutputCommand {
                    run_id: request.run_id.clone(),
                    output_generation: request.execution_generation,
                    lease_owner: Some(request.lease_owner.clone()),
                    budget_usage: unrecorded_usage,
                    actual_harness_id,
                    actual_model_id,
                    context_receipt_json,
                    contribution_id: Some(request.contribution_id.clone()),
                    completion_outcome: completion.outcome,
                    actor_principal_id: Some(request.initiating_user.id().clone()),
                    occurred_at: request.completed_at.clone(),
                })
                .await
                .map_err(|err| {
                    map_generation_conflict(&request.run_id, request.execution_generation, err)
                })?;
            (receipt.run, Some(receipt.event_id))
        } else {
            let target_state = completion_outcome_to_run_state(completion.outcome);
            let safe_code = completion
                .failure_code
                .as_deref()
                .map(|c| sanitize_dotted_code(c, completion.outcome.as_str()));
            let safe_detail = completion
                .failure_detail
                .as_deref()
                .map(|d| sanitize_audit_summary(d, completion.outcome.as_str()));

            // Clamp delta to remaining persisted budget when recording a terminal
            // failure/timeout so budget-overrun transitions commit cleanly instead
            // of leaving the run stranded in `Running`.
            let failure_budget_usage = BudgetUsage {
                elapsed_ms: unrecorded_usage
                    .elapsed_ms
                    .min(current_persisted.budget.remaining_time_ms),
                tokens_used: unrecorded_usage
                    .tokens_used
                    .min(current_persisted.budget.remaining_tokens),
                tool_calls_used: unrecorded_usage
                    .tool_calls_used
                    .min(current_persisted.budget.remaining_tool_calls),
            };

            match self
                .stores
                .bot_runs
                .transition_run(TransitionBotRunCommand {
                    run_id: request.run_id.clone(),
                    target_state,
                    expected_generation: request.execution_generation,
                    expected_revision: None,
                    lease_owner: Some(request.lease_owner.clone()),
                    budget_usage: failure_budget_usage,
                    actual_harness_id,
                    actual_model_id,
                    context_receipt_json,
                    contribution_id: None,
                    completion_outcome: Some(completion.outcome),
                    failure_code: safe_code,
                    failure_detail: safe_detail,
                    has_uncertain_external_effect: None,
                    actor_principal_id: Some(request.initiating_user.id().clone()),
                    cause_kind: EventCauseKind::System,
                    occurred_at: request.completed_at.clone(),
                })
                .await
            {
                Ok(receipt) => (receipt.run, Some(receipt.event_id)),
                Err(BotRunStoreError::Conflict {
                    code: RuntimeConflictCode::StaleExecutionGeneration,
                    ..
                }) if target_state == BotRunState::Cancelled => {
                    let latest = self.stores.bot_runs.get_run(&request.run_id).await?;
                    if latest.status == BotRunState::Cancelled {
                        (latest, None)
                    } else {
                        return Err(RunExecutionError::StaleExecutionGeneration {
                            run_id: request.run_id.clone(),
                            expected: request.execution_generation,
                            detail: format!(
                                "run generation advanced to {} before cancellation commit",
                                latest.execution_generation
                            ),
                        });
                    }
                }
                Err(err) => {
                    return Err(map_generation_conflict(
                        &request.run_id,
                        request.execution_generation,
                        err,
                    ));
                }
            }
        };

        // 10. Best-effort release of execution lease after terminal commit.
        let _ = self
            .stores
            .bot_runs
            .release_lease(ReleaseLeaseCommand {
                run_id: request.run_id.clone(),
                lease_owner: request.lease_owner.clone(),
                execution_generation: request.execution_generation,
            })
            .await;

        Ok(RunExecutionResult {
            run: final_run,
            terminal_event_id,
            context_receipt,
            harness_events,
            tool_receipts,
            disclosed_envelopes,
            validated_contribution,
            validation_attempts,
            completion,
            audit_event_ids,
        })
    }

    async fn is_run_cancelled_or_stale(
        &self,
        request: &RunExecutionRequest,
    ) -> Result<bool, RunExecutionError> {
        let current = self.stores.bot_runs.get_run(&request.run_id).await?;
        if current.execution_generation != request.execution_generation {
            return Err(RunExecutionError::StaleExecutionGeneration {
                run_id: request.run_id.clone(),
                expected: request.execution_generation,
                detail: format!(
                    "run generation advanced to {} during execution",
                    current.execution_generation
                ),
            });
        }
        Ok(current.status == BotRunState::Cancelled)
    }

    async fn persist_broker_outcome(
        &self,
        request: &RunExecutionRequest,
        step: &PlannedToolStep,
        outcome: &BrokerExecutionOutcome,
    ) -> Result<ToolCallReceiptRecord, RunExecutionError> {
        let tool_call_res_id = ResourceId::parse(step.proposal.call_id.as_str()).map_err(|_| {
            RunExecutionError::BotRunStore(BotRunStoreError::CorruptData("invalid tool_call_id"))
        })?;

        let (broker_receipt, final_status, evidence_ids, lineage_record) = match outcome {
            BrokerExecutionOutcome::Disclosed(disclosed) => {
                let ev_res =
                    ResourceId::parse(disclosed.envelope.evidence_id.as_str()).map_err(|_| {
                        RunExecutionError::BotRunStore(BotRunStoreError::CorruptData(
                            "invalid evidence_id",
                        ))
                    })?;
                let lineage = disclosed
                    .envelope
                    .calculation_lineage
                    .as_ref()
                    .map(map_calculation_lineage);
                (
                    &disclosed.receipt,
                    StoreToolCallStatus::Completed,
                    vec![ev_res],
                    lineage,
                )
            }
            BrokerExecutionOutcome::Denied(denial) => (
                &denial.receipt,
                StoreToolCallStatus::Denied,
                Vec::new(),
                None,
            ),
            BrokerExecutionOutcome::WorkerFailed { receipt, .. } => (
                receipt.as_ref(),
                map_broker_status(receipt.status),
                Vec::new(),
                None,
            ),
        };

        let store_mode = match step.proposal.execution_mode {
            ExecutionMode::Synthetic => terminalq_store::bot_runs::ExecutionMode::Synthetic,
            ExecutionMode::Live => terminalq_store::bot_runs::ExecutionMode::Live,
        };

        // Reuse existing tool_call row if pre-created for an approval workflow;
        // otherwise create a fresh sanitized receipt row.
        let mut current = match self
            .stores
            .tool_calls
            .get_receipt(&request.room_id, &tool_call_res_id)
            .await
        {
            Ok(existing) => existing,
            Err(ToolCallStoreError::NotFound(_)) => {
                let initial_status = if final_status == StoreToolCallStatus::Denied {
                    StoreToolCallStatus::Denied
                } else {
                    StoreToolCallStatus::Authorized
                };
                self.stores
                    .tool_calls
                    .create_tool_call(CreateToolCallCommand {
                        tool_call_id: tool_call_res_id.clone(),
                        run_id: request.run_id.clone(),
                        turn_id: request.turn_id.clone(),
                        room_id: request.room_id.clone(),
                        bot_id: request.bot_definition.bot_id().clone(),
                        bot_version: request.bot_definition.version(),
                        tool_id: step.proposal.tool_id.clone(),
                        tool_version: step.proposal.tool_version.clone(),
                        initial_status,
                        execution_generation: request.execution_generation,
                        execution_mode: store_mode,
                        canonical_args_digest: broker_receipt.canonical_args_digest.clone(),
                        safe_input_summary: broker_receipt.safe_input_summary.clone(),
                        outcome_summary: broker_receipt.outcome_summary.clone(),
                        isolation: step.isolation_receipt.clone(),
                        cost: step.cost_summary.clone(),
                        warnings: broker_receipt.warnings.clone(),
                        actor_principal_id: Some(request.initiating_user.id().clone()),
                        requested_at: step.proposal.requested_at.clone(),
                    })
                    .await?
            }
            Err(err) => return Err(RunExecutionError::ToolCallStore(err)),
        };

        if current.status.is_terminal() {
            return Ok(current);
        }

        // Advance `AwaitingApproval -> Authorized` if pre-created with an approval.
        if current.status == StoreToolCallStatus::AwaitingApproval
            && final_status != StoreToolCallStatus::Denied
        {
            let rev = Revision::new(current.revision).map_err(|_| {
                RunExecutionError::BotRunStore(BotRunStoreError::CorruptData("invalid revision"))
            })?;
            current = self
                .stores
                .tool_calls
                .transition_tool_call(TransitionToolCallCommand {
                    room_id: request.room_id.clone(),
                    tool_call_id: tool_call_res_id.clone(),
                    expected_revision: rev,
                    expected_execution_generation: request.execution_generation,
                    next_status: StoreToolCallStatus::Authorized,
                    outcome_summary: Some("authorized after single-use approval".to_owned()),
                    approval_id: step.proposal.execution_approval_id.clone(),
                    evidence_ids: Vec::new(),
                    calculation_lineage: None,
                    isolation: None,
                    cost: None,
                    warnings: None,
                    actor_principal_id: Some(request.initiating_user.id().clone()),
                    occurred_at: step.dispatch_at.clone(),
                })
                .await?;
        }

        // Advance `Authorized -> Running` before terminal `Completed`/`Failed`.
        if matches!(
            current.status,
            StoreToolCallStatus::Requested | StoreToolCallStatus::Authorized
        ) && final_status != StoreToolCallStatus::Denied
        {
            let rev = Revision::new(current.revision).map_err(|_| {
                RunExecutionError::BotRunStore(BotRunStoreError::CorruptData("invalid revision"))
            })?;
            current = self
                .stores
                .tool_calls
                .transition_tool_call(TransitionToolCallCommand {
                    room_id: request.room_id.clone(),
                    tool_call_id: tool_call_res_id.clone(),
                    expected_revision: rev,
                    expected_execution_generation: request.execution_generation,
                    next_status: StoreToolCallStatus::Running,
                    outcome_summary: Some("dispatched to isolated tool worker".to_owned()),
                    approval_id: step.proposal.execution_approval_id.clone(),
                    evidence_ids: Vec::new(),
                    calculation_lineage: None,
                    isolation: Some(step.isolation_receipt.clone()),
                    cost: None,
                    warnings: None,
                    actor_principal_id: Some(request.initiating_user.id().clone()),
                    occurred_at: step.dispatch_at.clone(),
                })
                .await?;
        }

        // Final transition to `Completed` / `Denied` / `Failed` / `TimedOut`.
        let rev = Revision::new(current.revision).map_err(|_| {
            RunExecutionError::BotRunStore(BotRunStoreError::CorruptData("invalid revision"))
        })?;
        let final_rec = self
            .stores
            .tool_calls
            .transition_tool_call(TransitionToolCallCommand {
                room_id: request.room_id.clone(),
                tool_call_id: tool_call_res_id,
                expected_revision: rev,
                expected_execution_generation: request.execution_generation,
                next_status: final_status,
                outcome_summary: broker_receipt.outcome_summary.clone(),
                approval_id: step
                    .disclosure_approval_id
                    .clone()
                    .or_else(|| step.proposal.execution_approval_id.clone()),
                evidence_ids,
                calculation_lineage: lineage_record,
                isolation: Some(step.isolation_receipt.clone()),
                cost: Some(step.cost_summary.clone()),
                warnings: Some(broker_receipt.warnings.clone()),
                actor_principal_id: Some(request.initiating_user.id().clone()),
                occurred_at: step.disclose_at.clone(),
            })
            .await?;

        Ok(final_rec)
    }

    async fn append_run_audit(
        &self,
        request: &RunExecutionRequest,
        action_kind: RuntimeAuditActionKind,
        policy_decision: RuntimePolicyDecision,
        outcome_code: &str,
        raw_summary: &str,
        occurred_at: &str,
    ) -> Result<String, RunExecutionError> {
        let safe_code = sanitize_dotted_code(outcome_code, "runtime_event");
        let safe_summary = sanitize_audit_summary(raw_summary, &safe_code);
        let record = self
            .stores
            .audit
            .append(RecordRuntimeAuditCommand {
                audit_event_id: None,
                room_id: Some(request.room_id.clone()),
                principal_id: request.initiating_user.id().clone(),
                authorizer_principal_id: None,
                bot_id: Some(request.bot_definition.bot_id().clone()),
                bot_version: Some(request.bot_definition.version()),
                run_id: Some(request.run_id.clone()),
                execution_generation: Some(request.execution_generation),
                tool_id: None,
                tool_version: None,
                tool_call_id: None,
                approval_id: None,
                action_kind,
                policy_decision,
                policy_revision: request.policy_revision,
                outcome_code: safe_code,
                outcome_summary: safe_summary,
                occurred_at: occurred_at.to_owned(),
            })
            .await?;
        Ok(record.audit_event_id)
    }
}

// ---------------------------------------------------------------------------
// Internal Mapping Helpers
// ---------------------------------------------------------------------------

fn map_generation_conflict(
    run_id: &BotRunId,
    expected: ExecutionGeneration,
    err: BotRunStoreError,
) -> RunExecutionError {
    match err {
        BotRunStoreError::Conflict {
            code: RuntimeConflictCode::StaleExecutionGeneration,
            detail,
        } => RunExecutionError::StaleExecutionGeneration {
            run_id: run_id.clone(),
            expected,
            detail,
        },
        other => RunExecutionError::BotRunStore(other),
    }
}

fn map_context_error_to_failure(err: ContextAssemblyError) -> RunTerminalFailure {
    match err {
        ContextAssemblyError::MemoryProviderFailed(inner) => RunTerminalFailure::ProviderFailure {
            code: "memory_provider_unavailable".to_owned(),
            detail: inner.to_string(),
        },
        other => RunTerminalFailure::AuthorizationDenied {
            code: "context_assembly_denied".to_owned(),
            detail: other.to_string(),
        },
    }
}

fn map_harness_start_error(err: HarnessStartError) -> RunTerminalFailure {
    match err {
        HarnessStartError::UnavailableSelection { reason, .. } => {
            RunTerminalFailure::UnavailableSelection {
                code: "unavailable_selection".to_owned(),
                detail: reason,
            }
        }
        HarnessStartError::AuthorizationDenied { reason, message } => {
            RunTerminalFailure::AuthorizationDenied {
                code: reason.as_str().to_owned(),
                detail: message,
            }
        }
        HarnessStartError::ProviderFailure { code, message, .. } => {
            RunTerminalFailure::ProviderFailure {
                code: sanitize_dotted_code(&code, "provider_failure"),
                detail: message,
            }
        }
        HarnessStartError::InvalidRequest { reason } => RunTerminalFailure::InvalidOutput {
            code: "invalid_harness_request".to_owned(),
            detail: reason,
        },
    }
}

fn completion_outcome_to_run_state(outcome: CompletionOutcome) -> BotRunState {
    match outcome {
        CompletionOutcome::Complete | CompletionOutcome::Partial => BotRunState::Completed,
        CompletionOutcome::Cancelled => BotRunState::Cancelled,
        CompletionOutcome::TimedOut => BotRunState::TimedOut,
        CompletionOutcome::InterruptedUncertain => BotRunState::Interrupted,
        CompletionOutcome::FailedMissingEvidence
        | CompletionOutcome::FailedMissingSynthesis
        | CompletionOutcome::FailedProvider
        | CompletionOutcome::FailedAuthorization
        | CompletionOutcome::FailedInvalidOutput
        | CompletionOutcome::FailedUnavailableSelection => BotRunState::Failed,
    }
}

fn map_broker_status(status: BrokerToolStatus) -> StoreToolCallStatus {
    match status {
        BrokerToolStatus::Requested => StoreToolCallStatus::Requested,
        BrokerToolStatus::AwaitingApproval => StoreToolCallStatus::AwaitingApproval,
        BrokerToolStatus::Authorized => StoreToolCallStatus::Authorized,
        BrokerToolStatus::Running => StoreToolCallStatus::Running,
        BrokerToolStatus::Completed => StoreToolCallStatus::Completed,
        BrokerToolStatus::Denied => StoreToolCallStatus::Denied,
        BrokerToolStatus::Failed => StoreToolCallStatus::Failed,
        BrokerToolStatus::Cancelled => StoreToolCallStatus::Cancelled,
        BrokerToolStatus::TimedOut => StoreToolCallStatus::TimedOut,
        BrokerToolStatus::Uncertain => StoreToolCallStatus::Uncertain,
    }
}

fn map_calculation_lineage(lineage: &CalculationLineage) -> CalculationLineageRecord {
    CalculationLineageRecord {
        calculation_id: lineage.calculation_id.as_str().to_owned(),
        calculation_name: lineage.calculation_name.clone(),
        calculation_version: lineage.calculation_version.as_str().to_owned(),
        input_evidence_ids: lineage
            .input_evidence_ids
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect(),
        formula_summary: lineage.formula_summary.clone(),
        inputs_digest: lineage.inputs_digest.as_str().to_owned(),
        computed_at: lineage.computed_at.clone(),
    }
}

fn sanitize_dotted_code(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || matches!(lower, '_' | '.') {
            out.push(lower);
        } else if matches!(ch, '-' | ' ') {
            out.push('_');
        }
    }
    if out.is_empty() || !out.as_bytes()[0].is_ascii_lowercase() {
        fallback.to_owned()
    } else {
        out.truncate(64);
        out
    }
}

fn epoch_ms_to_rfc3339(epoch_ms: u64) -> Option<String> {
    let millis = i64::try_from(epoch_ms).ok()?;
    let dt = DateTime::from_timestamp_millis(millis)?;
    Some(dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}
