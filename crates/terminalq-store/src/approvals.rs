//! Durable invocation-bound single-use `approvals` (`max_uses = 1`),
//! serialized SQLite `BEGIN IMMEDIATE` atomic allowance consumption,
//! `approval.requested` / `approval.resolved` / `toolcall.status` durable events,
//! and linked redacted runtime audit records (`terminalq-03-runtime:T311`, R008, R009).

#![forbid(unsafe_code)]

use crate::bot_runs::{BotRunStoreError, EventCauseKind, append_validated_runtime_event_tx};
use crate::idempotency::{NewIdempotencyRecord, RequestFingerprint, insert_record, load_record};
use crate::runtime_audit::{
    RecordRuntimeAuditCommand, RuntimeAuditActionKind, RuntimeAuditStoreError,
    RuntimePolicyDecision, WITHHELD_AFTER_REVOCATION_SUMMARY, append_runtime_audit_record_tx,
    is_active_room_member_tx, is_valid_cursor_chars, parse_rfc3339_utc_epoch_ms,
    validate_safe_public_text,
};
use crate::runtime_bots::{
    ProcessingDestinationKind, ProcessingDestinationRecord, RuntimeConflictCode,
    RuntimeValidationError, is_valid_contract_identifier, load_room_grant_tx, principal_kind_tx,
    validate_utc_timestamp,
};
use crate::tool_calls::{REDACTED_INPUT_SUMMARY, parse_approval_status};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use std::fmt;
use terminalq_domain::approval::{
    ApprovalBinding, ApprovalBindingSpec, ApprovalDecisionKind, ApprovalError, ApprovalId,
    ApprovalInvocation, ApprovalRequest, ApprovalStatus, CanonicalArgsDigest, DisclosureAudience,
    SINGLE_USE_MAX_USES,
};
use terminalq_domain::bot::{BotId, BotVersion, ProcessingDestination, ToolId, ToolVersion};
use terminalq_domain::bot_run::{BotRunId, ExecutionGeneration, TurnId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};

const MAX_DISPLAY_NAME_CHARS: usize = 120;
const MAX_PURPOSE_CHARS: usize = 400;
const MAX_ACTION_SUMMARY_CHARS: usize = 240;
const MAX_RESOURCE_SUMMARY_CHARS: usize = 240;
const MAX_SAFE_INPUT_SUMMARY_CHARS: usize = 500;
const MAX_DECISION_NOTE_CHARS: usize = 240;
const MAX_APPROVAL_LIST_LIMIT: usize = 100;
const DEFAULT_APPROVAL_LIST_LIMIT: usize = 50;
const MAX_CURSOR_LEN: usize = 128;
const IDEMPOTENCY_OP_DECIDE_APPROVAL: &str = "runtime.approvals.decide";

/// Audience kind serialized on wire/events matching OpenAPI `DisclosureAudienceKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisclosureAudienceKind {
    PrivateOwner,
    Room,
}

impl DisclosureAudienceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrivateOwner => "private_owner",
            Self::Room => "room",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "private_owner" => Some(Self::PrivateOwner),
            "room" => Some(Self::Room),
            _ => None,
        }
    }
}

/// Wire-compatible disclosure audience matching OpenAPI `DisclosureAudience`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisclosureAudienceRecord {
    pub kind: DisclosureAudienceKind,
    #[serde(default)]
    pub principal_id: Option<String>,
    #[serde(default)]
    pub room_id: Option<String>,
}

impl DisclosureAudienceRecord {
    pub fn from_domain(value: &DisclosureAudience) -> Self {
        match value {
            DisclosureAudience::PrivateOwner(principal_id) => Self {
                kind: DisclosureAudienceKind::PrivateOwner,
                principal_id: Some(principal_id.as_str().to_owned()),
                room_id: None,
            },
            DisclosureAudience::Room(room_id) => Self {
                kind: DisclosureAudienceKind::Room,
                principal_id: None,
                room_id: Some(room_id.as_str().to_owned()),
            },
        }
    }

    pub fn to_domain(&self) -> Result<DisclosureAudience, RuntimeValidationError> {
        match self.kind {
            DisclosureAudienceKind::PrivateOwner => {
                if self.room_id.is_some() {
                    return Err(RuntimeValidationError::new(
                        "disclosure_audience",
                        "invalid_audience",
                        "private_owner disclosure audience must not set room_id",
                    ));
                }
                let raw = self.principal_id.as_deref().ok_or_else(|| {
                    RuntimeValidationError::new(
                        "disclosure_audience.principal_id",
                        "missing_principal_id",
                        "private_owner disclosure audience requires principal_id",
                    )
                })?;
                let pid = PrincipalId::parse(raw).map_err(|_| {
                    RuntimeValidationError::new(
                        "disclosure_audience.principal_id",
                        "invalid_identifier",
                        "disclosure_audience.principal_id must be a valid contract identifier",
                    )
                })?;
                Ok(DisclosureAudience::PrivateOwner(pid))
            }
            DisclosureAudienceKind::Room => {
                if self.principal_id.is_some() {
                    return Err(RuntimeValidationError::new(
                        "disclosure_audience",
                        "invalid_audience",
                        "room disclosure audience must not set principal_id",
                    ));
                }
                let raw = self.room_id.as_deref().ok_or_else(|| {
                    RuntimeValidationError::new(
                        "disclosure_audience.room_id",
                        "missing_room_id",
                        "room disclosure audience requires room_id",
                    )
                })?;
                let rid = RoomId::parse(raw).map_err(|_| {
                    RuntimeValidationError::new(
                        "disclosure_audience.room_id",
                        "invalid_identifier",
                        "disclosure_audience.room_id must be a valid contract identifier",
                    )
                })?;
                Ok(DisclosureAudience::Room(rid))
            }
        }
    }
}

/// Wire-compatible decision kind matching OpenAPI `ApprovalDecisionKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecisionWire {
    Approve,
    Deny,
}

impl ApprovalDecisionWire {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Deny => "deny",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "approve" => Some(Self::Approve),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }

    pub const fn from_domain(kind: ApprovalDecisionKind) -> Self {
        match kind {
            ApprovalDecisionKind::Approve => Self::Approve,
            ApprovalDecisionKind::Deny => Self::Deny,
        }
    }

    pub const fn to_domain(self) -> ApprovalDecisionKind {
        match self {
            Self::Approve => ApprovalDecisionKind::Approve,
            Self::Deny => ApprovalDecisionKind::Deny,
        }
    }
}

/// Wire-compatible immutable binding matching OpenAPI `ApprovalBinding`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalBindingRecord {
    pub binding_ref: String,
    pub tool_id: String,
    pub tool_version: String,
    pub canonical_args_digest: String,
    pub target_resource_id: String,
    pub acting_principal_id: String,
    pub disclosure_audience: DisclosureAudienceRecord,
    pub destination: ProcessingDestinationRecord,
    pub policy_revision: u64,
    pub max_uses: u32,
    pub expires_at: String,
}

/// Wire-compatible human decision record matching OpenAPI `ApprovalDecisionRecord`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalDecisionRecord {
    pub authorizer_principal_id: String,
    pub decision: ApprovalDecisionWire,
    pub policy_revision: u64,
    pub note: Option<String>,
    pub decided_at: String,
}

/// Persisted approval summary matching OpenAPI `ApprovalRequestSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRecord {
    pub approval_id: String,
    pub room_id: String,
    pub turn_id: String,
    pub run_id: String,
    pub tool_call_id: String,
    pub requester_bot_id: String,
    pub requester_bot_version: u32,
    pub requester_display_name: String,
    pub owner_principal_id: String,
    pub purpose: String,
    pub action_summary: String,
    pub affected_resource_summary: String,
    pub safe_input_summary: String,
    pub binding: ApprovalBindingRecord,
    pub status: String,
    pub revision: u64,
    pub uses_consumed: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<ApprovalDecisionRecord>,
    pub created_at: String,
    pub updated_at: String,
}

/// Paginated list matching OpenAPI `ApprovalList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalListRecord {
    pub principal_id: String,
    pub items: Vec<ApprovalRecord>,
    pub pending_count: u64,
    pub next_cursor: Option<String>,
    pub total: u64,
}

/// Result of [`ApprovalStore::decide_approval`] matching OpenAPI `ApprovalDecisionResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalDecisionOutcome {
    pub approval: ApprovalRecord,
    pub idempotent_replay: bool,
    #[serde(skip)]
    pub first_event_sequence: Option<i64>,
    #[serde(skip)]
    pub last_event_sequence: Option<i64>,
}

/// Verified approval metadata mirroring `ToolBroker`'s `VerifiedApproval`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedApprovalRecord {
    pub approval_id: ApprovalId,
    pub binding_ref: String,
    pub room_id: RoomId,
    pub run_id: BotRunId,
    pub tool_call_id: ResourceId,
    pub owner_principal_id: PrincipalId,
    pub authorizer_principal_id: PrincipalId,
    pub status: ApprovalStatus,
    pub revision: Revision,
    pub uses_consumed: u32,
    pub disclosure_audience: DisclosureAudience,
    pub destination: ProcessingDestination,
    pub policy_revision: Revision,
    pub consumed: bool,
}

/// Machine-readable reason explaining why an approval decision or consumption was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalRejectionReason {
    BotSelfApprovalForbidden,
    AuthorizerNotHumanOwner,
    NotPending,
    AlreadyDenied,
    AllowanceExhausted,
    Expired,
    Cancelled,
    Revoked,
    MembershipRevoked,
    ServiceRevoked,
    BotDisabled,
    ToolDisabled,
    RunNotActive,
    ToolCallNotActive,
    StaleExecutionGeneration,
    StalePolicyRevision,
    BindingMismatch,
    ArgsDigestMismatch,
    ToolMismatch,
    TargetMismatch,
    ActingPrincipalMismatch,
    DisclosureAudienceMismatch,
    DestinationMismatch,
    RunIdMismatch,
    ConflictingIdempotencyKey,
    StaleRevision,
}

impl ApprovalRejectionReason {
    pub const fn conflict_code(self) -> RuntimeConflictCode {
        match self {
            Self::NotPending | Self::AlreadyDenied => RuntimeConflictCode::ApprovalNotPending,
            Self::AllowanceExhausted => RuntimeConflictCode::AllowanceExhausted,
            Self::Expired => RuntimeConflictCode::ApprovalExpired,
            Self::Cancelled | Self::RunNotActive | Self::ToolCallNotActive => {
                RuntimeConflictCode::ApprovalCancelled
            }
            Self::Revoked | Self::MembershipRevoked | Self::ServiceRevoked => {
                RuntimeConflictCode::ApprovalRevoked
            }
            Self::BotDisabled => RuntimeConflictCode::BotDisabled,
            Self::ToolDisabled => RuntimeConflictCode::ToolDisabled,
            Self::StaleExecutionGeneration => RuntimeConflictCode::StaleExecutionGeneration,
            Self::StalePolicyRevision => RuntimeConflictCode::StalePolicyRevision,
            Self::BindingMismatch
            | Self::ArgsDigestMismatch
            | Self::ToolMismatch
            | Self::TargetMismatch
            | Self::ActingPrincipalMismatch
            | Self::DisclosureAudienceMismatch
            | Self::DestinationMismatch
            | Self::RunIdMismatch
            | Self::BotSelfApprovalForbidden
            | Self::AuthorizerNotHumanOwner => RuntimeConflictCode::BindingMismatch,
            Self::ConflictingIdempotencyKey => RuntimeConflictCode::ConflictingIdempotencyKey,
            Self::StaleRevision => RuntimeConflictCode::StaleRevision,
        }
    }

    pub const fn outcome_code(self) -> &'static str {
        match self {
            Self::BotSelfApprovalForbidden => "bot_self_approval_forbidden",
            Self::AuthorizerNotHumanOwner => "approval_authorizer_mismatch",
            Self::NotPending => "approval_not_pending",
            Self::AlreadyDenied => "approval_denied",
            Self::AllowanceExhausted => "approval_allowance_exhausted",
            Self::Expired => "approval_expired",
            Self::Cancelled => "approval_cancelled",
            Self::Revoked => "approval_revoked",
            Self::MembershipRevoked => "approval_membership_revoked",
            Self::ServiceRevoked => "approval_service_revoked",
            Self::BotDisabled => "bot_disabled",
            Self::ToolDisabled => "tool_disabled",
            Self::RunNotActive => "approval_run_not_active",
            Self::ToolCallNotActive => "approval_tool_call_not_active",
            Self::StaleExecutionGeneration => "stale_execution_generation",
            Self::StalePolicyRevision => "approval_policy_revision_mismatch",
            Self::BindingMismatch => "approval_binding_mismatch",
            Self::ArgsDigestMismatch => "approval_args_digest_mismatch",
            Self::ToolMismatch => "approval_tool_mismatch",
            Self::TargetMismatch => "approval_target_mismatch",
            Self::ActingPrincipalMismatch => "approval_principal_mismatch",
            Self::DisclosureAudienceMismatch => "approval_disclosure_audience_mismatch",
            Self::DestinationMismatch => "approval_destination_mismatch",
            Self::RunIdMismatch => "approval_run_mismatch",
            Self::ConflictingIdempotencyKey => "conflicting_idempotency_key",
            Self::StaleRevision => "stale_revision",
        }
    }
}

/// Controlled failures returned by [`ApprovalStore`].
#[derive(Debug)]
pub enum ApprovalStoreError {
    Validation(Vec<RuntimeValidationError>),
    Conflict {
        code: RuntimeConflictCode,
        reason: ApprovalRejectionReason,
        detail: String,
    },
    Forbidden {
        reason: ApprovalRejectionReason,
        detail: String,
    },
    NotFound(String),
    Storage(sqlx::Error),
    CorruptData(&'static str),
}

impl fmt::Display for ApprovalStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errors) => {
                write!(f, "approval validation failed ({} error(s))", errors.len())
            }
            Self::Conflict {
                code,
                reason,
                detail,
            } => write!(
                f,
                "approval conflict ({code} / {}): {detail}",
                reason.outcome_code()
            ),
            Self::Forbidden { reason, detail } => {
                write!(
                    f,
                    "approval forbidden ({}): {detail}",
                    reason.outcome_code()
                )
            }
            Self::NotFound(detail) => write!(f, "not found: {detail}"),
            Self::Storage(error) => write!(f, "approval storage error: {error}"),
            Self::CorruptData(detail) => write!(f, "corrupt approval data: {detail}"),
        }
    }
}

impl std::error::Error for ApprovalStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for ApprovalStoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<BotRunStoreError> for ApprovalStoreError {
    fn from(error: BotRunStoreError) -> Self {
        match error {
            BotRunStoreError::Validation(errs) => Self::Validation(errs),
            BotRunStoreError::Conflict { code, detail } => Self::Conflict {
                code,
                reason: ApprovalRejectionReason::StaleRevision,
                detail,
            },
            BotRunStoreError::Forbidden(detail) => Self::Forbidden {
                reason: ApprovalRejectionReason::AuthorizerNotHumanOwner,
                detail,
            },
            BotRunStoreError::NotFound(detail) => Self::NotFound(detail),
            BotRunStoreError::Storage(err) => Self::Storage(err),
            BotRunStoreError::CorruptData(msg) => Self::CorruptData(msg),
            BotRunStoreError::Domain(err) => Self::Conflict {
                code: RuntimeConflictCode::BindingMismatch,
                reason: ApprovalRejectionReason::BindingMismatch,
                detail: err.to_string(),
            },
        }
    }
}

impl From<RuntimeAuditStoreError> for ApprovalStoreError {
    fn from(error: RuntimeAuditStoreError) -> Self {
        match error {
            RuntimeAuditStoreError::Validation(errs) => Self::Validation(errs),
            RuntimeAuditStoreError::Conflict { code, detail } => Self::Conflict {
                code,
                reason: ApprovalRejectionReason::StaleRevision,
                detail,
            },
            RuntimeAuditStoreError::Forbidden(detail) => Self::Forbidden {
                reason: ApprovalRejectionReason::BotSelfApprovalForbidden,
                detail,
            },
            RuntimeAuditStoreError::NotFound(detail) => Self::NotFound(detail),
            RuntimeAuditStoreError::Storage(err) => Self::Storage(err),
            RuntimeAuditStoreError::CorruptData(msg) => Self::CorruptData(msg),
        }
    }
}

/// Command to create a pending single-use (`max_uses = 1`) invocation-bound approval request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestApprovalCommand {
    pub approval_id: ApprovalId,
    pub binding_ref: String,
    pub room_id: RoomId,
    pub turn_id: TurnId,
    pub run_id: BotRunId,
    pub tool_call_id: ResourceId,
    pub requester_bot_id: BotId,
    pub requester_bot_version: BotVersion,
    pub requester_display_name: String,
    pub owner_principal_id: PrincipalId,
    pub acting_principal_id: PrincipalId,
    pub tool_id: ToolId,
    pub tool_version: ToolVersion,
    pub canonical_args_digest: CanonicalArgsDigest,
    pub target_resource_id: ResourceId,
    pub disclosure_audience: DisclosureAudience,
    pub destination: ProcessingDestinationRecord,
    pub policy_revision: Revision,
    pub max_uses: u32,
    pub purpose: String,
    pub action_summary: String,
    pub affected_resource_summary: String,
    pub safe_input_summary: String,
    pub expires_at: String,
    pub created_at: String,
}

/// Command for a human owner to approve or deny a pending approval request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecideApprovalCommand {
    pub approval_id: ApprovalId,
    pub authorizer_principal_id: PrincipalId,
    pub decision: ApprovalDecisionKind,
    pub expected_policy_revision: Revision,
    pub expected_canonical_args_digest: CanonicalArgsDigest,
    pub note: Option<String>,
    pub idempotency_key: Option<IdempotencyKey>,
    pub decided_at: String,
}

/// Non-consuming verification query matching `ApprovalVerifier::verify_approval`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyApprovalCommand {
    pub approval_id: ApprovalId,
    pub invocation: ApprovalInvocation,
    pub expected_owner: PrincipalId,
    pub expected_execution_generation: Option<ExecutionGeneration>,
    pub expected_service_binding_id: Option<String>,
    pub occurred_at: String,
}

/// Atomic single-use verification and consumption command matching
/// `ApprovalVerifier::verify_and_consume_approval`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumeApprovalCommand {
    pub approval_id: ApprovalId,
    pub invocation: ApprovalInvocation,
    pub expected_owner: PrincipalId,
    pub expected_execution_generation: Option<ExecutionGeneration>,
    pub expected_service_binding_id: Option<String>,
    pub occurred_at: String,
}

impl ConsumeApprovalCommand {
    /// Builds a consumption command whose canonical UTC `occurred_at` matches
    /// `invocation.invoked_at_epoch_ms`.
    pub fn from_invocation(
        approval_id: ApprovalId,
        invocation: ApprovalInvocation,
        expected_owner: PrincipalId,
    ) -> Result<Self, RuntimeValidationError> {
        let occurred_at = format_epoch_ms_utc(invocation.invoked_at_epoch_ms)?;
        Ok(Self {
            approval_id,
            invocation,
            expected_owner,
            expected_execution_generation: None,
            expected_service_binding_id: None,
            occurred_at,
        })
    }
}

/// Verified preflight snapshot captured before invoking an approval continuation
/// executor (`F-003`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalResumePreflight {
    pub approval_id: ApprovalId,
    pub room_id: RoomId,
    pub turn_id: String,
    pub run_id: String,
    pub execution_generation: ExecutionGeneration,
    pub service_binding_id: Option<String>,
}

/// Committed durable event range recorded when a background continuation fails
/// after the HTTP inline wait elapsed (`F-002`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundFailureReceipt {
    pub room_id: RoomId,
    pub first_event_sequence: i64,
    pub last_event_sequence: i64,
}

/// Atomic single-use approval consumption plus reply-linked main-chat
/// follow-up contribution publication command (`terminalq-09-runtime-live-wiring:T907`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumeAndPublishApprovalFollowupCommand {
    pub approval_id: ApprovalId,
    pub expected_owner: PrincipalId,
    pub expected_execution_generation: Option<ExecutionGeneration>,
    pub expected_service_binding_id: Option<String>,
    pub contribution_kind: String,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub stance: Option<String>,
    pub occurred_at: String,
}

/// Committed receipt returned by [`ApprovalStore::consume_and_publish_followup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumedApprovalFollowupReceipt {
    pub approval: ApprovalRecord,
    pub room_id: RoomId,
    pub resumed_turn_id: String,
    pub resumed_run_id: String,
    pub published_contribution_id: String,
    pub parent_contribution_id: Option<String>,
    pub root_contribution_id: Option<String>,
    pub first_event_sequence: i64,
    pub last_event_sequence: i64,
}

/// Command for the human owner to revoke an unused pending or approved request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeApprovalCommand {
    pub approval_id: ApprovalId,
    pub actor_principal_id: PrincipalId,
    pub reason: String,
    pub occurred_at: String,
}

/// Command to cancel an unused pending or approved request (e.g. run cancellation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelApprovalCommand {
    pub approval_id: ApprovalId,
    pub actor_principal_id: Option<PrincipalId>,
    pub reason: String,
    pub occurred_at: String,
}

/// Query parameters matching `GET /api/v1/me/approvals`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListPersonalApprovalsQuery {
    pub principal_id: PrincipalId,
    pub status: Option<ApprovalStatus>,
    pub room_id: Option<RoomId>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
}

#[derive(sqlx::FromRow)]
struct ApprovalRow {
    approval_id: String,
    binding_ref: String,
    room_id: String,
    turn_id: String,
    run_id: String,
    tool_call_id: String,
    requester_bot_id: String,
    requester_bot_version: i64,
    requester_display_name: String,
    owner_principal_id: String,
    acting_principal_id: String,
    tool_id: String,
    tool_version: String,
    canonical_args_digest: String,
    target_resource_id: String,
    disclosure_audience_kind: String,
    disclosure_principal_id: Option<String>,
    disclosure_room_id: Option<String>,
    destination_kind: String,
    destination_json: String,
    policy_revision: i64,
    max_uses: i64,
    uses_consumed: i64,
    purpose: String,
    action_summary: String,
    affected_resource_summary: String,
    safe_input_summary: String,
    status: String,
    revision: i64,
    authorizer_principal_id: Option<String>,
    decision: Option<String>,
    decision_policy_revision: Option<i64>,
    decision_note: Option<String>,
    decided_at: Option<String>,
    expires_at: String,
    created_at: String,
    updated_at: String,
}

const APPROVAL_SELECT_COLUMNS: &str = "approval_id, binding_ref, room_id, turn_id, run_id, \
    tool_call_id, requester_bot_id, requester_bot_version, requester_display_name, \
    owner_principal_id, acting_principal_id, tool_id, tool_version, canonical_args_digest, \
    target_resource_id, disclosure_audience_kind, disclosure_principal_id, disclosure_room_id, \
    destination_kind, destination_json, policy_revision, max_uses, uses_consumed, purpose, \
    action_summary, affected_resource_summary, safe_input_summary, status, revision, \
    authorizer_principal_id, decision, decision_policy_revision, decision_note, decided_at, \
    expires_at, created_at, updated_at";

/// Cloneable SQLite store for invocation-bound single-use approvals and atomic
/// `BEGIN IMMEDIATE` allowance consumption.
#[derive(Debug, Clone)]
pub struct ApprovalStore {
    pool: SqlitePool,
}

impl ApprovalStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Returns `true` when the owning runtime or room bot run is currently
    /// blocked in `awaiting_approval` and eligible for automatic resumption.
    pub async fn is_run_awaiting_approval(
        &self,
        room_id: &RoomId,
        run_id: &BotRunId,
    ) -> Result<bool, ApprovalStoreError> {
        let runtime_status: Option<String> =
            sqlx::query_scalar("SELECT status FROM bot_runs WHERE run_id = ? AND room_id = ?")
                .bind(run_id.as_str())
                .bind(room_id.as_str())
                .fetch_optional(&self.pool)
                .await?;
        if runtime_status.as_deref() == Some("awaiting_approval") {
            return Ok(true);
        }
        let room_run_status: Option<String> =
            sqlx::query_scalar("SELECT status FROM room_bot_runs WHERE run_id = ? AND room_id = ?")
                .bind(run_id.as_str())
                .bind(room_id.as_str())
                .fetch_optional(&self.pool)
                .await?;
        Ok(room_run_status.as_deref() == Some("awaiting_approval"))
    }

    /// Looks up an already-published main-chat follow-up contribution strictly
    /// scoped to `approval_id` from committed `approval.resolved` durable events
    /// (`F-005`), never falling back to unscoped `room_messages` queries.
    pub async fn find_published_followup_contribution(
        &self,
        room_id: &RoomId,
        approval_id: &str,
    ) -> Result<Option<String>, ApprovalStoreError> {
        let payload_json: Option<String> = sqlx::query_scalar(
            "SELECT payload_json
             FROM durable_events
             WHERE room_id = ? AND event_type = 'approval.resolved' AND entity_id = ?
             ORDER BY room_sequence DESC
             LIMIT 1",
        )
        .bind(room_id.as_str())
        .bind(approval_id)
        .fetch_optional(&self.pool)
        .await?;
        if let Some(raw) = payload_json {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(ctb_id) = val
                    .get("published_contribution_id")
                    .and_then(|v| v.as_str())
                {
                    return Ok(Some(ctb_id.to_owned()));
                }
            }
        }
        Ok(None)
    }

    /// Re-verifies approval, run awaiting state, bot/tool/membership, and live
    /// service-binding invariants BEFORE invoking any continuation executor,
    /// returning the exact `execution_generation` and optional `service_binding_id`
    /// to pin on atomic consumption (`F-003`). Returns `Ok(None)` when the owning
    /// run is not awaiting approval.
    pub async fn prepare_approval_resume_preflight(
        &self,
        approval_id: &ApprovalId,
        expected_owner: &PrincipalId,
        occurred_at: &str,
    ) -> Result<Option<ApprovalResumePreflight>, ApprovalStoreError> {
        let (occurred_dt, _) = parse_rfc3339_utc_epoch_ms(occurred_at, "occurred_at")
            .map_err(|err| ApprovalStoreError::Validation(vec![err]))?;
        let mut conn = self.pool.acquire().await?;

        let Some(row) = load_approval_row_opt_tx(&mut conn, approval_id).await? else {
            return Err(ApprovalStoreError::NotFound(format!(
                "approval {approval_id} not found"
            )));
        };

        match principal_kind_tx(&mut conn, expected_owner)
            .await?
            .as_deref()
        {
            Some("human") => {}
            Some("bot") => {
                return Err(ApprovalStoreError::Forbidden {
                    reason: ApprovalRejectionReason::BotSelfApprovalForbidden,
                    detail: "bot principals cannot own or authorize approvals".to_owned(),
                });
            }
            Some(_) => return Err(ApprovalStoreError::CorruptData("unknown principal kind")),
            None => {
                return Err(ApprovalStoreError::NotFound(format!(
                    "expected owner principal {expected_owner} not found"
                )));
            }
        }

        if row.owner_principal_id != expected_owner.as_str() {
            return Err(ApprovalStoreError::Forbidden {
                reason: ApprovalRejectionReason::AuthorizerNotHumanOwner,
                detail: "expected owner does not match approval owner".to_owned(),
            });
        }

        let status = parse_approval_status(&row.status)
            .ok_or(ApprovalStoreError::CorruptData("unknown approval status"))?;
        if status == ApprovalStatus::Consumed || row.uses_consumed >= row.max_uses {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::AllowanceExhausted,
                reason: ApprovalRejectionReason::AllowanceExhausted,
                detail: format!("single-use approval {approval_id} already consumed"),
            });
        }
        if status != ApprovalStatus::Approved {
            let reason = match status {
                ApprovalStatus::Pending => ApprovalRejectionReason::NotPending,
                ApprovalStatus::Denied => ApprovalRejectionReason::AlreadyDenied,
                ApprovalStatus::Cancelled => ApprovalRejectionReason::Cancelled,
                ApprovalStatus::Expired => ApprovalRejectionReason::Expired,
                ApprovalStatus::Consumed | ApprovalStatus::Approved => unreachable!(),
            };
            return Err(ApprovalStoreError::Conflict {
                code: reason.conflict_code(),
                reason,
                detail: format!("approval {approval_id} is not approved (status: {status})"),
            });
        }

        let (expires_dt, _) = parse_rfc3339_utc_epoch_ms(&row.expires_at, "expires_at")
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval expires_at"))?;
        if occurred_dt >= expires_dt {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalExpired,
                reason: ApprovalRejectionReason::Expired,
                detail: format!("approval {approval_id} expired at {}", row.expires_at),
            });
        }

        let room_id = RoomId::parse(&row.room_id)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval room_id"))?;
        let bot_id = BotId::parse(&row.requester_bot_id)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval bot_id"))?;
        let stored_policy_rev = Revision::from_i64(row.policy_revision)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval policy_revision"))?;

        let run_row: Option<(String, i64)> = sqlx::query_as(
            "SELECT status, execution_generation
             FROM bot_runs
             WHERE run_id = ? AND turn_id = ? AND room_id = ?",
        )
        .bind(&row.run_id)
        .bind(&row.turn_id)
        .bind(&row.room_id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((run_status, run_generation)) = run_row else {
            return Ok(None);
        };
        let room_run_status: Option<String> =
            sqlx::query_scalar("SELECT status FROM room_bot_runs WHERE run_id = ? AND room_id = ?")
                .bind(&row.run_id)
                .bind(&row.room_id)
                .fetch_optional(&mut *conn)
                .await?;
        let is_awaiting = run_status == "awaiting_approval"
            || room_run_status.as_deref() == Some("awaiting_approval");
        if !is_awaiting {
            return Ok(None);
        }

        let bot_status: String = sqlx::query_scalar("SELECT status FROM bots WHERE bot_id = ?")
            .bind(&row.requester_bot_id)
            .fetch_one(&mut *conn)
            .await?;
        if bot_status != "active" {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::BotDisabled,
                reason: ApprovalRejectionReason::BotDisabled,
                detail: format!("bot {} is disabled", row.requester_bot_id),
            });
        }

        let manifest_status: String = sqlx::query_scalar(
            "SELECT status FROM tool_manifests WHERE tool_id = ? AND version = ?",
        )
        .bind(&row.tool_id)
        .bind(&row.tool_version)
        .fetch_one(&mut *conn)
        .await?;
        if manifest_status != "enabled" {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ToolDisabled,
                reason: ApprovalRejectionReason::ToolDisabled,
                detail: format!("tool {}@{} is disabled", row.tool_id, row.tool_version),
            });
        }

        if let Some(grant) = load_room_grant_tx(&mut conn, &room_id, &bot_id)
            .await
            .map_err(|_| ApprovalStoreError::CorruptData("failed to load room grant"))?
        {
            if grant.policy_revision != stored_policy_rev.get() {
                return Err(ApprovalStoreError::Conflict {
                    code: RuntimeConflictCode::StalePolicyRevision,
                    reason: ApprovalRejectionReason::StalePolicyRevision,
                    detail: "room grant policy_revision changed".to_owned(),
                });
            }
        }

        if !is_active_room_member_tx(&mut conn, &row.room_id, &row.acting_principal_id).await? {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalRevoked,
                reason: ApprovalRejectionReason::MembershipRevoked,
                detail: "acting principal is no longer an active member of the room".to_owned(),
            });
        }

        let binding_state: Option<(String, String)> = sqlx::query_as(
            "SELECT status, vault_status FROM service_bindings WHERE binding_id = ?",
        )
        .bind(&row.target_resource_id)
        .fetch_optional(&mut *conn)
        .await?;
        let service_binding_id = match binding_state {
            Some((sb_status, sb_vault_status)) => {
                if sb_status != "connected" || sb_vault_status != "available" {
                    return Err(ApprovalStoreError::Conflict {
                        code: RuntimeConflictCode::ApprovalRevoked,
                        reason: ApprovalRejectionReason::ServiceRevoked,
                        detail: format!(
                            "service binding {} is not connected/available (status={sb_status}, vault={sb_vault_status})",
                            row.target_resource_id
                        ),
                    });
                }
                Some(row.target_resource_id.clone())
            }
            None => None,
        };

        let tc_row: Option<(String, i64, i64)> = sqlx::query_as(
            "SELECT status, execution_generation, post_revocation_redacted
             FROM tool_calls
             WHERE tool_call_id = ? AND run_id = ? AND room_id = ?",
        )
        .bind(&row.tool_call_id)
        .bind(&row.run_id)
        .bind(&row.room_id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((tc_status, tc_generation, tc_redacted)) = tc_row else {
            return Err(ApprovalStoreError::NotFound(format!(
                "tool call {} not found",
                row.tool_call_id
            )));
        };
        if tc_redacted != 0 {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalRevoked,
                reason: ApprovalRejectionReason::Revoked,
                detail: "linked tool call has been redacted after revocation".to_owned(),
            });
        }
        if tc_generation != run_generation {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::StaleExecutionGeneration,
                reason: ApprovalRejectionReason::StaleExecutionGeneration,
                detail: "linked tool call execution_generation does not match active bot run"
                    .to_owned(),
            });
        }
        if !matches!(
            tc_status.as_str(),
            "requested" | "awaiting_approval" | "authorized" | "running"
        ) {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalCancelled,
                reason: ApprovalRejectionReason::ToolCallNotActive,
                detail: format!(
                    "linked tool call {} is in status {tc_status}",
                    row.tool_call_id
                ),
            });
        }

        let generation_u64 = u64::try_from(run_generation)
            .map_err(|_| ApprovalStoreError::CorruptData("negative execution_generation"))?;
        let execution_generation = ExecutionGeneration::new(generation_u64)
            .map_err(|_| ApprovalStoreError::CorruptData("invalid execution_generation"))?;

        Ok(Some(ApprovalResumePreflight {
            approval_id: approval_id.clone(),
            room_id,
            turn_id: row.turn_id,
            run_id: row.run_id,
            execution_generation,
            service_binding_id,
        }))
    }

    /// Returns the latest committed durable event sequence for `room_id`.
    pub async fn latest_room_event_sequence(
        &self,
        room_id: &RoomId,
    ) -> Result<i64, ApprovalStoreError> {
        let seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(
                 (SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?),
                 0
             )",
        )
        .bind(room_id.as_str())
        .fetch_one(&self.pool)
        .await?;
        Ok(seq)
    }

    /// Creates a pending single-use (`max_uses = 1`) invocation-bound approval,
    /// links the owning tool call in `awaiting_approval`, emits `approval.requested`
    /// (and `toolcall.status` when updated), and records a redacted audit entry
    /// in one `BEGIN IMMEDIATE` transaction.
    pub async fn request_approval(
        &self,
        cmd: RequestApprovalCommand,
    ) -> Result<ApprovalRecord, ApprovalStoreError> {
        let mut errors = Vec::new();
        if !is_valid_contract_identifier(cmd.approval_id.as_str()) {
            errors.push(RuntimeValidationError::new(
                "approval_id",
                "invalid_identifier",
                "approval_id must be a valid contract identifier",
            ));
        }
        if !is_valid_contract_identifier(&cmd.binding_ref) {
            errors.push(RuntimeValidationError::new(
                "binding_ref",
                "invalid_identifier",
                "binding_ref must be a valid contract identifier",
            ));
        }
        if !is_valid_contract_identifier(cmd.target_resource_id.as_str()) {
            errors.push(RuntimeValidationError::new(
                "target_resource_id",
                "invalid_identifier",
                "target_resource_id must be a valid contract identifier",
            ));
        }
        if cmd.max_uses != SINGLE_USE_MAX_USES {
            errors.push(RuntimeValidationError::new(
                "max_uses",
                "standing_approval_forbidden",
                "standing approvals are forbidden in v1: max_uses must be 1",
            ));
        }
        let requester_display_name = match validate_safe_public_text(
            &cmd.requester_display_name,
            "requester_display_name",
            MAX_DISPLAY_NAME_CHARS,
        ) {
            Ok(trimmed) => trimmed,
            Err(err) => {
                errors.push(err);
                String::new()
            }
        };
        let purpose = match validate_safe_public_text(&cmd.purpose, "purpose", MAX_PURPOSE_CHARS) {
            Ok(trimmed) => trimmed,
            Err(err) => {
                errors.push(err);
                String::new()
            }
        };
        let action_summary = match validate_safe_public_text(
            &cmd.action_summary,
            "action_summary",
            MAX_ACTION_SUMMARY_CHARS,
        ) {
            Ok(trimmed) => trimmed,
            Err(err) => {
                errors.push(err);
                String::new()
            }
        };
        let affected_resource_summary = match validate_safe_public_text(
            &cmd.affected_resource_summary,
            "affected_resource_summary",
            MAX_RESOURCE_SUMMARY_CHARS,
        ) {
            Ok(trimmed) => trimmed,
            Err(err) => {
                errors.push(err);
                String::new()
            }
        };
        let safe_input_summary = match validate_safe_public_text(
            &cmd.safe_input_summary,
            "safe_input_summary",
            MAX_SAFE_INPUT_SUMMARY_CHARS,
        ) {
            Ok(trimmed) => trimmed,
            Err(err) => {
                errors.push(err);
                String::new()
            }
        };
        let domain_destination = match cmd.destination.to_domain() {
            Ok(dest) => Some(dest),
            Err(err) => {
                errors.push(err);
                None
            }
        };
        let created_pair = match parse_rfc3339_utc_epoch_ms(&cmd.created_at, "created_at") {
            Ok(pair) => Some(pair),
            Err(err) => {
                errors.push(err);
                None
            }
        };
        let expires_pair = match parse_rfc3339_utc_epoch_ms(&cmd.expires_at, "expires_at") {
            Ok(pair) => Some(pair),
            Err(err) => {
                errors.push(err);
                None
            }
        };
        if let (Some((created_dt, created_ms)), Some((expires_dt, expires_ms))) =
            (created_pair, expires_pair)
        {
            if created_dt >= expires_dt || created_ms >= expires_ms {
                errors.push(RuntimeValidationError::new(
                    "expires_at",
                    "already_expired",
                    "expires_at must be strictly later than created_at",
                ));
            }
        }
        match &cmd.disclosure_audience {
            DisclosureAudience::PrivateOwner(principal_id) => {
                if principal_id != &cmd.owner_principal_id {
                    errors.push(RuntimeValidationError::new(
                        "disclosure_audience",
                        "audience_owner_mismatch",
                        "private_owner disclosure audience must match owner_principal_id",
                    ));
                }
            }
            DisclosureAudience::Room(room_id) => {
                if room_id != &cmd.room_id {
                    errors.push(RuntimeValidationError::new(
                        "disclosure_audience",
                        "audience_room_mismatch",
                        "room disclosure audience must match room_id",
                    ));
                }
            }
        }
        if !errors.is_empty() {
            return Err(ApprovalStoreError::Validation(errors));
        }
        let mut cmd = cmd;
        cmd.requester_display_name = requester_display_name;
        cmd.purpose = purpose;
        cmd.action_summary = action_summary;
        cmd.affected_resource_summary = affected_resource_summary;
        cmd.safe_input_summary = safe_input_summary;

        let (_, created_ms) = created_pair.expect("validated created_at");
        let (_, expires_ms) = expires_pair.expect("validated expires_at");
        let domain_destination = domain_destination.expect("validated destination");

        // Enforce pure domain binding and non-expired creation invariants.
        let binding = ApprovalBinding::new(ApprovalBindingSpec {
            tool_id: cmd.tool_id.clone(),
            tool_version: cmd.tool_version.clone(),
            canonical_args_digest: cmd.canonical_args_digest.clone(),
            target: cmd.target_resource_id.clone(),
            acting_principal: cmd.acting_principal_id.clone(),
            disclosure_audience: cmd.disclosure_audience.clone(),
            destination: domain_destination,
            expires_at_epoch_ms: expires_ms,
            policy_revision: cmd.policy_revision,
            max_uses: cmd.max_uses,
        })
        .map_err(map_domain_validation_error)?;
        let _domain_req = ApprovalRequest::new(
            cmd.approval_id.clone(),
            cmd.run_id.clone(),
            binding,
            created_ms,
        )
        .map_err(map_domain_validation_error)?;

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        // Owner principal MUST be human; bot owners/approvers fail closed.
        match principal_kind_tx(&mut tx, &cmd.owner_principal_id)
            .await?
            .as_deref()
        {
            Some("human") => {}
            Some("bot") => {
                return Err(ApprovalStoreError::Forbidden {
                    reason: ApprovalRejectionReason::BotSelfApprovalForbidden,
                    detail: "bot principals cannot own or decide approval requests".to_owned(),
                });
            }
            Some(_) => return Err(ApprovalStoreError::CorruptData("unknown principal kind")),
            None => {
                return Err(ApprovalStoreError::NotFound(format!(
                    "owner principal {} not found",
                    cmd.owner_principal_id
                )));
            }
        }
        if principal_kind_tx(&mut tx, &cmd.acting_principal_id)
            .await?
            .is_none()
        {
            return Err(ApprovalStoreError::NotFound(format!(
                "acting principal {} not found",
                cmd.acting_principal_id
            )));
        }

        // Duplicate approval_id or binding_ref fails closed.
        let dup: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM approvals WHERE approval_id = ? OR binding_ref = ?)",
        )
        .bind(cmd.approval_id.as_str())
        .bind(&cmd.binding_ref)
        .fetch_one(&mut *tx)
        .await?;
        if dup {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::VersionAlreadyExists,
                reason: ApprovalRejectionReason::StaleRevision,
                detail: "approval_id or binding_ref already exists".to_owned(),
            });
        }

        // Active room membership check for acting principal.
        if !is_active_room_member_tx(
            &mut tx,
            cmd.room_id.as_str(),
            cmd.acting_principal_id.as_str(),
        )
        .await?
        {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalRevoked,
                reason: ApprovalRejectionReason::MembershipRevoked,
                detail: format!(
                    "acting principal {} is not an active member of room {}",
                    cmd.acting_principal_id, cmd.room_id
                ),
            });
        }

        // Verify owning BotRun is active.
        let run_row: Option<(String, i64, String)> = sqlx::query_as(
            "SELECT status, execution_generation, bot_id
             FROM bot_runs
             WHERE run_id = ? AND turn_id = ? AND room_id = ?",
        )
        .bind(cmd.run_id.as_str())
        .bind(cmd.turn_id.as_str())
        .bind(cmd.room_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        let Some((run_status, run_generation, run_bot_id)) = run_row else {
            return Err(ApprovalStoreError::NotFound(format!(
                "bot run {} not found in room {}",
                cmd.run_id, cmd.room_id
            )));
        };
        if !matches!(
            run_status.as_str(),
            "queued" | "running" | "awaiting_approval"
        ) {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalCancelled,
                reason: ApprovalRejectionReason::RunNotActive,
                detail: format!(
                    "owning bot run {} is in terminal status {run_status}",
                    cmd.run_id
                ),
            });
        }
        if run_bot_id != cmd.requester_bot_id.as_str() {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::BindingMismatch,
                reason: ApprovalRejectionReason::BindingMismatch,
                detail: "requester_bot_id does not match owning bot run".to_owned(),
            });
        }

        // Verify bot is active and room grant policy_revision matches if configured.
        let bot_status: Option<String> =
            sqlx::query_scalar("SELECT status FROM bots WHERE bot_id = ?")
                .bind(cmd.requester_bot_id.as_str())
                .fetch_optional(&mut *tx)
                .await?;
        match bot_status.as_deref() {
            Some("active") => {}
            Some("disabled") => {
                return Err(ApprovalStoreError::Conflict {
                    code: RuntimeConflictCode::BotDisabled,
                    reason: ApprovalRejectionReason::BotDisabled,
                    detail: format!("bot {} is disabled", cmd.requester_bot_id),
                });
            }
            Some(_) => return Err(ApprovalStoreError::CorruptData("unknown bot status")),
            None => {
                return Err(ApprovalStoreError::NotFound(format!(
                    "bot {} not found",
                    cmd.requester_bot_id
                )));
            }
        }
        if let Some(grant) = load_room_grant_tx(&mut tx, &cmd.room_id, &cmd.requester_bot_id)
            .await
            .map_err(|_| ApprovalStoreError::CorruptData("failed to load bot room grant"))?
        {
            if grant.policy_revision != cmd.policy_revision.get() {
                return Err(ApprovalStoreError::Conflict {
                    code: RuntimeConflictCode::StalePolicyRevision,
                    reason: ApprovalRejectionReason::StalePolicyRevision,
                    detail: format!(
                        "approval policy_revision {} does not match active room grant policy_revision {}",
                        cmd.policy_revision.get(),
                        grant.policy_revision
                    ),
                });
            }
        }

        // Verify ToolManifest is enabled.
        let manifest_status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM tool_manifests WHERE tool_id = ? AND version = ?",
        )
        .bind(cmd.tool_id.as_str())
        .bind(cmd.tool_version.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        match manifest_status.as_deref() {
            Some("enabled") => {}
            Some("disabled") => {
                return Err(ApprovalStoreError::Conflict {
                    code: RuntimeConflictCode::ToolDisabled,
                    reason: ApprovalRejectionReason::ToolDisabled,
                    detail: format!(
                        "tool manifest {}@{} is disabled",
                        cmd.tool_id, cmd.tool_version
                    ),
                });
            }
            Some(_) => return Err(ApprovalStoreError::CorruptData("unknown manifest status")),
            None => {
                return Err(ApprovalStoreError::NotFound(format!(
                    "tool manifest {}@{} not found",
                    cmd.tool_id, cmd.tool_version
                )));
            }
        }

        // Verify owning tool_calls row exists, is active, and matches exact invocation binding.
        type ToolCallBindingRow = (
            String,
            i64,
            String,
            String,
            String,
            String,
            i64,
            i64,
            String,
            Option<String>,
            String,
            String,
            i64,
        );
        let tc_row: Option<ToolCallBindingRow> = sqlx::query_as(
            "SELECT bot_id, bot_version, tool_id, tool_version, canonical_args_digest,
                    status, revision, execution_generation, execution_mode, approval_id,
                    evidence_ids_json, safe_input_summary, post_revocation_redacted
             FROM tool_calls
             WHERE tool_call_id = ? AND run_id = ? AND room_id = ?",
        )
        .bind(cmd.tool_call_id.as_str())
        .bind(cmd.run_id.as_str())
        .bind(cmd.room_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        let Some((
            tc_bot_id,
            tc_bot_version,
            tc_tool_id,
            tc_tool_version,
            tc_digest,
            tc_status,
            tc_revision,
            tc_generation,
            tc_mode,
            tc_approval_id,
            tc_evidence_ids_json,
            tc_safe_input_summary,
            tc_redacted,
        )) = tc_row
        else {
            return Err(ApprovalStoreError::NotFound(format!(
                "tool call {} not found for run {} in room {}",
                cmd.tool_call_id, cmd.run_id, cmd.room_id
            )));
        };
        if tc_redacted != 0 {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalRevoked,
                reason: ApprovalRejectionReason::Revoked,
                detail: format!(
                    "tool call {} has been redacted after revocation and cannot request approval",
                    cmd.tool_call_id
                ),
            });
        }
        if !matches!(tc_status.as_str(), "requested" | "awaiting_approval") {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalCancelled,
                reason: ApprovalRejectionReason::ToolCallNotActive,
                detail: format!(
                    "tool call {} in status {tc_status} cannot request approval",
                    cmd.tool_call_id
                ),
            });
        }
        if tc_bot_id != cmd.requester_bot_id.as_str()
            || tc_bot_version != i64::from(cmd.requester_bot_version.get())
            || tc_tool_id != cmd.tool_id.as_str()
            || tc_tool_version != cmd.tool_version.as_str()
            || tc_digest != cmd.canonical_args_digest.as_str()
        {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::BindingMismatch,
                reason: ApprovalRejectionReason::BindingMismatch,
                detail: "approval request binding does not match owning tool call".to_owned(),
            });
        }

        let (audience_kind, disclosure_principal_id, disclosure_room_id) = match &cmd
            .disclosure_audience
        {
            DisclosureAudience::PrivateOwner(pid) => ("private_owner", Some(pid.as_str()), None),
            DisclosureAudience::Room(rid) => ("room", None, Some(rid.as_str())),
        };
        let destination_json = serde_json::to_string(&cmd.destination)
            .map_err(|_| ApprovalStoreError::CorruptData("serialize destination_json"))?;

        sqlx::query(
            "INSERT INTO approvals (
                approval_id, binding_ref, room_id, turn_id, run_id, tool_call_id,
                requester_bot_id, requester_bot_version, requester_display_name,
                owner_principal_id, acting_principal_id, tool_id, tool_version,
                canonical_args_digest, target_resource_id,
                disclosure_audience_kind, disclosure_principal_id, disclosure_room_id,
                destination_kind, destination_json, policy_revision,
                max_uses, uses_consumed, purpose, action_summary,
                affected_resource_summary, safe_input_summary,
                status, revision, authorizer_principal_id, decision,
                decision_policy_revision, decision_note, decided_at,
                expires_at, created_at, updated_at
             ) VALUES (
                ?, ?, ?, ?, ?, ?,
                ?, ?, ?,
                ?, ?, ?, ?,
                ?, ?,
                ?, ?, ?,
                ?, ?, ?,
                1, 0, ?, ?,
                ?, ?,
                'pending', 1, NULL, NULL,
                NULL, NULL, NULL,
                ?, ?, ?
             )",
        )
        .bind(cmd.approval_id.as_str())
        .bind(&cmd.binding_ref)
        .bind(cmd.room_id.as_str())
        .bind(cmd.turn_id.as_str())
        .bind(cmd.run_id.as_str())
        .bind(cmd.tool_call_id.as_str())
        .bind(cmd.requester_bot_id.as_str())
        .bind(i64::from(cmd.requester_bot_version.get()))
        .bind(&cmd.requester_display_name)
        .bind(cmd.owner_principal_id.as_str())
        .bind(cmd.acting_principal_id.as_str())
        .bind(cmd.tool_id.as_str())
        .bind(cmd.tool_version.as_str())
        .bind(cmd.canonical_args_digest.as_str())
        .bind(cmd.target_resource_id.as_str())
        .bind(audience_kind)
        .bind(disclosure_principal_id)
        .bind(disclosure_room_id)
        .bind(cmd.destination.kind.as_str())
        .bind(&destination_json)
        .bind(cmd.policy_revision.as_i64())
        .bind(&cmd.purpose)
        .bind(&cmd.action_summary)
        .bind(&cmd.affected_resource_summary)
        .bind(&cmd.safe_input_summary)
        .bind(&cmd.expires_at)
        .bind(&cmd.created_at)
        .bind(&cmd.created_at)
        .execute(&mut *tx)
        .await?;

        // Link tool_calls -> awaiting_approval + emit toolcall.status if needed.
        if tc_status != "awaiting_approval"
            || tc_approval_id.as_deref() != Some(cmd.approval_id.as_str())
        {
            let tc_rev = Revision::from_i64(tc_revision)
                .map_err(|_| ApprovalStoreError::CorruptData("invalid tool_call revision"))?;
            let next_tc_rev = tc_rev
                .checked_next()
                .map_err(|_| ApprovalStoreError::CorruptData("tool_call revision overflow"))?;
            let updated = sqlx::query(
                "UPDATE tool_calls
                 SET status = 'awaiting_approval',
                     approval_id = ?,
                     revision = ?
                 WHERE tool_call_id = ? AND revision = ?",
            )
            .bind(cmd.approval_id.as_str())
            .bind(next_tc_rev.as_i64())
            .bind(cmd.tool_call_id.as_str())
            .bind(tc_rev.as_i64())
            .execute(&mut *tx)
            .await?;
            if updated.rows_affected() != 1 {
                return Err(ApprovalStoreError::Conflict {
                    code: RuntimeConflictCode::StaleRevision,
                    reason: ApprovalRejectionReason::StaleRevision,
                    detail: "tool call changed concurrently while requesting approval".to_owned(),
                });
            }
            let evidence_ids: Vec<String> = serde_json::from_str(&tc_evidence_ids_json)
                .map_err(|_| ApprovalStoreError::CorruptData("invalid evidence_ids_json"))?;
            let tc_payload = json!({
                "tool_call_id": cmd.tool_call_id.as_str(),
                "run_id": cmd.run_id.as_str(),
                "turn_id": cmd.turn_id.as_str(),
                "bot_id": cmd.requester_bot_id.as_str(),
                "tool_id": cmd.tool_id.as_str(),
                "tool_version": cmd.tool_version.as_str(),
                "status": "awaiting_approval",
                "revision": next_tc_rev.get(),
                "execution_generation": u64::try_from(tc_generation)
                    .map_err(|_| ApprovalStoreError::CorruptData("invalid execution_generation"))?,
                "execution_mode": tc_mode,
                "approval_id": cmd.approval_id.as_str(),
                "evidence_ids": evidence_ids,
                "safe_input_summary": tc_safe_input_summary,
                "outcome_summary": "Awaiting single-use human approval.",
            });
            append_validated_runtime_event_tx(
                &mut tx,
                &cmd.room_id,
                "toolcall.status",
                cmd.tool_call_id.as_str(),
                next_tc_rev,
                EventCauseKind::System,
                Some(&cmd.acting_principal_id),
                &cmd.created_at,
                &tc_payload,
            )
            .await?;
        }

        let approval_rev = Revision::new(1).expect("revision 1 is valid");
        let requested_payload = json!({
            "approval_id": cmd.approval_id.as_str(),
            "run_id": cmd.run_id.as_str(),
            "tool_call_id": cmd.tool_call_id.as_str(),
            "requester_bot_id": cmd.requester_bot_id.as_str(),
            "owner_principal_id": cmd.owner_principal_id.as_str(),
            "tool_id": cmd.tool_id.as_str(),
            "tool_version": cmd.tool_version.as_str(),
            "canonical_args_digest": cmd.canonical_args_digest.as_str(),
            "target_resource_id": cmd.target_resource_id.as_str(),
            "disclosure_audience_kind": audience_kind,
            "destination_kind": cmd.destination.kind.as_str(),
            "policy_revision": cmd.policy_revision.get(),
            "max_uses": SINGLE_USE_MAX_USES,
            "expires_at": &cmd.expires_at,
            "revision": approval_rev.get(),
            "purpose": &cmd.purpose,
        });
        append_validated_runtime_event_tx(
            &mut tx,
            &cmd.room_id,
            "approval.requested",
            cmd.approval_id.as_str(),
            approval_rev,
            EventCauseKind::System,
            Some(&cmd.acting_principal_id),
            &cmd.created_at,
            &requested_payload,
        )
        .await?;

        let run_gen = u64::try_from(run_generation)
            .ok()
            .and_then(|g| ExecutionGeneration::new(g).ok());
        append_runtime_audit_record_tx(
            &mut tx,
            RecordRuntimeAuditCommand {
                audit_event_id: None,
                room_id: Some(cmd.room_id.clone()),
                principal_id: cmd.acting_principal_id.clone(),
                authorizer_principal_id: None,
                bot_id: Some(cmd.requester_bot_id.clone()),
                bot_version: Some(cmd.requester_bot_version),
                run_id: Some(cmd.run_id.clone()),
                execution_generation: run_gen,
                tool_id: Some(cmd.tool_id.clone()),
                tool_version: Some(cmd.tool_version.clone()),
                tool_call_id: Some(cmd.tool_call_id.clone()),
                approval_id: Some(cmd.approval_id.clone()),
                action_kind: RuntimeAuditActionKind::ApprovalRequested,
                policy_decision: RuntimePolicyDecision::RequireApproval,
                policy_revision: cmd.policy_revision,
                outcome_code: "approval_requested".to_owned(),
                outcome_summary: format!(
                    "Single-use approval requested for tool {}@{}.",
                    cmd.tool_id, cmd.tool_version
                ),
                occurred_at: cmd.created_at.clone(),
            },
        )
        .await?;

        let record = load_approval_tx(&mut tx, &cmd.approval_id).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Records an explicit human `approve` or `deny` decision on a pending
    /// single-use approval in one `BEGIN IMMEDIATE` transaction.
    ///
    /// Bot principals fail closed with [`ApprovalStoreError::Forbidden`] and a
    /// durable `approval_rejected` audit record. Expired, cancelled, non-pending,
    /// digest-mismatched, stale-policy or revoked-membership attempts fail closed
    /// with an explicit conflict and durable audit record.
    pub async fn decide_approval(
        &self,
        cmd: DecideApprovalCommand,
    ) -> Result<ApprovalDecisionOutcome, ApprovalStoreError> {
        let mut errors = Vec::new();
        let validated_note = match cmd.note.as_deref() {
            Some(note) => match validate_safe_public_text(note, "note", MAX_DECISION_NOTE_CHARS) {
                Ok(trimmed) => Some(trimmed),
                Err(err) => {
                    errors.push(err);
                    None
                }
            },
            None => None,
        };
        let decided_pair = match parse_rfc3339_utc_epoch_ms(&cmd.decided_at, "decided_at") {
            Ok(pair) => Some(pair),
            Err(err) => {
                errors.push(err);
                None
            }
        };
        if !errors.is_empty() {
            return Err(ApprovalStoreError::Validation(errors));
        }
        let mut cmd = cmd;
        cmd.note = validated_note;
        let (decided_dt, decided_ms) = decided_pair.expect("validated decided_at");

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        // Check authorizer principal kind FIRST so bot self-approval fails closed immediately.
        let authorizer_kind = principal_kind_tx(&mut tx, &cmd.authorizer_principal_id).await?;
        let existing_row = load_approval_row_opt_tx(&mut tx, &cmd.approval_id).await?;

        match authorizer_kind.as_deref() {
            None => {
                return Err(ApprovalStoreError::NotFound(format!(
                    "authorizer principal {} not found",
                    cmd.authorizer_principal_id
                )));
            }
            Some("bot") => {
                if let Some(ref row) = existing_row {
                    record_approval_rejection_audit_tx(
                        &mut tx,
                        row,
                        &cmd.authorizer_principal_id,
                        None,
                        RuntimePolicyDecision::FailClosed,
                        ApprovalRejectionReason::BotSelfApprovalForbidden,
                        "Bot principal attempted to decide an approval request; rejected fail-closed.",
                        &cmd.decided_at,
                    )
                    .await?;
                    tx.commit().await?;
                }
                return Err(ApprovalStoreError::Forbidden {
                    reason: ApprovalRejectionReason::BotSelfApprovalForbidden,
                    detail: format!(
                        "bot principal {} cannot decide or approve requests",
                        cmd.authorizer_principal_id
                    ),
                });
            }
            Some("human") => {}
            Some(_) => return Err(ApprovalStoreError::CorruptData("unknown principal kind")),
        }

        let Some(row) = existing_row else {
            return Err(ApprovalStoreError::NotFound(format!(
                "approval {} not found",
                cmd.approval_id
            )));
        };

        // Only the human owner may decide this approval.
        if row.owner_principal_id != cmd.authorizer_principal_id.as_str() {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &cmd.authorizer_principal_id,
                Some(&cmd.authorizer_principal_id),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::AuthorizerNotHumanOwner,
                "Non-owner principal attempted to decide approval request.",
                &cmd.decided_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Forbidden {
                reason: ApprovalRejectionReason::AuthorizerNotHumanOwner,
                detail: format!(
                    "principal {} is not the owner of approval {}",
                    cmd.authorizer_principal_id, cmd.approval_id
                ),
            });
        }

        // Check idempotency key before state conflicts so identical retries succeed cleanly.
        let fingerprint = compute_decision_fingerprint(
            &cmd.approval_id,
            cmd.decision,
            cmd.expected_policy_revision,
            &cmd.expected_canonical_args_digest,
            cmd.note.as_deref(),
        );
        if let Some(ref key) = cmd.idempotency_key {
            if let Some(stored) = load_record(
                &mut tx,
                &cmd.authorizer_principal_id,
                IDEMPOTENCY_OP_DECIDE_APPROVAL,
                key,
            )
            .await?
            {
                if stored.request_fingerprint.as_slice() == fingerprint.as_bytes()
                    && stored.resource_id == cmd.approval_id.as_str()
                {
                    let approval = decode_approval_row(row)?;
                    tx.commit().await?;
                    return Ok(ApprovalDecisionOutcome {
                        approval,
                        idempotent_replay: true,
                        first_event_sequence: None,
                        last_event_sequence: None,
                    });
                }
                record_approval_rejection_audit_tx(
                    &mut tx,
                    &row,
                    &cmd.authorizer_principal_id,
                    Some(&cmd.authorizer_principal_id),
                    RuntimePolicyDecision::Deny,
                    ApprovalRejectionReason::ConflictingIdempotencyKey,
                    "Idempotency key reused with conflicting approval decision parameters.",
                    &cmd.decided_at,
                )
                .await?;
                tx.commit().await?;
                return Err(ApprovalStoreError::Conflict {
                    code: RuntimeConflictCode::ConflictingIdempotencyKey,
                    reason: ApprovalRejectionReason::ConflictingIdempotencyKey,
                    detail: "idempotency key was already used for a different approval decision"
                        .to_owned(),
                });
            }
        }

        let current_status = parse_approval_status(&row.status)
            .ok_or(ApprovalStoreError::CorruptData("unknown approval status"))?;
        if current_status != ApprovalStatus::Pending {
            let reason = match current_status {
                ApprovalStatus::Consumed => ApprovalRejectionReason::AllowanceExhausted,
                ApprovalStatus::Expired => ApprovalRejectionReason::Expired,
                ApprovalStatus::Cancelled => ApprovalRejectionReason::Cancelled,
                ApprovalStatus::Denied => ApprovalRejectionReason::AlreadyDenied,
                ApprovalStatus::Approved => ApprovalRejectionReason::NotPending,
                ApprovalStatus::Pending => unreachable!(),
            };
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &cmd.authorizer_principal_id,
                Some(&cmd.authorizer_principal_id),
                RuntimePolicyDecision::Deny,
                reason,
                &format!("Approval decision rejected because approval is {current_status}."),
                &cmd.decided_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: reason.conflict_code(),
                reason,
                detail: format!(
                    "approval {} is not pending (status: {current_status})",
                    cmd.approval_id
                ),
            });
        }

        // Check expiry against decided_at; if expired, persist expired state durably!
        let (expires_dt, _) = parse_rfc3339_utc_epoch_ms(&row.expires_at, "expires_at")
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval expires_at"))?;
        if decided_dt >= expires_dt {
            transition_approval_expired_tx(
                &mut tx,
                &row,
                Some(&cmd.authorizer_principal_id),
                &cmd.decided_at,
            )
            .await?;
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &cmd.authorizer_principal_id,
                Some(&cmd.authorizer_principal_id),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::Expired,
                "Approval expired before human decision could be applied.",
                &cmd.decided_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalExpired,
                reason: ApprovalRejectionReason::Expired,
                detail: format!("approval {} expired at {}", cmd.approval_id, row.expires_at),
            });
        }

        // Verify owning BotRun is still active.
        let run_status: String = sqlx::query_scalar(
            "SELECT status FROM bot_runs WHERE run_id = ? AND turn_id = ? AND room_id = ?",
        )
        .bind(&row.run_id)
        .bind(&row.turn_id)
        .bind(&row.room_id)
        .fetch_one(&mut *tx)
        .await?;
        if !matches!(
            run_status.as_str(),
            "queued" | "running" | "awaiting_approval"
        ) {
            transition_approval_cancelled_tx(
                &mut tx,
                &row,
                Some(&cmd.authorizer_principal_id),
                "Owning bot run is no longer active.",
                &cmd.decided_at,
            )
            .await?;
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &cmd.authorizer_principal_id,
                Some(&cmd.authorizer_principal_id),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::RunNotActive,
                "Approval cancelled because owning bot run is no longer active.",
                &cmd.decided_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalCancelled,
                reason: ApprovalRejectionReason::RunNotActive,
                detail: format!(
                    "owning bot run {} is in terminal status {run_status}",
                    row.run_id
                ),
            });
        }

        // Verify canonical args digest and policy revision match.
        if row.canonical_args_digest != cmd.expected_canonical_args_digest.as_str() {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &cmd.authorizer_principal_id,
                Some(&cmd.authorizer_principal_id),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::ArgsDigestMismatch,
                "Approval decision rejected due to canonical_args_digest mismatch.",
                &cmd.decided_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::BindingMismatch,
                reason: ApprovalRejectionReason::ArgsDigestMismatch,
                detail: "expected_canonical_args_digest does not match approval binding".to_owned(),
            });
        }
        let stored_policy_rev = Revision::from_i64(row.policy_revision)
            .map_err(|_| ApprovalStoreError::CorruptData("negative approval policy_revision"))?;
        if cmd.expected_policy_revision != stored_policy_rev {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &cmd.authorizer_principal_id,
                Some(&cmd.authorizer_principal_id),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::StalePolicyRevision,
                "Approval decision rejected due to policy_revision mismatch.",
                &cmd.decided_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::StalePolicyRevision,
                reason: ApprovalRejectionReason::StalePolicyRevision,
                detail: format!(
                    "expected_policy_revision {} does not match bound policy_revision {}",
                    cmd.expected_policy_revision.get(),
                    stored_policy_rev.get()
                ),
            });
        }

        let room_id = RoomId::parse(&row.room_id)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval room_id"))?;
        let bot_id = BotId::parse(&row.requester_bot_id)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval bot_id"))?;
        if let Some(grant) = load_room_grant_tx(&mut tx, &room_id, &bot_id)
            .await
            .map_err(|_| ApprovalStoreError::CorruptData("failed to load room grant"))?
        {
            if grant.policy_revision != stored_policy_rev.get() {
                record_approval_rejection_audit_tx(
                    &mut tx,
                    &row,
                    &cmd.authorizer_principal_id,
                    Some(&cmd.authorizer_principal_id),
                    RuntimePolicyDecision::Deny,
                    ApprovalRejectionReason::StalePolicyRevision,
                    "Approval decision rejected because room grant policy_revision advanced.",
                    &cmd.decided_at,
                )
                .await?;
                tx.commit().await?;
                return Err(ApprovalStoreError::Conflict {
                    code: RuntimeConflictCode::StalePolicyRevision,
                    reason: ApprovalRejectionReason::StalePolicyRevision,
                    detail: format!(
                        "room grant policy_revision {} supersedes approval policy_revision {}",
                        grant.policy_revision,
                        stored_policy_rev.get()
                    ),
                });
            }
        }

        // Check active membership for acting principal.
        if !is_active_room_member_tx(&mut tx, &row.room_id, &row.acting_principal_id).await? {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &cmd.authorizer_principal_id,
                Some(&cmd.authorizer_principal_id),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::MembershipRevoked,
                "Approval decision rejected because acting principal membership was removed.",
                &cmd.decided_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalRevoked,
                reason: ApprovalRejectionReason::MembershipRevoked,
                detail: "acting principal is no longer an active member of the room".to_owned(),
            });
        }

        // Verify backing service binding, active bot, and enabled tool manifest when approving
        // (explicit `deny` remains allowed even after revoking a service binding, F-006).
        if cmd.decision == ApprovalDecisionKind::Approve {
            let binding_state: Option<(String, String)> = sqlx::query_as(
                "SELECT status, vault_status FROM service_bindings WHERE binding_id = ?",
            )
            .bind(&row.target_resource_id)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some((sb_status, sb_vault_status)) = binding_state {
                if sb_status != "connected" || sb_vault_status != "available" {
                    record_approval_rejection_audit_tx(
                        &mut tx,
                        &row,
                        &cmd.authorizer_principal_id,
                        Some(&cmd.authorizer_principal_id),
                        RuntimePolicyDecision::Deny,
                        ApprovalRejectionReason::ServiceRevoked,
                        "Approval decision rejected because backing personal service binding was revoked or unavailable.",
                        &cmd.decided_at,
                    )
                    .await?;
                    tx.commit().await?;
                    return Err(ApprovalStoreError::Conflict {
                        code: RuntimeConflictCode::ApprovalRevoked,
                        reason: ApprovalRejectionReason::ServiceRevoked,
                        detail: format!(
                            "service binding {} is not connected/available (status={sb_status}, vault={sb_vault_status})",
                            row.target_resource_id
                        ),
                    });
                }
            }
            let bot_status: String = sqlx::query_scalar("SELECT status FROM bots WHERE bot_id = ?")
                .bind(&row.requester_bot_id)
                .fetch_one(&mut *tx)
                .await?;
            if bot_status != "active" {
                record_approval_rejection_audit_tx(
                    &mut tx,
                    &row,
                    &cmd.authorizer_principal_id,
                    Some(&cmd.authorizer_principal_id),
                    RuntimePolicyDecision::Deny,
                    ApprovalRejectionReason::BotDisabled,
                    "Approval rejected because requesting bot is disabled.",
                    &cmd.decided_at,
                )
                .await?;
                tx.commit().await?;
                return Err(ApprovalStoreError::Conflict {
                    code: RuntimeConflictCode::BotDisabled,
                    reason: ApprovalRejectionReason::BotDisabled,
                    detail: format!("bot {} is disabled", row.requester_bot_id),
                });
            }
            let manifest_status: String = sqlx::query_scalar(
                "SELECT status FROM tool_manifests WHERE tool_id = ? AND version = ?",
            )
            .bind(&row.tool_id)
            .bind(&row.tool_version)
            .fetch_one(&mut *tx)
            .await?;
            if manifest_status != "enabled" {
                record_approval_rejection_audit_tx(
                    &mut tx,
                    &row,
                    &cmd.authorizer_principal_id,
                    Some(&cmd.authorizer_principal_id),
                    RuntimePolicyDecision::Deny,
                    ApprovalRejectionReason::ToolDisabled,
                    "Approval rejected because target tool manifest version is disabled.",
                    &cmd.decided_at,
                )
                .await?;
                tx.commit().await?;
                return Err(ApprovalStoreError::Conflict {
                    code: RuntimeConflictCode::ToolDisabled,
                    reason: ApprovalRejectionReason::ToolDisabled,
                    detail: format!("tool {}@{} is disabled", row.tool_id, row.tool_version),
                });
            }
        }

        // Cross-check pure domain ApprovalRequest decision transition.
        let mut domain_req = build_domain_approval_request(&row)?;
        let authorizer_principal = Principal::new(
            cmd.authorizer_principal_id.clone(),
            PrincipalKind::Human,
            "Human Authorizer",
        )
        .map_err(|_| ApprovalStoreError::CorruptData("invalid authorizer principal"))?;
        domain_req
            .apply_decision(
                &authorizer_principal,
                cmd.decision,
                decided_ms,
                stored_policy_rev,
            )
            .map_err(|err| map_domain_conflict_error(&err))?;

        let current_rev = Revision::from_i64(row.revision)
            .map_err(|_| ApprovalStoreError::CorruptData("invalid approval revision"))?;
        let next_rev = current_rev
            .checked_next()
            .map_err(|_| ApprovalStoreError::CorruptData("approval revision overflow"))?;
        let new_status = match cmd.decision {
            ApprovalDecisionKind::Approve => "approved",
            ApprovalDecisionKind::Deny => "denied",
        };
        let decision_wire = ApprovalDecisionWire::from_domain(cmd.decision);

        let updated = sqlx::query(
            "UPDATE approvals
             SET status = ?,
                 revision = ?,
                 authorizer_principal_id = ?,
                 decision = ?,
                 decision_policy_revision = ?,
                 decision_note = ?,
                 decided_at = ?,
                 updated_at = ?
             WHERE approval_id = ? AND status = 'pending' AND revision = ?",
        )
        .bind(new_status)
        .bind(next_rev.as_i64())
        .bind(cmd.authorizer_principal_id.as_str())
        .bind(decision_wire.as_str())
        .bind(stored_policy_rev.as_i64())
        .bind(cmd.note.as_deref())
        .bind(&cmd.decided_at)
        .bind(&cmd.decided_at)
        .bind(cmd.approval_id.as_str())
        .bind(current_rev.as_i64())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                reason: ApprovalRejectionReason::StaleRevision,
                detail: "approval changed concurrently during decision".to_owned(),
            });
        }

        let resolved_payload = json!({
            "approval_id": &row.approval_id,
            "run_id": &row.run_id,
            "tool_call_id": &row.tool_call_id,
            "status": new_status,
            "revision": next_rev.get(),
            "policy_revision": stored_policy_rev.get(),
            "uses_consumed": 0,
            "authorizer_principal_id": cmd.authorizer_principal_id.as_str(),
            "decision": decision_wire.as_str(),
            "resolved_at": &cmd.decided_at,
        });
        let (_evt_id, first_seq) = append_validated_runtime_event_tx(
            &mut tx,
            &room_id,
            "approval.resolved",
            &row.approval_id,
            next_rev,
            EventCauseKind::Mutation,
            Some(&cmd.authorizer_principal_id),
            &cmd.decided_at,
            &resolved_payload,
        )
        .await?;

        let mut last_seq = first_seq;
        if cmd.decision == ApprovalDecisionKind::Deny {
            if let Some(tc_seq) = transition_linked_tool_call_terminal_tx(
                &mut tx,
                &room_id,
                &row.tool_call_id,
                "denied",
                "Tool invocation denied by human resource owner.",
                Some(&cmd.authorizer_principal_id),
                &cmd.decided_at,
            )
            .await?
            {
                last_seq = tc_seq;
            }
        }

        if let Some(ref key) = cmd.idempotency_key {
            let room_revision: i64 =
                sqlx::query_scalar("SELECT revision FROM room_mutation_heads WHERE room_id = ?")
                    .bind(room_id.as_str())
                    .fetch_one(&mut *tx)
                    .await?;
            insert_record(
                &mut tx,
                NewIdempotencyRecord {
                    principal_id: &cmd.authorizer_principal_id,
                    room_id: &room_id,
                    operation: IDEMPOTENCY_OP_DECIDE_APPROVAL,
                    key,
                    request_fingerprint: &fingerprint,
                    resource_id: &row.approval_id,
                    room_revision,
                    entity_revision: next_rev.as_i64(),
                    first_event_sequence: first_seq,
                    last_event_sequence: last_seq,
                    created_at: &cmd.decided_at,
                },
            )
            .await?;
        }

        let (policy_decision, outcome_code, summary) = match cmd.decision {
            ApprovalDecisionKind::Approve => (
                RuntimePolicyDecision::Allow,
                "approval_approved",
                "Human owner approved single-use tool invocation.",
            ),
            ApprovalDecisionKind::Deny => (
                RuntimePolicyDecision::Deny,
                "approval_denied",
                "Human owner denied tool invocation.",
            ),
        };
        append_approval_audit_tx(
            &mut tx,
            &row,
            &cmd.authorizer_principal_id,
            Some(&cmd.authorizer_principal_id),
            RuntimeAuditActionKind::ApprovalDecided,
            policy_decision,
            outcome_code,
            summary,
            &cmd.decided_at,
        )
        .await?;

        let approval = load_approval_tx(&mut tx, &cmd.approval_id).await?;
        tx.commit().await?;
        Ok(ApprovalDecisionOutcome {
            approval,
            idempotent_replay: false,
            first_event_sequence: Some(first_seq),
            last_event_sequence: Some(last_seq),
        })
    }

    /// Non-consuming verification matching `ToolBroker`'s `ApprovalVerifier::verify_approval`.
    pub async fn verify_approval(
        &self,
        cmd: VerifyApprovalCommand,
    ) -> Result<VerifiedApprovalRecord, ApprovalStoreError> {
        let mut tx = self.pool.begin().await?;
        let verified = verify_approval_inner_tx(
            &mut tx,
            &cmd.approval_id,
            &cmd.invocation,
            &cmd.expected_owner,
            cmd.expected_execution_generation,
            cmd.expected_service_binding_id.as_deref(),
            &cmd.occurred_at,
            false,
        )
        .await?;
        tx.commit().await?;
        Ok(verified)
    }

    /// Serialized `BEGIN IMMEDIATE` atomic single-use allowance verification and
    /// consumption matching `ToolBroker`'s `ApprovalVerifier::verify_and_consume_approval`.
    ///
    /// Guarantees that under concurrent races at most ONE authorized caller
    /// consumes `uses_consumed: 0 -> 1`, emits `approval.resolved (consumed)` +
    /// `toolcall.status (authorized)`, and appends an `approval_consumed` audit
    /// record. Every invalid, expired, cancelled, revoked, changed-input or
    /// losing-race attempt fails closed with an explicit conflict/reason and
    /// durably records its `approval_rejected` audit entry.
    pub async fn verify_and_consume_approval(
        &self,
        cmd: ConsumeApprovalCommand,
    ) -> Result<VerifiedApprovalRecord, ApprovalStoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        match verify_approval_inner_tx(
            &mut tx,
            &cmd.approval_id,
            &cmd.invocation,
            &cmd.expected_owner,
            cmd.expected_execution_generation,
            cmd.expected_service_binding_id.as_deref(),
            &cmd.occurred_at,
            true,
        )
        .await
        {
            Ok(verified) => {
                tx.commit().await?;
                Ok(verified)
            }
            Err(err) => {
                // If verify_approval_inner_tx recorded durable rejection state/audit inside tx,
                // commit that rejection record before returning the explicit failure!
                match &err {
                    ApprovalStoreError::Conflict { .. } | ApprovalStoreError::Forbidden { .. } => {
                        tx.commit().await?;
                    }
                    _ => {
                        tx.rollback().await?;
                    }
                }
                Err(err)
            }
        }
    }

    /// Human owner revokes an unused `pending` or `approved` approval before
    /// execution, emitting `approval.resolved (cancelled)`, denying the linked
    /// tool call, and appending a redacted audit record.
    pub async fn revoke_approval(
        &self,
        cmd: RevokeApprovalCommand,
    ) -> Result<ApprovalRecord, ApprovalStoreError> {
        let mut errors = Vec::new();
        let trimmed_reason =
            match validate_safe_public_text(&cmd.reason, "reason", MAX_DECISION_NOTE_CHARS) {
                Ok(trimmed) => trimmed,
                Err(err) => {
                    errors.push(err);
                    String::new()
                }
            };
        if let Err(err) = validate_utc_timestamp(&cmd.occurred_at, "occurred_at") {
            errors.push(err);
        }
        if !errors.is_empty() {
            return Err(ApprovalStoreError::Validation(errors));
        }
        let mut cmd = cmd;
        cmd.reason = trimmed_reason;

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor_kind = principal_kind_tx(&mut tx, &cmd.actor_principal_id).await?;
        let existing_row = load_approval_row_opt_tx(&mut tx, &cmd.approval_id).await?;
        match actor_kind.as_deref() {
            None => {
                return Err(ApprovalStoreError::NotFound(format!(
                    "principal {} not found",
                    cmd.actor_principal_id
                )));
            }
            Some("bot") => {
                if let Some(ref row) = existing_row {
                    record_approval_rejection_audit_tx(
                        &mut tx,
                        row,
                        &cmd.actor_principal_id,
                        None,
                        RuntimePolicyDecision::FailClosed,
                        ApprovalRejectionReason::BotSelfApprovalForbidden,
                        "Bot principal attempted to revoke an approval request.",
                        &cmd.occurred_at,
                    )
                    .await?;
                    tx.commit().await?;
                }
                return Err(ApprovalStoreError::Forbidden {
                    reason: ApprovalRejectionReason::BotSelfApprovalForbidden,
                    detail: "bot principals cannot revoke approvals".to_owned(),
                });
            }
            Some("human") => {}
            Some(_) => return Err(ApprovalStoreError::CorruptData("unknown principal kind")),
        }

        let Some(row) = existing_row else {
            return Err(ApprovalStoreError::NotFound(format!(
                "approval {} not found",
                cmd.approval_id
            )));
        };
        if row.owner_principal_id != cmd.actor_principal_id.as_str() {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &cmd.actor_principal_id,
                Some(&cmd.actor_principal_id),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::AuthorizerNotHumanOwner,
                "Non-owner principal attempted to revoke approval.",
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Forbidden {
                reason: ApprovalRejectionReason::AuthorizerNotHumanOwner,
                detail: "only the human resource owner may revoke an approval".to_owned(),
            });
        }

        let status = parse_approval_status(&row.status)
            .ok_or(ApprovalStoreError::CorruptData("unknown approval status"))?;
        if !matches!(status, ApprovalStatus::Pending | ApprovalStatus::Approved) {
            let reason = match status {
                ApprovalStatus::Consumed => ApprovalRejectionReason::AllowanceExhausted,
                ApprovalStatus::Expired => ApprovalRejectionReason::Expired,
                ApprovalStatus::Cancelled => ApprovalRejectionReason::Cancelled,
                ApprovalStatus::Denied => ApprovalRejectionReason::AlreadyDenied,
                ApprovalStatus::Pending | ApprovalStatus::Approved => unreachable!(),
            };
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &cmd.actor_principal_id,
                Some(&cmd.actor_principal_id),
                RuntimePolicyDecision::Deny,
                reason,
                &format!("Cannot revoke approval in terminal status {status}."),
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: reason.conflict_code(),
                reason,
                detail: format!(
                    "cannot revoke approval {} in status {status}",
                    cmd.approval_id
                ),
            });
        }

        transition_approval_cancelled_tx(
            &mut tx,
            &row,
            Some(&cmd.actor_principal_id),
            &cmd.reason,
            &cmd.occurred_at,
        )
        .await?;
        append_approval_audit_tx(
            &mut tx,
            &row,
            &cmd.actor_principal_id,
            Some(&cmd.actor_principal_id),
            RuntimeAuditActionKind::ApprovalRejected,
            RuntimePolicyDecision::Redact,
            "approval_revoked",
            &cmd.reason,
            &cmd.occurred_at,
        )
        .await?;

        let record = load_approval_tx(&mut tx, &cmd.approval_id).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Cancels an unused `pending` or `approved` approval (e.g. run cancellation
    /// or membership revocation), emitting `approval.resolved (cancelled)` and
    /// `toolcall.status (cancelled)` plus a redacted audit entry.
    pub async fn cancel_approval(
        &self,
        cmd: CancelApprovalCommand,
    ) -> Result<ApprovalRecord, ApprovalStoreError> {
        let mut errors = Vec::new();
        let trimmed_reason =
            match validate_safe_public_text(&cmd.reason, "reason", MAX_DECISION_NOTE_CHARS) {
                Ok(trimmed) => trimmed,
                Err(err) => {
                    errors.push(err);
                    String::new()
                }
            };
        if let Err(err) = validate_utc_timestamp(&cmd.occurred_at, "occurred_at") {
            errors.push(err);
        }
        if !errors.is_empty() {
            return Err(ApprovalStoreError::Validation(errors));
        }
        let mut cmd = cmd;
        cmd.reason = trimmed_reason;

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(row) = load_approval_row_opt_tx(&mut tx, &cmd.approval_id).await? else {
            return Err(ApprovalStoreError::NotFound(format!(
                "approval {} not found",
                cmd.approval_id
            )));
        };

        let human_actor = match cmd.actor_principal_id.as_ref() {
            Some(actor) => match principal_kind_tx(&mut tx, actor).await?.as_deref() {
                Some("human") => {
                    let is_authorized = row.owner_principal_id == actor.as_str()
                        || row.acting_principal_id == actor.as_str()
                        || is_active_room_member_tx(&mut tx, &row.room_id, actor.as_str()).await?
                        || sqlx::query_scalar::<_, bool>(
                            "SELECT EXISTS(SELECT 1 FROM rooms WHERE id = ? AND owner_principal_id = ?)",
                        )
                        .bind(&row.room_id)
                        .bind(actor.as_str())
                        .fetch_one(&mut *tx)
                        .await?;
                    if !is_authorized {
                        record_approval_rejection_audit_tx(
                            &mut tx,
                            &row,
                            actor,
                            Some(actor),
                            RuntimePolicyDecision::Deny,
                            ApprovalRejectionReason::AuthorizerNotHumanOwner,
                            "Unauthorized human principal attempted to cancel another user's approval.",
                            &cmd.occurred_at,
                        )
                        .await?;
                        tx.commit().await?;
                        return Err(ApprovalStoreError::Forbidden {
                            reason: ApprovalRejectionReason::AuthorizerNotHumanOwner,
                            detail: format!(
                                "principal {actor} is not authorized to cancel approval {}",
                                cmd.approval_id
                            ),
                        });
                    }
                    Some(actor.clone())
                }
                Some("bot") => {
                    record_approval_rejection_audit_tx(
                        &mut tx,
                        &row,
                        actor,
                        None,
                        RuntimePolicyDecision::FailClosed,
                        ApprovalRejectionReason::BotSelfApprovalForbidden,
                        "Bot principal attempted to cancel an approval directly.",
                        &cmd.occurred_at,
                    )
                    .await?;
                    tx.commit().await?;
                    return Err(ApprovalStoreError::Forbidden {
                        reason: ApprovalRejectionReason::BotSelfApprovalForbidden,
                        detail: "bot principals cannot cancel human approvals".to_owned(),
                    });
                }
                Some(_) => return Err(ApprovalStoreError::CorruptData("unknown principal kind")),
                None => {
                    return Err(ApprovalStoreError::NotFound(format!(
                        "principal {actor} not found"
                    )));
                }
            },
            None => None,
        };

        let status = parse_approval_status(&row.status)
            .ok_or(ApprovalStoreError::CorruptData("unknown approval status"))?;
        if !matches!(status, ApprovalStatus::Pending | ApprovalStatus::Approved) {
            let reason = match status {
                ApprovalStatus::Consumed => ApprovalRejectionReason::AllowanceExhausted,
                ApprovalStatus::Expired => ApprovalRejectionReason::Expired,
                ApprovalStatus::Cancelled => ApprovalRejectionReason::Cancelled,
                ApprovalStatus::Denied => ApprovalRejectionReason::AlreadyDenied,
                ApprovalStatus::Pending | ApprovalStatus::Approved => unreachable!(),
            };
            let acting_pid = human_actor.clone().unwrap_or_else(|| {
                PrincipalId::parse(&row.acting_principal_id).expect("valid stored acting principal")
            });
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                human_actor.as_ref(),
                RuntimePolicyDecision::Deny,
                reason,
                &format!("Cannot cancel approval in terminal status {status}."),
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: reason.conflict_code(),
                reason,
                detail: format!(
                    "cannot cancel approval {} in status {status}",
                    cmd.approval_id
                ),
            });
        }

        transition_approval_cancelled_tx(
            &mut tx,
            &row,
            human_actor.as_ref(),
            &cmd.reason,
            &cmd.occurred_at,
        )
        .await?;
        let audit_principal = human_actor.clone().unwrap_or_else(|| {
            PrincipalId::parse(&row.acting_principal_id).expect("valid stored acting principal")
        });
        append_approval_audit_tx(
            &mut tx,
            &row,
            &audit_principal,
            human_actor.as_ref(),
            RuntimeAuditActionKind::ApprovalRejected,
            RuntimePolicyDecision::Deny,
            "approval_cancelled",
            &cmd.reason,
            &cmd.occurred_at,
        )
        .await?;

        let record = load_approval_tx(&mut tx, &cmd.approval_id).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Expires all unused `pending` or `approved` approvals whose `expires_at <= now_rfc3339`
    /// in one `BEGIN IMMEDIATE` transaction, emitting `approval.resolved (expired)`,
    /// denying linked active tool calls and recording redacted audit entries.
    pub async fn expire_overdue_approvals(
        &self,
        now_rfc3339: &str,
    ) -> Result<Vec<ApprovalId>, ApprovalStoreError> {
        let (now_dt, _) = parse_rfc3339_utc_epoch_ms(now_rfc3339, "now_rfc3339")
            .map_err(|err| ApprovalStoreError::Validation(vec![err]))?;

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let sql = format!(
            "SELECT {APPROVAL_SELECT_COLUMNS}
             FROM approvals
             WHERE status IN ('pending', 'approved') AND uses_consumed = 0
             ORDER BY expires_at ASC, approval_id ASC"
        );
        let rows: Vec<ApprovalRow> = sqlx::query_as(&sql).fetch_all(&mut *tx).await?;
        let mut expired_ids = Vec::new();
        for row in rows {
            let (expires_dt, _) = parse_rfc3339_utc_epoch_ms(&row.expires_at, "expires_at")
                .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval expires_at"))?;
            if now_dt >= expires_dt {
                transition_approval_expired_tx(&mut tx, &row, None, now_rfc3339).await?;
                let acting_pid = PrincipalId::parse(&row.acting_principal_id)
                    .map_err(|_| ApprovalStoreError::CorruptData("corrupt acting_principal_id"))?;
                append_approval_audit_tx(
                    &mut tx,
                    &row,
                    &acting_pid,
                    None,
                    RuntimeAuditActionKind::ApprovalRejected,
                    RuntimePolicyDecision::Deny,
                    "approval_expired",
                    "Approval expired before consumption.",
                    now_rfc3339,
                )
                .await?;
                let id = ApprovalId::parse(&row.approval_id)
                    .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval_id"))?;
                expired_ids.push(id);
            }
        }
        tx.commit().await?;
        Ok(expired_ids)
    }

    /// Reads an approval record by ID without owner filtering (for internal/broker use).
    pub async fn get_approval(
        &self,
        approval_id: &ApprovalId,
    ) -> Result<ApprovalRecord, ApprovalStoreError> {
        let mut tx = self.pool.begin().await?;
        let record = load_approval_tx(&mut tx, approval_id).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Reads an approval record strictly for its human owner; bots and non-owners fail closed.
    pub async fn get_approval_for_owner(
        &self,
        viewer_principal_id: &PrincipalId,
        approval_id: &ApprovalId,
    ) -> Result<ApprovalRecord, ApprovalStoreError> {
        let mut tx = self.pool.begin().await?;
        match principal_kind_tx(&mut tx, viewer_principal_id)
            .await?
            .as_deref()
        {
            Some("human") => {}
            Some("bot") => {
                return Err(ApprovalStoreError::Forbidden {
                    reason: ApprovalRejectionReason::BotSelfApprovalForbidden,
                    detail: "bot principals cannot access personal approval records".to_owned(),
                });
            }
            Some(_) => return Err(ApprovalStoreError::CorruptData("unknown principal kind")),
            None => {
                return Err(ApprovalStoreError::NotFound(format!(
                    "principal {viewer_principal_id} not found"
                )));
            }
        }
        let record = load_approval_tx(&mut tx, approval_id).await?;
        tx.commit().await?;
        if record.owner_principal_id != viewer_principal_id.as_str() {
            return Err(ApprovalStoreError::Forbidden {
                reason: ApprovalRejectionReason::AuthorizerNotHumanOwner,
                detail: "only the owning human principal may inspect this personal approval"
                    .to_owned(),
            });
        }
        Ok(record)
    }

    /// Lists personal single-use tool-execution approvals owned by the
    /// authenticated human principal, matching `GET /api/v1/me/approvals`.
    pub async fn list_personal_approvals(
        &self,
        query: ListPersonalApprovalsQuery,
    ) -> Result<ApprovalListRecord, ApprovalStoreError> {
        let limit = match query.limit {
            Some(0) => {
                return Err(ApprovalStoreError::Validation(vec![
                    RuntimeValidationError::new(
                        "limit",
                        "out_of_range",
                        "limit must be between 1 and 100",
                    ),
                ]));
            }
            Some(n) if n > MAX_APPROVAL_LIST_LIMIT => {
                return Err(ApprovalStoreError::Validation(vec![
                    RuntimeValidationError::new(
                        "limit",
                        "out_of_range",
                        "limit must be between 1 and 100",
                    ),
                ]));
            }
            Some(n) => n,
            None => DEFAULT_APPROVAL_LIST_LIMIT,
        };
        let parsed_cursor = match query.cursor.as_deref() {
            Some(raw) => Some(decode_approval_cursor(raw)?),
            None => None,
        };

        let mut tx = self.pool.begin().await?;
        match principal_kind_tx(&mut tx, &query.principal_id)
            .await?
            .as_deref()
        {
            Some("human") => {}
            Some("bot") => {
                return Err(ApprovalStoreError::Forbidden {
                    reason: ApprovalRejectionReason::BotSelfApprovalForbidden,
                    detail: "bot principals cannot list personal approval queues".to_owned(),
                });
            }
            Some(_) => return Err(ApprovalStoreError::CorruptData("unknown principal kind")),
            None => {
                return Err(ApprovalStoreError::NotFound(format!(
                    "principal {} not found",
                    query.principal_id
                )));
            }
        }

        let pending_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
             FROM approvals
             WHERE owner_principal_id = ?
               AND status = 'pending'
               AND (? IS NULL OR room_id = ?)",
        )
        .bind(query.principal_id.as_str())
        .bind(query.room_id.as_ref().map(RoomId::as_str))
        .bind(query.room_id.as_ref().map(RoomId::as_str))
        .fetch_one(&mut *tx)
        .await?;

        let sql = format!(
            "SELECT {APPROVAL_SELECT_COLUMNS}
             FROM approvals
             WHERE owner_principal_id = ?
               AND (? IS NULL OR status = ?)
               AND (? IS NULL OR room_id = ?)
             ORDER BY created_at ASC, approval_id ASC"
        );
        let rows: Vec<ApprovalRow> = sqlx::query_as(&sql)
            .bind(query.principal_id.as_str())
            .bind(query.status.map(ApprovalStatus::as_str))
            .bind(query.status.map(ApprovalStatus::as_str))
            .bind(query.room_id.as_ref().map(RoomId::as_str))
            .bind(query.room_id.as_ref().map(RoomId::as_str))
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;

        let all_items: Vec<ApprovalRecord> = rows
            .into_iter()
            .map(decode_approval_row)
            .collect::<Result<Vec<_>, _>>()?;
        let total = u64::try_from(all_items.len())
            .map_err(|_| ApprovalStoreError::CorruptData("approval list count overflow"))?;

        let after_cursor: Vec<ApprovalRecord> = match parsed_cursor {
            Some((cursor_ts, cursor_id)) => all_items
                .into_iter()
                .filter(|item| {
                    let key = (item.created_at.as_str(), item.approval_id.as_str());
                    key > (cursor_ts.as_str(), cursor_id.as_str())
                })
                .collect(),
            None => all_items,
        };

        let has_more = after_cursor.len() > limit;
        let items: Vec<ApprovalRecord> = after_cursor.into_iter().take(limit).collect();
        let next_cursor = if has_more {
            items
                .last()
                .map(|last| encode_approval_cursor(&last.created_at, &last.approval_id))
                .transpose()?
        } else {
            None
        };

        Ok(ApprovalListRecord {
            principal_id: query.principal_id.as_str().to_owned(),
            items,
            pending_count: u64::try_from(pending_count).unwrap_or(0),
            next_cursor,
            total,
        })
    }

    /// Atomically consumes a single-use `approved` grant (`uses_consumed: 0 -> 1`,
    /// `status: 'consumed'`), transitions the linked tool call and blocked `BotRun`
    /// to `completed`, publishes the bot's reply-linked follow-up contribution into
    /// `room_messages`, and emits `contribution.created`, `toolcall.status`, and
    /// `approval.resolved` (`resumed_run_id`, `published_contribution_id`) inside
    /// ONE `BEGIN IMMEDIATE` SQLite transaction (`T907`, `D-C3`, `D001`).
    pub async fn consume_and_publish_followup(
        &self,
        cmd: ConsumeAndPublishApprovalFollowupCommand,
    ) -> Result<ConsumedApprovalFollowupReceipt, ApprovalStoreError> {
        let mut errors = Vec::new();
        let (occurred_dt, _) = match parse_rfc3339_utc_epoch_ms(&cmd.occurred_at, "occurred_at") {
            Ok(pair) => pair,
            Err(err) => {
                return Err(ApprovalStoreError::Validation(vec![err]));
            }
        };
        if !matches!(cmd.contribution_kind.as_str(), "dispatch" | "synthesis") {
            errors.push(RuntimeValidationError::new(
                "contribution_kind",
                "invalid_enum",
                "contribution_kind must be dispatch or synthesis",
            ));
        }
        let body = cmd.body.trim().to_owned();
        if body.is_empty() || body.chars().count() > 8_000 {
            errors.push(RuntimeValidationError::new(
                "body",
                "invalid_length",
                "follow-up contribution body must contain 1 to 8000 characters",
            ));
        }
        let title = cmd.title.trim().to_owned();
        if title.is_empty() || title.chars().count() > 240 {
            errors.push(RuntimeValidationError::new(
                "title",
                "invalid_length",
                "follow-up contribution title must contain 1 to 240 characters",
            ));
        }
        let summary = cmd.summary.trim().to_owned();
        if summary.is_empty() || summary.chars().count() > 1_000 {
            errors.push(RuntimeValidationError::new(
                "summary",
                "invalid_length",
                "follow-up contribution summary must contain 1 to 1000 characters",
            ));
        }
        if let Some(ref stance) = cmd.stance {
            if !matches!(stance.as_str(), "supports" | "challenges" | "neutral") {
                errors.push(RuntimeValidationError::new(
                    "stance",
                    "invalid_enum",
                    "stance must be supports, challenges, or neutral",
                ));
            }
        }
        if !errors.is_empty() {
            return Err(ApprovalStoreError::Validation(errors));
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let Some(row) = load_approval_row_opt_tx(&mut tx, &cmd.approval_id).await? else {
            return Err(ApprovalStoreError::NotFound(format!(
                "approval {} not found",
                cmd.approval_id
            )));
        };

        // 1. Owner must be human and match stored owner.
        match principal_kind_tx(&mut tx, &cmd.expected_owner)
            .await?
            .as_deref()
        {
            Some("human") => {}
            Some("bot") => {
                record_approval_rejection_audit_tx(
                    &mut tx,
                    &row,
                    &cmd.expected_owner,
                    None,
                    RuntimePolicyDecision::FailClosed,
                    ApprovalRejectionReason::BotSelfApprovalForbidden,
                    "Bot principal presented as approval owner during auto-resume; rejected fail-closed.",
                    &cmd.occurred_at,
                )
                .await?;
                tx.commit().await?;
                return Err(ApprovalStoreError::Forbidden {
                    reason: ApprovalRejectionReason::BotSelfApprovalForbidden,
                    detail: "bot principals cannot own or authorize approvals".to_owned(),
                });
            }
            Some(_) => return Err(ApprovalStoreError::CorruptData("unknown principal kind")),
            None => {
                return Err(ApprovalStoreError::NotFound(format!(
                    "expected owner principal {} not found",
                    cmd.expected_owner
                )));
            }
        }

        let acting_pid = PrincipalId::parse(&row.acting_principal_id)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt acting_principal_id"))?;
        let stored_owner_pid = PrincipalId::parse(&row.owner_principal_id)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt owner_principal_id"))?;
        if cmd.expected_owner != stored_owner_pid {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                None,
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::AuthorizerNotHumanOwner,
                "Auto-resume rejected because expected_owner does not match approval owner.",
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Forbidden {
                reason: ApprovalRejectionReason::AuthorizerNotHumanOwner,
                detail: "expected owner does not match approval owner".to_owned(),
            });
        }

        // 2. Enforce strict single-use approved state.
        let status = parse_approval_status(&row.status)
            .ok_or(ApprovalStoreError::CorruptData("unknown approval status"))?;
        if status == ApprovalStatus::Consumed || row.uses_consumed >= row.max_uses {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                None,
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::AllowanceExhausted,
                "Auto-resume rejected because single-use approval allowance is already exhausted.",
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::AllowanceExhausted,
                reason: ApprovalRejectionReason::AllowanceExhausted,
                detail: format!("single-use approval {} already consumed", cmd.approval_id),
            });
        }
        if status != ApprovalStatus::Approved {
            let reason = match status {
                ApprovalStatus::Pending => ApprovalRejectionReason::NotPending,
                ApprovalStatus::Denied => ApprovalRejectionReason::AlreadyDenied,
                ApprovalStatus::Cancelled => ApprovalRejectionReason::Cancelled,
                ApprovalStatus::Expired => ApprovalRejectionReason::Expired,
                ApprovalStatus::Consumed | ApprovalStatus::Approved => unreachable!(),
            };
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                None,
                RuntimePolicyDecision::Deny,
                reason,
                &format!("Auto-resume rejected because approval status is {status}."),
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: reason.conflict_code(),
                reason,
                detail: format!(
                    "approval {} is not approved (status: {status})",
                    cmd.approval_id
                ),
            });
        }

        let Some(ref authorizer_str) = row.authorizer_principal_id else {
            return Err(ApprovalStoreError::CorruptData(
                "approved record missing authorizer_principal_id",
            ));
        };
        let authorizer_pid = PrincipalId::parse(authorizer_str)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt authorizer_principal_id"))?;
        if principal_kind_tx(&mut tx, &authorizer_pid)
            .await?
            .as_deref()
            != Some("human")
            || authorizer_pid != stored_owner_pid
            || row.decision.as_deref() != Some("approve")
        {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                None,
                RuntimePolicyDecision::FailClosed,
                ApprovalRejectionReason::AuthorizerNotHumanOwner,
                "Auto-resume rejected because stored authorizer failed human-owner verification.",
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Forbidden {
                reason: ApprovalRejectionReason::AuthorizerNotHumanOwner,
                detail: "approval authorizer must be the human resource owner".to_owned(),
            });
        }

        // 3. Re-check expiry before committing consumption.
        let (expires_dt, _) = parse_rfc3339_utc_epoch_ms(&row.expires_at, "expires_at")
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval expires_at"))?;
        if occurred_dt >= expires_dt {
            transition_approval_expired_tx(&mut tx, &row, None, &cmd.occurred_at).await?;
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                Some(&authorizer_pid),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::Expired,
                "Approved single-use request expired prior to auto-resume consumption.",
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalExpired,
                reason: ApprovalRejectionReason::Expired,
                detail: format!("approval {} expired at {}", cmd.approval_id, row.expires_at),
            });
        }

        // 4. Re-check live run, bot, tool manifest, room grant, membership, service binding, tool call.
        let room_id = RoomId::parse(&row.room_id)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval room_id"))?;
        let bot_id = BotId::parse(&row.requester_bot_id)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval bot_id"))?;
        let stored_policy_rev = Revision::from_i64(row.policy_revision)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval policy_revision"))?;

        type ActiveBotRunRow = (String, i64, i64, i64, String, String, i64, Option<String>);
        let (
            run_status,
            run_rev,
            run_generation,
            run_bot_version,
            bot_principal_str,
            run_execution_mode,
            run_has_uncertain,
            run_started_at,
        ): ActiveBotRunRow = sqlx::query_as(
            "SELECT status, revision, execution_generation, bot_version, bot_principal_id,
                    execution_mode, has_uncertain_external_effect, started_at
             FROM bot_runs
             WHERE run_id = ? AND turn_id = ? AND room_id = ?",
        )
        .bind(&row.run_id)
        .bind(&row.turn_id)
        .bind(&row.room_id)
        .fetch_one(&mut *tx)
        .await?;

        if !matches!(
            run_status.as_str(),
            "queued" | "running" | "awaiting_approval"
        ) {
            transition_approval_cancelled_tx(
                &mut tx,
                &row,
                None,
                "Owning bot run entered terminal state before auto-resume consumption.",
                &cmd.occurred_at,
            )
            .await?;
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                Some(&authorizer_pid),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::RunNotActive,
                "Auto-resume rejected because owning bot run is no longer active.",
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalCancelled,
                reason: ApprovalRejectionReason::RunNotActive,
                detail: format!(
                    "owning bot run {} is in terminal status {run_status}",
                    row.run_id
                ),
            });
        }
        if let Some(expected_gen) = cmd.expected_execution_generation {
            if expected_gen.as_i64() != run_generation {
                record_approval_rejection_audit_tx(
                    &mut tx,
                    &row,
                    &acting_pid,
                    Some(&authorizer_pid),
                    RuntimePolicyDecision::Deny,
                    ApprovalRejectionReason::StaleExecutionGeneration,
                    "Auto-resume rejected due to stale execution_generation.",
                    &cmd.occurred_at,
                )
                .await?;
                tx.commit().await?;
                return Err(ApprovalStoreError::Conflict {
                    code: RuntimeConflictCode::StaleExecutionGeneration,
                    reason: ApprovalRejectionReason::StaleExecutionGeneration,
                    detail: "expected execution_generation does not match active run generation"
                        .to_owned(),
                });
            }
        }

        let bot_status: String = sqlx::query_scalar("SELECT status FROM bots WHERE bot_id = ?")
            .bind(&row.requester_bot_id)
            .fetch_one(&mut *tx)
            .await?;
        if bot_status != "active" {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                Some(&authorizer_pid),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::BotDisabled,
                "Auto-resume rejected because requesting bot is disabled.",
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::BotDisabled,
                reason: ApprovalRejectionReason::BotDisabled,
                detail: format!("bot {} is disabled", row.requester_bot_id),
            });
        }

        let manifest_status: String = sqlx::query_scalar(
            "SELECT status FROM tool_manifests WHERE tool_id = ? AND version = ?",
        )
        .bind(&row.tool_id)
        .bind(&row.tool_version)
        .fetch_one(&mut *tx)
        .await?;
        if manifest_status != "enabled" {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                Some(&authorizer_pid),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::ToolDisabled,
                "Auto-resume rejected because tool manifest version is disabled.",
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ToolDisabled,
                reason: ApprovalRejectionReason::ToolDisabled,
                detail: format!("tool {}@{} is disabled", row.tool_id, row.tool_version),
            });
        }

        if let Some(grant) = load_room_grant_tx(&mut tx, &room_id, &bot_id)
            .await
            .map_err(|_| ApprovalStoreError::CorruptData("failed to load room grant"))?
        {
            if grant.policy_revision != stored_policy_rev.get() {
                record_approval_rejection_audit_tx(
                    &mut tx,
                    &row,
                    &acting_pid,
                    Some(&authorizer_pid),
                    RuntimePolicyDecision::Deny,
                    ApprovalRejectionReason::StalePolicyRevision,
                    "Auto-resume rejected because room grant policy_revision changed.",
                    &cmd.occurred_at,
                )
                .await?;
                tx.commit().await?;
                return Err(ApprovalStoreError::Conflict {
                    code: RuntimeConflictCode::StalePolicyRevision,
                    reason: ApprovalRejectionReason::StalePolicyRevision,
                    detail: "room grant policy_revision changed".to_owned(),
                });
            }
        }

        if !is_active_room_member_tx(&mut tx, &row.room_id, &row.acting_principal_id).await? {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                Some(&authorizer_pid),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::MembershipRevoked,
                "Auto-resume rejected because acting principal membership was removed.",
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalRevoked,
                reason: ApprovalRejectionReason::MembershipRevoked,
                detail: "acting principal is no longer an active member of the room".to_owned(),
            });
        }

        let service_binding_id = cmd
            .expected_service_binding_id
            .as_deref()
            .unwrap_or(&row.target_resource_id);
        let binding_state: Option<(String, String)> = sqlx::query_as(
            "SELECT status, vault_status FROM service_bindings WHERE binding_id = ?",
        )
        .bind(service_binding_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((sb_status, sb_vault_status)) = binding_state {
            if sb_status != "connected" || sb_vault_status != "available" {
                record_approval_rejection_audit_tx(
                    &mut tx,
                    &row,
                    &acting_pid,
                    Some(&authorizer_pid),
                    RuntimePolicyDecision::Deny,
                    ApprovalRejectionReason::ServiceRevoked,
                    "Auto-resume rejected because backing personal service binding was revoked or unavailable.",
                    &cmd.occurred_at,
                )
                .await?;
                tx.commit().await?;
                return Err(ApprovalStoreError::Conflict {
                    code: RuntimeConflictCode::ApprovalRevoked,
                    reason: ApprovalRejectionReason::ServiceRevoked,
                    detail: format!(
                        "service binding {service_binding_id} is not connected/available"
                    ),
                });
            }
        } else if cmd.expected_service_binding_id.is_some() {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                Some(&authorizer_pid),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::ServiceRevoked,
                "Auto-resume rejected because expected service binding was not found.",
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalRevoked,
                reason: ApprovalRejectionReason::ServiceRevoked,
                detail: format!("expected service binding {service_binding_id} not found"),
            });
        }

        type LiveToolCallRow = (
            String,
            i64,
            i64,
            i64,
            String,
            Option<String>,
            String,
            String,
        );
        let (
            tc_status,
            tc_revision,
            tc_generation,
            tc_redacted,
            tc_mode,
            _tc_approval_id,
            tc_evidence_ids_json,
            tc_safe_input_summary,
        ): LiveToolCallRow = sqlx::query_as(
            "SELECT status, revision, execution_generation, post_revocation_redacted,
                    execution_mode, approval_id, evidence_ids_json, safe_input_summary
             FROM tool_calls
             WHERE tool_call_id = ? AND run_id = ? AND room_id = ?",
        )
        .bind(&row.tool_call_id)
        .bind(&row.run_id)
        .bind(&row.room_id)
        .fetch_one(&mut *tx)
        .await?;
        if tc_redacted != 0 {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                Some(&authorizer_pid),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::Revoked,
                "Auto-resume rejected because linked tool call was redacted after revocation.",
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalRevoked,
                reason: ApprovalRejectionReason::Revoked,
                detail: "linked tool call has been redacted after revocation".to_owned(),
            });
        }
        if tc_generation != run_generation {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                Some(&authorizer_pid),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::StaleExecutionGeneration,
                "Auto-resume rejected because tool call execution_generation is stale.",
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::StaleExecutionGeneration,
                reason: ApprovalRejectionReason::StaleExecutionGeneration,
                detail: "linked tool call execution_generation does not match active bot run"
                    .to_owned(),
            });
        }
        if !matches!(
            tc_status.as_str(),
            "requested" | "awaiting_approval" | "authorized" | "running"
        ) {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                Some(&authorizer_pid),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::ToolCallNotActive,
                &format!("Auto-resume rejected because linked tool call is {tc_status}."),
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalCancelled,
                reason: ApprovalRejectionReason::ToolCallNotActive,
                detail: format!(
                    "linked tool call {} is in status {tc_status}",
                    row.tool_call_id
                ),
            });
        }

        // 5. Atomically consume single-use approval allowance (`uses_consumed: 0 -> 1`).
        let current_rev = Revision::from_i64(row.revision)
            .map_err(|_| ApprovalStoreError::CorruptData("invalid approval revision"))?;
        let next_rev = current_rev
            .checked_next()
            .map_err(|_| ApprovalStoreError::CorruptData("approval revision overflow"))?;
        let updated = sqlx::query(
            "UPDATE approvals
             SET status = 'consumed',
                 uses_consumed = 1,
                 revision = ?,
                 updated_at = ?
             WHERE approval_id = ?
               AND status = 'approved'
               AND uses_consumed = 0
               AND max_uses = 1
               AND revision = ?",
        )
        .bind(next_rev.as_i64())
        .bind(&cmd.occurred_at)
        .bind(cmd.approval_id.as_str())
        .bind(current_rev.as_i64())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            record_approval_rejection_audit_tx(
                &mut tx,
                &row,
                &acting_pid,
                Some(&authorizer_pid),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::AllowanceExhausted,
                "Concurrent consumption race lost; single-use allowance already consumed.",
                &cmd.occurred_at,
            )
            .await?;
            tx.commit().await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::AllowanceExhausted,
                reason: ApprovalRejectionReason::AllowanceExhausted,
                detail: format!(
                    "single-use approval {} already consumed concurrently",
                    cmd.approval_id
                ),
            });
        }

        // 6. Resolve reply-link parent & root contribution in main chat (`room_messages`).
        let (stored_root_id, stored_parent_id) =
            resolve_approval_reply_target_tx(&mut tx, &room_id, &row.turn_id, &row.run_id).await?;

        let bot_principal_id = PrincipalId::parse(&bot_principal_str)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt bot_principal_id"))?;
        let bot_handle: Option<String> = sqlx::query_scalar(
            "SELECT handle FROM room_member_details WHERE room_id = ? AND principal_id = ?",
        )
        .bind(&row.room_id)
        .bind(&bot_principal_str)
        .fetch_optional(&mut *tx)
        .await?
        .flatten();

        let next_order: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(message_order), 0) + 1 FROM room_messages WHERE room_id = ?",
        )
        .bind(&row.room_id)
        .fetch_one(&mut *tx)
        .await?;
        let order_u64 = u64::try_from(next_order.max(1))
            .map_err(|_| ApprovalStoreError::CorruptData("invalid message_order"))?;
        let contribution_id =
            derive_approval_followup_contribution_id(&row.approval_id, &row.run_id, next_order);

        let mut author_obj = serde_json::Map::new();
        author_obj.insert("principal_id".to_owned(), json!(&bot_principal_str));
        author_obj.insert("kind".to_owned(), json!("bot"));
        author_obj.insert(
            "display_name".to_owned(),
            json!(&row.requester_display_name),
        );
        if let Some(ref handle) = bot_handle {
            author_obj.insert("handle".to_owned(), json!(handle));
        }
        let contribution_payload = json!({
            "contribution_id": &contribution_id,
            "order": order_u64,
            "author": serde_json::Value::Object(author_obj),
            "contribution_kind": &cmd.contribution_kind,
            "title": &title,
            "summary": &summary,
            "status": "filed",
            "stance": cmd.stance.as_deref(),
        });
        let (_ctb_evt_id, first_event_sequence) = append_validated_runtime_event_tx(
            &mut tx,
            &room_id,
            "contribution.created",
            &contribution_id,
            Revision::new(1).expect("revision 1 is valid"),
            EventCauseKind::System,
            Some(&bot_principal_id),
            &cmd.occurred_at,
            &contribution_payload,
        )
        .await?;

        let has_room_turn: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM room_turns WHERE turn_id = ? AND room_id = ?)",
        )
        .bind(&row.turn_id)
        .bind(&row.room_id)
        .fetch_one(&mut *tx)
        .await?;
        let has_room_bot_run: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM room_bot_runs WHERE run_id = ? AND room_id = ?)",
        )
        .bind(&row.run_id)
        .bind(&row.room_id)
        .fetch_one(&mut *tx)
        .await?;
        let linked_turn_id = if has_room_turn {
            Some(row.turn_id.as_str())
        } else {
            None
        };
        let linked_bot_run_id = if has_room_bot_run {
            Some(row.run_id.as_str())
        } else {
            None
        };

        let audience_json = load_active_room_audience_json_tx(&mut tx, &row.room_id).await?;
        sqlx::query(
            "INSERT INTO room_messages (
                 contribution_id, room_id, room_seq, message_order, revision,
                 author_principal_id, contribution_kind, title, body, summary, status,
                 stance, root_contribution_id, parent_contribution_id, addressing_mode,
                 audience_json, addressed_principal_ids_json, turn_id, bot_run_id,
                 handoff_id, starter_id, created_at
             ) VALUES (?, ?, ?, ?, 1, ?, ?, ?, ?, ?, 'filed', ?, ?, ?, 'default_policy', ?, '[]', ?, ?, NULL, NULL, ?)",
        )
        .bind(&contribution_id)
        .bind(&row.room_id)
        .bind(first_event_sequence)
        .bind(next_order.max(1))
        .bind(&bot_principal_str)
        .bind(&cmd.contribution_kind)
        .bind(&title)
        .bind(&body)
        .bind(&summary)
        .bind(cmd.stance.as_deref())
        .bind(stored_root_id.as_deref())
        .bind(stored_parent_id.as_deref())
        .bind(&audience_json)
        .bind(linked_turn_id)
        .bind(linked_bot_run_id)
        .bind(&cmd.occurred_at)
        .execute(&mut *tx)
        .await?;

        let has_search_table: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'room_search_documents')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if has_search_table {
            let hit_id = format!("hit_{contribution_id}");
            sqlx::query(
                "INSERT OR IGNORE INTO room_search_documents (
                     hit_id, room_id, kind, entity_id, room_seq, author_principal_id,
                     author_display_name, title, body, created_at
                 ) VALUES (?, ?, 'message', ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&hit_id)
            .bind(&row.room_id)
            .bind(&contribution_id)
            .bind(first_event_sequence)
            .bind(&bot_principal_str)
            .bind(&row.requester_display_name)
            .bind(&title)
            .bind(&body)
            .bind(&cmd.occurred_at)
            .execute(&mut *tx)
            .await?;
        }

        // 7. Transition linked tool_calls -> completed and emit toolcall.status.
        let tc_rev = Revision::from_i64(tc_revision)
            .map_err(|_| ApprovalStoreError::CorruptData("invalid tool_call revision"))?;
        let next_tc_rev = tc_rev
            .checked_next()
            .map_err(|_| ApprovalStoreError::CorruptData("tool_call revision overflow"))?;
        let tc_updated = sqlx::query(
            "UPDATE tool_calls
             SET status = 'completed',
                 approval_id = ?,
                 revision = ?,
                 outcome_summary = ?,
                 started_at = COALESCE(started_at, ?),
                 completed_at = ?
             WHERE tool_call_id = ? AND revision = ?",
        )
        .bind(cmd.approval_id.as_str())
        .bind(next_tc_rev.as_i64())
        .bind("Completed after single-use approval auto-resume.")
        .bind(&cmd.occurred_at)
        .bind(&cmd.occurred_at)
        .bind(&row.tool_call_id)
        .bind(tc_rev.as_i64())
        .execute(&mut *tx)
        .await?;
        if tc_updated.rows_affected() != 1 {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                reason: ApprovalRejectionReason::StaleRevision,
                detail: "tool call changed concurrently during auto-resume".to_owned(),
            });
        }
        let evidence_ids: Vec<String> = serde_json::from_str(&tc_evidence_ids_json)
            .map_err(|_| ApprovalStoreError::CorruptData("invalid evidence_ids_json"))?;
        let tc_payload = json!({
            "tool_call_id": &row.tool_call_id,
            "run_id": &row.run_id,
            "turn_id": &row.turn_id,
            "bot_id": &row.requester_bot_id,
            "tool_id": &row.tool_id,
            "tool_version": &row.tool_version,
            "status": "completed",
            "revision": next_tc_rev.get(),
            "execution_generation": u64::try_from(tc_generation)
                .map_err(|_| ApprovalStoreError::CorruptData("invalid execution_generation"))?,
            "execution_mode": tc_mode,
            "approval_id": cmd.approval_id.as_str(),
            "evidence_ids": evidence_ids,
            "safe_input_summary": tc_safe_input_summary,
            "outcome_summary": "Completed after single-use approval auto-resume.",
        });
        append_validated_runtime_event_tx(
            &mut tx,
            &room_id,
            "toolcall.status",
            &row.tool_call_id,
            next_tc_rev,
            EventCauseKind::System,
            Some(&acting_pid),
            &cmd.occurred_at,
            &tc_payload,
        )
        .await?;

        // 8. Transition owning bot_runs (stepping through `running` per monotonic trigger),
        //    check `rows_affected() == 1` on every step, emit `botrun.status`, and update
        //    optional `room_bot_runs` row to `completed` (`F-007`).
        let mut current_run_rev = run_rev;
        if run_status != "running" {
            let running_rev = current_run_rev
                .checked_add(1)
                .ok_or(ApprovalStoreError::CorruptData("bot run revision overflow"))?;
            let started_at_val = run_started_at.as_deref().unwrap_or(&cmd.occurred_at);
            let run_step = sqlx::query(
                "UPDATE bot_runs
                 SET status = 'running',
                     revision = ?,
                     started_at = ?,
                     updated_at = ?
                 WHERE run_id = ? AND revision = ?",
            )
            .bind(running_rev)
            .bind(started_at_val)
            .bind(&cmd.occurred_at)
            .bind(&row.run_id)
            .bind(current_run_rev)
            .execute(&mut *tx)
            .await?;
            if run_step.rows_affected() != 1 {
                return Err(ApprovalStoreError::Conflict {
                    code: RuntimeConflictCode::StaleRevision,
                    reason: ApprovalRejectionReason::StaleRevision,
                    detail: "bot run changed concurrently while resuming from approval".to_owned(),
                });
            }
            current_run_rev = running_rev;
        }
        let completed_run_rev = current_run_rev
            .checked_add(1)
            .ok_or(ApprovalStoreError::CorruptData("bot run revision overflow"))?;
        let completed_step = sqlx::query(
            "UPDATE bot_runs
             SET status = 'completed',
                 revision = ?,
                 contribution_id = ?,
                 completed_at = ?,
                 updated_at = ?
             WHERE run_id = ? AND revision = ?",
        )
        .bind(completed_run_rev)
        .bind(&contribution_id)
        .bind(&cmd.occurred_at)
        .bind(&cmd.occurred_at)
        .bind(&row.run_id)
        .bind(current_run_rev)
        .execute(&mut *tx)
        .await?;
        if completed_step.rows_affected() != 1 {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                reason: ApprovalRejectionReason::StaleRevision,
                detail: "bot run changed concurrently while completing after approval".to_owned(),
            });
        }

        let completed_run_rev_typed = Revision::from_i64(completed_run_rev)
            .map_err(|_| ApprovalStoreError::CorruptData("invalid bot run revision"))?;
        let botrun_payload = json!({
            "run_id": &row.run_id,
            "turn_id": &row.turn_id,
            "bot_id": &row.requester_bot_id,
            "bot_version": u64::try_from(run_bot_version)
                .map_err(|_| ApprovalStoreError::CorruptData("invalid bot_version"))?,
            "status": "completed",
            "revision": completed_run_rev_typed.get(),
            "execution_generation": u64::try_from(run_generation)
                .map_err(|_| ApprovalStoreError::CorruptData("invalid execution_generation"))?,
            "execution_mode": run_execution_mode,
            "has_uncertain_external_effect": run_has_uncertain != 0,
            "contribution_id": &contribution_id,
            "failure_code": serde_json::Value::Null,
        });
        append_validated_runtime_event_tx(
            &mut tx,
            &room_id,
            "botrun.status",
            &row.run_id,
            completed_run_rev_typed,
            EventCauseKind::System,
            Some(&bot_principal_id),
            &cmd.occurred_at,
            &botrun_payload,
        )
        .await?;

        sqlx::query(
            "UPDATE room_bot_runs
             SET status = 'completed',
                 revision = revision + 1,
                 queue_position = NULL,
                 contribution_id = ?,
                 started_at = COALESCE(started_at, ?),
                 completed_at = ?
             WHERE run_id = ? AND room_id = ?
               AND status IN ('queued', 'running', 'awaiting_approval')",
        )
        .bind(&contribution_id)
        .bind(&cmd.occurred_at)
        .bind(&cmd.occurred_at)
        .bind(&row.run_id)
        .bind(&row.room_id)
        .execute(&mut *tx)
        .await?;

        // 9. Emit `approval.resolved` (`consumed`, `uses_consumed = 1`, `resumed_run_id`,
        //    `published_contribution_id`) atomically before commit.
        let resolved_payload = json!({
            "approval_id": &row.approval_id,
            "run_id": &row.run_id,
            "tool_call_id": &row.tool_call_id,
            "status": "consumed",
            "revision": next_rev.get(),
            "policy_revision": stored_policy_rev.get(),
            "uses_consumed": 1,
            "authorizer_principal_id": authorizer_pid.as_str(),
            "decision": "approve",
            "resolved_at": &cmd.occurred_at,
            "resumed_run_id": &row.run_id,
            "published_contribution_id": &contribution_id,
        });
        let (_resolved_evt_id, last_event_sequence) = append_validated_runtime_event_tx(
            &mut tx,
            &room_id,
            "approval.resolved",
            &row.approval_id,
            next_rev,
            EventCauseKind::System,
            Some(&acting_pid),
            &cmd.occurred_at,
            &resolved_payload,
        )
        .await?;

        append_approval_audit_tx(
            &mut tx,
            &row,
            &acting_pid,
            Some(&authorizer_pid),
            RuntimeAuditActionKind::ApprovalConsumed,
            RuntimePolicyDecision::Allow,
            "approval_consumed",
            "Single-use approval consumed atomically and follow-up contribution published.",
            &cmd.occurred_at,
        )
        .await?;

        let updated_approval = load_approval_tx(&mut tx, &cmd.approval_id).await?;
        tx.commit().await?;

        Ok(ConsumedApprovalFollowupReceipt {
            approval: updated_approval,
            room_id,
            resumed_turn_id: row.turn_id,
            resumed_run_id: row.run_id,
            published_contribution_id: contribution_id,
            parent_contribution_id: stored_parent_id,
            root_contribution_id: stored_root_id,
            first_event_sequence,
            last_event_sequence,
        })
    }

    /// Records a redacted runtime audit record when an inline continuation
    /// fails before consumption, preserving `status = 'approved'` (`uses_consumed = 0`)
    /// so an idempotent retry can recover (`F-002`).
    pub async fn record_inline_continuation_failure_audit(
        &self,
        approval_id: &ApprovalId,
        expected_owner: &PrincipalId,
        outcome_code: &str,
        summary: &str,
        occurred_at: &str,
    ) -> Result<(), ApprovalStoreError> {
        let _ = parse_rfc3339_utc_epoch_ms(occurred_at, "occurred_at")
            .map_err(|err| ApprovalStoreError::Validation(vec![err]))?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(row) = load_approval_row_opt_tx(&mut tx, approval_id).await? else {
            return Ok(());
        };
        let acting_pid = PrincipalId::parse(&row.acting_principal_id)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt acting_principal_id"))?;
        append_approval_audit_tx(
            &mut tx,
            &row,
            &acting_pid,
            Some(expected_owner),
            RuntimeAuditActionKind::RunTransitioned,
            RuntimePolicyDecision::FailClosed,
            outcome_code,
            summary,
            occurred_at,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Atomically settles a failed background continuation (after the HTTP inline
    /// wait has elapsed) so the approval is never stranded unconsumed and errors
    /// never vanish silently (`F-002`, `F-007`):
    /// - Transitions `approvals` `approved -> cancelled` (`uses_consumed = 0`) + emits `approval.resolved`
    /// - Transitions active `tool_calls` -> `failed` + emits `toolcall.status`
    /// - Transitions active `bot_runs` -> `failed` (with `rows_affected() == 1`) + emits `botrun.status`
    /// - Transitions optional `room_bot_runs` -> `failed`
    /// - Appends a redacted runtime audit entry.
    pub async fn fail_approval_continuation_in_background(
        &self,
        approval_id: &ApprovalId,
        expected_owner: &PrincipalId,
        failure_code: &str,
        failure_detail: &str,
        occurred_at: &str,
    ) -> Result<Option<BackgroundFailureReceipt>, ApprovalStoreError> {
        let _ = parse_rfc3339_utc_epoch_ms(occurred_at, "occurred_at")
            .map_err(|err| ApprovalStoreError::Validation(vec![err]))?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(row) = load_approval_row_opt_tx(&mut tx, approval_id).await? else {
            return Ok(None);
        };
        if row.status != "approved" || row.uses_consumed != 0 {
            return Ok(None);
        }

        let room_id = RoomId::parse(&row.room_id)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval room_id"))?;
        let acting_pid = PrincipalId::parse(&row.acting_principal_id)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt acting_principal_id"))?;
        let stored_policy_rev = Revision::from_i64(row.policy_revision)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval policy_revision"))?;
        let current_rev = Revision::from_i64(row.revision)
            .map_err(|_| ApprovalStoreError::CorruptData("invalid approval revision"))?;
        let next_rev = current_rev
            .checked_next()
            .map_err(|_| ApprovalStoreError::CorruptData("approval revision overflow"))?;

        let updated = sqlx::query(
            "UPDATE approvals
             SET status = 'cancelled',
                 revision = ?,
                 updated_at = ?
             WHERE approval_id = ?
               AND status = 'approved'
               AND uses_consumed = 0
               AND revision = ?",
        )
        .bind(next_rev.as_i64())
        .bind(occurred_at)
        .bind(approval_id.as_str())
        .bind(current_rev.as_i64())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Ok(None);
        }

        let resolved_payload = json!({
            "approval_id": &row.approval_id,
            "run_id": &row.run_id,
            "tool_call_id": &row.tool_call_id,
            "status": "cancelled",
            "revision": next_rev.get(),
            "policy_revision": stored_policy_rev.get(),
            "uses_consumed": 0,
            "authorizer_principal_id": row.authorizer_principal_id.as_deref(),
            "decision": row.decision.as_deref(),
            "resolved_at": occurred_at,
            "resumed_run_id": serde_json::Value::Null,
            "published_contribution_id": serde_json::Value::Null,
        });
        let (_resolved_id, first_event_sequence) = append_validated_runtime_event_tx(
            &mut tx,
            &room_id,
            "approval.resolved",
            &row.approval_id,
            next_rev,
            EventCauseKind::System,
            Some(&acting_pid),
            occurred_at,
            &resolved_payload,
        )
        .await?;
        let mut last_event_sequence = first_event_sequence;

        if let Some(tc_seq) = transition_linked_tool_call_terminal_tx(
            &mut tx,
            &room_id,
            &row.tool_call_id,
            "failed",
            "Auto-resumed tool continuation failed in background.",
            Some(&acting_pid),
            occurred_at,
        )
        .await?
        {
            last_event_sequence = tc_seq;
        }

        type ActiveFailRunRow = (String, i64, i64, i64, String, String, i64, Option<String>);
        let run_opt: Option<ActiveFailRunRow> = sqlx::query_as(
            "SELECT status, revision, execution_generation, bot_version, bot_principal_id,
                    execution_mode, has_uncertain_external_effect, started_at
             FROM bot_runs
             WHERE run_id = ? AND turn_id = ? AND room_id = ?",
        )
        .bind(&row.run_id)
        .bind(&row.turn_id)
        .bind(&row.room_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((
            run_status,
            run_rev,
            run_generation,
            run_bot_version,
            bot_principal_str,
            run_execution_mode,
            run_has_uncertain,
            run_started_at,
        )) = run_opt
        {
            if matches!(
                run_status.as_str(),
                "queued" | "running" | "awaiting_approval"
            ) {
                let mut current_run_rev = run_rev;
                if run_status != "running" {
                    let running_rev = current_run_rev
                        .checked_add(1)
                        .ok_or(ApprovalStoreError::CorruptData("bot run revision overflow"))?;
                    let started_val = run_started_at.as_deref().unwrap_or(occurred_at);
                    let step = sqlx::query(
                        "UPDATE bot_runs
                         SET status = 'running',
                             revision = ?,
                             started_at = ?,
                             updated_at = ?
                         WHERE run_id = ? AND revision = ?",
                    )
                    .bind(running_rev)
                    .bind(started_val)
                    .bind(occurred_at)
                    .bind(&row.run_id)
                    .bind(current_run_rev)
                    .execute(&mut *tx)
                    .await?;
                    if step.rows_affected() != 1 {
                        return Err(ApprovalStoreError::Conflict {
                            code: RuntimeConflictCode::StaleRevision,
                            reason: ApprovalRejectionReason::StaleRevision,
                            detail: "bot run changed concurrently during background failure"
                                .to_owned(),
                        });
                    }
                    current_run_rev = running_rev;
                }
                let failed_run_rev = current_run_rev
                    .checked_add(1)
                    .ok_or(ApprovalStoreError::CorruptData("bot run revision overflow"))?;
                let bounded_detail: String = failure_detail.chars().take(240).collect();
                let fail_step = sqlx::query(
                    "UPDATE bot_runs
                     SET status = 'failed',
                         revision = ?,
                         failure_code = ?,
                         failure_detail = ?,
                         completed_at = ?,
                         updated_at = ?
                     WHERE run_id = ? AND revision = ?",
                )
                .bind(failed_run_rev)
                .bind(failure_code)
                .bind(&bounded_detail)
                .bind(occurred_at)
                .bind(occurred_at)
                .bind(&row.run_id)
                .bind(current_run_rev)
                .execute(&mut *tx)
                .await?;
                if fail_step.rows_affected() != 1 {
                    return Err(ApprovalStoreError::Conflict {
                        code: RuntimeConflictCode::StaleRevision,
                        reason: ApprovalRejectionReason::StaleRevision,
                        detail: "bot run changed concurrently while failing after approval"
                            .to_owned(),
                    });
                }

                let failed_run_rev_typed = Revision::from_i64(failed_run_rev)
                    .map_err(|_| ApprovalStoreError::CorruptData("invalid bot run revision"))?;
                let bot_pid = PrincipalId::parse(&bot_principal_str)
                    .map_err(|_| ApprovalStoreError::CorruptData("corrupt bot_principal_id"))?;
                let botrun_payload = json!({
                    "run_id": &row.run_id,
                    "turn_id": &row.turn_id,
                    "bot_id": &row.requester_bot_id,
                    "bot_version": u64::try_from(run_bot_version)
                        .map_err(|_| ApprovalStoreError::CorruptData("invalid bot_version"))?,
                    "status": "failed",
                    "revision": failed_run_rev_typed.get(),
                    "execution_generation": u64::try_from(run_generation)
                        .map_err(|_| ApprovalStoreError::CorruptData("invalid execution_generation"))?,
                    "execution_mode": run_execution_mode,
                    "has_uncertain_external_effect": run_has_uncertain != 0,
                    "contribution_id": serde_json::Value::Null,
                    "failure_code": failure_code,
                });
                let (_run_evt_id, run_seq) = append_validated_runtime_event_tx(
                    &mut tx,
                    &room_id,
                    "botrun.status",
                    &row.run_id,
                    failed_run_rev_typed,
                    EventCauseKind::System,
                    Some(&bot_pid),
                    occurred_at,
                    &botrun_payload,
                )
                .await?;
                last_event_sequence = run_seq;

                sqlx::query(
                    "UPDATE room_bot_runs
                     SET status = 'failed',
                         revision = revision + 1,
                         queue_position = NULL,
                         failure_reason = ?,
                         completed_at = ?
                     WHERE run_id = ? AND room_id = ?
                       AND status IN ('queued', 'running', 'awaiting_approval')",
                )
                .bind(&bounded_detail)
                .bind(occurred_at)
                .bind(&row.run_id)
                .bind(&row.room_id)
                .execute(&mut *tx)
                .await?;
            }
        }

        append_approval_audit_tx(
            &mut tx,
            &row,
            &acting_pid,
            Some(expected_owner),
            RuntimeAuditActionKind::RunTransitioned,
            RuntimePolicyDecision::FailClosed,
            failure_code,
            "Background auto-resume continuation failed; approval cancelled and run marked failed.",
            occurred_at,
        )
        .await?;

        tx.commit().await?;
        Ok(Some(BackgroundFailureReceipt {
            room_id,
            first_event_sequence,
            last_event_sequence,
        }))
    }
}

#[allow(clippy::too_many_arguments)]
async fn verify_approval_inner_tx(
    conn: &mut SqliteConnection,
    approval_id: &ApprovalId,
    invocation: &ApprovalInvocation,
    expected_owner: &PrincipalId,
    expected_execution_generation: Option<ExecutionGeneration>,
    expected_service_binding_id: Option<&str>,
    occurred_at: &str,
    consume: bool,
) -> Result<VerifiedApprovalRecord, ApprovalStoreError> {
    let (occurred_dt, occurred_ms) = parse_rfc3339_utc_epoch_ms(occurred_at, "occurred_at")
        .map_err(|err| ApprovalStoreError::Validation(vec![err]))?;
    if occurred_ms != invocation.invoked_at_epoch_ms {
        return Err(ApprovalStoreError::Validation(vec![
            RuntimeValidationError::new(
                "occurred_at",
                "timestamp_mismatch",
                "occurred_at must match invocation.invoked_at_epoch_ms",
            ),
        ]));
    }

    let Some(row) = load_approval_row_opt_tx(&mut *conn, approval_id).await? else {
        return Err(ApprovalStoreError::NotFound(format!(
            "approval {approval_id} not found"
        )));
    };

    // Helper closure-style audit writer: only writes durably during mutating consume transactions.
    let audit_rejection = async |conn: &mut SqliteConnection,
                                 principal_id: &PrincipalId,
                                 authorizer: Option<&PrincipalId>,
                                 decision: RuntimePolicyDecision,
                                 reason: ApprovalRejectionReason,
                                 summary: &str|
           -> Result<(), ApprovalStoreError> {
        if consume {
            record_approval_rejection_audit_tx(
                conn,
                &row,
                principal_id,
                authorizer,
                decision,
                reason,
                summary,
                occurred_at,
            )
            .await?;
        }
        Ok(())
    };

    // 1. Expected owner must be a human principal matching stored owner.
    match principal_kind_tx(&mut *conn, expected_owner)
        .await?
        .as_deref()
    {
        Some("human") => {}
        Some("bot") => {
            audit_rejection(
                &mut *conn,
                expected_owner,
                None,
                RuntimePolicyDecision::FailClosed,
                ApprovalRejectionReason::BotSelfApprovalForbidden,
                "Bot principal presented as approval owner/authorizer; rejected fail-closed.",
            )
            .await?;
            return Err(ApprovalStoreError::Forbidden {
                reason: ApprovalRejectionReason::BotSelfApprovalForbidden,
                detail: "bot principals cannot own or authorize approvals".to_owned(),
            });
        }
        Some(_) => return Err(ApprovalStoreError::CorruptData("unknown principal kind")),
        None => {
            return Err(ApprovalStoreError::NotFound(format!(
                "expected owner principal {expected_owner} not found"
            )));
        }
    }

    let acting_pid = PrincipalId::parse(&row.acting_principal_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt acting_principal_id"))?;
    let stored_owner_pid = PrincipalId::parse(&row.owner_principal_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt owner_principal_id"))?;

    if expected_owner != &stored_owner_pid {
        audit_rejection(
            &mut *conn,
            &acting_pid,
            None,
            RuntimePolicyDecision::Deny,
            ApprovalRejectionReason::AuthorizerNotHumanOwner,
            "Approval verification rejected because expected_owner does not match approval owner.",
        )
        .await?;
        return Err(ApprovalStoreError::Forbidden {
            reason: ApprovalRejectionReason::AuthorizerNotHumanOwner,
            detail: format!(
                "expected owner {expected_owner} does not match approval owner {stored_owner_pid}"
            ),
        });
    }

    // 2. Check current approval lifecycle status & single-use allowance.
    let status = parse_approval_status(&row.status)
        .ok_or(ApprovalStoreError::CorruptData("unknown approval status"))?;
    if status == ApprovalStatus::Consumed || row.uses_consumed >= row.max_uses {
        audit_rejection(
            &mut *conn,
            &acting_pid,
            None,
            RuntimePolicyDecision::Deny,
            ApprovalRejectionReason::AllowanceExhausted,
            "Single-use approval allowance already exhausted.",
        )
        .await?;
        return Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::AllowanceExhausted,
            reason: ApprovalRejectionReason::AllowanceExhausted,
            detail: format!(
                "single-use approval {} allowance already consumed ({}/{})",
                approval_id, row.uses_consumed, row.max_uses
            ),
        });
    }
    if status != ApprovalStatus::Approved {
        let reason = match status {
            ApprovalStatus::Pending => ApprovalRejectionReason::NotPending,
            ApprovalStatus::Denied => ApprovalRejectionReason::AlreadyDenied,
            ApprovalStatus::Cancelled => ApprovalRejectionReason::Cancelled,
            ApprovalStatus::Expired => ApprovalRejectionReason::Expired,
            ApprovalStatus::Consumed | ApprovalStatus::Approved => unreachable!(),
        };
        audit_rejection(
            &mut *conn,
            &acting_pid,
            None,
            RuntimePolicyDecision::Deny,
            reason,
            &format!("Approval consumption rejected because status is {status}."),
        )
        .await?;
        return Err(ApprovalStoreError::Conflict {
            code: reason.conflict_code(),
            reason,
            detail: format!("approval {approval_id} is not approved (status: {status})"),
        });
    }

    // 3. Verify human authorizer integrity on stored approval.
    let Some(ref authorizer_str) = row.authorizer_principal_id else {
        return Err(ApprovalStoreError::CorruptData(
            "approved record missing authorizer_principal_id",
        ));
    };
    let authorizer_pid = PrincipalId::parse(authorizer_str)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt authorizer_principal_id"))?;
    if principal_kind_tx(&mut *conn, &authorizer_pid)
        .await?
        .as_deref()
        != Some("human")
        || authorizer_pid != stored_owner_pid
        || row.decision.as_deref() != Some("approve")
    {
        audit_rejection(
            &mut *conn,
            &acting_pid,
            None,
            RuntimePolicyDecision::FailClosed,
            ApprovalRejectionReason::AuthorizerNotHumanOwner,
            "Stored approval authorizer failed human-owner verification.",
        )
        .await?;
        return Err(ApprovalStoreError::Forbidden {
            reason: ApprovalRejectionReason::AuthorizerNotHumanOwner,
            detail: "approval authorizer must be the human resource owner".to_owned(),
        });
    }

    // 4. Check expiry before consumption; persist expired status durably during consume.
    let (expires_dt, _) = parse_rfc3339_utc_epoch_ms(&row.expires_at, "expires_at")
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval expires_at"))?;
    if occurred_dt >= expires_dt {
        if consume {
            transition_approval_expired_tx(&mut *conn, &row, None, occurred_at).await?;
        }
        audit_rejection(
            &mut *conn,
            &acting_pid,
            Some(&authorizer_pid),
            RuntimePolicyDecision::Deny,
            ApprovalRejectionReason::Expired,
            "Approved single-use request expired prior to consumption.",
        )
        .await?;
        return Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::ApprovalExpired,
            reason: ApprovalRejectionReason::Expired,
            detail: format!("approval {approval_id} expired at {}", row.expires_at),
        });
    }

    // 5. Enforce exact invocation binding via pure domain `ApprovalRequest::validate_invocation`.
    let mut domain_req = build_domain_approval_request(&row)?;
    if let Err(domain_err) = domain_req.validate_invocation(invocation) {
        let reason = map_domain_error_to_reason(&domain_err);
        audit_rejection(
            &mut *conn,
            &acting_pid,
            Some(&authorizer_pid),
            RuntimePolicyDecision::Deny,
            reason,
            &format!("Approval binding verification failed: {domain_err}"),
        )
        .await?;
        return Err(ApprovalStoreError::Conflict {
            code: reason.conflict_code(),
            reason,
            detail: domain_err.to_string(),
        });
    }

    // 6. Live database recheck immediately before execution:
    //    - active BotRun & matching execution_generation
    //    - active bot & enabled tool manifest
    //    - live room grant policy_revision
    //    - active room membership (and non-tombstoned room)
    //    - active non-redacted tool_calls row
    //    - live service_bindings status if applicable
    let room_id = RoomId::parse(&row.room_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval room_id"))?;
    let bot_id = BotId::parse(&row.requester_bot_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval bot_id"))?;
    let stored_policy_rev = Revision::from_i64(row.policy_revision)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval policy_revision"))?;

    let (run_status, run_generation): (String, i64) = sqlx::query_as(
        "SELECT status, execution_generation
         FROM bot_runs
         WHERE run_id = ? AND turn_id = ? AND room_id = ?",
    )
    .bind(&row.run_id)
    .bind(&row.turn_id)
    .bind(&row.room_id)
    .fetch_one(&mut *conn)
    .await?;
    if !matches!(
        run_status.as_str(),
        "queued" | "running" | "awaiting_approval"
    ) {
        if consume {
            transition_approval_cancelled_tx(
                &mut *conn,
                &row,
                None,
                "Owning bot run entered terminal state before approval consumption.",
                occurred_at,
            )
            .await?;
        }
        audit_rejection(
            &mut *conn,
            &acting_pid,
            Some(&authorizer_pid),
            RuntimePolicyDecision::Deny,
            ApprovalRejectionReason::RunNotActive,
            "Approval consumption rejected because owning bot run is no longer active.",
        )
        .await?;
        return Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::ApprovalCancelled,
            reason: ApprovalRejectionReason::RunNotActive,
            detail: format!(
                "owning bot run {} is in terminal status {run_status}",
                row.run_id
            ),
        });
    }
    if let Some(expected_gen) = expected_execution_generation {
        if expected_gen.as_i64() != run_generation {
            audit_rejection(
                &mut *conn,
                &acting_pid,
                Some(&authorizer_pid),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::StaleExecutionGeneration,
                "Approval consumption rejected due to stale execution_generation.",
            )
            .await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::StaleExecutionGeneration,
                reason: ApprovalRejectionReason::StaleExecutionGeneration,
                detail: format!(
                    "expected execution_generation {} does not match active run generation {}",
                    expected_gen.get(),
                    run_generation
                ),
            });
        }
    }

    let bot_status: String = sqlx::query_scalar("SELECT status FROM bots WHERE bot_id = ?")
        .bind(&row.requester_bot_id)
        .fetch_one(&mut *conn)
        .await?;
    if bot_status != "active" {
        audit_rejection(
            &mut *conn,
            &acting_pid,
            Some(&authorizer_pid),
            RuntimePolicyDecision::Deny,
            ApprovalRejectionReason::BotDisabled,
            "Approval consumption rejected because requesting bot is disabled.",
        )
        .await?;
        return Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::BotDisabled,
            reason: ApprovalRejectionReason::BotDisabled,
            detail: format!("bot {} is disabled", row.requester_bot_id),
        });
    }

    let manifest_status: String =
        sqlx::query_scalar("SELECT status FROM tool_manifests WHERE tool_id = ? AND version = ?")
            .bind(&row.tool_id)
            .bind(&row.tool_version)
            .fetch_one(&mut *conn)
            .await?;
    if manifest_status != "enabled" {
        audit_rejection(
            &mut *conn,
            &acting_pid,
            Some(&authorizer_pid),
            RuntimePolicyDecision::Deny,
            ApprovalRejectionReason::ToolDisabled,
            "Approval consumption rejected because tool manifest version is disabled.",
        )
        .await?;
        return Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::ToolDisabled,
            reason: ApprovalRejectionReason::ToolDisabled,
            detail: format!("tool {}@{} is disabled", row.tool_id, row.tool_version),
        });
    }

    if let Some(grant) = load_room_grant_tx(&mut *conn, &room_id, &bot_id)
        .await
        .map_err(|_| ApprovalStoreError::CorruptData("failed to load room grant"))?
    {
        if grant.policy_revision != stored_policy_rev.get() {
            audit_rejection(
                &mut *conn,
                &acting_pid,
                Some(&authorizer_pid),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::StalePolicyRevision,
                "Approval consumption rejected because room grant policy_revision changed.",
            )
            .await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::StalePolicyRevision,
                reason: ApprovalRejectionReason::StalePolicyRevision,
                detail: format!(
                    "active room grant policy_revision {} supersedes approval policy_revision {}",
                    grant.policy_revision,
                    stored_policy_rev.get()
                ),
            });
        }
    }

    if !is_active_room_member_tx(&mut *conn, &row.room_id, &row.acting_principal_id).await? {
        audit_rejection(
            &mut *conn,
            &acting_pid,
            Some(&authorizer_pid),
            RuntimePolicyDecision::Deny,
            ApprovalRejectionReason::MembershipRevoked,
            "Approval consumption rejected because acting principal membership was removed.",
        )
        .await?;
        return Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::ApprovalRevoked,
            reason: ApprovalRejectionReason::MembershipRevoked,
            detail: "acting principal is no longer an active member of the room".to_owned(),
        });
    }

    // Check service_bindings live status when explicitly provided or when target_resource_id is a service binding.
    let service_binding_id = expected_service_binding_id.unwrap_or(&row.target_resource_id);
    let binding_state: Option<(String, String)> =
        sqlx::query_as("SELECT status, vault_status FROM service_bindings WHERE binding_id = ?")
            .bind(service_binding_id)
            .fetch_optional(&mut *conn)
            .await?;
    if let Some((sb_status, sb_vault_status)) = binding_state {
        if sb_status != "connected" || sb_vault_status != "available" {
            audit_rejection(
                &mut *conn,
                &acting_pid,
                Some(&authorizer_pid),
                RuntimePolicyDecision::Deny,
                ApprovalRejectionReason::ServiceRevoked,
                "Approval consumption rejected because backing personal service binding was revoked or unavailable.",
            )
            .await?;
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::ApprovalRevoked,
                reason: ApprovalRejectionReason::ServiceRevoked,
                detail: format!(
                    "service binding {service_binding_id} is not connected/available (status={sb_status}, vault={sb_vault_status})"
                ),
            });
        }
    } else if expected_service_binding_id.is_some() {
        audit_rejection(
            &mut *conn,
            &acting_pid,
            Some(&authorizer_pid),
            RuntimePolicyDecision::Deny,
            ApprovalRejectionReason::ServiceRevoked,
            "Approval consumption rejected because expected service binding was not found.",
        )
        .await?;
        return Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::ApprovalRevoked,
            reason: ApprovalRejectionReason::ServiceRevoked,
            detail: format!("expected service binding {service_binding_id} not found"),
        });
    }

    // Check linked tool_calls state, generation, and redaction flag.
    type LiveToolCallRow = (
        String,
        i64,
        i64,
        i64,
        String,
        Option<String>,
        String,
        String,
    );
    let (
        tc_status,
        tc_revision,
        tc_generation,
        tc_redacted,
        tc_mode,
        tc_approval_id,
        tc_evidence_ids_json,
        tc_safe_input_summary,
    ): LiveToolCallRow = sqlx::query_as(
        "SELECT status, revision, execution_generation, post_revocation_redacted,
                execution_mode, approval_id, evidence_ids_json, safe_input_summary
         FROM tool_calls
         WHERE tool_call_id = ? AND run_id = ? AND room_id = ?",
    )
    .bind(&row.tool_call_id)
    .bind(&row.run_id)
    .bind(&row.room_id)
    .fetch_one(&mut *conn)
    .await?;
    if tc_redacted != 0 {
        audit_rejection(
            &mut *conn,
            &acting_pid,
            Some(&authorizer_pid),
            RuntimePolicyDecision::Deny,
            ApprovalRejectionReason::Revoked,
            "Approval consumption rejected because linked tool call was redacted after revocation.",
        )
        .await?;
        return Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::ApprovalRevoked,
            reason: ApprovalRejectionReason::Revoked,
            detail: "linked tool call has been redacted after revocation".to_owned(),
        });
    }
    if tc_generation != run_generation {
        audit_rejection(
            &mut *conn,
            &acting_pid,
            Some(&authorizer_pid),
            RuntimePolicyDecision::Deny,
            ApprovalRejectionReason::StaleExecutionGeneration,
            "Approval consumption rejected because tool call execution_generation is stale.",
        )
        .await?;
        return Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::StaleExecutionGeneration,
            reason: ApprovalRejectionReason::StaleExecutionGeneration,
            detail: "linked tool call execution_generation does not match active bot run"
                .to_owned(),
        });
    }
    if !matches!(
        tc_status.as_str(),
        "requested" | "awaiting_approval" | "authorized"
    ) {
        audit_rejection(
            &mut *conn,
            &acting_pid,
            Some(&authorizer_pid),
            RuntimePolicyDecision::Deny,
            ApprovalRejectionReason::ToolCallNotActive,
            &format!("Approval consumption rejected because linked tool call is {tc_status}."),
        )
        .await?;
        return Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::ApprovalCancelled,
            reason: ApprovalRejectionReason::ToolCallNotActive,
            detail: format!(
                "linked tool call {} is in status {tc_status}",
                row.tool_call_id
            ),
        });
    }

    let current_rev = Revision::from_i64(row.revision)
        .map_err(|_| ApprovalStoreError::CorruptData("invalid approval revision"))?;

    if !consume {
        let run_id = BotRunId::parse(&row.run_id)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval run_id"))?;
        let tool_call_id = ResourceId::parse(&row.tool_call_id)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval tool_call_id"))?;
        return Ok(VerifiedApprovalRecord {
            approval_id: approval_id.clone(),
            binding_ref: row.binding_ref,
            room_id,
            run_id,
            tool_call_id,
            owner_principal_id: stored_owner_pid,
            authorizer_principal_id: authorizer_pid,
            status: ApprovalStatus::Approved,
            revision: current_rev,
            uses_consumed: 0,
            disclosure_audience: domain_req.binding().disclosure_audience().clone(),
            destination: domain_req.binding().destination().clone(),
            policy_revision: stored_policy_rev,
            consumed: false,
        });
    }

    // 7. Atomic single-use allowance consumption inside BEGIN IMMEDIATE.
    domain_req
        .validate_and_consume(invocation)
        .map_err(|err| map_domain_conflict_error(&err))?;

    let next_rev = current_rev
        .checked_next()
        .map_err(|_| ApprovalStoreError::CorruptData("approval revision overflow"))?;
    let updated = sqlx::query(
        "UPDATE approvals
         SET status = 'consumed',
             uses_consumed = 1,
             revision = ?,
             updated_at = ?
         WHERE approval_id = ?
           AND status = 'approved'
           AND uses_consumed = 0
           AND max_uses = 1
           AND revision = ?",
    )
    .bind(next_rev.as_i64())
    .bind(occurred_at)
    .bind(approval_id.as_str())
    .bind(current_rev.as_i64())
    .execute(&mut *conn)
    .await?;
    if updated.rows_affected() != 1 {
        audit_rejection(
            &mut *conn,
            &acting_pid,
            Some(&authorizer_pid),
            RuntimePolicyDecision::Deny,
            ApprovalRejectionReason::AllowanceExhausted,
            "Concurrent consumption race lost; single-use allowance already consumed.",
        )
        .await?;
        return Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::AllowanceExhausted,
            reason: ApprovalRejectionReason::AllowanceExhausted,
            detail: format!("single-use approval {approval_id} already consumed concurrently"),
        });
    }

    // Emit approval.resolved (consumed, uses_consumed = 1).
    let resolved_payload = json!({
        "approval_id": &row.approval_id,
        "run_id": &row.run_id,
        "tool_call_id": &row.tool_call_id,
        "status": "consumed",
        "revision": next_rev.get(),
        "policy_revision": stored_policy_rev.get(),
        "uses_consumed": 1,
        "authorizer_principal_id": authorizer_pid.as_str(),
        "decision": "approve",
        "resolved_at": occurred_at,
    });
    append_validated_runtime_event_tx(
        &mut *conn,
        &room_id,
        "approval.resolved",
        &row.approval_id,
        next_rev,
        EventCauseKind::System,
        Some(&acting_pid),
        occurred_at,
        &resolved_payload,
    )
    .await?;

    // Transition linked tool_calls -> authorized + emit toolcall.status if not yet authorized.
    if tc_status != "authorized" || tc_approval_id.as_deref() != Some(approval_id.as_str()) {
        let tc_rev = Revision::from_i64(tc_revision)
            .map_err(|_| ApprovalStoreError::CorruptData("invalid tool_call revision"))?;
        let next_tc_rev = tc_rev
            .checked_next()
            .map_err(|_| ApprovalStoreError::CorruptData("tool_call revision overflow"))?;
        let tc_updated = sqlx::query(
            "UPDATE tool_calls
             SET status = 'authorized',
                 approval_id = ?,
                 revision = ?
             WHERE tool_call_id = ? AND revision = ?",
        )
        .bind(approval_id.as_str())
        .bind(next_tc_rev.as_i64())
        .bind(&row.tool_call_id)
        .bind(tc_rev.as_i64())
        .execute(&mut *conn)
        .await?;
        if tc_updated.rows_affected() != 1 {
            return Err(ApprovalStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                reason: ApprovalRejectionReason::StaleRevision,
                detail: "tool call changed concurrently during approval consumption".to_owned(),
            });
        }
        let evidence_ids: Vec<String> = serde_json::from_str(&tc_evidence_ids_json)
            .map_err(|_| ApprovalStoreError::CorruptData("invalid evidence_ids_json"))?;
        let tc_payload = json!({
            "tool_call_id": &row.tool_call_id,
            "run_id": &row.run_id,
            "turn_id": &row.turn_id,
            "bot_id": &row.requester_bot_id,
            "tool_id": &row.tool_id,
            "tool_version": &row.tool_version,
            "status": "authorized",
            "revision": next_tc_rev.get(),
            "execution_generation": u64::try_from(tc_generation)
                .map_err(|_| ApprovalStoreError::CorruptData("invalid execution_generation"))?,
            "execution_mode": tc_mode,
            "approval_id": approval_id.as_str(),
            "evidence_ids": evidence_ids,
            "safe_input_summary": tc_safe_input_summary,
            "outcome_summary": "Authorized after single-use approval consumption.",
        });
        append_validated_runtime_event_tx(
            &mut *conn,
            &room_id,
            "toolcall.status",
            &row.tool_call_id,
            next_tc_rev,
            EventCauseKind::System,
            Some(&acting_pid),
            occurred_at,
            &tc_payload,
        )
        .await?;
    }

    append_approval_audit_tx(
        &mut *conn,
        &row,
        &acting_pid,
        Some(&authorizer_pid),
        RuntimeAuditActionKind::ApprovalConsumed,
        RuntimePolicyDecision::Allow,
        "approval_consumed",
        "Single-use approval allowance consumed atomically prior to tool execution.",
        occurred_at,
    )
    .await?;

    let run_id = BotRunId::parse(&row.run_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval run_id"))?;
    let tool_call_id = ResourceId::parse(&row.tool_call_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval tool_call_id"))?;

    Ok(VerifiedApprovalRecord {
        approval_id: approval_id.clone(),
        binding_ref: row.binding_ref,
        room_id,
        run_id,
        tool_call_id,
        owner_principal_id: stored_owner_pid,
        authorizer_principal_id: authorizer_pid,
        status: ApprovalStatus::Consumed,
        revision: next_rev,
        uses_consumed: 1,
        disclosure_audience: domain_req.binding().disclosure_audience().clone(),
        destination: domain_req.binding().destination().clone(),
        policy_revision: stored_policy_rev,
        consumed: true,
    })
}

async fn transition_approval_expired_tx(
    conn: &mut SqliteConnection,
    row: &ApprovalRow,
    actor_principal_id: Option<&PrincipalId>,
    occurred_at: &str,
) -> Result<(), ApprovalStoreError> {
    let current_rev = Revision::from_i64(row.revision)
        .map_err(|_| ApprovalStoreError::CorruptData("invalid approval revision"))?;
    let next_rev = current_rev
        .checked_next()
        .map_err(|_| ApprovalStoreError::CorruptData("approval revision overflow"))?;
    let updated = sqlx::query(
        "UPDATE approvals
         SET status = 'expired',
             revision = ?,
             updated_at = ?
         WHERE approval_id = ? AND status IN ('pending', 'approved') AND uses_consumed = 0 AND revision = ?",
    )
    .bind(next_rev.as_i64())
    .bind(occurred_at)
    .bind(&row.approval_id)
    .bind(current_rev.as_i64())
    .execute(&mut *conn)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::StaleRevision,
            reason: ApprovalRejectionReason::StaleRevision,
            detail: "approval changed concurrently during expiry".to_owned(),
        });
    }

    let room_id = RoomId::parse(&row.room_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval room_id"))?;
    let policy_rev = u64::try_from(row.policy_revision)
        .map_err(|_| ApprovalStoreError::CorruptData("negative policy_revision"))?;
    let payload = json!({
        "approval_id": &row.approval_id,
        "run_id": &row.run_id,
        "tool_call_id": &row.tool_call_id,
        "status": "expired",
        "revision": next_rev.get(),
        "policy_revision": policy_rev,
        "uses_consumed": 0,
        "authorizer_principal_id": row.authorizer_principal_id.as_deref(),
        "decision": row.decision.as_deref(),
        "resolved_at": occurred_at,
    });
    append_validated_runtime_event_tx(
        &mut *conn,
        &room_id,
        "approval.resolved",
        &row.approval_id,
        next_rev,
        EventCauseKind::System,
        actor_principal_id,
        occurred_at,
        &payload,
    )
    .await?;

    let _ = transition_linked_tool_call_terminal_tx(
        &mut *conn,
        &room_id,
        &row.tool_call_id,
        "denied",
        "Tool invocation denied because single-use approval expired.",
        actor_principal_id,
        occurred_at,
    )
    .await?;
    Ok(())
}

async fn transition_approval_cancelled_tx(
    conn: &mut SqliteConnection,
    row: &ApprovalRow,
    actor_principal_id: Option<&PrincipalId>,
    reason: &str,
    occurred_at: &str,
) -> Result<(), ApprovalStoreError> {
    let current_rev = Revision::from_i64(row.revision)
        .map_err(|_| ApprovalStoreError::CorruptData("invalid approval revision"))?;
    let next_rev = current_rev
        .checked_next()
        .map_err(|_| ApprovalStoreError::CorruptData("approval revision overflow"))?;
    let updated = sqlx::query(
        "UPDATE approvals
         SET status = 'cancelled',
             revision = ?,
             updated_at = ?
         WHERE approval_id = ? AND status IN ('pending', 'approved') AND uses_consumed = 0 AND revision = ?",
    )
    .bind(next_rev.as_i64())
    .bind(occurred_at)
    .bind(&row.approval_id)
    .bind(current_rev.as_i64())
    .execute(&mut *conn)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::StaleRevision,
            reason: ApprovalRejectionReason::StaleRevision,
            detail: "approval changed concurrently during cancellation".to_owned(),
        });
    }

    let room_id = RoomId::parse(&row.room_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval room_id"))?;
    let policy_rev = u64::try_from(row.policy_revision)
        .map_err(|_| ApprovalStoreError::CorruptData("negative policy_revision"))?;
    let payload = json!({
        "approval_id": &row.approval_id,
        "run_id": &row.run_id,
        "tool_call_id": &row.tool_call_id,
        "status": "cancelled",
        "revision": next_rev.get(),
        "policy_revision": policy_rev,
        "uses_consumed": 0,
        "authorizer_principal_id": row.authorizer_principal_id.as_deref(),
        "decision": row.decision.as_deref(),
        "resolved_at": occurred_at,
    });
    append_validated_runtime_event_tx(
        &mut *conn,
        &room_id,
        "approval.resolved",
        &row.approval_id,
        next_rev,
        if actor_principal_id.is_some() {
            EventCauseKind::Mutation
        } else {
            EventCauseKind::System
        },
        actor_principal_id,
        occurred_at,
        &payload,
    )
    .await?;

    let _ = transition_linked_tool_call_terminal_tx(
        &mut *conn,
        &room_id,
        &row.tool_call_id,
        "cancelled",
        reason,
        actor_principal_id,
        occurred_at,
    )
    .await?;
    Ok(())
}

async fn transition_linked_tool_call_terminal_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    tool_call_id: &str,
    target_status: &str,
    outcome_summary: &str,
    actor_principal_id: Option<&PrincipalId>,
    occurred_at: &str,
) -> Result<Option<i64>, ApprovalStoreError> {
    type ActiveTc = (
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        i64,
        String,
        Option<String>,
        String,
        String,
        i64,
    );
    let row: Option<ActiveTc> = sqlx::query_as(
        "SELECT run_id, turn_id, bot_id, tool_id, tool_version, status, revision,
                execution_generation, execution_mode, approval_id,
                evidence_ids_json, safe_input_summary, post_revocation_redacted
         FROM tool_calls
         WHERE room_id = ? AND tool_call_id = ?
           AND status IN ('requested', 'awaiting_approval', 'authorized')",
    )
    .bind(room_id.as_str())
    .bind(tool_call_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((
        run_id,
        turn_id,
        bot_id,
        tool_id,
        tool_version,
        _current_status,
        revision,
        execution_generation,
        execution_mode,
        approval_id,
        evidence_ids_json,
        safe_input_summary,
        post_revocation_redacted,
    )) = row
    else {
        return Ok(None);
    };

    let is_redacted = post_revocation_redacted != 0;
    let clear_evidence = target_status == "denied" || is_redacted;
    let persisted_outcome = if is_redacted {
        WITHHELD_AFTER_REVOCATION_SUMMARY
    } else {
        outcome_summary
    };

    let current_rev = Revision::from_i64(revision)
        .map_err(|_| ApprovalStoreError::CorruptData("invalid tool_call revision"))?;
    let next_rev = current_rev
        .checked_next()
        .map_err(|_| ApprovalStoreError::CorruptData("tool_call revision overflow"))?;
    let updated = if clear_evidence {
        sqlx::query(
            "UPDATE tool_calls
             SET status = ?,
                 revision = ?,
                 outcome_summary = ?,
                 evidence_ids_json = '[]',
                 calculation_lineage_json = NULL,
                 completed_at = ?
             WHERE room_id = ? AND tool_call_id = ? AND revision = ?",
        )
        .bind(target_status)
        .bind(next_rev.as_i64())
        .bind(persisted_outcome)
        .bind(occurred_at)
        .bind(room_id.as_str())
        .bind(tool_call_id)
        .bind(current_rev.as_i64())
        .execute(&mut *conn)
        .await?
    } else {
        sqlx::query(
            "UPDATE tool_calls
             SET status = ?,
                 revision = ?,
                 outcome_summary = ?,
                 completed_at = ?
             WHERE room_id = ? AND tool_call_id = ? AND revision = ?",
        )
        .bind(target_status)
        .bind(next_rev.as_i64())
        .bind(persisted_outcome)
        .bind(occurred_at)
        .bind(room_id.as_str())
        .bind(tool_call_id)
        .bind(current_rev.as_i64())
        .execute(&mut *conn)
        .await?
    };
    if updated.rows_affected() != 1 {
        return Err(ApprovalStoreError::Conflict {
            code: RuntimeConflictCode::StaleRevision,
            reason: ApprovalRejectionReason::StaleRevision,
            detail: "tool call changed concurrently during terminal transition".to_owned(),
        });
    }

    let evidence_ids: Vec<String> = if clear_evidence {
        Vec::new()
    } else {
        serde_json::from_str(&evidence_ids_json)
            .map_err(|_| ApprovalStoreError::CorruptData("invalid tool_call evidence_ids_json"))?
    };
    let event_safe_input = if is_redacted {
        REDACTED_INPUT_SUMMARY
    } else {
        safe_input_summary.as_str()
    };
    let payload = json!({
        "tool_call_id": tool_call_id,
        "run_id": run_id,
        "turn_id": turn_id,
        "bot_id": bot_id,
        "tool_id": tool_id,
        "tool_version": tool_version,
        "status": target_status,
        "revision": next_rev.get(),
        "execution_generation": u64::try_from(execution_generation)
            .map_err(|_| ApprovalStoreError::CorruptData("invalid execution_generation"))?,
        "execution_mode": execution_mode,
        "approval_id": approval_id,
        "evidence_ids": evidence_ids,
        "safe_input_summary": event_safe_input,
        "outcome_summary": persisted_outcome,
    });
    let (_evt_id, seq) = append_validated_runtime_event_tx(
        &mut *conn,
        room_id,
        "toolcall.status",
        tool_call_id,
        next_rev,
        EventCauseKind::System,
        actor_principal_id,
        occurred_at,
        &payload,
    )
    .await?;
    Ok(Some(seq))
}

#[allow(clippy::too_many_arguments)]
async fn record_approval_rejection_audit_tx(
    conn: &mut SqliteConnection,
    row: &ApprovalRow,
    principal_id: &PrincipalId,
    authorizer_principal_id: Option<&PrincipalId>,
    policy_decision: RuntimePolicyDecision,
    reason: ApprovalRejectionReason,
    summary: &str,
    occurred_at: &str,
) -> Result<(), ApprovalStoreError> {
    append_approval_audit_tx(
        conn,
        row,
        principal_id,
        authorizer_principal_id,
        RuntimeAuditActionKind::ApprovalRejected,
        policy_decision,
        reason.outcome_code(),
        summary,
        occurred_at,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn append_approval_audit_tx(
    conn: &mut SqliteConnection,
    row: &ApprovalRow,
    principal_id: &PrincipalId,
    authorizer_principal_id: Option<&PrincipalId>,
    action_kind: RuntimeAuditActionKind,
    policy_decision: RuntimePolicyDecision,
    outcome_code: &str,
    outcome_summary: &str,
    occurred_at: &str,
) -> Result<(), ApprovalStoreError> {
    let room_id = RoomId::parse(&row.room_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval room_id"))?;
    let bot_id = BotId::parse(&row.requester_bot_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval bot_id"))?;
    let bot_version = u32::try_from(row.requester_bot_version)
        .ok()
        .and_then(|v| BotVersion::new(v).ok())
        .ok_or(ApprovalStoreError::CorruptData(
            "corrupt approval bot_version",
        ))?;
    let run_id = BotRunId::parse(&row.run_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval run_id"))?;
    let tool_id = ToolId::parse(&row.tool_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval tool_id"))?;
    let tool_version = ToolVersion::parse(&row.tool_version)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval tool_version"))?;
    let tool_call_id = ResourceId::parse(&row.tool_call_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval tool_call_id"))?;
    let approval_id = ApprovalId::parse(&row.approval_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval_id"))?;
    let policy_revision = Revision::from_i64(row.policy_revision)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval policy_revision"))?;
    let exec_gen: Option<i64> =
        sqlx::query_scalar("SELECT execution_generation FROM tool_calls WHERE tool_call_id = ?")
            .bind(&row.tool_call_id)
            .fetch_optional(&mut *conn)
            .await?;
    let execution_generation = exec_gen
        .and_then(|g| u64::try_from(g).ok())
        .and_then(|g| ExecutionGeneration::new(g).ok());

    append_runtime_audit_record_tx(
        conn,
        RecordRuntimeAuditCommand {
            audit_event_id: None,
            room_id: Some(room_id),
            principal_id: principal_id.clone(),
            authorizer_principal_id: authorizer_principal_id.cloned(),
            bot_id: Some(bot_id),
            bot_version: Some(bot_version),
            run_id: Some(run_id),
            execution_generation,
            tool_id: Some(tool_id),
            tool_version: Some(tool_version),
            tool_call_id: Some(tool_call_id),
            approval_id: Some(approval_id),
            action_kind,
            policy_decision,
            policy_revision,
            outcome_code: outcome_code.to_owned(),
            outcome_summary: outcome_summary.to_owned(),
            occurred_at: occurred_at.to_owned(),
        },
    )
    .await?;
    Ok(())
}

async fn load_approval_row_opt_tx(
    conn: &mut SqliteConnection,
    approval_id: &ApprovalId,
) -> Result<Option<ApprovalRow>, sqlx::Error> {
    let sql = format!("SELECT {APPROVAL_SELECT_COLUMNS} FROM approvals WHERE approval_id = ?");
    sqlx::query_as(&sql)
        .bind(approval_id.as_str())
        .fetch_optional(conn)
        .await
}

async fn load_approval_tx(
    conn: &mut SqliteConnection,
    approval_id: &ApprovalId,
) -> Result<ApprovalRecord, ApprovalStoreError> {
    let Some(row) = load_approval_row_opt_tx(conn, approval_id).await? else {
        return Err(ApprovalStoreError::NotFound(format!(
            "approval {approval_id} not found"
        )));
    };
    decode_approval_row(row)
}

fn decode_approval_row(row: ApprovalRow) -> Result<ApprovalRecord, ApprovalStoreError> {
    let bot_version = u32::try_from(row.requester_bot_version)
        .ok()
        .filter(|&v| v >= 1)
        .ok_or(ApprovalStoreError::CorruptData(
            "invalid requester_bot_version",
        ))?;
    let policy_revision = u64::try_from(row.policy_revision)
        .map_err(|_| ApprovalStoreError::CorruptData("negative policy_revision"))?;
    let max_uses = u32::try_from(row.max_uses)
        .ok()
        .filter(|&v| v == SINGLE_USE_MAX_USES)
        .ok_or(ApprovalStoreError::CorruptData("invalid max_uses"))?;
    let uses_consumed = u32::try_from(row.uses_consumed)
        .ok()
        .filter(|&v| v <= SINGLE_USE_MAX_USES)
        .ok_or(ApprovalStoreError::CorruptData("invalid uses_consumed"))?;
    let revision = u64::try_from(row.revision)
        .ok()
        .filter(|&v| v >= 1)
        .ok_or(ApprovalStoreError::CorruptData("invalid approval revision"))?;
    let audience_kind = DisclosureAudienceKind::parse(&row.disclosure_audience_kind).ok_or(
        ApprovalStoreError::CorruptData("invalid disclosure_audience_kind"),
    )?;
    let destination: ProcessingDestinationRecord = serde_json::from_str(&row.destination_json)
        .map_err(|_| ApprovalStoreError::CorruptData("invalid destination_json"))?;
    if ProcessingDestinationKind::parse(&row.destination_kind) != Some(destination.kind) {
        return Err(ApprovalStoreError::CorruptData(
            "destination_kind disagrees with destination_json",
        ));
    }
    if parse_approval_status(&row.status).is_none() {
        return Err(ApprovalStoreError::CorruptData("unknown approval status"));
    }

    let decision = match (
        row.authorizer_principal_id,
        row.decision,
        row.decision_policy_revision,
        row.decided_at,
    ) {
        (Some(authorizer), Some(decision_str), Some(dec_policy_rev), Some(decided_at)) => {
            let decision_wire = ApprovalDecisionWire::parse(&decision_str)
                .ok_or(ApprovalStoreError::CorruptData("invalid decision kind"))?;
            let dec_rev = u64::try_from(dec_policy_rev).map_err(|_| {
                ApprovalStoreError::CorruptData("negative decision_policy_revision")
            })?;
            Some(ApprovalDecisionRecord {
                authorizer_principal_id: authorizer,
                decision: decision_wire,
                policy_revision: dec_rev,
                note: row.decision_note,
                decided_at,
            })
        }
        (None, None, None, None) => None,
        _ => {
            return Err(ApprovalStoreError::CorruptData(
                "inconsistent approval decision columns",
            ));
        }
    };

    Ok(ApprovalRecord {
        approval_id: row.approval_id,
        room_id: row.room_id,
        turn_id: row.turn_id,
        run_id: row.run_id,
        tool_call_id: row.tool_call_id,
        requester_bot_id: row.requester_bot_id,
        requester_bot_version: bot_version,
        requester_display_name: row.requester_display_name,
        owner_principal_id: row.owner_principal_id,
        purpose: row.purpose,
        action_summary: row.action_summary,
        affected_resource_summary: row.affected_resource_summary,
        safe_input_summary: row.safe_input_summary,
        binding: ApprovalBindingRecord {
            binding_ref: row.binding_ref,
            tool_id: row.tool_id,
            tool_version: row.tool_version,
            canonical_args_digest: row.canonical_args_digest,
            target_resource_id: row.target_resource_id,
            acting_principal_id: row.acting_principal_id,
            disclosure_audience: DisclosureAudienceRecord {
                kind: audience_kind,
                principal_id: row.disclosure_principal_id,
                room_id: row.disclosure_room_id,
            },
            destination,
            policy_revision,
            max_uses,
            expires_at: row.expires_at,
        },
        status: row.status,
        revision,
        uses_consumed,
        decision,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

fn build_domain_approval_request(row: &ApprovalRow) -> Result<ApprovalRequest, ApprovalStoreError> {
    let approval_id = ApprovalId::parse(&row.approval_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval_id"))?;
    let run_id = BotRunId::parse(&row.run_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval run_id"))?;
    let tool_id = ToolId::parse(&row.tool_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval tool_id"))?;
    let tool_version = ToolVersion::parse(&row.tool_version)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt approval tool_version"))?;
    let canonical_args_digest = CanonicalArgsDigest::parse(&row.canonical_args_digest)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt canonical_args_digest"))?;
    let target = ResourceId::parse(&row.target_resource_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt target_resource_id"))?;
    let acting_principal = PrincipalId::parse(&row.acting_principal_id)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt acting_principal_id"))?;
    let audience_kind = DisclosureAudienceKind::parse(&row.disclosure_audience_kind).ok_or(
        ApprovalStoreError::CorruptData("corrupt disclosure_audience_kind"),
    )?;
    let audience_rec = DisclosureAudienceRecord {
        kind: audience_kind,
        principal_id: row.disclosure_principal_id.clone(),
        room_id: row.disclosure_room_id.clone(),
    };
    let disclosure_audience = audience_rec
        .to_domain()
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt disclosure_audience"))?;
    let dest_rec: ProcessingDestinationRecord = serde_json::from_str(&row.destination_json)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt destination_json"))?;
    let destination = dest_rec
        .to_domain()
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt destination"))?;
    let (_, created_ms) = parse_rfc3339_utc_epoch_ms(&row.created_at, "created_at")
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt created_at"))?;
    let (_, expires_ms) = parse_rfc3339_utc_epoch_ms(&row.expires_at, "expires_at")
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt expires_at"))?;
    let policy_revision = Revision::from_i64(row.policy_revision)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt policy_revision"))?;
    let max_uses = u32::try_from(row.max_uses)
        .map_err(|_| ApprovalStoreError::CorruptData("corrupt max_uses"))?;

    let binding = ApprovalBinding::new(ApprovalBindingSpec {
        tool_id,
        tool_version,
        canonical_args_digest,
        target,
        acting_principal,
        disclosure_audience,
        destination,
        expires_at_epoch_ms: expires_ms,
        policy_revision,
        max_uses,
    })
    .map_err(|_| ApprovalStoreError::CorruptData("stored approval violates domain binding"))?;

    let mut req = ApprovalRequest::new(approval_id, run_id, binding, created_ms)
        .map_err(|_| ApprovalStoreError::CorruptData("stored approval violates creation rule"))?;

    if let (Some(authorizer), Some(decision_str), Some(dec_rev), Some(decided_at)) = (
        row.authorizer_principal_id.as_deref(),
        row.decision.as_deref(),
        row.decision_policy_revision,
        row.decided_at.as_deref(),
    ) {
        let authorizer_pid = PrincipalId::parse(authorizer)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt authorizer_principal_id"))?;
        let decision_wire = ApprovalDecisionWire::parse(decision_str)
            .ok_or(ApprovalStoreError::CorruptData("corrupt decision kind"))?;
        let dec_policy_rev = Revision::from_i64(dec_rev)
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt decision_policy_revision"))?;
        let (_, decided_ms) = parse_rfc3339_utc_epoch_ms(decided_at, "decided_at")
            .map_err(|_| ApprovalStoreError::CorruptData("corrupt decided_at"))?;
        let authorizer_principal =
            Principal::new(authorizer_pid, PrincipalKind::Human, "Human Authorizer")
                .map_err(|_| ApprovalStoreError::CorruptData("invalid stored authorizer"))?;
        req.apply_decision(
            &authorizer_principal,
            decision_wire.to_domain(),
            decided_ms,
            dec_policy_rev,
        )
        .map_err(|_| ApprovalStoreError::CorruptData("stored approval decision invalid"))?;
    }

    match row.status.as_str() {
        "pending" | "approved" | "denied" => {}
        "cancelled" => {
            req.cancel()
                .map_err(|_| ApprovalStoreError::CorruptData("invalid stored cancelled state"))?;
        }
        "expired" => {
            req.expire_if_due(expires_ms);
        }
        "consumed" => {
            // Consumed state is checked before build_domain_approval_request is used for consumption.
        }
        _ => {
            return Err(ApprovalStoreError::CorruptData(
                "unknown stored approval status",
            ));
        }
    }
    Ok(req)
}

fn compute_decision_fingerprint(
    approval_id: &ApprovalId,
    decision: ApprovalDecisionKind,
    expected_policy_revision: Revision,
    expected_canonical_args_digest: &CanonicalArgsDigest,
    note: Option<&str>,
) -> RequestFingerprint {
    let payload = json!({
        "op": IDEMPOTENCY_OP_DECIDE_APPROVAL,
        "approval_id": approval_id.as_str(),
        "decision": ApprovalDecisionWire::from_domain(decision).as_str(),
        "expected_policy_revision": expected_policy_revision.get(),
        "expected_canonical_args_digest": expected_canonical_args_digest.as_str(),
        "note": note,
    });
    let bytes = serde_json::to_vec(&payload).expect("serialize approval decision fingerprint");
    RequestFingerprint::from_bytes(bytes)
}

fn map_domain_validation_error(err: ApprovalError) -> ApprovalStoreError {
    match err {
        ApprovalError::StandingApprovalForbidden { .. } => {
            ApprovalStoreError::Validation(vec![RuntimeValidationError::new(
                "max_uses",
                "standing_approval_forbidden",
                "standing approvals are forbidden in v1: max_uses must be 1",
            )])
        }
        ApprovalError::AlreadyExpiredAtCreation { .. } | ApprovalError::InvalidExpiry => {
            ApprovalStoreError::Validation(vec![RuntimeValidationError::new(
                "expires_at",
                "invalid_expiry",
                "approval expiry must be strictly in the future",
            )])
        }
        ApprovalError::InvalidDestination => {
            ApprovalStoreError::Validation(vec![RuntimeValidationError::new(
                "destination",
                "invalid_destination",
                "approval destination identifier must not be blank",
            )])
        }
        ApprovalError::BotSelfApprovalForbidden { .. } => ApprovalStoreError::Forbidden {
            reason: ApprovalRejectionReason::BotSelfApprovalForbidden,
            detail: err.to_string(),
        },
        other => ApprovalStoreError::Validation(vec![RuntimeValidationError::new(
            "binding",
            "invalid_binding",
            match other {
                ApprovalError::InvalidTimestamp => "invalid approval timestamp",
                _ => "invalid approval binding",
            },
        )]),
    }
}

fn map_domain_error_to_reason(err: &ApprovalError) -> ApprovalRejectionReason {
    match err {
        ApprovalError::BotSelfApprovalForbidden { .. } => {
            ApprovalRejectionReason::BotSelfApprovalForbidden
        }
        ApprovalError::AllowanceExhausted { .. } => ApprovalRejectionReason::AllowanceExhausted,
        ApprovalError::Expired { .. } => ApprovalRejectionReason::Expired,
        ApprovalError::NotApproved {
            status: ApprovalStatus::Pending,
        }
        | ApprovalError::NotPending { .. } => ApprovalRejectionReason::NotPending,
        ApprovalError::NotApproved {
            status: ApprovalStatus::Denied,
        } => ApprovalRejectionReason::AlreadyDenied,
        ApprovalError::NotApproved {
            status: ApprovalStatus::Cancelled,
        } => ApprovalRejectionReason::Cancelled,
        ApprovalError::NotApproved {
            status: ApprovalStatus::Expired,
        } => ApprovalRejectionReason::Expired,
        ApprovalError::PolicyRevisionMismatch { .. } => {
            ApprovalRejectionReason::StalePolicyRevision
        }
        ApprovalError::CanonicalArgsDigestMismatch { .. } => {
            ApprovalRejectionReason::ArgsDigestMismatch
        }
        ApprovalError::ToolIdMismatch { .. } | ApprovalError::ToolVersionMismatch { .. } => {
            ApprovalRejectionReason::ToolMismatch
        }
        ApprovalError::TargetMismatch { .. } => ApprovalRejectionReason::TargetMismatch,
        ApprovalError::ActingPrincipalMismatch { .. } => {
            ApprovalRejectionReason::ActingPrincipalMismatch
        }
        ApprovalError::DisclosureAudienceMismatch { .. } => {
            ApprovalRejectionReason::DisclosureAudienceMismatch
        }
        ApprovalError::DestinationMismatch { .. } => ApprovalRejectionReason::DestinationMismatch,
        ApprovalError::RunIdMismatch { .. } => ApprovalRejectionReason::RunIdMismatch,
        _ => ApprovalRejectionReason::BindingMismatch,
    }
}

fn map_domain_conflict_error(err: &ApprovalError) -> ApprovalStoreError {
    let reason = map_domain_error_to_reason(err);
    if matches!(reason, ApprovalRejectionReason::BotSelfApprovalForbidden) {
        ApprovalStoreError::Forbidden {
            reason,
            detail: err.to_string(),
        }
    } else {
        ApprovalStoreError::Conflict {
            code: reason.conflict_code(),
            reason,
            detail: err.to_string(),
        }
    }
}

fn format_epoch_ms_utc(epoch_ms: u64) -> Result<String, RuntimeValidationError> {
    let millis_i64 = i64::try_from(epoch_ms).map_err(|_| {
        RuntimeValidationError::new(
            "invoked_at_epoch_ms",
            "invalid_timestamp",
            "epoch_ms exceeds SQLite integer range",
        )
    })?;
    let dt = DateTime::<Utc>::from_timestamp_millis(millis_i64).ok_or_else(|| {
        RuntimeValidationError::new(
            "invoked_at_epoch_ms",
            "invalid_timestamp",
            "epoch_ms is out of UTC datetime range",
        )
    })?;
    let has_millis = millis_i64 % 1000 != 0;
    if has_millis {
        Ok(dt.to_rfc3339_opts(SecondsFormat::Millis, true))
    } else {
        Ok(dt.to_rfc3339_opts(SecondsFormat::Secs, true))
    }
}

fn encode_approval_cursor(
    created_at: &str,
    approval_id: &str,
) -> Result<String, ApprovalStoreError> {
    let encoded = format!("{created_at}={approval_id}");
    if encoded.len() > MAX_CURSOR_LEN || !is_valid_cursor_chars(&encoded) {
        return Err(ApprovalStoreError::CorruptData(
            "encoded approval cursor violates contract pattern",
        ));
    }
    Ok(encoded)
}

fn decode_approval_cursor(raw: &str) -> Result<(String, String), ApprovalStoreError> {
    if raw.is_empty() || raw.len() > MAX_CURSOR_LEN || !is_valid_cursor_chars(raw) {
        return Err(ApprovalStoreError::Validation(vec![
            RuntimeValidationError::new(
                "cursor",
                "invalid_cursor",
                "cursor must match ^[A-Za-z0-9_.:=-]{1,128}$",
            ),
        ]));
    }
    let Some((ts, id)) = raw.split_once('=') else {
        return Err(ApprovalStoreError::Validation(vec![
            RuntimeValidationError::new("cursor", "invalid_cursor", "malformed approval cursor"),
        ]));
    };
    validate_utc_timestamp(ts, "cursor")
        .map_err(|err| ApprovalStoreError::Validation(vec![err]))?;
    if !is_valid_contract_identifier(id) {
        return Err(ApprovalStoreError::Validation(vec![
            RuntimeValidationError::new("cursor", "invalid_cursor", "malformed approval cursor id"),
        ]));
    }
    Ok((ts.to_owned(), id.to_owned()))
}

fn derive_approval_followup_contribution_id(
    approval_id: &str,
    run_id: &str,
    next_order: i64,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:approval_followup:v1\0");
    hasher.update(approval_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(run_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(next_order.to_be_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(24);
    for byte in &digest[..12] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("ctb_{hex}")
}

async fn resolve_approval_reply_target_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    turn_id: &str,
    run_id: &str,
) -> Result<(Option<String>, Option<String>), ApprovalStoreError> {
    // 1. Prefer an existing contribution associated with this approval's `(turn_id, run_id)`
    //    (e.g., an inline approval card message).
    let run_msg: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT contribution_id, root_contribution_id
         FROM room_messages
         WHERE room_id = ? AND turn_id = ? AND bot_run_id = ?
         ORDER BY message_order DESC
         LIMIT 1",
    )
    .bind(room_id.as_str())
    .bind(turn_id)
    .bind(run_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((parent_id, parent_root)) = run_msg {
        let root_id = parent_root.unwrap_or_else(|| parent_id.clone());
        return Ok((Some(root_id), Some(parent_id)));
    }

    // 2. Otherwise link to the turn's trigger message if a `room_turns` row exists.
    let turn_trigger: Option<(String, String)> = sqlx::query_as(
        "SELECT trigger_contribution_id, root_contribution_id
         FROM room_turns
         WHERE room_id = ? AND turn_id = ?",
    )
    .bind(room_id.as_str())
    .bind(turn_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((trigger_id, turn_root_id)) = turn_trigger {
        let trigger_exists: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT contribution_id, root_contribution_id
             FROM room_messages
             WHERE room_id = ? AND contribution_id = ?",
        )
        .bind(room_id.as_str())
        .bind(&trigger_id)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some((parent_id, parent_root)) = trigger_exists {
            let root_id = parent_root.unwrap_or(turn_root_id);
            let root_exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM room_messages WHERE room_id = ? AND contribution_id = ?)",
            )
            .bind(room_id.as_str())
            .bind(&root_id)
            .fetch_one(&mut *conn)
            .await?;
            let effective_root = if root_exists {
                root_id
            } else {
                parent_id.clone()
            };
            return Ok((Some(effective_root), Some(parent_id)));
        }
    }

    // 3. Fallback: latest message in `room_messages` referencing this `turn_id`.
    let turn_msg: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT contribution_id, root_contribution_id
         FROM room_messages
         WHERE room_id = ? AND turn_id = ?
         ORDER BY message_order DESC
         LIMIT 1",
    )
    .bind(room_id.as_str())
    .bind(turn_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((parent_id, parent_root)) = turn_msg {
        let root_id = parent_root.unwrap_or_else(|| parent_id.clone());
        return Ok((Some(root_id), Some(parent_id)));
    }

    Ok((None, None))
}

async fn load_active_room_audience_json_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
) -> Result<String, ApprovalStoreError> {
    let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT rm.principal_id, p.kind, p.display_name, rmd.handle
         FROM room_members rm
         JOIN principals p ON p.id = rm.principal_id
         LEFT JOIN room_member_details rmd
           ON rmd.room_id = rm.room_id AND rmd.principal_id = rm.principal_id
         WHERE rm.room_id = ? AND (rmd.status IS NULL OR rmd.status = 'active')
         ORDER BY rm.principal_id ASC",
    )
    .bind(room_id)
    .fetch_all(&mut *conn)
    .await?;
    let audience: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(principal_id, kind, display_name, handle)| {
            let mut map = serde_json::Map::new();
            map.insert("principal_id".to_owned(), json!(principal_id));
            map.insert("kind".to_owned(), json!(kind));
            map.insert("display_name".to_owned(), json!(display_name));
            if let Some(h) = handle {
                map.insert("handle".to_owned(), json!(h));
            }
            serde_json::Value::Object(map)
        })
        .collect();
    serde_json::to_string(&audience)
        .map_err(|_| ApprovalStoreError::CorruptData("failed to serialize follow-up audience"))
}
