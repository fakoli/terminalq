//! Application-controlled centralized `ToolBroker` enforcing:
//! 1. Operator-approved versioned `ToolManifest` resolution (R006)
//! 2. Deterministic argument canonicalization, schema validation and SHA-256
//!    digesting (`canonical_args`)
//! 3. Strict 6-layer intersection authorization (`authority`)
//! 4. Pre-execution recheck immediately before worker dispatch (catching
//!    membership removal, policy/grant changes, manifest disablement or
//!    invalidated/consumed approvals between queueing and dispatch, emitting a
//!    sanitized denied receipt)
//! 5. Pre-disclosure recheck immediately before publishing tool results into a
//!    room (preventing private-origin read results from reaching the room
//!    without separate disclosure authorization)

use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Arc, RwLock};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use terminalq_domain::approval::{
    ApprovalId, ApprovalStatus, CanonicalArgsDigest, DisclosureAudience,
};
use terminalq_domain::bot::{
    BotCapability, BotId, BotVersion, ProcessingDestination, ToolId, ToolVersion,
};
use terminalq_domain::bot_run::{BotRunId, ExecutionGeneration, TurnId};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::{ServiceScope, contains_sensitive_marker};
use terminalq_domain::room::{ResourceId, RoomId};

use crate::tools::authority::{
    ApprovalVerifier, AuthorityDenial, AuthorityDenialReason, AuthoritySnapshot,
    DisclosureAuthorityCheck, DisclosureDenial, EffectiveAuthority, EvidenceStatusResolver,
    ExecutionAuthorityCheck, FailClosedEvidenceStatusResolver, VerifiedDisclosure,
    evaluate_disclosure_authority, evaluate_execution_authority,
};
use crate::tools::canonical_args::{
    CanonicalArgsError, CanonicalizedArgs, MAX_SAFE_INPUT_SUMMARY_LEN,
    build_rejected_input_summary, canonicalize_and_validate_args, rejected_args_digest,
};
use crate::tools::evidence::{
    EvidenceEnvelope, EvidenceId, EvidenceVisibility, ExecutionMode, MAX_WARNING_LEN, ToolCallId,
};
use crate::tools::manifest::{
    ManifestDispatchError, ToolManifest, ToolManifestKey, ToolManifestRegistry,
    contains_personal_path_or_userinfo, validate_canonical_utc_timestamp,
};
use crate::tools::readonly::{ReadOnlyToolSuite, ToolExecutionError, ToolInvocationRequest};

/// Maximum UTF-8 character length of `outcome_summary` on a sanitized receipt
/// (`contracts/openapi.yaml` `ToolCallReceipt.outcome_summary`).
pub const MAX_OUTCOME_SUMMARY_LEN: usize = 500;

/// Lifecycle status of a brokered tool invocation (`contracts/openapi.yaml` `ToolCallStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Requested,
    AwaitingApproval,
    Authorized,
    Running,
    Completed,
    Denied,
    Failed,
    Cancelled,
    TimedOut,
    Uncertain,
}

impl ToolCallStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Authorized => "authorized",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Denied => "denied",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
            Self::Uncertain => "uncertain",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed
                | Self::Denied
                | Self::Failed
                | Self::Cancelled
                | Self::TimedOut
                | Self::Uncertain
        )
    }
}

impl fmt::Display for ToolCallStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Phase in the broker pipeline at which a check occurred or denied execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrokerCheckPhase {
    Queueing,
    PreExecutionRecheck,
    WorkerExecution,
    PreDisclosureRecheck,
}

impl BrokerCheckPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queueing => "queueing",
            Self::PreExecutionRecheck => "pre_execution_recheck",
            Self::WorkerExecution => "worker_execution",
            Self::PreDisclosureRecheck => "pre_disclosure_recheck",
        }
    }
}

impl fmt::Display for BrokerCheckPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Proposal submitted by a harness adapter to [`ToolBroker`].
///
/// Harnesses never execute tools directly; every invocation enters through
/// `ProposedToolInvocation` and is canonicalized, schema-validated and
/// authorized by `ToolBroker`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProposedToolInvocation {
    pub call_id: ToolCallId,
    pub evidence_id: EvidenceId,
    pub tool_id: ToolId,
    pub tool_version: ToolVersion,
    pub target_resource_id: ResourceId,
    pub raw_args: Value,
    pub execution_mode: ExecutionMode,
    pub requested_destination: ProcessingDestination,
    pub execution_disclosure_audience: DisclosureAudience,
    pub execution_approval_id: Option<ApprovalId>,
    pub require_approval: bool,
    pub additional_required_capabilities: BTreeSet<BotCapability>,
    pub requested_at: String,
    pub requested_at_epoch_ms: u64,
}

/// Sanitized tool-call receipt emitted by [`ToolBroker`] for queueing,
/// completion, worker failure, pre-execution denial and pre-disclosure denial.
///
/// Excludes raw argument values, private payloads, credentials, raw process
/// streams, hidden instructions, personal paths and private reasoning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedToolCallReceipt {
    pub tool_call_id: ToolCallId,
    pub run_id: BotRunId,
    pub turn_id: TurnId,
    pub room_id: RoomId,
    pub bot_id: BotId,
    pub bot_version: BotVersion,
    pub tool_id: ToolId,
    pub tool_version: ToolVersion,
    pub status: ToolCallStatus,
    pub revision: Revision,
    pub execution_generation: ExecutionGeneration,
    pub execution_mode: ExecutionMode,
    pub canonical_args_digest: CanonicalArgsDigest,
    pub safe_input_summary: String,
    pub outcome_summary: Option<String>,
    pub approval_id: Option<ApprovalId>,
    pub approval_status: Option<ApprovalStatus>,
    pub disclosure_approval_id: Option<ApprovalId>,
    pub denial_phase: Option<BrokerCheckPhase>,
    pub denial_code: Option<String>,
    pub evidence_ids: Vec<EvidenceId>,
    pub warnings: Vec<String>,
    pub requested_at: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

impl SanitizedToolCallReceipt {
    /// Verifies that every textual field on the receipt obeys public-safe
    /// length, credential, personal-path and private-content invariants.
    pub fn is_sanitized(&self) -> bool {
        if !is_safe_public_summary(&self.safe_input_summary, MAX_SAFE_INPUT_SUMMARY_LEN) {
            return false;
        }
        if let Some(outcome) = &self.outcome_summary {
            if !is_safe_public_summary(outcome, MAX_OUTCOME_SUMMARY_LEN) {
                return false;
            }
        }
        if let Some(code) = &self.denial_code {
            if !is_safe_public_summary(code, 128) {
                return false;
            }
        }
        if !self
            .warnings
            .iter()
            .all(|warning| is_safe_public_summary(warning, MAX_WARNING_LEN))
        {
            return false;
        }
        if self.status == ToolCallStatus::Denied
            && (!self.evidence_ids.is_empty() || self.completed_at.is_none())
        {
            return false;
        }
        true
    }
}

/// Typed denial reason returned alongside a [`SanitizedToolCallReceipt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerDenialKind {
    InvalidTimestamp,
    RegistryUnavailable,
    Manifest(ManifestDispatchError),
    CanonicalArgs(CanonicalArgsError),
    Authority(AuthorityDenial),
    Disclosure(DisclosureDenial),
}

impl BrokerDenialKind {
    /// Machine-readable safe reason code.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidTimestamp => "invalid_timestamp",
            Self::RegistryUnavailable => "manifest_registry_unavailable",
            Self::Manifest(ManifestDispatchError::UnknownToolVersion { .. }) => {
                "manifest_unknown_tool_version"
            }
            Self::Manifest(ManifestDispatchError::UnapprovedToolVersion { .. }) => {
                "manifest_unapproved_tool_version"
            }
            Self::Manifest(ManifestDispatchError::DisabledToolVersion { .. }) => {
                "manifest_disabled_tool_version"
            }
            Self::CanonicalArgs(err) => err.reason_code(),
            Self::Authority(denial) => denial.detail_code,
            Self::Disclosure(denial) => denial.detail_code,
        }
    }
}

impl fmt::Display for BrokerDenialKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

/// Sanitized denial outcome returned by any broker gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerDenial {
    pub phase: BrokerCheckPhase,
    pub kind: BrokerDenialKind,
    pub receipt: SanitizedToolCallReceipt,
}

impl fmt::Display for BrokerDenial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "tool broker denied at {}: {}",
            self.phase.as_str(),
            self.kind.code()
        )
    }
}

impl std::error::Error for BrokerDenial {}

/// Opaque token representing an invocation that passed queueing canonicalization,
/// schema validation and initial 6-layer authority intersection.
///
/// Fields are private so callers cannot bypass [`ToolBroker::queue_invocation`]
/// before reaching [`ToolBroker::dispatch_queued`].
#[derive(Debug, Clone, PartialEq)]
pub struct QueuedToolInvocation {
    proposal: ProposedToolInvocation,
    manifest_key: ToolManifestKey,
    required_scopes: BTreeSet<ServiceScope>,
    service_dependencies: BTreeSet<String>,
    canonical_args: CanonicalizedArgs,
    queued_authority: EffectiveAuthority,
    receipt: SanitizedToolCallReceipt,
}

impl QueuedToolInvocation {
    pub fn call_id(&self) -> &ToolCallId {
        &self.proposal.call_id
    }

    pub fn evidence_id(&self) -> &EvidenceId {
        &self.proposal.evidence_id
    }

    pub fn manifest_key(&self) -> &ToolManifestKey {
        &self.manifest_key
    }

    pub fn canonical_args(&self) -> &CanonicalizedArgs {
        &self.canonical_args
    }

    pub fn queued_authority(&self) -> &EffectiveAuthority {
        &self.queued_authority
    }

    pub fn receipt(&self) -> &SanitizedToolCallReceipt {
        &self.receipt
    }
}

/// Outcome of [`ToolBroker::queue_invocation`].
#[derive(Debug, Clone, PartialEq)]
pub enum QueueOutcome {
    Queued(Box<QueuedToolInvocation>),
    Denied(Box<BrokerDenial>),
}

/// Opaque wrapper around an executed tool result whose [`EvidenceEnvelope`]
/// cannot be published into a room without passing
/// [`ToolBroker::authorize_disclosure`].
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutedToolInvocation {
    run_id: BotRunId,
    turn_id: TurnId,
    room_id: RoomId,
    bot_id: BotId,
    bot_version: BotVersion,
    initiating_user_id: PrincipalId,
    execution_generation: ExecutionGeneration,
    policy_revision: Revision,
    manifest_key: ToolManifestKey,
    is_derived_calculation: bool,
    required_scopes: BTreeSet<ServiceScope>,
    service_dependencies: BTreeSet<String>,
    canonical_args_digest: CanonicalArgsDigest,
    target_resource_id: ResourceId,
    effective_destination: ProcessingDestination,
    execution_approval_id: Option<ApprovalId>,
    executed_at_rfc3339: String,
    executed_at_epoch_ms: u64,
    envelope: EvidenceEnvelope,
    receipt: SanitizedToolCallReceipt,
}

impl ExecutedToolInvocation {
    pub fn call_id(&self) -> &ToolCallId {
        &self.envelope.call_id
    }

    pub fn evidence_id(&self) -> &EvidenceId {
        &self.envelope.evidence_id
    }

    pub const fn visibility(&self) -> EvidenceVisibility {
        self.envelope.visibility
    }

    pub const fn is_revoked(&self) -> bool {
        self.envelope.revoked
    }

    pub fn canonical_args_digest(&self) -> &CanonicalArgsDigest {
        &self.canonical_args_digest
    }

    pub fn receipt(&self) -> &SanitizedToolCallReceipt {
        &self.receipt
    }
}

/// Outcome of [`ToolBroker::dispatch_queued`].
#[derive(Debug, Clone, PartialEq)]
pub enum DispatchOutcome {
    Executed(Box<ExecutedToolInvocation>),
    Denied(Box<BrokerDenial>),
    WorkerFailed {
        receipt: Box<SanitizedToolCallReceipt>,
        error: Box<ToolExecutionError>,
    },
}

/// Approved disclosure bundle releasing the [`EvidenceEnvelope`] strictly for
/// the verified [`DisclosureAudience`].
#[derive(Debug, Clone, PartialEq)]
pub struct DisclosedToolResult {
    pub envelope: EvidenceEnvelope,
    pub receipt: SanitizedToolCallReceipt,
    pub disclosure: VerifiedDisclosure,
    pub disclosed_at: String,
}

/// Outcome of [`ToolBroker::authorize_disclosure`].
#[derive(Debug, Clone, PartialEq)]
pub enum DisclosureOutcome {
    Disclosed(Box<DisclosedToolResult>),
    Denied(Box<BrokerDenial>),
}

/// Injectable worker dispatcher seam invoked strictly after
/// [`ToolBroker::dispatch_queued`] passes the pre-execution recheck.
///
/// Implemented by [`ReadOnlySuiteWorker`] for in-process deterministic read-only
/// tool execution and by `ContainerWorkerBackend` (T310) for container-isolated
/// worker dispatch. No lock on `ToolManifestRegistry` is held when `dispatch`
/// executes.
pub trait ToolWorkerDispatcher: Send + Sync {
    fn dispatch(
        &self,
        manifest: &ToolManifest,
        request: &ToolInvocationRequest,
        effective_authority: &EffectiveAuthority,
    ) -> Result<EvidenceEnvelope, ToolExecutionError>;
}

/// Default read-only worker adapter bridging [`ReadOnlyToolSuite`] into
/// [`ToolBroker`].
///
/// Clones a point-in-time snapshot of the registry and immediately releases the
/// read lock before executing the handler so emergency manifest disablement
/// never blocks on in-flight tool execution.
pub struct ReadOnlySuiteWorker {
    suite: Arc<ReadOnlyToolSuite>,
    registry: Arc<RwLock<ToolManifestRegistry>>,
}

impl ReadOnlySuiteWorker {
    pub fn new(suite: Arc<ReadOnlyToolSuite>, registry: Arc<RwLock<ToolManifestRegistry>>) -> Self {
        Self { suite, registry }
    }
}

impl ToolWorkerDispatcher for ReadOnlySuiteWorker {
    fn dispatch(
        &self,
        manifest: &ToolManifest,
        request: &ToolInvocationRequest,
        _effective_authority: &EffectiveAuthority,
    ) -> Result<EvidenceEnvelope, ToolExecutionError> {
        let registry_snapshot = self
            .registry
            .read()
            .map_err(|_| ToolExecutionError::EnvelopeInvalid {
                key: manifest.key(),
                reason: "tool manifest registry lock unavailable".to_owned(),
            })?
            .clone();
        self.suite.execute(&registry_snapshot, request)
    }
}

/// Injectable live authority snapshot provider enabling single-call end-to-end
/// broker execution where each phase (queueing, pre-execution, pre-disclosure)
/// reads the latest authoritative membership, policy, service and grant state.
pub trait AuthoritySnapshotProvider: Send + Sync {
    fn snapshot_for(&self, phase: BrokerCheckPhase) -> AuthoritySnapshot;
}

/// Full end-to-end outcome returned by [`ToolBroker::execute_and_disclose`].
#[derive(Debug, Clone, PartialEq)]
pub enum BrokerExecutionOutcome {
    Disclosed(Box<DisclosedToolResult>),
    Denied(Box<BrokerDenial>),
    WorkerFailed {
        receipt: Box<SanitizedToolCallReceipt>,
        error: Box<ToolExecutionError>,
    },
}

/// Centralized, application-controlled broker through which every proposed tool
/// invocation must pass (R006, R007, R014).
pub struct ToolBroker {
    registry: Arc<RwLock<ToolManifestRegistry>>,
    approval_verifier: Arc<dyn ApprovalVerifier>,
    worker: Arc<dyn ToolWorkerDispatcher>,
    evidence_status_resolver: Arc<dyn EvidenceStatusResolver>,
}

impl ToolBroker {
    /// Constructs a new `ToolBroker` backed by an operator-managed
    /// [`ToolManifestRegistry`], an injectable [`ApprovalVerifier`], and an
    /// injectable [`ToolWorkerDispatcher`]. Defaults to
    /// [`FailClosedEvidenceStatusResolver`] so unverified derived calculation
    /// inputs never downgrade to `Room` visibility.
    pub fn new(
        registry: Arc<RwLock<ToolManifestRegistry>>,
        approval_verifier: Arc<dyn ApprovalVerifier>,
        worker: Arc<dyn ToolWorkerDispatcher>,
    ) -> Self {
        Self {
            registry,
            approval_verifier,
            worker,
            evidence_status_resolver: Arc::new(FailClosedEvidenceStatusResolver),
        }
    }

    /// Configures an authoritative [`EvidenceStatusResolver`] used to verify
    /// derived calculation input visibility and detect post-dispatch evidence
    /// revocation before disclosure.
    pub fn with_evidence_status_resolver(
        mut self,
        resolver: Arc<dyn EvidenceStatusResolver>,
    ) -> Self {
        self.evidence_status_resolver = resolver;
        self
    }

    fn resolve_manifest_snapshot(
        &self,
        key: &ToolManifestKey,
    ) -> Result<ToolManifest, BrokerDenialKind> {
        let registry_guard = self
            .registry
            .read()
            .map_err(|_| BrokerDenialKind::RegistryUnavailable)?;
        registry_guard
            .resolve_for_dispatch(key)
            .cloned()
            .map_err(BrokerDenialKind::Manifest)
    }

    /// Resolves effective `(visibility, revoked)` fail-closed against the
    /// authoritative [`EvidenceStatusResolver`] bound to `target_room_id` and
    /// `initiating_user_id`.
    ///
    /// For derived calculations (`ToolEffectClass::DerivedCalculation` or any
    /// envelope carrying `calculation_lineage`), every `input_evidence_id` must
    /// be authoritatively proven non-revoked, `Room`-visible, and owned by
    /// `target_room_id` before the result may retain `Room` visibility;
    /// unverified or cross-room inputs default fail-closed to `PrivateOwner`,
    /// cross-owner private inputs or revoked evidence force
    /// `RedactedAfterRevocation`.
    fn resolve_effective_evidence_state(
        &self,
        envelope: &EvidenceEnvelope,
        is_derived_calculation: bool,
        target_room_id: &RoomId,
        initiating_user_id: &PrincipalId,
    ) -> (EvidenceVisibility, bool) {
        let mut visibility = envelope.visibility;
        let mut revoked =
            envelope.revoked || visibility == EvidenceVisibility::RedactedAfterRevocation;

        let apply_record_status = |status: &crate::tools::authority::EvidenceRecordStatus,
                                   visibility: &mut EvidenceVisibility,
                                   revoked: &mut bool| {
            if status.revoked || status.visibility == EvidenceVisibility::RedactedAfterRevocation {
                *revoked = true;
                *visibility = EvidenceVisibility::RedactedAfterRevocation;
                return;
            }
            if let Some(owner) = &status.owner_principal_id {
                if owner != initiating_user_id {
                    *revoked = true;
                    *visibility = EvidenceVisibility::RedactedAfterRevocation;
                    return;
                }
            }
            match status.visibility {
                EvidenceVisibility::Room => {
                    if status.room_id.as_ref() == Some(target_room_id) {
                        *visibility = visibility.most_restrictive(EvidenceVisibility::Room);
                    } else {
                        // Room-scoped evidence from another room (or missing
                        // originating room identity) never inherits Room
                        // visibility in `target_room_id`.
                        *visibility = visibility.most_restrictive(EvidenceVisibility::PrivateOwner);
                    }
                }
                EvidenceVisibility::PrivateOwner => {
                    *visibility = visibility.most_restrictive(EvidenceVisibility::PrivateOwner);
                }
                EvidenceVisibility::RedactedAfterRevocation => {
                    *revoked = true;
                    *visibility = EvidenceVisibility::RedactedAfterRevocation;
                }
            }
        };

        if let Some(status) = self
            .evidence_status_resolver
            .status_for(&envelope.evidence_id)
        {
            apply_record_status(&status, &mut visibility, &mut revoked);
            if revoked {
                return (EvidenceVisibility::RedactedAfterRevocation, true);
            }
        }

        if is_derived_calculation || envelope.calculation_lineage.is_some() {
            match &envelope.calculation_lineage {
                None => {
                    visibility = visibility.most_restrictive(EvidenceVisibility::PrivateOwner);
                }
                Some(lineage) => {
                    for input_id in &lineage.input_evidence_ids {
                        match self.evidence_status_resolver.status_for(input_id) {
                            None => {
                                visibility =
                                    visibility.most_restrictive(EvidenceVisibility::PrivateOwner);
                            }
                            Some(status) => {
                                apply_record_status(&status, &mut visibility, &mut revoked);
                                if revoked {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }

        if revoked {
            (EvidenceVisibility::RedactedAfterRevocation, true)
        } else {
            (visibility, false)
        }
    }

    /// Phase 1 (Queueing): resolves an operator-approved enabled manifest,
    /// canonicalizes and schema-validates proposed arguments, computes the
    /// deterministic SHA-256 `CanonicalArgsDigest`, and evaluates 6-layer
    /// intersection authority without consuming single-use approvals yet.
    pub fn queue_invocation(
        &self,
        proposal: ProposedToolInvocation,
        snapshot: &AuthoritySnapshot,
    ) -> QueueOutcome {
        let key = ToolManifestKey::new(proposal.tool_id.clone(), proposal.tool_version.clone());

        if validate_timestamp_pair(&proposal.requested_at, proposal.requested_at_epoch_ms).is_err()
        {
            return QueueOutcome::Denied(Box::new(build_pre_canonical_denial(
                &proposal,
                snapshot,
                &key,
                BrokerCheckPhase::Queueing,
                BrokerDenialKind::InvalidTimestamp,
                &proposal.requested_at,
            )));
        }

        let manifest = match self.resolve_manifest_snapshot(&key) {
            Ok(manifest) => manifest,
            Err(denial_kind) => {
                return QueueOutcome::Denied(Box::new(build_pre_canonical_denial(
                    &proposal,
                    snapshot,
                    &key,
                    BrokerCheckPhase::Queueing,
                    denial_kind,
                    &proposal.requested_at,
                )));
            }
        };

        let canonical_args = match canonicalize_and_validate_args(&manifest, &proposal.raw_args) {
            Ok(args) => args,
            Err(err) => {
                return QueueOutcome::Denied(Box::new(build_pre_canonical_denial(
                    &proposal,
                    snapshot,
                    &key,
                    BrokerCheckPhase::Queueing,
                    BrokerDenialKind::CanonicalArgs(err),
                    &proposal.requested_at,
                )));
            }
        };

        let check = ExecutionAuthorityCheck {
            manifest: &manifest,
            canonical_args_digest: canonical_args.digest(),
            target_resource_id: &proposal.target_resource_id,
            requested_destination: &proposal.requested_destination,
            execution_disclosure_audience: &proposal.execution_disclosure_audience,
            execution_approval_id: proposal.execution_approval_id.as_ref(),
            require_approval: proposal.require_approval,
            additional_required_capabilities: &proposal.additional_required_capabilities,
            expected_policy_revision: None,
            now_epoch_ms: proposal.requested_at_epoch_ms,
            consume_approval: false,
        };

        let effective_authority =
            match evaluate_execution_authority(&check, snapshot, self.approval_verifier.as_ref()) {
                Ok(authority) => authority,
                Err(denial) => {
                    return QueueOutcome::Denied(Box::new(build_queue_authority_denial(
                        &proposal,
                        snapshot,
                        &canonical_args,
                        BrokerDenialKind::Authority(denial),
                    )));
                }
            };

        let approval_status = effective_authority
            .verified_approval
            .as_ref()
            .map(|approved| approved.status);
        let receipt = SanitizedToolCallReceipt {
            tool_call_id: proposal.call_id.clone(),
            run_id: snapshot.delegation.run_id().clone(),
            turn_id: snapshot.delegation.turn_id().clone(),
            room_id: effective_authority.room_id.clone(),
            bot_id: effective_authority.acting_bot_id.clone(),
            bot_version: effective_authority.acting_bot_version,
            tool_id: proposal.tool_id.clone(),
            tool_version: proposal.tool_version.clone(),
            status: ToolCallStatus::Authorized,
            revision: initial_revision(),
            execution_generation: snapshot.delegation.execution_generation(),
            execution_mode: proposal.execution_mode,
            canonical_args_digest: canonical_args.digest().clone(),
            safe_input_summary: canonical_args.safe_input_summary().to_owned(),
            outcome_summary: Some("queued after 6-layer authority intersection".to_owned()),
            approval_id: proposal.execution_approval_id.clone(),
            approval_status,
            disclosure_approval_id: None,
            denial_phase: None,
            denial_code: None,
            evidence_ids: Vec::new(),
            warnings: Vec::new(),
            requested_at: proposal.requested_at.clone(),
            started_at: None,
            completed_at: None,
        };

        let required_scopes = manifest.required_scopes().clone();
        let service_dependencies = manifest.service_dependencies().clone();

        QueueOutcome::Queued(Box::new(QueuedToolInvocation {
            proposal,
            manifest_key: key,
            required_scopes,
            service_dependencies,
            canonical_args,
            queued_authority: effective_authority,
            receipt,
        }))
    }

    /// Phase 2 (Pre-Execution Recheck + Worker Dispatch): re-verifies the
    /// operator manifest status, live membership, room policy revision, service
    /// ownership/scopes, bot capabilities, tool grants and atomically consumes
    /// any required single-use approval immediately before dispatching the
    /// worker.
    ///
    /// Any change or invalidation between queueing and execution refuses
    /// worker dispatch and emits a sanitized denied receipt attributed to the
    /// queued invocation.
    pub fn dispatch_queued(
        &self,
        queued: QueuedToolInvocation,
        live_snapshot: &AuthoritySnapshot,
        now_rfc3339: &str,
        now_epoch_ms: u64,
    ) -> DispatchOutcome {
        let parsed_now = match validate_timestamp_pair(now_rfc3339, now_epoch_ms) {
            Ok(dt) => dt,
            Err(()) => {
                return DispatchOutcome::Denied(Box::new(build_pre_exec_denial(
                    &queued,
                    BrokerDenialKind::InvalidTimestamp,
                    &queued.receipt.requested_at,
                )));
            }
        };
        let parsed_requested = validate_canonical_utc_timestamp(&queued.proposal.requested_at);
        if now_epoch_ms < queued.proposal.requested_at_epoch_ms
            || parsed_requested.is_ok_and(|req_dt| parsed_now < req_dt)
        {
            return DispatchOutcome::Denied(Box::new(build_pre_exec_denial(
                &queued,
                BrokerDenialKind::InvalidTimestamp,
                &queued.receipt.requested_at,
            )));
        }

        // Verify live delegation still refers to the exact same run, room, bot
        // and initiating principal that queued the invocation.
        if live_snapshot.delegation.run_id() != &queued.receipt.run_id
            || live_snapshot.delegation.initiating_user().id()
                != &queued.queued_authority.initiating_user_id
        {
            return DispatchOutcome::Denied(Box::new(build_pre_exec_denial(
                &queued,
                BrokerDenialKind::Authority(AuthorityDenial::new(
                    AuthorityDenialReason::DelegationInactive,
                )),
                now_rfc3339,
            )));
        }
        if live_snapshot.delegation.acting_bot_id() != &queued.queued_authority.acting_bot_id
            || live_snapshot.delegation.acting_bot_version()
                != queued.queued_authority.acting_bot_version
        {
            return DispatchOutcome::Denied(Box::new(build_pre_exec_denial(
                &queued,
                BrokerDenialKind::Authority(AuthorityDenial::new(
                    AuthorityDenialReason::BotIdentityMismatch,
                )),
                now_rfc3339,
            )));
        }
        if live_snapshot.delegation.room_id() != &queued.queued_authority.room_id {
            return DispatchOutcome::Denied(Box::new(build_pre_exec_denial(
                &queued,
                BrokerDenialKind::Authority(AuthorityDenial::new(
                    AuthorityDenialReason::RoomMismatch,
                )),
                now_rfc3339,
            )));
        }
        if live_snapshot.delegation.execution_generation() != queued.receipt.execution_generation {
            return DispatchOutcome::Denied(Box::new(build_pre_exec_denial(
                &queued,
                BrokerDenialKind::Authority(AuthorityDenial::new(
                    AuthorityDenialReason::StaleExecutionGeneration,
                )),
                now_rfc3339,
            )));
        }

        // Resolve and clone manifest, immediately releasing the registry read lock
        // before approval verification and worker dispatch.
        let manifest = match self.resolve_manifest_snapshot(&queued.manifest_key) {
            Ok(manifest) => manifest,
            Err(denial_kind) => {
                return DispatchOutcome::Denied(Box::new(build_pre_exec_denial(
                    &queued,
                    denial_kind,
                    now_rfc3339,
                )));
            }
        };

        let check = ExecutionAuthorityCheck {
            manifest: &manifest,
            canonical_args_digest: queued.canonical_args.digest(),
            target_resource_id: &queued.proposal.target_resource_id,
            requested_destination: &queued.proposal.requested_destination,
            execution_disclosure_audience: &queued.proposal.execution_disclosure_audience,
            execution_approval_id: queued.proposal.execution_approval_id.as_ref(),
            require_approval: queued.proposal.require_approval,
            additional_required_capabilities: &queued.proposal.additional_required_capabilities,
            expected_policy_revision: Some(queued.queued_authority.policy_revision),
            now_epoch_ms,
            consume_approval: true,
        };

        let live_authority = match evaluate_execution_authority(
            &check,
            live_snapshot,
            self.approval_verifier.as_ref(),
        ) {
            Ok(authority) => authority,
            Err(denial) => {
                return DispatchOutcome::Denied(Box::new(build_pre_exec_denial(
                    &queued,
                    BrokerDenialKind::Authority(denial),
                    now_rfc3339,
                )));
            }
        };

        // Build worker request strictly from canonicalized, validated arguments.
        let invocation_request = ToolInvocationRequest {
            call_id: queued.proposal.call_id.clone(),
            evidence_id: queued.proposal.evidence_id.clone(),
            run_id: queued.receipt.run_id.clone(),
            tool_id: queued.manifest_key.tool_id.clone(),
            tool_version: queued.manifest_key.version.clone(),
            execution_mode: queued.proposal.execution_mode,
            retrieved_at: now_rfc3339.to_owned(),
            input: queued.canonical_args.canonical_value().clone(),
        };

        let approval_status = live_authority
            .verified_approval
            .as_ref()
            .map(|approved| approved.status);

        let mut envelope =
            match self
                .worker
                .dispatch(&manifest, &invocation_request, &live_authority)
            {
                Ok(envelope) => envelope,
                Err(error) => {
                    let failure_code = worker_error_code(&error);
                    let receipt = SanitizedToolCallReceipt {
                        tool_call_id: queued.proposal.call_id.clone(),
                        run_id: queued.receipt.run_id.clone(),
                        turn_id: queued.receipt.turn_id.clone(),
                        room_id: live_authority.room_id.clone(),
                        bot_id: live_authority.acting_bot_id.clone(),
                        bot_version: live_authority.acting_bot_version,
                        tool_id: queued.manifest_key.tool_id.clone(),
                        tool_version: queued.manifest_key.version.clone(),
                        status: ToolCallStatus::Failed,
                        revision: next_revision(queued.receipt.revision)
                            .unwrap_or(queued.receipt.revision),
                        execution_generation: queued.receipt.execution_generation,
                        execution_mode: queued.proposal.execution_mode,
                        canonical_args_digest: queued.canonical_args.digest().clone(),
                        safe_input_summary: queued.canonical_args.safe_input_summary().to_owned(),
                        outcome_summary: Some(format!(
                            "worker execution failed at {}: {failure_code}",
                            BrokerCheckPhase::WorkerExecution.as_str()
                        )),
                        approval_id: queued.proposal.execution_approval_id.clone(),
                        approval_status,
                        disclosure_approval_id: None,
                        denial_phase: None,
                        denial_code: None,
                        evidence_ids: Vec::new(),
                        warnings: Vec::new(),
                        requested_at: queued.proposal.requested_at.clone(),
                        started_at: Some(now_rfc3339.to_owned()),
                        completed_at: Some(now_rfc3339.to_owned()),
                    };
                    return DispatchOutcome::WorkerFailed {
                        receipt: Box::new(receipt),
                        error: Box::new(error),
                    };
                }
            };

        // Defense in depth: verify worker output still satisfies envelope
        // identity, schema, and R014 invariants even for custom worker backends.
        if let Err(error) = verify_worker_envelope(&manifest, &invocation_request, &envelope) {
            let failure_code = worker_error_code(&error);
            let receipt = SanitizedToolCallReceipt {
                tool_call_id: queued.proposal.call_id.clone(),
                run_id: queued.receipt.run_id.clone(),
                turn_id: queued.receipt.turn_id.clone(),
                room_id: live_authority.room_id.clone(),
                bot_id: live_authority.acting_bot_id.clone(),
                bot_version: live_authority.acting_bot_version,
                tool_id: queued.manifest_key.tool_id.clone(),
                tool_version: queued.manifest_key.version.clone(),
                status: ToolCallStatus::Failed,
                revision: next_revision(queued.receipt.revision).unwrap_or(queued.receipt.revision),
                execution_generation: queued.receipt.execution_generation,
                execution_mode: queued.proposal.execution_mode,
                canonical_args_digest: queued.canonical_args.digest().clone(),
                safe_input_summary: queued.canonical_args.safe_input_summary().to_owned(),
                outcome_summary: Some(format!(
                    "worker output rejected at {}: {failure_code}",
                    BrokerCheckPhase::WorkerExecution.as_str()
                )),
                approval_id: queued.proposal.execution_approval_id.clone(),
                approval_status,
                disclosure_approval_id: None,
                denial_phase: None,
                denial_code: None,
                evidence_ids: Vec::new(),
                warnings: Vec::new(),
                requested_at: queued.proposal.requested_at.clone(),
                started_at: Some(now_rfc3339.to_owned()),
                completed_at: Some(now_rfc3339.to_owned()),
            };
            return DispatchOutcome::WorkerFailed {
                receipt: Box::new(receipt),
                error: Box::new(error),
            };
        }

        // Authoritatively clamp envelope visibility against the evidence status
        // resolver so caller-supplied input_visibility="room" on derived
        // calculations can never downgrade private, cross-room, or unverified
        // inputs. When revoked, redact the retained payload immediately via
        // EvidenceEnvelope::redact_after_revocation.
        let is_derived_calculation = manifest.effect_class().is_derived_calculation();
        let (effective_visibility, effective_revoked) = self.resolve_effective_evidence_state(
            &envelope,
            is_derived_calculation,
            &live_authority.room_id,
            &live_authority.initiating_user_id,
        );
        if effective_revoked {
            if let Err(err) =
                envelope.redact_after_revocation("source evidence revoked before publication")
            {
                let error = ToolExecutionError::EnvelopeInvalid {
                    key: manifest.key(),
                    reason: err.to_string(),
                };
                let failure_code = worker_error_code(&error);
                let receipt = SanitizedToolCallReceipt {
                    tool_call_id: queued.proposal.call_id.clone(),
                    run_id: queued.receipt.run_id.clone(),
                    turn_id: queued.receipt.turn_id.clone(),
                    room_id: live_authority.room_id.clone(),
                    bot_id: live_authority.acting_bot_id.clone(),
                    bot_version: live_authority.acting_bot_version,
                    tool_id: queued.manifest_key.tool_id.clone(),
                    tool_version: queued.manifest_key.version.clone(),
                    status: ToolCallStatus::Failed,
                    revision: next_revision(queued.receipt.revision)
                        .unwrap_or(queued.receipt.revision),
                    execution_generation: queued.receipt.execution_generation,
                    execution_mode: queued.proposal.execution_mode,
                    canonical_args_digest: queued.canonical_args.digest().clone(),
                    safe_input_summary: queued.canonical_args.safe_input_summary().to_owned(),
                    outcome_summary: Some(format!(
                        "worker output redaction failed at {}: {failure_code}",
                        BrokerCheckPhase::WorkerExecution.as_str()
                    )),
                    approval_id: queued.proposal.execution_approval_id.clone(),
                    approval_status,
                    disclosure_approval_id: None,
                    denial_phase: None,
                    denial_code: None,
                    evidence_ids: Vec::new(),
                    warnings: Vec::new(),
                    requested_at: queued.proposal.requested_at.clone(),
                    started_at: Some(now_rfc3339.to_owned()),
                    completed_at: Some(now_rfc3339.to_owned()),
                };
                return DispatchOutcome::WorkerFailed {
                    receipt: Box::new(receipt),
                    error: Box::new(error),
                };
            }
        } else {
            envelope.visibility = effective_visibility;
        }

        let safe_warnings: Vec<String> = envelope
            .warnings
            .iter()
            .filter(|warning| is_safe_public_summary(warning, MAX_WARNING_LEN))
            .cloned()
            .collect();

        let receipt = SanitizedToolCallReceipt {
            tool_call_id: queued.proposal.call_id.clone(),
            run_id: queued.receipt.run_id.clone(),
            turn_id: queued.receipt.turn_id.clone(),
            room_id: live_authority.room_id.clone(),
            bot_id: live_authority.acting_bot_id.clone(),
            bot_version: live_authority.acting_bot_version,
            tool_id: queued.manifest_key.tool_id.clone(),
            tool_version: queued.manifest_key.version.clone(),
            status: ToolCallStatus::Completed,
            revision: next_revision(queued.receipt.revision).unwrap_or(queued.receipt.revision),
            execution_generation: queued.receipt.execution_generation,
            execution_mode: queued.proposal.execution_mode,
            canonical_args_digest: queued.canonical_args.digest().clone(),
            safe_input_summary: queued.canonical_args.safe_input_summary().to_owned(),
            outcome_summary: Some(format!(
                "completed (visibility={}; awaiting pre-disclosure check)",
                envelope.visibility.as_str()
            )),
            approval_id: queued.proposal.execution_approval_id.clone(),
            approval_status,
            disclosure_approval_id: None,
            denial_phase: None,
            denial_code: None,
            evidence_ids: vec![envelope.evidence_id.clone()],
            warnings: safe_warnings,
            requested_at: queued.proposal.requested_at.clone(),
            started_at: Some(now_rfc3339.to_owned()),
            completed_at: Some(now_rfc3339.to_owned()),
        };

        DispatchOutcome::Executed(Box::new(ExecutedToolInvocation {
            run_id: queued.receipt.run_id,
            turn_id: queued.receipt.turn_id,
            room_id: live_authority.room_id,
            bot_id: live_authority.acting_bot_id,
            bot_version: live_authority.acting_bot_version,
            initiating_user_id: live_authority.initiating_user_id,
            execution_generation: queued.receipt.execution_generation,
            policy_revision: live_authority.policy_revision,
            manifest_key: queued.manifest_key,
            is_derived_calculation,
            required_scopes: queued.required_scopes,
            service_dependencies: queued.service_dependencies,
            canonical_args_digest: queued.canonical_args.digest().clone(),
            target_resource_id: queued.proposal.target_resource_id,
            effective_destination: live_authority.effective_destination,
            execution_approval_id: queued.proposal.execution_approval_id,
            executed_at_rfc3339: now_rfc3339.to_owned(),
            executed_at_epoch_ms: now_epoch_ms,
            envelope,
            receipt,
        }))
    }

    /// Phase 3 (Pre-Disclosure Recheck): verifies manifest enablement,
    /// authoritative evidence revocation/visibility, live 6-layer authority and
    /// separate disclosure authorization immediately before releasing a
    /// completed tool result to `target_audience`.
    ///
    /// When the tool read private data (`EvidenceVisibility::PrivateOwner`)
    /// with read permission only, attempting to publish into a room
    /// (`DisclosureAudience::Room`) fails closed without separate disclosure
    /// authorization and a distinct single-use disclosure approval, withholding
    /// the [`EvidenceEnvelope`] and emitting a sanitized denied receipt.
    pub fn authorize_disclosure(
        &self,
        executed: &ExecutedToolInvocation,
        target_audience: DisclosureAudience,
        disclosure_approval_id: Option<ApprovalId>,
        live_snapshot: &AuthoritySnapshot,
        disclosed_at: &str,
        disclosed_at_epoch_ms: u64,
    ) -> DisclosureOutcome {
        let parsed_disclosed = match validate_timestamp_pair(disclosed_at, disclosed_at_epoch_ms) {
            Ok(dt) => dt,
            Err(()) => {
                return DisclosureOutcome::Denied(Box::new(build_disclosure_denial(
                    executed,
                    disclosure_approval_id,
                    BrokerDenialKind::InvalidTimestamp,
                    &executed.executed_at_rfc3339,
                )));
            }
        };
        let parsed_executed = validate_canonical_utc_timestamp(&executed.executed_at_rfc3339);
        if disclosed_at_epoch_ms < executed.executed_at_epoch_ms
            || parsed_executed.is_ok_and(|exec_dt| parsed_disclosed < exec_dt)
        {
            return DisclosureOutcome::Denied(Box::new(build_disclosure_denial(
                executed,
                disclosure_approval_id,
                BrokerDenialKind::InvalidTimestamp,
                &executed.executed_at_rfc3339,
            )));
        }

        // Re-verify the operator manifest has not been disabled since dispatch.
        if let Err(denial_kind) = self.resolve_manifest_snapshot(&executed.manifest_key) {
            return DisclosureOutcome::Denied(Box::new(build_disclosure_denial(
                executed,
                disclosure_approval_id,
                denial_kind,
                disclosed_at,
            )));
        }

        // Re-query authoritative evidence visibility and post-dispatch revocation
        // bound to the target room and initiating owner.
        let effective_room_id = match &target_audience {
            DisclosureAudience::Room(room_id) => room_id,
            DisclosureAudience::PrivateOwner(_) => &executed.room_id,
        };
        let (effective_visibility, effective_revoked) = self.resolve_effective_evidence_state(
            &executed.envelope,
            executed.is_derived_calculation,
            effective_room_id,
            &executed.initiating_user_id,
        );

        let check = DisclosureAuthorityCheck {
            run_id: &executed.run_id,
            room_id: &executed.room_id,
            bot_id: &executed.bot_id,
            bot_version: executed.bot_version,
            initiating_user_id: &executed.initiating_user_id,
            execution_generation: executed.execution_generation,
            expected_policy_revision: executed.policy_revision,
            tool_key: &executed.manifest_key,
            required_scopes: &executed.required_scopes,
            service_dependencies: &executed.service_dependencies,
            canonical_args_digest: &executed.canonical_args_digest,
            target_resource_id: &executed.target_resource_id,
            effective_destination: &executed.effective_destination,
            envelope_visibility: effective_visibility,
            envelope_revoked: effective_revoked,
            execution_approval_id: executed.execution_approval_id.as_ref(),
            target_audience: &target_audience,
            disclosure_approval_id: disclosure_approval_id.as_ref(),
            now_epoch_ms: disclosed_at_epoch_ms,
        };

        let verified = match evaluate_disclosure_authority(
            &check,
            live_snapshot,
            self.approval_verifier.as_ref(),
        ) {
            Ok(verified) => verified,
            Err(denial) => {
                return DisclosureOutcome::Denied(Box::new(build_disclosure_denial(
                    executed,
                    disclosure_approval_id,
                    BrokerDenialKind::Disclosure(denial),
                    disclosed_at,
                )));
            }
        };

        let mut envelope = executed.envelope.clone();
        envelope.visibility = effective_visibility;

        let mut receipt = executed.receipt.clone();
        receipt.revision = next_revision(receipt.revision).unwrap_or(receipt.revision);
        receipt.disclosure_approval_id = verified
            .disclosure_approval
            .as_ref()
            .map(|approved| approved.approval_id.clone());
        let audience_label = match &verified.target_audience {
            DisclosureAudience::PrivateOwner(_) => "private_owner",
            DisclosureAudience::Room(_) => "room",
        };
        receipt.outcome_summary = Some(format!(
            "disclosed to {audience_label} after pre-disclosure recheck"
        ));

        DisclosureOutcome::Disclosed(Box::new(DisclosedToolResult {
            envelope,
            receipt,
            disclosure: verified,
            disclosed_at: disclosed_at.to_owned(),
        }))
    }

    /// Convenience orchestration running all three phases (queueing,
    /// pre-execution recheck + dispatch, pre-disclosure recheck) against a live
    /// [`AuthoritySnapshotProvider`].
    #[allow(clippy::too_many_arguments)]
    pub fn execute_and_disclose(
        &self,
        proposal: ProposedToolInvocation,
        target_disclosure_audience: DisclosureAudience,
        disclosure_approval_id: Option<ApprovalId>,
        snapshots: &dyn AuthoritySnapshotProvider,
        dispatch_at_rfc3339: &str,
        dispatch_at_epoch_ms: u64,
        disclose_at_rfc3339: &str,
        disclose_at_epoch_ms: u64,
    ) -> BrokerExecutionOutcome {
        let queue_snapshot = snapshots.snapshot_for(BrokerCheckPhase::Queueing);
        let queued = match self.queue_invocation(proposal, &queue_snapshot) {
            QueueOutcome::Queued(queued) => *queued,
            QueueOutcome::Denied(denial) => return BrokerExecutionOutcome::Denied(denial),
        };

        let pre_exec_snapshot = snapshots.snapshot_for(BrokerCheckPhase::PreExecutionRecheck);
        let executed = match self.dispatch_queued(
            queued,
            &pre_exec_snapshot,
            dispatch_at_rfc3339,
            dispatch_at_epoch_ms,
        ) {
            DispatchOutcome::Executed(executed) => *executed,
            DispatchOutcome::Denied(denial) => return BrokerExecutionOutcome::Denied(denial),
            DispatchOutcome::WorkerFailed { receipt, error } => {
                return BrokerExecutionOutcome::WorkerFailed { receipt, error };
            }
        };

        let pre_disclosure_snapshot =
            snapshots.snapshot_for(BrokerCheckPhase::PreDisclosureRecheck);
        match self.authorize_disclosure(
            &executed,
            target_disclosure_audience,
            disclosure_approval_id,
            &pre_disclosure_snapshot,
            disclose_at_rfc3339,
            disclose_at_epoch_ms,
        ) {
            DisclosureOutcome::Disclosed(result) => BrokerExecutionOutcome::Disclosed(result),
            DisclosureOutcome::Denied(denial) => BrokerExecutionOutcome::Denied(denial),
        }
    }
}

fn verify_worker_envelope(
    manifest: &ToolManifest,
    request: &ToolInvocationRequest,
    envelope: &EvidenceEnvelope,
) -> Result<(), ToolExecutionError> {
    if envelope.call_id != request.call_id
        || envelope.evidence_id != request.evidence_id
        || envelope.run_id != request.run_id
        || &envelope.tool_id != manifest.tool_id()
        || &envelope.tool_version != manifest.version()
        || envelope.effect_class != manifest.effect_class()
        || envelope.execution_mode != request.execution_mode
        || envelope.retrieved_at != request.retrieved_at
    {
        return Err(ToolExecutionError::EnvelopeInvalid {
            key: manifest.key(),
            reason: "worker returned evidence envelope with mismatched invocation binding"
                .to_owned(),
        });
    }

    manifest
        .validate_output(&envelope.output)
        .map_err(|error| ToolExecutionError::OutputSchemaViolation {
            key: manifest.key(),
            error,
        })?;

    let output_bytes = serde_json::to_vec(&envelope.output)
        .map_err(|err| ToolExecutionError::EnvelopeInvalid {
            key: manifest.key(),
            reason: err.to_string(),
        })?
        .len();
    let max_bytes = manifest.resource_limits().max_output_bytes;
    if output_bytes > max_bytes {
        return Err(ToolExecutionError::OutputLimitExceeded {
            key: manifest.key(),
            actual_bytes: output_bytes,
            max_bytes,
        });
    }

    envelope
        .validate()
        .map_err(|err| ToolExecutionError::EnvelopeInvalid {
            key: manifest.key(),
            reason: err.to_string(),
        })
}

fn build_pre_canonical_denial(
    proposal: &ProposedToolInvocation,
    snapshot: &AuthoritySnapshot,
    key: &ToolManifestKey,
    phase: BrokerCheckPhase,
    kind: BrokerDenialKind,
    completed_at: &str,
) -> BrokerDenial {
    let code = kind.code();
    let digest = rejected_args_digest(key, &proposal.raw_args, code);
    let safe_input_summary = build_rejected_input_summary(key, code);
    let safe_requested_at = sanitize_receipt_timestamp(&proposal.requested_at, None);
    let safe_timestamp = sanitize_receipt_timestamp(completed_at, Some(&safe_requested_at));

    let receipt = SanitizedToolCallReceipt {
        tool_call_id: proposal.call_id.clone(),
        run_id: snapshot.delegation.run_id().clone(),
        turn_id: snapshot.delegation.turn_id().clone(),
        room_id: snapshot.delegation.room_id().clone(),
        bot_id: snapshot.delegation.acting_bot_id().clone(),
        bot_version: snapshot.delegation.acting_bot_version(),
        tool_id: proposal.tool_id.clone(),
        tool_version: proposal.tool_version.clone(),
        status: ToolCallStatus::Denied,
        revision: initial_revision(),
        execution_generation: snapshot.delegation.execution_generation(),
        execution_mode: proposal.execution_mode,
        canonical_args_digest: digest,
        safe_input_summary,
        outcome_summary: Some(format!("denied at {}: {code}", phase.as_str())),
        approval_id: proposal.execution_approval_id.clone(),
        approval_status: None,
        disclosure_approval_id: None,
        denial_phase: Some(phase),
        denial_code: Some(code.to_owned()),
        evidence_ids: Vec::new(),
        warnings: Vec::new(),
        requested_at: safe_requested_at,
        started_at: None,
        completed_at: Some(safe_timestamp),
    };

    BrokerDenial {
        phase,
        kind,
        receipt,
    }
}

fn build_queue_authority_denial(
    proposal: &ProposedToolInvocation,
    snapshot: &AuthoritySnapshot,
    canonical_args: &CanonicalizedArgs,
    kind: BrokerDenialKind,
) -> BrokerDenial {
    let code = kind.code();
    let safe_requested_at = sanitize_receipt_timestamp(&proposal.requested_at, None);

    let receipt = SanitizedToolCallReceipt {
        tool_call_id: proposal.call_id.clone(),
        run_id: snapshot.delegation.run_id().clone(),
        turn_id: snapshot.delegation.turn_id().clone(),
        room_id: snapshot.delegation.room_id().clone(),
        bot_id: snapshot.delegation.acting_bot_id().clone(),
        bot_version: snapshot.delegation.acting_bot_version(),
        tool_id: proposal.tool_id.clone(),
        tool_version: proposal.tool_version.clone(),
        status: ToolCallStatus::Denied,
        revision: initial_revision(),
        execution_generation: snapshot.delegation.execution_generation(),
        execution_mode: proposal.execution_mode,
        canonical_args_digest: canonical_args.digest().clone(),
        safe_input_summary: canonical_args.safe_input_summary().to_owned(),
        outcome_summary: Some(format!(
            "denied at {}: {code}",
            BrokerCheckPhase::Queueing.as_str()
        )),
        approval_id: proposal.execution_approval_id.clone(),
        approval_status: None,
        disclosure_approval_id: None,
        denial_phase: Some(BrokerCheckPhase::Queueing),
        denial_code: Some(code.to_owned()),
        evidence_ids: Vec::new(),
        warnings: Vec::new(),
        requested_at: safe_requested_at.clone(),
        started_at: None,
        completed_at: Some(safe_requested_at),
    };

    BrokerDenial {
        phase: BrokerCheckPhase::Queueing,
        kind,
        receipt,
    }
}

fn build_pre_exec_denial(
    queued: &QueuedToolInvocation,
    kind: BrokerDenialKind,
    completed_at: &str,
) -> BrokerDenial {
    let code = kind.code();
    let safe_timestamp =
        sanitize_receipt_timestamp(completed_at, Some(&queued.receipt.requested_at));

    let receipt = SanitizedToolCallReceipt {
        tool_call_id: queued.receipt.tool_call_id.clone(),
        run_id: queued.receipt.run_id.clone(),
        turn_id: queued.receipt.turn_id.clone(),
        room_id: queued.receipt.room_id.clone(),
        bot_id: queued.receipt.bot_id.clone(),
        bot_version: queued.receipt.bot_version,
        tool_id: queued.manifest_key.tool_id.clone(),
        tool_version: queued.manifest_key.version.clone(),
        status: ToolCallStatus::Denied,
        revision: next_revision(queued.receipt.revision).unwrap_or(queued.receipt.revision),
        execution_generation: queued.receipt.execution_generation,
        execution_mode: queued.receipt.execution_mode,
        canonical_args_digest: queued.canonical_args.digest().clone(),
        safe_input_summary: queued.canonical_args.safe_input_summary().to_owned(),
        outcome_summary: Some(format!(
            "denied at {}: {code}",
            BrokerCheckPhase::PreExecutionRecheck.as_str()
        )),
        approval_id: queued.proposal.execution_approval_id.clone(),
        approval_status: None,
        disclosure_approval_id: None,
        denial_phase: Some(BrokerCheckPhase::PreExecutionRecheck),
        denial_code: Some(code.to_owned()),
        evidence_ids: Vec::new(),
        warnings: Vec::new(),
        requested_at: queued.receipt.requested_at.clone(),
        started_at: None,
        completed_at: Some(safe_timestamp),
    };

    BrokerDenial {
        phase: BrokerCheckPhase::PreExecutionRecheck,
        kind,
        receipt,
    }
}

fn build_disclosure_denial(
    executed: &ExecutedToolInvocation,
    disclosure_approval_id: Option<ApprovalId>,
    kind: BrokerDenialKind,
    completed_at: &str,
) -> BrokerDenial {
    let code = kind.code();
    let safe_timestamp =
        sanitize_receipt_timestamp(completed_at, Some(&executed.executed_at_rfc3339));

    let receipt = SanitizedToolCallReceipt {
        tool_call_id: executed.receipt.tool_call_id.clone(),
        run_id: executed.run_id.clone(),
        turn_id: executed.turn_id.clone(),
        room_id: executed.room_id.clone(),
        bot_id: executed.bot_id.clone(),
        bot_version: executed.bot_version,
        tool_id: executed.manifest_key.tool_id.clone(),
        tool_version: executed.manifest_key.version.clone(),
        status: ToolCallStatus::Denied,
        revision: next_revision(executed.receipt.revision).unwrap_or(executed.receipt.revision),
        execution_generation: executed.execution_generation,
        execution_mode: executed.receipt.execution_mode,
        canonical_args_digest: executed.canonical_args_digest.clone(),
        safe_input_summary: executed.receipt.safe_input_summary.clone(),
        outcome_summary: Some(format!(
            "denied at {}: {code} (private payload withheld)",
            BrokerCheckPhase::PreDisclosureRecheck.as_str()
        )),
        approval_id: executed.execution_approval_id.clone(),
        approval_status: executed.receipt.approval_status,
        disclosure_approval_id,
        denial_phase: Some(BrokerCheckPhase::PreDisclosureRecheck),
        denial_code: Some(code.to_owned()),
        evidence_ids: Vec::new(),
        warnings: Vec::new(),
        requested_at: executed.receipt.requested_at.clone(),
        started_at: executed.receipt.started_at.clone(),
        completed_at: Some(safe_timestamp),
    };

    BrokerDenial {
        phase: BrokerCheckPhase::PreDisclosureRecheck,
        kind,
        receipt,
    }
}

fn worker_error_code(error: &ToolExecutionError) -> &'static str {
    match error {
        ToolExecutionError::ManifestDenied(_) => "manifest_denied",
        ToolExecutionError::MissingHandler { .. } => "missing_handler",
        ToolExecutionError::InvalidTimestamp { .. } => "invalid_timestamp",
        ToolExecutionError::InputSchemaViolation { .. } => "input_schema_violation",
        ToolExecutionError::OutputSchemaViolation { .. } => "output_schema_violation",
        ToolExecutionError::OutputLimitExceeded { .. } => "output_limit_exceeded",
        ToolExecutionError::ProviderFailed { .. } => "provider_failed",
        ToolExecutionError::CalculationFailed { .. } => "calculation_failed",
        ToolExecutionError::EnvelopeInvalid { .. } => "envelope_invalid",
    }
}

fn is_valid_epoch_ms(epoch_ms: u64) -> bool {
    epoch_ms > 0 && epoch_ms <= i64::MAX as u64
}

fn validate_timestamp_pair(rfc3339: &str, epoch_ms: u64) -> Result<DateTime<Utc>, ()> {
    if !is_valid_epoch_ms(epoch_ms) {
        return Err(());
    }
    let parsed = validate_canonical_utc_timestamp(rfc3339).map_err(|_| ())?;
    let parsed_ms = u64::try_from(parsed.timestamp_millis()).map_err(|_| ())?;
    if parsed_ms != epoch_ms {
        return Err(());
    }
    Ok(parsed)
}

fn initial_revision() -> Revision {
    Revision::new(1).expect("revision 1 is always valid")
}

fn next_revision(current: Revision) -> Option<Revision> {
    current.checked_next().ok()
}

fn sanitize_receipt_timestamp(raw: &str, monotonic_fallback: Option<&str>) -> String {
    if validate_canonical_utc_timestamp(raw).is_ok() {
        raw.to_owned()
    } else if let Some(fallback) = monotonic_fallback {
        if validate_canonical_utc_timestamp(fallback).is_ok() {
            fallback.to_owned()
        } else {
            "1970-01-01T00:00:00Z".to_owned()
        }
    } else {
        "1970-01-01T00:00:00Z".to_owned()
    }
}

fn is_safe_public_summary(text: &str, max_chars: usize) -> bool {
    if text.trim().is_empty() || text.chars().count() > max_chars {
        return false;
    }
    if contains_sensitive_marker(text) || contains_personal_path_or_userinfo(text) {
        return false;
    }
    let lowered = text.to_ascii_lowercase();
    for forbidden in [
        "<think>",
        "</think>",
        "<reasoning>",
        "</reasoning>",
        "chain_of_thought",
        "private_reasoning",
        "hidden_instruction",
        "system_prompt",
        "raw_process_stream",
        "stdout:",
        "stderr:",
    ] {
        if lowered.contains(forbidden) {
            return false;
        }
    }
    true
}
