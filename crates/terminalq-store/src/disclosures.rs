//! Durable read-versus-disclosure authorization store, room privacy policies,
//! and temporary-room promotion confirmations (`terminalq-04-memory-services:T405`).
//!
//! Enforces R006, R007, R016 and D005/D007/D009:
//! - Reading private service data and disclosing derived findings are strictly
//!   separate: private analysis remains owner-visible only until the human owner
//!   explicitly approves a [`DisclosureProposal`] bound to exact `content_sha256`,
//!   `destination_room_id`, `audience_scope`, `policy_version`, `revision` and
//!   `expires_at`.
//! - Bots attempting to self-approve or read foreign proposals fail closed with
//!   [`DisclosureStoreError::Unauthorized`] (HTTP `403`).
//! - Changed content, destination, audience, expiry, revoked source binding, or
//!   concurrent policy/revision races invalidate approval and return
//!   [`DisclosureStoreError::Conflict`] (HTTP `409 PrivacyConflictProblem`).
//! - Temporary rooms (`24h` renewable) default durable memory capture to
//!   `disabled`, support disabling recall, refuse expired access, and retain
//!   only explicitly confirmed content, audience and retention policy on
//!   pre-expiry promotion.

#![forbid(unsafe_code)]

use crate::service_bindings::{
    PrivacyConflictCode, ProcessingDestinationWire, ServiceConnectionStatus, ServiceProviderKind,
    VaultStatus,
};
use crate::tx::NewEvent;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::collections::BTreeSet;
use std::fmt;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::policy::{
    OperationKind, PolicyAuditRecord, PolicyDenial, PolicyDenialReason, PolicyMode, PolicyOutcome,
    PolicyService, PrincipalRole, ProtectedObject, ProtectedSurface, ResolvedCaller,
    redact_diagnostic_text,
};
use terminalq_domain::room::{ResourceId, RoomId};

/// Additive durable privacy SSE event types registered for `terminalq-sse-v1`.
pub const PRIVACY_DURABLE_EVENT_TYPES: &[&str] = &[
    "service.revoked",
    "disclosure.requested",
    "disclosure.resolved",
    "memory.updated",
    "deletion.progressed",
];

/// Default TTL in hours for temporary rooms (D005, R016).
pub const DEFAULT_TEMPORARY_TTL_HOURS: u32 = 24;
/// Default purge target in minutes after temporary-room expiry (D005, D008).
pub const DEFAULT_TEMPORARY_PURGE_TARGET_MINUTES: u32 = 60;
/// Default survival notice surfaced before creating or contributing to a temporary room.
pub const DEFAULT_TEMPORARY_SURVIVAL_NOTICE: &str = "Temporary room expires after 24h (renewable), disables durable memory capture by default, is excluded from backups, purges within 1h of expiry, and retains only a minimal non-content tombstone unless promoted before expiry.";
/// Default non-recallable notice attached to disclosure proposals.
pub const DEFAULT_NON_RECALLABLE_NOTICE: &str = "Approving this disclosure publishes the exact summary above to the destination room and cannot be recalled once delivered.";

const MAX_IDENTIFIER_LEN: usize = 128;
const MAX_DISPLAY_NAME_LEN: usize = 120;
const MAX_SUMMARY_LEN: usize = 4000;
const MAX_NOTICE_LEN: usize = 300;
const MAX_NOTE_LEN: usize = 240;
const MAX_INVALIDATION_REASON_LEN: usize = 200;
const DEFAULT_LIST_LIMIT: usize = 50;
const MAX_LIST_LIMIT: usize = 100;

const OP_DISCLOSURE_DECIDE: &str = "disclosure_decide";
const OP_ROOM_PRIVACY_POLICY_UPDATE: &str = "room_privacy_policy_update";
const OP_ROOM_PROMOTE: &str = "roomPromote";

const VALID_MEMORY_SCOPES: [&str; 4] = ["user_private", "user_bot", "room_shared", "room_bot"];

fn initial_revision() -> Revision {
    Revision::new(1).expect("revision 1 is valid")
}

fn checked_i64(value: u64, context: &'static str) -> Result<i64, DisclosureStoreError> {
    i64::try_from(value).map_err(|_| DisclosureStoreError::CorruptData(context))
}

/// Computes the canonical lowercase 64-char SHA-256 hex digest of a proposed
/// disclosure summary.
pub fn compute_content_sha256(proposed_summary: &str) -> String {
    let digest = Sha256::digest(proposed_summary.as_bytes());
    encode_hex(&digest)
}

/// Builds the server-authored temporary-room expiry and survival rules surfaced
/// before creating or contributing to a temporary room (R016, D005).
pub fn default_temporary_room_privacy_rules(
    ttl_hours: Option<u32>,
) -> Result<TemporaryRoomPrivacyRules, DisclosureStoreError> {
    let hours = ttl_hours.unwrap_or(DEFAULT_TEMPORARY_TTL_HOURS);
    if !(1..=DEFAULT_TEMPORARY_TTL_HOURS).contains(&hours) {
        return Err(DisclosureStoreError::Validation(
            DisclosureValidationError {
                field: "default_ttl_hours",
                code: "out_of_range",
                detail: "temporary room default_ttl_hours must be between 1 and 24",
            },
        ));
    }
    Ok(TemporaryRoomPrivacyRules {
        default_ttl_hours: hours,
        renewable: true,
        excluded_from_backups: true,
        purge_target_minutes: DEFAULT_TEMPORARY_PURGE_TARGET_MINUTES,
        tombstone_retained: true,
        survival_notice: DEFAULT_TEMPORARY_SURVIVAL_NOTICE.to_owned(),
    })
}

/// Lifecycle state of an explicit private-to-room disclosure proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisclosureStatus {
    Pending,
    Approved,
    Denied,
    Expired,
    Invalidated,
}

impl DisclosureStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Expired => "expired",
            Self::Invalidated => "invalidated",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DisclosureStoreError> {
        match raw {
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "denied" => Ok(Self::Denied),
            "expired" => Ok(Self::Expired),
            "invalidated" => Ok(Self::Invalidated),
            _ => Err(DisclosureStoreError::Validation(
                DisclosureValidationError {
                    field: "status",
                    code: "invalid_enum",
                    detail: "status must be one of pending, approved, denied, expired or invalidated",
                },
            )),
        }
    }
}

/// Confirmed audience scope for a disclosure proposal or temporary-room promotion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisclosureAudienceScope {
    OwnerOnly,
    RoomMembers,
    RoomAllParticipants,
}

impl DisclosureAudienceScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OwnerOnly => "owner_only",
            Self::RoomMembers => "room_members",
            Self::RoomAllParticipants => "room_all_participants",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DisclosureStoreError> {
        match raw {
            "owner_only" => Ok(Self::OwnerOnly),
            "room_members" => Ok(Self::RoomMembers),
            "room_all_participants" => Ok(Self::RoomAllParticipants),
            _ => Err(DisclosureStoreError::Validation(
                DisclosureValidationError {
                    field: "audience_scope",
                    code: "invalid_enum",
                    detail: "audience_scope must be owner_only, room_members or room_all_participants",
                },
            )),
        }
    }
}

/// Explicit owner decision on a pending disclosure proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisclosureDecisionKind {
    ApproveOnce,
    Deny,
}

impl DisclosureDecisionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ApproveOnce => "approve_once",
            Self::Deny => "deny",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DisclosureStoreError> {
        match raw {
            "approve_once" => Ok(Self::ApproveOnce),
            "deny" => Ok(Self::Deny),
            _ => Err(DisclosureStoreError::Validation(
                DisclosureValidationError {
                    field: "decision",
                    code: "invalid_enum",
                    detail: "decision must be approve_once or deny",
                },
            )),
        }
    }
}

/// Active room policy governing durable memory capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryCaptureMode {
    Disabled,
    ExplicitOnly,
    SuggestOnly,
}

impl MemoryCaptureMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::ExplicitOnly => "explicit_only",
            Self::SuggestOnly => "suggest_only",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DisclosureStoreError> {
        match raw {
            "disabled" => Ok(Self::Disabled),
            "explicit_only" => Ok(Self::ExplicitOnly),
            "suggest_only" => Ok(Self::SuggestOnly),
            _ => Err(DisclosureStoreError::Validation(
                DisclosureValidationError {
                    field: "memory_capture_mode",
                    code: "invalid_enum",
                    detail: "memory_capture_mode must be disabled, explicit_only or suggest_only",
                },
            )),
        }
    }
}

/// Retention policy explicitly confirmed during temporary-room promotion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromotionRetentionPolicy {
    RoomLifetime,
    MemoryUntilForgotten,
    Days90,
    CustomExpiry,
}

impl PromotionRetentionPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RoomLifetime => "room_lifetime",
            Self::MemoryUntilForgotten => "memory_until_forgotten",
            Self::Days90 => "days_90",
            Self::CustomExpiry => "custom_expiry",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DisclosureStoreError> {
        match raw {
            "room_lifetime" => Ok(Self::RoomLifetime),
            "memory_until_forgotten" => Ok(Self::MemoryUntilForgotten),
            "days_90" => Ok(Self::Days90),
            "custom_expiry" => Ok(Self::CustomExpiry),
            _ => Err(DisclosureStoreError::Validation(
                DisclosureValidationError {
                    field: "retention_policy",
                    code: "invalid_enum",
                    detail: "retention_policy must be room_lifetime, memory_until_forgotten, days_90 or custom_expiry",
                },
            )),
        }
    }
}

/// Recorded human owner decision matching `components.schemas.DisclosureDecisionRecord`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisclosureDecisionRecord {
    pub decider_principal_id: String,
    pub decision: DisclosureDecisionKind,
    pub policy_version: u64,
    pub non_recallable_acknowledged: bool,
    pub note: Option<String>,
    pub decided_at: String,
}

/// Content- and audience-bound disclosure proposal matching `components.schemas.DisclosureProposal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisclosureProposal {
    pub disclosure_id: String,
    pub owner_principal_id: String,
    pub requester_bot_id: String,
    pub requester_display_name: String,
    pub initiating_principal_id: String,
    pub source_binding_id: Option<String>,
    pub source_run_id: String,
    pub destination_room_id: String,
    pub audience_scope: DisclosureAudienceScope,
    pub proposed_summary: String,
    pub content_sha256: String,
    pub non_recallable_notice: String,
    pub processing_destination: ProcessingDestinationWire,
    pub policy_version: u64,
    pub status: DisclosureStatus,
    pub revision: u64,
    pub expires_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<DisclosureDecisionRecord>,
    pub published_contribution_id: Option<String>,
    pub invalidation_reason: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Paginated owner-scoped list matching `components.schemas.DisclosureList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisclosureList {
    pub principal_id: String,
    pub items: Vec<DisclosureProposal>,
    pub pending_count: u64,
    pub next_cursor: Option<String>,
    pub total: u64,
}

/// Outcome of deciding a disclosure proposal matching `components.schemas.DisclosureDecisionResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisclosureDecisionResult {
    pub disclosure: DisclosureProposal,
    pub published_contribution_id: Option<String>,
    pub decided_at: String,
}

/// Expiry, backup-exclusion and purge rules matching `components.schemas.TemporaryRoomPrivacyRules`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemporaryRoomPrivacyRules {
    pub default_ttl_hours: u32,
    pub renewable: bool,
    pub excluded_from_backups: bool,
    pub purge_target_minutes: u32,
    pub tombstone_retained: bool,
    pub survival_notice: String,
}

/// Active room privacy policy matching `components.schemas.RoomPrivacyPolicy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomPrivacyPolicy {
    pub room_id: String,
    pub room_kind: String,
    pub policy_version: u64,
    pub memory_capture_mode: MemoryCaptureMode,
    pub memory_recall_enabled: bool,
    pub allow_service_invocations: bool,
    pub allowed_service_providers: Vec<ServiceProviderKind>,
    pub default_disclosure_requires_approval: bool,
    pub local_only_processing: bool,
    pub paid_ai_disabled_in_v1: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temporary_room_rules: Option<TemporaryRoomPrivacyRules>,
    pub updated_by_principal_id: String,
    pub updated_at: String,
}

/// Persisted confirmation recorded during temporary-room promotion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomPromotionConfirmation {
    pub promotion_id: String,
    pub room_id: String,
    pub confirmed_by_principal_id: String,
    pub retained_content_ids: Vec<String>,
    pub retained_memory_scope: Option<String>,
    pub audience_scope: DisclosureAudienceScope,
    pub retention_policy: PromotionRetentionPolicy,
    pub policy_version: u64,
    pub confirmed_at: String,
}

/// Non-echoing field-level validation error (HTTP 400 `ValidationProblem`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisclosureValidationError {
    pub field: &'static str,
    pub code: &'static str,
    pub detail: &'static str,
}

impl fmt::Display for DisclosureValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} ({})", self.field, self.detail, self.code)
    }
}

impl std::error::Error for DisclosureValidationError {}

/// Controlled errors returned by [`DisclosureStore`].
#[derive(Debug)]
pub enum DisclosureStoreError {
    Validation(DisclosureValidationError),
    Unauthorized(Box<PolicyDenial>),
    Conflict {
        code: PrivacyConflictCode,
        detail: &'static str,
        committed_event: Option<Box<PrivacyDurableEvent>>,
    },
    NotFound,
    RoomExpired,
    CorruptData(&'static str),
    Storage(sqlx::Error),
}

impl DisclosureStoreError {
    fn conflict(code: PrivacyConflictCode, detail: &'static str) -> Self {
        Self::Conflict {
            code,
            detail,
            committed_event: None,
        }
    }

    fn conflict_with_event(
        code: PrivacyConflictCode,
        detail: &'static str,
        event: PrivacyDurableEvent,
    ) -> Self {
        Self::Conflict {
            code,
            detail,
            committed_event: Some(Box::new(event)),
        }
    }
}

impl fmt::Display for DisclosureStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(err) => write!(f, "disclosure validation failed: {err}"),
            Self::Unauthorized(denial) => write!(f, "{denial}"),
            Self::Conflict { code, detail, .. } => {
                write!(
                    f,
                    "disclosure privacy conflict ({}): {detail}",
                    code.as_str()
                )
            }
            Self::NotFound => f.write_str("requested privacy resource was not found"),
            Self::RoomExpired => f.write_str("temporary room has expired"),
            Self::CorruptData(detail) => write!(f, "corrupt disclosure store state: {detail}"),
            Self::Storage(_) => f.write_str("disclosure storage operation failed"),
        }
    }
}

impl std::error::Error for DisclosureStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Validation(err) => Some(err),
            Self::Unauthorized(denial) => Some(denial),
            Self::Storage(err) => Some(err),
            Self::Conflict { .. } | Self::NotFound | Self::RoomExpired | Self::CorruptData(_) => {
                None
            }
        }
    }
}

impl From<sqlx::Error> for DisclosureStoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

/// Request to create a pending owner-visible [`DisclosureProposal`].
#[derive(Debug, Clone)]
pub struct CreateDisclosureProposalRequest {
    pub disclosure_id: String,
    pub requester_bot_id: String,
    pub requester_display_name: String,
    pub source_binding_id: Option<String>,
    pub source_run_id: String,
    pub destination_room_id: RoomId,
    pub audience_scope: DisclosureAudienceScope,
    pub proposed_summary: String,
    pub non_recallable_notice: Option<String>,
    pub processing_destination: Option<ProcessingDestinationWire>,
    pub expires_at: String,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// A committed durable event reconstructed from `durable_events` matching the
/// canonical `contracts/events.yaml` envelope (supporting all declared v1,
/// rooms, runtime and privacy event types).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivacyDurableEvent {
    event_id: String,
    room_id: RoomId,
    room_sequence: i64,
    event_type: String,
    entity_id: ResourceId,
    entity_revision: Revision,
    cause_kind: String,
    actor_principal_id: Option<PrincipalId>,
    occurred_at: String,
    payload_json: String,
}

impl PrivacyDurableEvent {
    pub fn event_id(&self) -> &str {
        &self.event_id
    }

    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub const fn room_sequence(&self) -> i64 {
        self.room_sequence
    }

    pub fn event_type(&self) -> &str {
        &self.event_type
    }

    pub fn entity_id(&self) -> &ResourceId {
        &self.entity_id
    }

    pub const fn entity_revision(&self) -> Revision {
        self.entity_revision
    }

    pub fn cause_kind(&self) -> &str {
        &self.cause_kind
    }

    pub fn actor_principal_id(&self) -> Option<&PrincipalId> {
        self.actor_principal_id.as_ref()
    }

    pub fn occurred_at(&self) -> &str {
        &self.occurred_at
    }

    pub fn payload_json(&self) -> &str {
        &self.payload_json
    }

    /// Builds the exact single-object data envelope declared by `contracts/events.yaml`.
    pub fn envelope(&self) -> Result<serde_json::Value, DisclosureStoreError> {
        let payload: serde_json::Value = serde_json::from_str(&self.payload_json)
            .map_err(|_| DisclosureStoreError::CorruptData("invalid durable event payload"))?;
        if !payload.is_object() {
            return Err(DisclosureStoreError::CorruptData(
                "durable event payload is not an object",
            ));
        }
        Ok(serde_json::json!({
            "event_id": self.event_id,
            "room_id": self.room_id.as_str(),
            "room_seq": self.room_sequence,
            "event_type": self.event_type,
            "entity_id": self.entity_id.as_str(),
            "entity_revision": self.entity_revision.get(),
            "cause": {
                "kind": self.cause_kind,
                "actor_principal_id": self.actor_principal_id.as_ref().map(PrincipalId::as_str),
                "request_id": serde_json::Value::Null,
            },
            "occurred_at": self.occurred_at,
            "payload": payload,
        }))
    }
}

/// Created proposal plus its committed metadata-only `disclosure.requested` event.
#[derive(Debug, Clone)]
pub struct CreateDisclosureProposalOutcome {
    pub proposal: DisclosureProposal,
    pub event: PrivacyDurableEvent,
}

/// Request to supersede a pending disclosure proposal when its summary,
/// destination room or audience scope changes. Because proposal bindings are
/// immutable in SQLite, this invalidates the prior proposal and creates a new
/// pending proposal with the updated digest/binding.
#[derive(Debug, Clone)]
pub struct ReviseDisclosureProposalRequest {
    pub replacement_disclosure_id: String,
    pub proposed_summary: Option<String>,
    pub destination_room_id: Option<RoomId>,
    pub audience_scope: Option<DisclosureAudienceScope>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Query filter for listing owner-scoped disclosure proposals.
#[derive(Debug, Clone)]
pub struct ListDisclosuresFilter {
    pub status: Option<DisclosureStatus>,
    pub room_id: Option<RoomId>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Owner decision request bound to exact digest, destination, audience, policy
/// version and revision.
#[derive(Debug, Clone)]
pub struct DecideDisclosureRequest {
    pub decision: DisclosureDecisionKind,
    pub expected_revision: Revision,
    pub expected_content_sha256: String,
    pub expected_destination_room_id: RoomId,
    pub expected_audience_scope: DisclosureAudienceScope,
    pub expected_policy_version: u64,
    pub acknowledge_non_recallable: Option<bool>,
    pub note: Option<String>,
    pub idempotency_key: Option<IdempotencyKey>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Result of deciding a disclosure proposal plus its committed `disclosure.resolved`
/// event and (on `ApproveOnce`) its distinct room-visible `contribution.created` event.
#[derive(Debug, Clone)]
pub struct DecideDisclosureOutcome {
    pub result: DisclosureDecisionResult,
    pub published_message_event: Option<PrivacyDurableEvent>,
    pub event: PrivacyDurableEvent,
    pub replayed: bool,
    pub blocked_run_present: bool,
}

/// Owner-only optimistic-concurrency update to a room's privacy policy.
#[derive(Debug, Clone)]
pub struct UpdateRoomPrivacyPolicyRequest {
    pub expected_policy_version: u64,
    pub memory_capture_mode: MemoryCaptureMode,
    pub memory_recall_enabled: bool,
    pub allow_service_invocations: bool,
    pub allowed_service_providers: Vec<ServiceProviderKind>,
    pub local_only_processing: Option<bool>,
    pub idempotency_key: Option<IdempotencyKey>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Updated room privacy policy, advanced global owner policy version, and any
/// `disclosure.resolved` invalidation events.
#[derive(Debug, Clone)]
pub struct UpdateRoomPrivacyPolicyOutcome {
    pub policy: RoomPrivacyPolicy,
    pub owner_policy_version: u64,
    pub invalidated_disclosure_events: Vec<PrivacyDurableEvent>,
}

/// Explicit privacy confirmation recorded during temporary-room promotion.
#[derive(Debug, Clone)]
pub struct RecordPromotionConfirmationRequest {
    pub retained_content_ids: Vec<String>,
    pub retained_memory_scope: Option<String>,
    pub audience_scope: DisclosureAudienceScope,
    pub retention_policy: PromotionRetentionPolicy,
    pub enable_durable_memory: bool,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Recorded promotion confirmation, updated room privacy policy, global owner
/// policy version, pruned message count and invalidated pending-disclosure events.
#[derive(Debug, Clone)]
pub struct RecordPromotionConfirmationOutcome {
    pub confirmation: RoomPromotionConfirmation,
    pub policy: RoomPrivacyPolicy,
    pub owner_policy_version: u64,
    pub pruned_message_count: u64,
    pub invalidated_disclosure_events: Vec<PrivacyDurableEvent>,
}

/// Single-transaction atomic temporary-room promotion + privacy confirmation request.
#[derive(Debug, Clone)]
pub struct AtomicPromotionRequest {
    pub confirm_promotion: bool,
    pub enable_durable_memory: bool,
    pub expected_revision: u64,
    pub retained_content_ids: Vec<String>,
    pub retained_memory_scope: Option<String>,
    pub audience_scope: DisclosureAudienceScope,
    pub retention_policy: PromotionRetentionPolicy,
    pub idempotency_key: Option<IdempotencyKey>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Result of atomically promoting a temporary room and recording privacy confirmation
/// in one SQLite `BEGIN IMMEDIATE` transaction.
#[derive(Debug, Clone)]
pub struct AtomicPromotionOutcome {
    pub confirmation: RoomPromotionConfirmation,
    pub policy: RoomPrivacyPolicy,
    pub owner_policy_version: u64,
    pub pruned_message_count: u64,
    pub room_updated_event: Option<PrivacyDurableEvent>,
    pub invalidated_disclosure_events: Vec<PrivacyDurableEvent>,
    pub replayed: bool,
}

/// Durable SQLite store for read-versus-disclosure proposals, room privacy
/// policies and temporary-room promotion confirmations.
#[derive(Debug, Clone)]
pub struct DisclosureStore {
    pool: SqlitePool,
    policy: PolicyService,
}

impl DisclosureStore {
    pub fn new(pool: SqlitePool, mode: PolicyMode) -> Self {
        Self {
            pool,
            policy: PolicyService::new(mode),
        }
    }

    pub const fn policy(&self) -> PolicyService {
        self.policy
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Creates a pending, owner-visible [`DisclosureProposal`] bound to exact
    /// `content_sha256`, `destination_room_id`, `audience_scope`,
    /// `policy_version` and `expires_at`, and commits a metadata-only
    /// `disclosure.requested` durable event.
    pub async fn create_proposal(
        &self,
        caller: &ResolvedCaller,
        req: CreateDisclosureProposalRequest,
    ) -> Result<CreateDisclosureProposalOutcome, DisclosureStoreError> {
        validate_prefixed_identifier(&req.disclosure_id, "disclosure_id")?;
        validate_prefixed_identifier(&req.requester_bot_id, "requester_bot_id")?;
        validate_display_name(&req.requester_display_name)?;
        validate_prefixed_identifier(&req.source_run_id, "source_run_id")?;
        if let Some(binding_id) = req.source_binding_id.as_deref() {
            validate_prefixed_identifier(binding_id, "source_binding_id")?;
        }
        validate_summary(&req.proposed_summary)?;
        let notice = req
            .non_recallable_notice
            .unwrap_or_else(|| DEFAULT_NON_RECALLABLE_NOTICE.to_owned());
        validate_notice(&notice, "non_recallable_notice")?;

        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        let expires_dt = validate_utc_timestamp(&req.expires_at, "expires_at")?;
        if expires_dt <= now_dt {
            return Err(DisclosureStoreError::Validation(
                DisclosureValidationError {
                    field: "expires_at",
                    code: "expiry_in_past",
                    detail: "expires_at must be strictly after the current UTC timestamp",
                },
            ));
        }

        let processing_dest = req
            .processing_destination
            .unwrap_or_else(default_local_dest);
        validate_local_processing_destination(&processing_dest)?;

        // Bots may create a proposal ONLY on behalf of their attributed owner
        // and matching their own acting_bot_id. Human callers must be owners.
        if let Some(bot_attr) = caller.bot_attribution() {
            if bot_attr.acting_bot_id().as_str() != req.requester_bot_id {
                return Err(deny_direct(
                    self.policy.mode(),
                    PolicyDenialReason::BotMutationDenied,
                    ProtectedSurface::Rest,
                    OperationKind::Write,
                    Some(caller.initiating_user_id().clone()),
                    Some(bot_attr.acting_bot_id().clone()),
                    Some(req.destination_room_id.clone()),
                    Some(bot_attr.originating_execution().clone()),
                    None,
                    initial_revision(),
                    req.timestamp_epoch_ms,
                ));
            }
        } else if !caller.role().satisfies(PrincipalRole::Owner) {
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::InsufficientRole,
                ProtectedSurface::Rest,
                OperationKind::Write,
                Some(caller.initiating_user_id().clone()),
                None,
                Some(req.destination_room_id.clone()),
                None,
                None,
                initial_revision(),
                req.timestamp_epoch_ms,
            ));
        }

        let owner_id = caller.initiating_user_id().clone();
        let content_sha256 = compute_content_sha256(&req.proposed_summary);
        let processing_dest_json = serde_json::to_string(&processing_dest).map_err(|_| {
            DisclosureStoreError::CorruptData("failed to serialize processing_destination")
        })?;

        let mut connection = self.pool.acquire().await?;
        let mut tx = sqlx::Transaction::<sqlx::Sqlite>::begin(
            &mut *connection,
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await?;

        let room = load_room_meta(&mut tx, &req.destination_room_id)
            .await?
            .ok_or(DisclosureStoreError::NotFound)?;
        ensure_principal_room_member(
            &mut tx,
            &req.destination_room_id,
            &owner_id,
            self.policy.mode(),
            req.timestamp_epoch_ms,
        )
        .await?;
        if is_room_meta_expired(&room, now_dt)? {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::RoomExpired);
        }
        if room.room_status == "archived" {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::PolicyChanged,
                "archived rooms cannot receive new disclosure proposals",
            ));
        }

        if let Some(binding_id) = req.source_binding_id.as_deref() {
            let row: Option<(String, String, Option<String>)> = sqlx::query_as(
                "SELECT owner_principal_id, status, expires_at
                 FROM service_bindings
                 WHERE binding_id = ?",
            )
            .bind(binding_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((binding_owner, binding_status, binding_expires)) = row else {
                let _ = tx.rollback().await;
                return Err(DisclosureStoreError::NotFound);
            };
            if binding_owner != owner_id.as_str() {
                let _ = tx.rollback().await;
                return Err(deny_direct(
                    self.policy.mode(),
                    PolicyDenialReason::CrossPrincipalAccessDenied,
                    ProtectedSurface::Rest,
                    OperationKind::Write,
                    Some(owner_id.clone()),
                    caller.bot_attribution().map(|b| b.acting_bot_id().clone()),
                    Some(req.destination_room_id.clone()),
                    None,
                    None,
                    initial_revision(),
                    req.timestamp_epoch_ms,
                ));
            }
            let binding_expired = match binding_expires.as_deref() {
                Some(ts) => validate_utc_timestamp(ts, "expires_at")? <= now_dt,
                None => false,
            };
            if binding_status != "connected" || binding_expired {
                let _ = tx.rollback().await;
                return Err(DisclosureStoreError::conflict(
                    PrivacyConflictCode::ApprovalInvalidated,
                    "source service binding is not actively connected",
                ));
            }
        }

        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM disclosure_proposals WHERE disclosure_id = ?)",
        )
        .bind(&req.disclosure_id)
        .fetch_one(&mut *tx)
        .await?;
        if exists {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::ConflictingIdempotencyKey,
                "a disclosure proposal with this disclosure_id already exists",
            ));
        }

        let owner_policy_version =
            current_owner_policy_version(&mut tx, &owner_id, &req.now).await?;
        let room_policy_version =
            current_room_policy_version(&mut tx, &req.destination_room_id).await?;
        let bound_policy_version = owner_policy_version.max(room_policy_version);

        sqlx::query(
            "INSERT INTO disclosure_proposals (
                 disclosure_id, owner_principal_id, requester_bot_id, requester_display_name,
                 initiating_principal_id, source_binding_id, source_run_id, destination_room_id,
                 audience_scope, proposed_summary, content_sha256, non_recallable_notice,
                 processing_destination_json, policy_version, status, revision, expires_at,
                 created_at, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', 1, ?, ?, ?)",
        )
        .bind(&req.disclosure_id)
        .bind(owner_id.as_str())
        .bind(&req.requester_bot_id)
        .bind(&req.requester_display_name)
        .bind(owner_id.as_str())
        .bind(req.source_binding_id.as_deref())
        .bind(&req.source_run_id)
        .bind(req.destination_room_id.as_str())
        .bind(req.audience_scope.as_str())
        .bind(&req.proposed_summary)
        .bind(&content_sha256)
        .bind(&notice)
        .bind(&processing_dest_json)
        .bind(checked_i64(
            bound_policy_version,
            "policy_version overflow",
        )?)
        .bind(&req.expires_at)
        .bind(&req.now)
        .bind(&req.now)
        .execute(&mut *tx)
        .await?;

        let event_payload = serde_json::json!({
            "disclosure_id": req.disclosure_id,
            "owner_principal_id": owner_id.as_str(),
            "requester_bot_id": req.requester_bot_id,
            "source_run_id": req.source_run_id,
            "destination_room_id": req.destination_room_id.as_str(),
            "audience_scope": req.audience_scope.as_str(),
            "content_sha256": content_sha256,
            "policy_version": bound_policy_version,
            "status": "pending",
            "revision": 1_u64,
            "expires_at": req.expires_at,
        });
        let seq = append_privacy_durable_event(
            &mut tx,
            &req.destination_room_id,
            &req.disclosure_id,
            1,
            "disclosure.requested",
            "mutation",
            Some(&owner_id),
            &req.now,
            &event_payload,
        )
        .await?;

        let proposal = load_proposal_by_id(&mut tx, &req.disclosure_id, Some(now_dt))
            .await?
            .ok_or(DisclosureStoreError::CorruptData(
                "created disclosure proposal missing",
            ))?;
        tx.commit().await?;

        let event = load_committed_event(&self.pool, &req.destination_room_id, seq).await?;
        Ok(CreateDisclosureProposalOutcome { proposal, event })
    }

    /// Reads one owner-scoped disclosure proposal. Bots and foreign principals
    /// fail closed without leaking any preview text or digest.
    pub async fn get_proposal(
        &self,
        caller: &ResolvedCaller,
        disclosure_id: &str,
        now: &str,
        timestamp_epoch_ms: u64,
    ) -> Result<DisclosureProposal, DisclosureStoreError> {
        validate_prefixed_identifier(disclosure_id, "disclosure_id")?;
        let now_dt = validate_utc_timestamp(now, "now")?;
        if let Some(bot_attr) = caller.bot_attribution() {
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::BotMutationDenied,
                ProtectedSurface::Rest,
                OperationKind::Read,
                Some(caller.initiating_user_id().clone()),
                Some(bot_attr.acting_bot_id().clone()),
                Some(bot_attr.room_id().clone()),
                Some(bot_attr.originating_execution().clone()),
                None,
                initial_revision(),
                timestamp_epoch_ms,
            ));
        }

        let mut connection = self.pool.acquire().await?;
        let Some(proposal) =
            load_proposal_by_id(&mut connection, disclosure_id, Some(now_dt)).await?
        else {
            return Err(DisclosureStoreError::NotFound);
        };
        authorize_owner_proposal_access(
            self.policy,
            caller,
            &proposal,
            OperationKind::Read,
            timestamp_epoch_ms,
        )?;
        Ok(proposal)
    }

    /// Lists disclosure proposals owned by the authenticated human caller.
    pub async fn list_proposals(
        &self,
        caller: &ResolvedCaller,
        filter: ListDisclosuresFilter,
    ) -> Result<DisclosureList, DisclosureStoreError> {
        let now_dt = validate_utc_timestamp(&filter.now, "now")?;
        if let Some(bot_attr) = caller.bot_attribution() {
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::BotMutationDenied,
                ProtectedSurface::Rest,
                OperationKind::Read,
                Some(caller.initiating_user_id().clone()),
                Some(bot_attr.acting_bot_id().clone()),
                Some(bot_attr.room_id().clone()),
                Some(bot_attr.originating_execution().clone()),
                None,
                initial_revision(),
                filter.timestamp_epoch_ms,
            ));
        }

        let limit = match filter.limit {
            Some(0) => {
                return Err(DisclosureStoreError::Validation(
                    DisclosureValidationError {
                        field: "limit",
                        code: "out_of_range",
                        detail: "limit must be between 1 and 100",
                    },
                ));
            }
            Some(n) if n > MAX_LIST_LIMIT => {
                return Err(DisclosureStoreError::Validation(
                    DisclosureValidationError {
                        field: "limit",
                        code: "out_of_range",
                        detail: "limit must be between 1 and 100",
                    },
                ));
            }
            Some(n) => n,
            None => DEFAULT_LIST_LIMIT,
        };
        let offset = match filter.cursor.as_deref() {
            Some(raw) => parse_offset_cursor(raw)?,
            None => 0,
        };

        let owner_id = caller.initiating_user_id().as_str();
        let mut connection = self.pool.acquire().await?;
        let rows = sqlx::query(
            "SELECT disclosure_id, owner_principal_id, requester_bot_id, requester_display_name,
                    initiating_principal_id, source_binding_id, source_run_id, destination_room_id,
                    audience_scope, proposed_summary, content_sha256, non_recallable_notice,
                    processing_destination_json, policy_version, status, revision, expires_at,
                    decider_principal_id, decision, decision_policy_version,
                    non_recallable_acknowledged, decision_note, decided_at,
                    published_contribution_id, invalidation_reason, created_at, updated_at
             FROM disclosure_proposals
             WHERE owner_principal_id = ?
             ORDER BY created_at DESC, disclosure_id DESC",
        )
        .bind(owner_id)
        .fetch_all(&mut *connection)
        .await?;

        let mut all_owned = Vec::with_capacity(rows.len());
        for row in rows {
            all_owned.push(proposal_from_row(&row, Some(now_dt))?);
        }

        // Count pending proposals for owner (respecting room filter if provided).
        let pending_count = all_owned
            .iter()
            .filter(|p| {
                p.status == DisclosureStatus::Pending
                    && filter
                        .room_id
                        .as_ref()
                        .is_none_or(|rid| p.destination_room_id == rid.as_str())
            })
            .count() as u64;

        let filtered: Vec<DisclosureProposal> = all_owned
            .into_iter()
            .filter(|p| {
                filter.status.is_none_or(|st| p.status == st)
                    && filter
                        .room_id
                        .as_ref()
                        .is_none_or(|rid| p.destination_room_id == rid.as_str())
            })
            .collect();

        let total = filtered.len() as u64;
        let end = offset.saturating_add(limit).min(filtered.len());
        let page = if offset < filtered.len() {
            filtered[offset..end].to_vec()
        } else {
            Vec::new()
        };
        let next_cursor = if end < filtered.len() {
            Some(format!("off_{end}"))
        } else {
            None
        };

        Ok(DisclosureList {
            principal_id: owner_id.to_owned(),
            items: page,
            pending_count,
            next_cursor,
            total,
        })
    }

    /// Supersedes a pending proposal when its summary, destination room or
    /// audience scope changes: atomically marks the original proposal
    /// `invalidated` (respecting SQLite's immutable content/audience binding
    /// trigger) and creates a replacement pending proposal with the new digest
    /// and binding.
    pub async fn revise_pending_proposal(
        &self,
        caller: &ResolvedCaller,
        disclosure_id: &str,
        req: ReviseDisclosureProposalRequest,
    ) -> Result<DisclosureProposal, DisclosureStoreError> {
        validate_prefixed_identifier(disclosure_id, "disclosure_id")?;
        validate_prefixed_identifier(&req.replacement_disclosure_id, "replacement_disclosure_id")?;
        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        if req.proposed_summary.is_none()
            && req.destination_room_id.is_none()
            && req.audience_scope.is_none()
        {
            return Err(DisclosureStoreError::Validation(
                DisclosureValidationError {
                    field: "revision",
                    code: "empty_update",
                    detail: "at least one of proposed_summary, destination_room_id or audience_scope must be provided",
                },
            ));
        }
        if let Some(summary) = req.proposed_summary.as_deref() {
            validate_summary(summary)?;
        }

        let mut connection = self.pool.acquire().await?;
        let mut tx = sqlx::Transaction::<sqlx::Sqlite>::begin(
            &mut *connection,
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await?;

        let Some(existing) = load_proposal_by_id(&mut tx, disclosure_id, None).await? else {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::NotFound);
        };
        if existing.owner_principal_id != caller.initiating_user_id().as_str() {
            let _ = tx.rollback().await;
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::CrossPrincipalAccessDenied,
                ProtectedSurface::Rest,
                OperationKind::Write,
                Some(caller.initiating_user_id().clone()),
                caller.bot_attribution().map(|b| b.acting_bot_id().clone()),
                None,
                None,
                None,
                initial_revision(),
                req.timestamp_epoch_ms,
            ));
        }
        // Enforce bot/owner-role authorization consistent with create_proposal:
        // bots may only revise proposals they themselves requested for their owner;
        // human callers must hold Owner role.
        if let Some(bot_attr) = caller.bot_attribution() {
            if bot_attr.acting_bot_id().as_str() != existing.requester_bot_id {
                let _ = tx.rollback().await;
                return Err(deny_direct(
                    self.policy.mode(),
                    PolicyDenialReason::BotMutationDenied,
                    ProtectedSurface::Rest,
                    OperationKind::Write,
                    Some(caller.initiating_user_id().clone()),
                    Some(bot_attr.acting_bot_id().clone()),
                    Some(bot_attr.room_id().clone()),
                    Some(bot_attr.originating_execution().clone()),
                    None,
                    initial_revision(),
                    req.timestamp_epoch_ms,
                ));
            }
        } else if !caller.role().satisfies(PrincipalRole::Owner) {
            let _ = tx.rollback().await;
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::InsufficientRole,
                ProtectedSurface::Rest,
                OperationKind::Write,
                Some(caller.initiating_user_id().clone()),
                None,
                None,
                None,
                None,
                initial_revision(),
                req.timestamp_epoch_ms,
            ));
        }
        if existing.status != DisclosureStatus::Pending {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::ApprovalInvalidated,
                "only pending disclosure proposals can be revised",
            ));
        }
        if validate_utc_timestamp(&existing.expires_at, "expires_at")? <= now_dt {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::ApprovalInvalidated,
                "expired disclosure proposals cannot be revised",
            ));
        }

        let replacement_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM disclosure_proposals WHERE disclosure_id = ?)",
        )
        .bind(&req.replacement_disclosure_id)
        .fetch_one(&mut *tx)
        .await?;
        if replacement_exists {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::ConflictingIdempotencyKey,
                "a disclosure proposal with this replacement_disclosure_id already exists",
            ));
        }

        let owner_id = caller.initiating_user_id();
        let next_summary = req
            .proposed_summary
            .unwrap_or_else(|| existing.proposed_summary.clone());
        let next_sha = compute_content_sha256(&next_summary);
        let next_dest_room_id = match req.destination_room_id {
            Some(rid) => rid,
            None => RoomId::parse(existing.destination_room_id.clone()).map_err(|_| {
                DisclosureStoreError::CorruptData("stored destination_room_id invalid")
            })?,
        };
        let room = load_room_meta(&mut tx, &next_dest_room_id)
            .await?
            .ok_or(DisclosureStoreError::NotFound)?;
        ensure_principal_room_member(
            &mut tx,
            &next_dest_room_id,
            owner_id,
            self.policy.mode(),
            req.timestamp_epoch_ms,
        )
        .await?;
        if is_room_meta_expired(&room, now_dt)? {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::RoomExpired);
        }
        if room.room_status == "archived" {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::PolicyChanged,
                "archived rooms cannot receive revised disclosure proposals",
            ));
        }
        let next_audience = req.audience_scope.unwrap_or(existing.audience_scope);
        let invalidated_rev = existing
            .revision
            .checked_add(1)
            .ok_or(DisclosureStoreError::CorruptData("revision overflow"))?;
        let old_room_id = RoomId::parse(existing.destination_room_id.clone())
            .map_err(|_| DisclosureStoreError::CorruptData("stored destination_room_id invalid"))?;

        // Invalidate the immutable prior proposal.
        sqlx::query(
            "UPDATE disclosure_proposals
             SET status = 'invalidated',
                 invalidation_reason = 'content_or_audience_changed',
                 revision = ?,
                 updated_at = ?
             WHERE disclosure_id = ?",
        )
        .bind(checked_i64(invalidated_rev, "revision overflow")?)
        .bind(&req.now)
        .bind(disclosure_id)
        .execute(&mut *tx)
        .await?;

        let inv_payload = build_disclosure_resolved_payload(
            disclosure_id,
            &existing.owner_principal_id,
            &existing.destination_room_id,
            DisclosureStatus::Invalidated,
            None,
            None,
            None,
            Some("content_or_audience_changed"),
            existing.policy_version,
            invalidated_rev,
            &req.now,
        );
        let _ = append_privacy_durable_event(
            &mut tx,
            &old_room_id,
            disclosure_id,
            invalidated_rev,
            "disclosure.resolved",
            "system",
            None,
            &req.now,
            &inv_payload,
        )
        .await?;

        let processing_dest_json = serde_json::to_string(&existing.processing_destination)
            .map_err(|_| {
                DisclosureStoreError::CorruptData("failed to serialize processing_destination")
            })?;
        let owner_pv = current_owner_policy_version(&mut tx, owner_id, &req.now).await?;
        let room_pv = current_room_policy_version(&mut tx, &next_dest_room_id).await?;
        let bound_pv = owner_pv.max(room_pv);

        sqlx::query(
            "INSERT INTO disclosure_proposals (
                 disclosure_id, owner_principal_id, requester_bot_id, requester_display_name,
                 initiating_principal_id, source_binding_id, source_run_id, destination_room_id,
                 audience_scope, proposed_summary, content_sha256, non_recallable_notice,
                 processing_destination_json, policy_version, status, revision, expires_at,
                 created_at, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', 1, ?, ?, ?)",
        )
        .bind(&req.replacement_disclosure_id)
        .bind(&existing.owner_principal_id)
        .bind(&existing.requester_bot_id)
        .bind(&existing.requester_display_name)
        .bind(&existing.initiating_principal_id)
        .bind(existing.source_binding_id.as_deref())
        .bind(&existing.source_run_id)
        .bind(next_dest_room_id.as_str())
        .bind(next_audience.as_str())
        .bind(&next_summary)
        .bind(&next_sha)
        .bind(&existing.non_recallable_notice)
        .bind(&processing_dest_json)
        .bind(checked_i64(bound_pv, "policy_version overflow")?)
        .bind(&existing.expires_at)
        .bind(&req.now)
        .bind(&req.now)
        .execute(&mut *tx)
        .await?;

        let req_payload = serde_json::json!({
            "disclosure_id": req.replacement_disclosure_id,
            "owner_principal_id": existing.owner_principal_id,
            "requester_bot_id": existing.requester_bot_id,
            "source_run_id": existing.source_run_id,
            "destination_room_id": next_dest_room_id.as_str(),
            "audience_scope": next_audience.as_str(),
            "content_sha256": next_sha,
            "policy_version": bound_pv,
            "status": "pending",
            "revision": 1_u64,
            "expires_at": existing.expires_at,
        });
        let _ = append_privacy_durable_event(
            &mut tx,
            &next_dest_room_id,
            &req.replacement_disclosure_id,
            1,
            "disclosure.requested",
            "mutation",
            Some(owner_id),
            &req.now,
            &req_payload,
        )
        .await?;

        let replacement =
            load_proposal_by_id(&mut tx, &req.replacement_disclosure_id, Some(now_dt))
                .await?
                .ok_or(DisclosureStoreError::CorruptData(
                    "replacement disclosure proposal missing",
                ))?;
        tx.commit().await?;
        Ok(replacement)
    }

    /// Explicitly approves once or denies a pending [`DisclosureProposal`].
    ///
    /// - Bots attempting self-approval fail closed with `Unauthorized` (`403`).
    /// - Non-owner human callers fail closed with `Unauthorized` (`403`).
    /// - Missing `acknowledge_non_recallable: true` on `approve_once` fails
    ///   closed with `Validation` (`400`).
    /// - Changed content digest, destination room, audience scope, expiry,
    ///   revoked source binding, or concurrent policy/revision race fails closed
    ///   with `Conflict` (`409 PrivacyConflictProblem`).
    pub async fn decide_proposal(
        &self,
        caller: &ResolvedCaller,
        disclosure_id: &str,
        req: DecideDisclosureRequest,
    ) -> Result<DecideDisclosureOutcome, DisclosureStoreError> {
        validate_prefixed_identifier(disclosure_id, "disclosure_id")?;
        validate_sha256_hex(&req.expected_content_sha256, "expected_content_sha256")?;
        if req.expected_policy_version == 0 {
            return Err(DisclosureStoreError::Validation(
                DisclosureValidationError {
                    field: "expected_policy_version",
                    code: "out_of_range",
                    detail: "expected_policy_version must be at least 1",
                },
            ));
        }
        if req.expected_revision.get() == 0 {
            return Err(DisclosureStoreError::Validation(
                DisclosureValidationError {
                    field: "expected_revision",
                    code: "out_of_range",
                    detail: "expected_revision must be at least 1",
                },
            ));
        }
        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        if let Some(note) = req.note.as_deref() {
            if note.chars().count() > MAX_NOTE_LEN || note.contains('\0') {
                return Err(DisclosureStoreError::Validation(
                    DisclosureValidationError {
                        field: "note",
                        code: "invalid_length",
                        detail: "decision note must be at most 240 characters without NUL bytes",
                    },
                ));
            }
        }

        // Strict anti-self-approval: bots can NEVER decide a disclosure proposal.
        if let Some(bot_attr) = caller.bot_attribution() {
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::BotMutationDenied,
                ProtectedSurface::Rest,
                OperationKind::Write,
                Some(caller.initiating_user_id().clone()),
                Some(bot_attr.acting_bot_id().clone()),
                Some(bot_attr.room_id().clone()),
                Some(bot_attr.originating_execution().clone()),
                None,
                initial_revision(),
                req.timestamp_epoch_ms,
            ));
        }
        if !caller.role().satisfies(PrincipalRole::Owner) {
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::InsufficientRole,
                ProtectedSurface::Rest,
                OperationKind::Write,
                Some(caller.initiating_user_id().clone()),
                None,
                None,
                None,
                None,
                initial_revision(),
                req.timestamp_epoch_ms,
            ));
        }

        if req.decision == DisclosureDecisionKind::ApproveOnce
            && req.acknowledge_non_recallable != Some(true)
        {
            return Err(DisclosureStoreError::Validation(
                DisclosureValidationError {
                    field: "acknowledge_non_recallable",
                    code: "confirmation_required",
                    detail: "acknowledge_non_recallable must be true when approving a disclosure",
                },
            ));
        }

        let owner_id = caller.initiating_user_id().clone();
        let fingerprint = fingerprint_decide_disclosure(disclosure_id, &req);

        let mut connection = self.pool.acquire().await?;
        let mut tx = sqlx::Transaction::<sqlx::Sqlite>::begin(
            &mut *connection,
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await?;

        let Some(proposal) = load_proposal_by_id(&mut tx, disclosure_id, None).await? else {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::NotFound);
        };

        // Authorize ownership BEFORE probing revision/conflict/idempotency state.
        authorize_owner_proposal_access(
            self.policy,
            caller,
            &proposal,
            OperationKind::Write,
            req.timestamp_epoch_ms,
        )?;

        if let Some(key) = req.idempotency_key.as_ref() {
            if let Some((stored_fp, stored_room, stored_seq)) =
                load_idempotency_record(&mut tx, &owner_id, OP_DISCLOSURE_DECIDE, key).await?
            {
                if stored_fp.as_slice() != fingerprint.as_slice() {
                    let _ = tx.rollback().await;
                    return Err(DisclosureStoreError::conflict(
                        PrivacyConflictCode::ConflictingIdempotencyKey,
                        "idempotency_key was already used for a different disclosure decision",
                    ));
                }
                let decided_at = proposal
                    .decision
                    .as_ref()
                    .map(|d| d.decided_at.clone())
                    .unwrap_or_else(|| proposal.updated_at.clone());
                let published_contribution_id = proposal.published_contribution_id.clone();
                tx.commit().await?;
                let room_id = RoomId::parse(stored_room)
                    .map_err(|_| DisclosureStoreError::CorruptData("invalid stored room_id"))?;
                let event = load_committed_event(&self.pool, &room_id, stored_seq).await?;
                return Ok(DecideDisclosureOutcome {
                    result: DisclosureDecisionResult {
                        disclosure: proposal,
                        published_contribution_id,
                        decided_at,
                    },
                    published_message_event: None,
                    event,
                    replayed: true,
                    blocked_run_present: false,
                });
            }
        }

        let dest_room_id = RoomId::parse(proposal.destination_room_id.clone()).map_err(|_| {
            DisclosureStoreError::CorruptData("stored destination_room_id is invalid")
        })?;

        // Check expiry first and durably mark expired if elapsed.
        let expires_dt = validate_utc_timestamp(&proposal.expires_at, "expires_at")?;
        if proposal.status == DisclosureStatus::Pending && expires_dt <= now_dt {
            let next_rev = proposal
                .revision
                .checked_add(1)
                .ok_or(DisclosureStoreError::CorruptData("revision overflow"))?;
            sqlx::query(
                "UPDATE disclosure_proposals
                 SET status = 'expired',
                     invalidation_reason = 'proposal_expired',
                     revision = ?,
                     updated_at = ?
                 WHERE disclosure_id = ?",
            )
            .bind(checked_i64(next_rev, "revision overflow")?)
            .bind(&req.now)
            .bind(disclosure_id)
            .execute(&mut *tx)
            .await?;
            let payload = build_disclosure_resolved_payload(
                disclosure_id,
                &proposal.owner_principal_id,
                &proposal.destination_room_id,
                DisclosureStatus::Expired,
                None,
                None,
                None,
                Some("proposal_expired"),
                proposal.policy_version,
                next_rev,
                &req.now,
            );
            let exp_seq = append_privacy_durable_event(
                &mut tx,
                &dest_room_id,
                disclosure_id,
                next_rev,
                "disclosure.resolved",
                "system",
                None,
                &req.now,
                &payload,
            )
            .await?;
            tx.commit().await?;
            let exp_event = load_committed_event(&self.pool, &dest_room_id, exp_seq).await?;
            return Err(DisclosureStoreError::conflict_with_event(
                PrivacyConflictCode::ApprovalInvalidated,
                "disclosure proposal has expired",
                exp_event,
            ));
        }

        if proposal.status != DisclosureStatus::Pending {
            let _ = tx.rollback().await;
            let code = match proposal.status {
                DisclosureStatus::Expired | DisclosureStatus::Invalidated => {
                    PrivacyConflictCode::ApprovalInvalidated
                }
                DisclosureStatus::Approved | DisclosureStatus::Denied => {
                    PrivacyConflictCode::StaleRevision
                }
                DisclosureStatus::Pending => unreachable!(),
            };
            return Err(DisclosureStoreError::conflict(
                code,
                "disclosure proposal is no longer pending",
            ));
        }

        // Verify bound content digest, destination room, and audience scope.
        let computed_sha = compute_content_sha256(&proposal.proposed_summary);
        if computed_sha != proposal.content_sha256
            || req.expected_content_sha256 != proposal.content_sha256
            || req.expected_destination_room_id.as_str() != proposal.destination_room_id
            || req.expected_audience_scope != proposal.audience_scope
        {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::ApprovalInvalidated,
                "disclosure content, destination or audience no longer matches the approved binding",
            ));
        }

        // Verify source service binding is still actively connected if present.
        if let Some(binding_id) = proposal.source_binding_id.as_deref() {
            let binding_state: Option<(String, Option<String>)> = sqlx::query_as(
                "SELECT status, expires_at FROM service_bindings WHERE binding_id = ?",
            )
            .bind(binding_id)
            .fetch_optional(&mut *tx)
            .await?;
            let invalid_binding = match binding_state {
                None => true,
                Some((st, exp)) => {
                    st != "connected"
                        || match exp.as_deref() {
                            Some(ts) => validate_utc_timestamp(ts, "expires_at")? <= now_dt,
                            None => false,
                        }
                }
            };
            if invalid_binding {
                let next_rev = proposal
                    .revision
                    .checked_add(1)
                    .ok_or(DisclosureStoreError::CorruptData("revision overflow"))?;
                sqlx::query(
                    "UPDATE disclosure_proposals
                     SET status = 'invalidated',
                         invalidation_reason = 'source_binding_unavailable',
                         revision = ?,
                         updated_at = ?
                     WHERE disclosure_id = ?",
                )
                .bind(checked_i64(next_rev, "revision overflow")?)
                .bind(&req.now)
                .bind(disclosure_id)
                .execute(&mut *tx)
                .await?;
                let payload = build_disclosure_resolved_payload(
                    disclosure_id,
                    &proposal.owner_principal_id,
                    &proposal.destination_room_id,
                    DisclosureStatus::Invalidated,
                    None,
                    None,
                    None,
                    Some("source_binding_unavailable"),
                    proposal.policy_version,
                    next_rev,
                    &req.now,
                );
                let inv_seq = append_privacy_durable_event(
                    &mut tx,
                    &dest_room_id,
                    disclosure_id,
                    next_rev,
                    "disclosure.resolved",
                    "system",
                    None,
                    &req.now,
                    &payload,
                )
                .await?;
                tx.commit().await?;
                let inv_event = load_committed_event(&self.pool, &dest_room_id, inv_seq).await?;
                return Err(DisclosureStoreError::conflict_with_event(
                    PrivacyConflictCode::ApprovalInvalidated,
                    "source service binding was revoked or expired",
                    inv_event,
                ));
            }
        }

        // Verify destination room is still active and not expired.
        let room_meta = load_room_meta(&mut tx, &dest_room_id)
            .await?
            .ok_or(DisclosureStoreError::NotFound)?;
        if is_room_meta_expired(&room_meta, now_dt)? || room_meta.room_status == "archived" {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::ApprovalInvalidated,
                "destination room is expired or read-only",
            ));
        }

        // Verify monotonic policy version hasn't drifted since the proposal was created.
        let owner_pv = current_owner_policy_version(&mut tx, &owner_id, &req.now).await?;
        let room_pv = current_room_policy_version(&mut tx, &dest_room_id).await?;
        let active_policy_version = owner_pv.max(room_pv);
        if active_policy_version > proposal.policy_version {
            let next_rev = proposal
                .revision
                .checked_add(1)
                .ok_or(DisclosureStoreError::CorruptData("revision overflow"))?;
            sqlx::query(
                "UPDATE disclosure_proposals
                 SET status = 'invalidated',
                     invalidation_reason = 'policy_version_changed',
                     revision = ?,
                     updated_at = ?
                 WHERE disclosure_id = ?",
            )
            .bind(checked_i64(next_rev, "revision overflow")?)
            .bind(&req.now)
            .bind(disclosure_id)
            .execute(&mut *tx)
            .await?;
            let payload = build_disclosure_resolved_payload(
                disclosure_id,
                &proposal.owner_principal_id,
                &proposal.destination_room_id,
                DisclosureStatus::Invalidated,
                None,
                None,
                None,
                Some("policy_version_changed"),
                active_policy_version,
                next_rev,
                &req.now,
            );
            let drift_seq = append_privacy_durable_event(
                &mut tx,
                &dest_room_id,
                disclosure_id,
                next_rev,
                "disclosure.resolved",
                "system",
                None,
                &req.now,
                &payload,
            )
            .await?;
            tx.commit().await?;
            let drift_event = load_committed_event(&self.pool, &dest_room_id, drift_seq).await?;
            return Err(DisclosureStoreError::conflict_with_event(
                PrivacyConflictCode::PolicyChanged,
                "privacy policy version changed after the disclosure proposal was created",
                drift_event,
            ));
        }
        if req.expected_policy_version != proposal.policy_version {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::PolicyChanged,
                "expected_policy_version does not match the disclosure proposal policy_version",
            ));
        }

        // Optimistic concurrency revision check.
        if req.expected_revision.get() != proposal.revision {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::StaleRevision,
                "expected_revision does not match the current disclosure proposal revision",
            ));
        }

        let next_rev = proposal
            .revision
            .checked_add(1)
            .ok_or(DisclosureStoreError::CorruptData("revision overflow"))?;
        let sanitized_note = req.note.as_deref().map(redact_diagnostic_text);

        let (next_status, published_ctb_id, published_msg_seq, ack_int) = match req.decision {
            DisclosureDecisionKind::ApproveOnce => {
                let (ctb_id, msg_seq_opt) = publish_approved_disclosure_message(
                    &mut tx,
                    &dest_room_id,
                    &owner_id,
                    &proposal,
                    &req.now,
                )
                .await?;
                (DisclosureStatus::Approved, Some(ctb_id), msg_seq_opt, 1_i64)
            }
            DisclosureDecisionKind::Deny => (
                DisclosureStatus::Denied,
                None,
                None,
                if req.acknowledge_non_recallable == Some(true) {
                    1_i64
                } else {
                    0_i64
                },
            ),
        };

        sqlx::query(
            "UPDATE disclosure_proposals
             SET status = ?,
                 decider_principal_id = ?,
                 decision = ?,
                 decision_policy_version = ?,
                 non_recallable_acknowledged = ?,
                 decision_note = ?,
                 decided_at = ?,
                 published_contribution_id = ?,
                 revision = ?,
                 updated_at = ?
             WHERE disclosure_id = ?",
        )
        .bind(next_status.as_str())
        .bind(owner_id.as_str())
        .bind(req.decision.as_str())
        .bind(checked_i64(
            active_policy_version,
            "policy_version overflow",
        )?)
        .bind(ack_int)
        .bind(sanitized_note.as_deref())
        .bind(&req.now)
        .bind(published_ctb_id.as_deref())
        .bind(checked_i64(next_rev, "revision overflow")?)
        .bind(&req.now)
        .bind(disclosure_id)
        .execute(&mut *tx)
        .await?;

        // Only report `resumed_run_id` when an actual blocked `awaiting_approval`
        // run exists for `proposal.source_run_id` in `dest_room_id` (`F-004`).
        let blocked_run_present = if req.decision == DisclosureDecisionKind::ApproveOnce {
            let runtime_awaiting: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                     SELECT 1 FROM bot_runs
                     WHERE run_id = ? AND room_id = ? AND status = 'awaiting_approval'
                 )",
            )
            .bind(&proposal.source_run_id)
            .bind(dest_room_id.as_str())
            .fetch_one(&mut *tx)
            .await?;
            let room_awaiting: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                     SELECT 1 FROM room_bot_runs
                     WHERE run_id = ? AND room_id = ? AND status = 'awaiting_approval'
                 )",
            )
            .bind(&proposal.source_run_id)
            .bind(dest_room_id.as_str())
            .fetch_one(&mut *tx)
            .await?;
            runtime_awaiting || room_awaiting
        } else {
            false
        };
        let resumed_run_id = if blocked_run_present {
            Some(proposal.source_run_id.as_str())
        } else {
            None
        };
        let event_payload = build_disclosure_resolved_payload(
            disclosure_id,
            &proposal.owner_principal_id,
            &proposal.destination_room_id,
            next_status,
            Some(req.decision),
            published_ctb_id.as_deref(),
            resumed_run_id,
            None,
            active_policy_version,
            next_rev,
            &req.now,
        );
        let event_seq = append_privacy_durable_event(
            &mut tx,
            &dest_room_id,
            disclosure_id,
            next_rev,
            "disclosure.resolved",
            "mutation",
            Some(&owner_id),
            &req.now,
            &event_payload,
        )
        .await?;

        if let Some(key) = req.idempotency_key.as_ref() {
            let room_rev = current_room_head_revision(&mut tx, &dest_room_id).await?;
            record_idempotency(
                &mut tx,
                &owner_id,
                &dest_room_id,
                OP_DISCLOSURE_DECIDE,
                key,
                &fingerprint,
                disclosure_id,
                room_rev,
                next_rev,
                event_seq,
                &req.now,
            )
            .await?;
        }

        let updated = load_proposal_by_id(&mut tx, disclosure_id, Some(now_dt))
            .await?
            .ok_or(DisclosureStoreError::CorruptData(
                "decided disclosure proposal missing",
            ))?;
        tx.commit().await?;

        let published_message_event = match published_msg_seq {
            Some(seq) => Some(load_committed_event(&self.pool, &dest_room_id, seq).await?),
            None => None,
        };
        let event = load_committed_event(&self.pool, &dest_room_id, event_seq).await?;
        Ok(DecideDisclosureOutcome {
            result: DisclosureDecisionResult {
                disclosure: updated,
                published_contribution_id: published_ctb_id,
                decided_at: req.now,
            },
            published_message_event,
            event,
            replayed: false,
            blocked_run_present,
        })
    }

    /// Atomically resumes and completes any `awaiting_approval` runtime or room
    /// `BotRun` matching `source_run_id` after an owner `approve_once` disclosure
    /// decision (`T907`, `D-C3`, `F-007`), verifying `rows_affected() == 1` and
    /// emitting a contract-validated `botrun.status` durable event.
    pub async fn complete_blocked_run_after_disclosure(
        &self,
        room_id: &RoomId,
        source_run_id: &str,
        published_contribution_id: Option<&str>,
        occurred_at: &str,
    ) -> Result<(bool, Option<PrivacyDurableEvent>), DisclosureStoreError> {
        let _ = validate_utc_timestamp(occurred_at, "occurred_at")?;
        let mut connection = self.pool.acquire().await?;
        let mut tx = sqlx::Transaction::<sqlx::Sqlite>::begin(
            &mut *connection,
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await?;

        let mut resumed = false;
        let mut botrun_event_seq: Option<i64> = None;

        type DisclosureBotRunRow = (
            String,
            i64,
            String,
            String,
            i64,
            i64,
            String,
            String,
            i64,
            Option<String>,
        );
        let runtime_run: Option<DisclosureBotRunRow> = sqlx::query_as(
            "SELECT status, revision, turn_id, bot_id, bot_version, execution_generation,
                    bot_principal_id, execution_mode, has_uncertain_external_effect, started_at
             FROM bot_runs
             WHERE run_id = ? AND room_id = ?",
        )
        .bind(source_run_id)
        .bind(room_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((
            status,
            rev,
            turn_id,
            bot_id,
            bot_version,
            execution_generation,
            bot_principal_id,
            execution_mode,
            has_uncertain,
            started_at,
        )) = runtime_run
        {
            if matches!(status.as_str(), "queued" | "running" | "awaiting_approval") {
                let mut current_rev = rev;
                if status != "running" {
                    let running_rev = current_rev
                        .checked_add(1)
                        .ok_or(DisclosureStoreError::CorruptData("run revision overflow"))?;
                    let started_val = started_at.as_deref().unwrap_or(occurred_at);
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
                    .bind(source_run_id)
                    .bind(current_rev)
                    .execute(&mut *tx)
                    .await?;
                    if step.rows_affected() != 1 {
                        let _ = tx.rollback().await;
                        return Err(DisclosureStoreError::conflict(
                            PrivacyConflictCode::StaleRevision,
                            "bot run changed concurrently while resuming after disclosure",
                        ));
                    }
                    current_rev = running_rev;
                }
                let completed_rev = current_rev
                    .checked_add(1)
                    .ok_or(DisclosureStoreError::CorruptData("run revision overflow"))?;
                let completed_step = sqlx::query(
                    "UPDATE bot_runs
                     SET status = 'completed',
                         revision = ?,
                         contribution_id = COALESCE(?, contribution_id),
                         completed_at = ?,
                         updated_at = ?
                     WHERE run_id = ? AND revision = ?",
                )
                .bind(completed_rev)
                .bind(published_contribution_id)
                .bind(occurred_at)
                .bind(occurred_at)
                .bind(source_run_id)
                .bind(current_rev)
                .execute(&mut *tx)
                .await?;
                if completed_step.rows_affected() != 1 {
                    let _ = tx.rollback().await;
                    return Err(DisclosureStoreError::conflict(
                        PrivacyConflictCode::StaleRevision,
                        "bot run changed concurrently while completing after disclosure",
                    ));
                }

                let completed_rev_u64 = u64::try_from(completed_rev)
                    .map_err(|_| DisclosureStoreError::CorruptData("invalid bot run revision"))?;
                let bot_version_u64 = u64::try_from(bot_version)
                    .map_err(|_| DisclosureStoreError::CorruptData("invalid bot_version"))?;
                let exec_gen_u64 = u64::try_from(execution_generation).map_err(|_| {
                    DisclosureStoreError::CorruptData("invalid execution_generation")
                })?;
                let bot_pid = PrincipalId::parse(&bot_principal_id)
                    .map_err(|_| DisclosureStoreError::CorruptData("invalid bot_principal_id"))?;
                let botrun_payload = serde_json::json!({
                    "run_id": source_run_id,
                    "turn_id": turn_id,
                    "bot_id": bot_id,
                    "bot_version": bot_version_u64,
                    "status": "completed",
                    "revision": completed_rev_u64,
                    "execution_generation": exec_gen_u64,
                    "execution_mode": execution_mode,
                    "has_uncertain_external_effect": has_uncertain != 0,
                    "contribution_id": published_contribution_id,
                    "failure_code": serde_json::Value::Null,
                });
                let seq = append_privacy_durable_event(
                    &mut tx,
                    room_id,
                    source_run_id,
                    completed_rev_u64,
                    "botrun.status",
                    "system",
                    Some(&bot_pid),
                    occurred_at,
                    &botrun_payload,
                )
                .await?;
                botrun_event_seq = Some(seq);
                resumed = true;
            }
        }

        let room_run_affected = sqlx::query(
            "UPDATE room_bot_runs
             SET status = 'completed',
                 revision = revision + 1,
                 queue_position = NULL,
                 contribution_id = COALESCE(?, contribution_id),
                 started_at = COALESCE(started_at, ?),
                 completed_at = ?
             WHERE run_id = ? AND room_id = ?
               AND status IN ('queued', 'running', 'awaiting_approval')",
        )
        .bind(published_contribution_id)
        .bind(occurred_at)
        .bind(occurred_at)
        .bind(source_run_id)
        .bind(room_id.as_str())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if room_run_affected > 0 {
            resumed = true;
        }

        tx.commit().await?;
        let botrun_event = match botrun_event_seq {
            Some(seq) => Some(load_committed_event(&self.pool, room_id, seq).await?),
            None => None,
        };
        Ok((resumed, botrun_event))
    }

    /// Returns `true` when `source_run_id` in `room_id` is currently blocked in
    /// `awaiting_approval` (either in `bot_runs` or `room_bot_runs`, `F-010`).
    pub async fn is_run_awaiting_approval(
        &self,
        room_id: &RoomId,
        source_run_id: &str,
    ) -> Result<bool, DisclosureStoreError> {
        let runtime_awaiting: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM bot_runs
                 WHERE run_id = ? AND room_id = ? AND status = 'awaiting_approval'
             )",
        )
        .bind(source_run_id)
        .bind(room_id.as_str())
        .fetch_one(&self.pool)
        .await?;
        if runtime_awaiting {
            return Ok(true);
        }
        let room_awaiting: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM room_bot_runs
                 WHERE run_id = ? AND room_id = ? AND status = 'awaiting_approval'
             )",
        )
        .bind(source_run_id)
        .bind(room_id.as_str())
        .fetch_one(&self.pool)
        .await?;
        Ok(room_awaiting)
    }

    /// Atomically transitions a blocked `BotRun` (`bot_runs` and optional
    /// `room_bot_runs`) to `failed` and emits a contract-validated
    /// `botrun.status(failed)` durable event when a background disclosure
    /// continuation fails after the HTTP inline wait elapsed (`F-010`).
    pub async fn fail_blocked_run_after_disclosure(
        &self,
        room_id: &RoomId,
        source_run_id: &str,
        failure_code: &str,
        failure_detail: &str,
        occurred_at: &str,
    ) -> Result<Option<PrivacyDurableEvent>, DisclosureStoreError> {
        let _ = validate_utc_timestamp(occurred_at, "occurred_at")?;
        let mut connection = self.pool.acquire().await?;
        let mut tx = sqlx::Transaction::<sqlx::Sqlite>::begin(
            &mut *connection,
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await?;

        let mut botrun_event_seq: Option<i64> = None;
        let bounded_detail: String = failure_detail.chars().take(240).collect();

        type DisclosureFailRunRow = (
            String,
            i64,
            String,
            String,
            i64,
            i64,
            String,
            String,
            i64,
            Option<String>,
        );
        let runtime_run: Option<DisclosureFailRunRow> = sqlx::query_as(
            "SELECT status, revision, turn_id, bot_id, bot_version, execution_generation,
                    bot_principal_id, execution_mode, has_uncertain_external_effect, started_at
             FROM bot_runs
             WHERE run_id = ? AND room_id = ?",
        )
        .bind(source_run_id)
        .bind(room_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((
            status,
            rev,
            turn_id,
            bot_id,
            bot_version,
            execution_generation,
            bot_principal_id,
            execution_mode,
            has_uncertain,
            started_at,
        )) = runtime_run
        {
            if matches!(status.as_str(), "queued" | "running" | "awaiting_approval") {
                let mut current_rev = rev;
                if status != "running" {
                    let running_rev = current_rev
                        .checked_add(1)
                        .ok_or(DisclosureStoreError::CorruptData("run revision overflow"))?;
                    let started_val = started_at.as_deref().unwrap_or(occurred_at);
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
                    .bind(source_run_id)
                    .bind(current_rev)
                    .execute(&mut *tx)
                    .await?;
                    if step.rows_affected() != 1 {
                        let _ = tx.rollback().await;
                        return Err(DisclosureStoreError::conflict(
                            PrivacyConflictCode::StaleRevision,
                            "bot run changed concurrently during disclosure failure transition",
                        ));
                    }
                    current_rev = running_rev;
                }
                let failed_rev = current_rev
                    .checked_add(1)
                    .ok_or(DisclosureStoreError::CorruptData("run revision overflow"))?;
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
                .bind(failed_rev)
                .bind(failure_code)
                .bind(&bounded_detail)
                .bind(occurred_at)
                .bind(occurred_at)
                .bind(source_run_id)
                .bind(current_rev)
                .execute(&mut *tx)
                .await?;
                if fail_step.rows_affected() != 1 {
                    let _ = tx.rollback().await;
                    return Err(DisclosureStoreError::conflict(
                        PrivacyConflictCode::StaleRevision,
                        "bot run changed concurrently while failing after disclosure",
                    ));
                }

                let failed_rev_u64 = u64::try_from(failed_rev)
                    .map_err(|_| DisclosureStoreError::CorruptData("invalid bot run revision"))?;
                let bot_version_u64 = u64::try_from(bot_version)
                    .map_err(|_| DisclosureStoreError::CorruptData("invalid bot_version"))?;
                let exec_gen_u64 = u64::try_from(execution_generation).map_err(|_| {
                    DisclosureStoreError::CorruptData("invalid execution_generation")
                })?;
                let bot_pid = PrincipalId::parse(&bot_principal_id)
                    .map_err(|_| DisclosureStoreError::CorruptData("invalid bot_principal_id"))?;
                let botrun_payload = serde_json::json!({
                    "run_id": source_run_id,
                    "turn_id": turn_id,
                    "bot_id": bot_id,
                    "bot_version": bot_version_u64,
                    "status": "failed",
                    "revision": failed_rev_u64,
                    "execution_generation": exec_gen_u64,
                    "execution_mode": execution_mode,
                    "has_uncertain_external_effect": has_uncertain != 0,
                    "contribution_id": serde_json::Value::Null,
                    "failure_code": failure_code,
                });
                let seq = append_privacy_durable_event(
                    &mut tx,
                    room_id,
                    source_run_id,
                    failed_rev_u64,
                    "botrun.status",
                    "system",
                    Some(&bot_pid),
                    occurred_at,
                    &botrun_payload,
                )
                .await?;
                botrun_event_seq = Some(seq);
            }
        }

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
        .bind(source_run_id)
        .bind(room_id.as_str())
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        let botrun_event = match botrun_event_seq {
            Some(seq) => Some(load_committed_event(&self.pool, room_id, seq).await?),
            None => None,
        };
        Ok(botrun_event)
    }

    /// Reads the active [`RoomPrivacyPolicy`] for an authorized human room member.
    /// Bots are denied fail-closed; temporary rooms default `memory_capture_mode`
    /// to `disabled` and surface `temporary_room_rules`; expired temporary rooms
    /// refuse access.
    pub async fn get_room_privacy_policy(
        &self,
        caller: &ResolvedCaller,
        room_id: &RoomId,
        now: &str,
        timestamp_epoch_ms: u64,
    ) -> Result<RoomPrivacyPolicy, DisclosureStoreError> {
        let now_dt = validate_utc_timestamp(now, "now")?;
        if let Some(bot_attr) = caller.bot_attribution() {
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::BotGrantRequired,
                ProtectedSurface::Rest,
                OperationKind::Read,
                Some(caller.initiating_user_id().clone()),
                Some(bot_attr.acting_bot_id().clone()),
                Some(room_id.clone()),
                Some(bot_attr.originating_execution().clone()),
                None,
                initial_revision(),
                timestamp_epoch_ms,
            ));
        }
        let mut connection = self.pool.acquire().await?;

        let room = load_room_meta(&mut connection, room_id)
            .await?
            .ok_or(DisclosureStoreError::NotFound)?;
        ensure_principal_room_member(
            &mut connection,
            room_id,
            caller.initiating_user_id(),
            self.policy.mode(),
            timestamp_epoch_ms,
        )
        .await?;

        if is_room_meta_expired(&room, now_dt)? {
            return Err(DisclosureStoreError::RoomExpired);
        }

        load_or_default_room_privacy_policy(&mut connection, &room).await
    }

    /// Replaces the owner-governed [`RoomPrivacyPolicy`] under optimistic
    /// concurrency (`expected_policy_version`), advancing `policy_version` and
    /// invalidating pending disclosures targeting `room_id`.
    pub async fn update_room_privacy_policy(
        &self,
        caller: &ResolvedCaller,
        room_id: &RoomId,
        req: UpdateRoomPrivacyPolicyRequest,
    ) -> Result<UpdateRoomPrivacyPolicyOutcome, DisclosureStoreError> {
        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        if req.expected_policy_version == 0 {
            return Err(DisclosureStoreError::Validation(
                DisclosureValidationError {
                    field: "expected_policy_version",
                    code: "out_of_range",
                    detail: "expected_policy_version must be at least 1",
                },
            ));
        }
        if req.local_only_processing == Some(false) {
            return Err(DisclosureStoreError::Validation(
                DisclosureValidationError {
                    field: "local_only_processing",
                    code: "local_only_required",
                    detail: "external or paid processing destinations are disabled in v1",
                },
            ));
        }
        let mut unique_providers = BTreeSet::new();
        for provider in &req.allowed_service_providers {
            if !unique_providers.insert(*provider) {
                return Err(DisclosureStoreError::Validation(
                    DisclosureValidationError {
                        field: "allowed_service_providers",
                        code: "duplicate_items",
                        detail: "allowed_service_providers must not contain duplicates",
                    },
                ));
            }
        }

        if let Some(bot_attr) = caller.bot_attribution() {
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::BotMutationDenied,
                ProtectedSurface::Rest,
                OperationKind::Write,
                Some(caller.initiating_user_id().clone()),
                Some(bot_attr.acting_bot_id().clone()),
                Some(room_id.clone()),
                Some(bot_attr.originating_execution().clone()),
                None,
                initial_revision(),
                req.timestamp_epoch_ms,
            ));
        }

        let owner_id = caller.initiating_user_id().clone();
        let fingerprint = fingerprint_room_privacy_update(room_id, &req);

        let mut connection = self.pool.acquire().await?;
        let mut tx = sqlx::Transaction::<sqlx::Sqlite>::begin(
            &mut *connection,
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await?;

        let room = load_room_meta(&mut tx, room_id)
            .await?
            .ok_or(DisclosureStoreError::NotFound)?;
        if room.owner_principal_id != owner_id.as_str()
            || !caller.role().satisfies(PrincipalRole::Owner)
        {
            let _ = tx.rollback().await;
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::InsufficientRole,
                ProtectedSurface::Rest,
                OperationKind::Write,
                Some(owner_id),
                None,
                Some(room_id.clone()),
                None,
                None,
                initial_revision(),
                req.timestamp_epoch_ms,
            ));
        }

        // Idempotent replay: if a confirmation for this room was already committed,
        // return the existing confirmation and current policy without mutating again.
        // (Only checked inside record_promotion_confirmation below.)

        if let Some(key) = req.idempotency_key.as_ref() {
            if let Some((stored_fp, _, _)) =
                load_idempotency_record(&mut tx, &owner_id, OP_ROOM_PRIVACY_POLICY_UPDATE, key)
                    .await?
            {
                if stored_fp.as_slice() != fingerprint.as_slice() {
                    let _ = tx.rollback().await;
                    return Err(DisclosureStoreError::conflict(
                        PrivacyConflictCode::ConflictingIdempotencyKey,
                        "idempotency_key was already used for a different privacy policy update",
                    ));
                }
                if is_room_meta_expired(&room, now_dt)? {
                    let _ = tx.rollback().await;
                    return Err(DisclosureStoreError::RoomExpired);
                }
                let policy = load_or_default_room_privacy_policy(&mut tx, &room).await?;
                let owner_pv = current_owner_policy_version(&mut tx, &owner_id, &req.now).await?;
                tx.commit().await?;
                return Ok(UpdateRoomPrivacyPolicyOutcome {
                    policy,
                    owner_policy_version: owner_pv,
                    invalidated_disclosure_events: Vec::new(),
                });
            }
        }

        if is_room_meta_expired(&room, now_dt)? {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::RoomExpired);
        }
        if room.room_status == "archived" {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::PolicyChanged,
                "archived rooms are read-only",
            ));
        }

        let current_policy = load_or_default_room_privacy_policy(&mut tx, &room).await?;
        if req.expected_policy_version != current_policy.policy_version {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::StaleRevision,
                "expected_policy_version does not match the current room privacy policy_version",
            ));
        }

        let next_policy_version = current_policy
            .policy_version
            .checked_add(1)
            .ok_or(DisclosureStoreError::CorruptData("policy_version overflow"))?;
        let providers_json =
            serde_json::to_string(&req.allowed_service_providers).map_err(|_| {
                DisclosureStoreError::CorruptData("failed to serialize allowed_service_providers")
            })?;
        let survival_notice = if room.room_kind == "temporary" {
            Some(
                current_policy
                    .temporary_room_rules
                    .as_ref()
                    .map(|r| r.survival_notice.clone())
                    .unwrap_or_else(|| DEFAULT_TEMPORARY_SURVIVAL_NOTICE.to_owned()),
            )
        } else {
            None
        };

        upsert_room_privacy_policy_row(
            &mut tx,
            room_id,
            next_policy_version,
            req.memory_capture_mode,
            req.memory_recall_enabled,
            req.allow_service_invocations,
            &providers_json,
            survival_notice.as_deref(),
            owner_id.as_str(),
            &req.now,
        )
        .await?;

        // Keep room_settings.durable_memory_enabled coherent with memory_capture_mode.
        let durable_memory_int = if req.memory_capture_mode == MemoryCaptureMode::Disabled {
            0_i64
        } else {
            1_i64
        };
        sqlx::query(
            "UPDATE room_settings SET durable_memory_enabled = ?, updated_at = ? WHERE room_id = ?",
        )
        .bind(durable_memory_int)
        .bind(&req.now)
        .bind(room_id.as_str())
        .execute(&mut *tx)
        .await?;

        let owner_policy_version =
            advance_owner_policy_version(&mut tx, &owner_id, &req.now).await?;

        // Invalidate pending disclosures targeting this room because policy_version changed.
        let invalidated_seqs = invalidate_pending_room_disclosures(
            &mut tx,
            room_id,
            "room_privacy_policy_changed",
            next_policy_version,
            &req.now,
        )
        .await?;

        if let Some(key) = req.idempotency_key.as_ref() {
            ensure_room_resource_row(&mut tx, room_id, room_id.as_str(), &req.now).await?;
            let (room_rev, seq_for_idem) = match invalidated_seqs.last().copied() {
                Some(seq) => (current_room_head_revision(&mut tx, room_id).await?, seq),
                None => {
                    let existing_head: Option<(i64, i64)> = sqlx::query_as(
                        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
                    )
                    .bind(room_id.as_str())
                    .fetch_optional(&mut *tx)
                    .await?;
                    let (r, s) = existing_head.unwrap_or((1, 1));
                    (u64::try_from(r.max(1)).unwrap_or(1), s.max(1))
                }
            };
            record_idempotency(
                &mut tx,
                &owner_id,
                room_id,
                OP_ROOM_PRIVACY_POLICY_UPDATE,
                key,
                &fingerprint,
                room_id.as_str(),
                room_rev,
                next_policy_version,
                seq_for_idem,
                &req.now,
            )
            .await?;
        }

        let updated_policy = load_or_default_room_privacy_policy(&mut tx, &room).await?;
        tx.commit().await?;

        let mut invalidated_disclosure_events = Vec::with_capacity(invalidated_seqs.len());
        for seq in invalidated_seqs {
            invalidated_disclosure_events
                .push(load_committed_event(&self.pool, room_id, seq).await?);
        }

        Ok(UpdateRoomPrivacyPolicyOutcome {
            policy: updated_policy,
            owner_policy_version,
            invalidated_disclosure_events,
        })
    }

    /// Verifies that `room_id` is an active, non-expired temporary room owned by
    /// `actor`. Used by [`RoomPromotionPrivacyHook`] before promoting a room.
    pub async fn verify_active_temporary_room_for_owner(
        &self,
        actor: &PrincipalId,
        room_id: &RoomId,
        now: &str,
        timestamp_epoch_ms: u64,
    ) -> Result<(), DisclosureStoreError> {
        let now_dt = validate_utc_timestamp(now, "now")?;
        let mut connection = self.pool.acquire().await?;
        let room = load_room_meta(&mut connection, room_id)
            .await?
            .ok_or(DisclosureStoreError::NotFound)?;
        if room.owner_principal_id != actor.as_str() {
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::InsufficientRole,
                ProtectedSurface::Rest,
                OperationKind::Write,
                Some(actor.clone()),
                None,
                Some(room_id.clone()),
                None,
                None,
                initial_revision(),
                timestamp_epoch_ms,
            ));
        }
        if is_room_meta_expired(&room, now_dt)? {
            return Err(DisclosureStoreError::RoomExpired);
        }
        if room.room_kind != "temporary" || room.room_status != "active" {
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::PolicyChanged,
                "only active temporary rooms can be promoted with privacy confirmation",
            ));
        }
        Ok(())
    }

    /// Atomically promotes an active temporary room to persistent storage,
    /// records the durable [`RoomPromotionConfirmation`], prunes unconfirmed
    /// temporary messages, updates `room_privacy_policies`, advances the owner's
    /// global policy epoch, invalidates pending room disclosures, emits
    /// `room.updated`, and records idempotency in ONE `BEGIN IMMEDIATE`
    /// SQLite transaction (R016).
    pub async fn promote_temporary_room_atomically(
        &self,
        caller: &ResolvedCaller,
        room_id: &RoomId,
        req: AtomicPromotionRequest,
    ) -> Result<AtomicPromotionOutcome, DisclosureStoreError> {
        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        if !req.confirm_promotion {
            return Err(DisclosureStoreError::Validation(
                DisclosureValidationError {
                    field: "confirm_promotion",
                    code: "confirmation_required",
                    detail: "confirm_promotion must be true to promote a temporary room",
                },
            ));
        }
        if let Some(bot_attr) = caller.bot_attribution() {
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::BotMutationDenied,
                ProtectedSurface::Rest,
                OperationKind::Write,
                Some(caller.initiating_user_id().clone()),
                Some(bot_attr.acting_bot_id().clone()),
                Some(room_id.clone()),
                Some(bot_attr.originating_execution().clone()),
                None,
                initial_revision(),
                req.timestamp_epoch_ms,
            ));
        }
        let mut unique_ids = BTreeSet::new();
        for id in &req.retained_content_ids {
            validate_prefixed_identifier(id, "retained_content_ids")?;
            if !unique_ids.insert(id.as_str()) {
                return Err(DisclosureStoreError::Validation(
                    DisclosureValidationError {
                        field: "retained_content_ids",
                        code: "duplicate_items",
                        detail: "retained_content_ids must not contain duplicates",
                    },
                ));
            }
        }
        if let Some(scope) = req.retained_memory_scope.as_deref() {
            if !VALID_MEMORY_SCOPES.contains(&scope) {
                return Err(DisclosureStoreError::Validation(
                    DisclosureValidationError {
                        field: "retained_memory_scope",
                        code: "invalid_enum",
                        detail: "retained_memory_scope must be user_private, user_bot, room_shared or room_bot",
                    },
                ));
            }
        }

        let owner_id = caller.initiating_user_id().clone();
        let fingerprint = fingerprint_atomic_promotion(room_id, &req);

        let mut connection = self.pool.acquire().await?;
        let mut tx = sqlx::Transaction::<sqlx::Sqlite>::begin(
            &mut *connection,
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await?;

        let room = load_room_meta(&mut tx, room_id)
            .await?
            .ok_or(DisclosureStoreError::NotFound)?;
        if room.owner_principal_id != owner_id.as_str()
            || !caller.role().satisfies(PrincipalRole::Owner)
        {
            let _ = tx.rollback().await;
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::InsufficientRole,
                ProtectedSurface::Rest,
                OperationKind::Write,
                Some(owner_id),
                None,
                Some(room_id.clone()),
                None,
                None,
                initial_revision(),
                req.timestamp_epoch_ms,
            ));
        }

        if let Some(key) = req.idempotency_key.as_ref() {
            if let Some((stored_fp, _, _)) =
                load_idempotency_record(&mut tx, &owner_id, OP_ROOM_PROMOTE, key).await?
            {
                if stored_fp.as_slice() != fingerprint.as_slice() {
                    let _ = tx.rollback().await;
                    return Err(DisclosureStoreError::conflict(
                        PrivacyConflictCode::ConflictingIdempotencyKey,
                        "idempotency_key was already used for a different room promotion",
                    ));
                }
                if is_room_meta_expired(&room, now_dt)? {
                    let _ = tx.rollback().await;
                    return Err(DisclosureStoreError::RoomExpired);
                }
                let confirmation = load_latest_promotion_confirmation(&mut tx, room_id)
                    .await?
                    .ok_or(DisclosureStoreError::CorruptData(
                        "promotion confirmation missing on idempotent replay",
                    ))?;
                let policy = load_or_default_room_privacy_policy(&mut tx, &room).await?;
                let owner_pv = current_owner_policy_version(&mut tx, &owner_id, &req.now).await?;
                tx.commit().await?;
                return Ok(AtomicPromotionOutcome {
                    confirmation,
                    policy,
                    owner_policy_version: owner_pv,
                    pruned_message_count: 0,
                    room_updated_event: None,
                    invalidated_disclosure_events: Vec::new(),
                    replayed: true,
                });
            }
        }

        if is_room_meta_expired(&room, now_dt)? {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::RoomExpired);
        }
        if room.room_kind != "temporary" || room.room_status != "active" {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::PolicyChanged,
                "only active temporary rooms can be promoted",
            ));
        }

        let current_room_rev = current_room_head_revision_raw(&mut tx, room_id).await?;
        if req.expected_revision != current_room_rev {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::StaleRevision,
                "expected_revision does not match the current room revision",
            ));
        }

        for content_id in &req.retained_content_ids {
            let exists_in_room: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                     SELECT 1 FROM room_messages WHERE room_id = ? AND contribution_id = ?
                 ) OR EXISTS(
                     SELECT 1 FROM room_mandate_versions WHERE room_id = ? AND artifact_id = ?
                 ) OR EXISTS(
                     SELECT 1 FROM resources WHERE room_id = ? AND id = ?
                 )",
            )
            .bind(room_id.as_str())
            .bind(content_id)
            .bind(room_id.as_str())
            .bind(content_id)
            .bind(room_id.as_str())
            .bind(content_id)
            .fetch_one(&mut *tx)
            .await?;
            if !exists_in_room {
                let _ = tx.rollback().await;
                return Err(DisclosureStoreError::Validation(
                    DisclosureValidationError {
                        field: "retained_content_ids",
                        code: "unknown_retained_content_id",
                        detail: "retained_content_ids must reference existing items in this room",
                    },
                ));
            }
        }

        let next_settings_policy_rev =
            room.policy_revision
                .checked_add(1)
                .ok_or(DisclosureStoreError::CorruptData(
                    "policy_revision overflow",
                ))?;
        sqlx::query(
            "UPDATE room_settings
             SET room_kind = 'persistent',
                 expires_at = NULL,
                 temporary_ttl_hours = NULL,
                 purge_within_minutes = NULL,
                 backup_excluded = 0,
                 durable_memory_enabled = ?,
                 policy_revision = ?,
                 updated_at = ?
             WHERE room_id = ?",
        )
        .bind(if req.enable_durable_memory {
            1_i64
        } else {
            0_i64
        })
        .bind(checked_i64(
            next_settings_policy_rev,
            "policy_revision overflow",
        )?)
        .bind(&req.now)
        .bind(room_id.as_str())
        .execute(&mut *tx)
        .await?;

        ensure_room_resource_row(&mut tx, room_id, room_id.as_str(), &req.now).await?;
        let (room_revision, room_updated_seq) = advance_room_head_tx(&mut tx, room_id).await?;
        let room_updated_payload = serde_json::json!({
            "room_id": room_id.as_str(),
            "revision": room_revision,
            "room_kind": "persistent",
            "room_status": "active",
            "policy_revision": next_settings_policy_rev,
            "roster_revision": room.roster_revision,
            "title": room.title,
            "purpose": room.purpose,
            "expires_at": serde_json::Value::Null,
        });
        insert_raw_durable_event(
            &mut tx,
            room_id,
            room_updated_seq,
            room_id.as_str(),
            u64::try_from(room_revision)
                .map_err(|_| DisclosureStoreError::CorruptData("invalid room_revision"))?,
            "room.updated",
            "mutation",
            Some(&owner_id),
            &req.now,
            &room_updated_payload,
        )
        .await?;

        let current_policy = load_or_default_room_privacy_policy(&mut tx, &room).await?;
        let next_policy_version = current_policy
            .policy_version
            .checked_add(1)
            .ok_or(DisclosureStoreError::CorruptData("policy_version overflow"))?;
        let promotion_id =
            derive_promotion_confirmation_id(room_id, &owner_id, next_policy_version, &req.now);
        let retained_json = serde_json::to_string(&req.retained_content_ids).map_err(|_| {
            DisclosureStoreError::CorruptData("failed to serialize retained_content_ids")
        })?;

        sqlx::query(
            "INSERT INTO room_promotion_confirmations (
                 promotion_id, room_id, confirmed_by_principal_id, retained_content_ids_json,
                 retained_memory_scope, audience_scope, retention_policy,
                 policy_version, confirmed_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&promotion_id)
        .bind(room_id.as_str())
        .bind(owner_id.as_str())
        .bind(&retained_json)
        .bind(req.retained_memory_scope.as_deref())
        .bind(req.audience_scope.as_str())
        .bind(req.retention_policy.as_str())
        .bind(checked_i64(next_policy_version, "policy_version overflow")?)
        .bind(&req.now)
        .execute(&mut *tx)
        .await?;

        let pruned_message_count =
            prune_unconfirmed_room_messages(&mut tx, room_id, &req.retained_content_ids).await?;

        let next_capture_mode = if req.enable_durable_memory {
            MemoryCaptureMode::ExplicitOnly
        } else {
            MemoryCaptureMode::Disabled
        };
        let providers_json = serde_json::to_string(&current_policy.allowed_service_providers)
            .map_err(|_| {
                DisclosureStoreError::CorruptData("failed to serialize allowed_service_providers")
            })?;
        upsert_room_privacy_policy_row(
            &mut tx,
            room_id,
            next_policy_version,
            next_capture_mode,
            current_policy.memory_recall_enabled,
            current_policy.allow_service_invocations,
            &providers_json,
            None,
            owner_id.as_str(),
            &req.now,
        )
        .await?;

        let owner_policy_version =
            advance_owner_policy_version(&mut tx, &owner_id, &req.now).await?;
        let invalidated_seqs = invalidate_pending_room_disclosures(
            &mut tx,
            room_id,
            "temporary_room_promoted",
            next_policy_version,
            &req.now,
        )
        .await?;

        if let Some(key) = req.idempotency_key.as_ref() {
            let room_rev_u64 = u64::try_from(room_revision)
                .map_err(|_| DisclosureStoreError::CorruptData("invalid room_revision"))?;
            let last_seq = invalidated_seqs.last().copied().unwrap_or(room_updated_seq);
            sqlx::query(
                "INSERT INTO idempotency_records (
                     principal_id, room_id, operation, idempotency_key, request_fingerprint,
                     resource_id, room_revision, entity_revision,
                     first_event_sequence, last_event_sequence, created_at
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(owner_id.as_str())
            .bind(room_id.as_str())
            .bind(OP_ROOM_PROMOTE)
            .bind(key.as_str())
            .bind(fingerprint.as_slice())
            .bind(room_id.as_str())
            .bind(checked_i64(room_rev_u64, "room_revision overflow")?)
            .bind(checked_i64(room_rev_u64, "entity_revision overflow")?)
            .bind(room_updated_seq)
            .bind(last_seq)
            .bind(&req.now)
            .execute(&mut *tx)
            .await?;
        }

        let refreshed_room = load_room_meta(&mut tx, room_id)
            .await?
            .ok_or(DisclosureStoreError::NotFound)?;
        let updated_policy = load_or_default_room_privacy_policy(&mut tx, &refreshed_room).await?;
        tx.commit().await?;

        let room_updated_event =
            Some(load_committed_event(&self.pool, room_id, room_updated_seq).await?);
        let mut invalidated_disclosure_events = Vec::with_capacity(invalidated_seqs.len());
        for seq in invalidated_seqs {
            invalidated_disclosure_events
                .push(load_committed_event(&self.pool, room_id, seq).await?);
        }

        Ok(AtomicPromotionOutcome {
            confirmation: RoomPromotionConfirmation {
                promotion_id,
                room_id: room_id.as_str().to_owned(),
                confirmed_by_principal_id: owner_id.as_str().to_owned(),
                retained_content_ids: req.retained_content_ids,
                retained_memory_scope: req.retained_memory_scope,
                audience_scope: req.audience_scope,
                retention_policy: req.retention_policy,
                policy_version: next_policy_version,
                confirmed_at: req.now,
            },
            policy: updated_policy,
            owner_policy_version,
            pruned_message_count,
            room_updated_event,
            invalidated_disclosure_events,
            replayed: false,
        })
    }

    /// Returns `true` when `room_id` is an expired temporary room at `now`.
    pub async fn is_room_expired(
        &self,
        room_id: &RoomId,
        now: &str,
    ) -> Result<bool, DisclosureStoreError> {
        let now_dt = validate_utc_timestamp(now, "now")?;
        let mut connection = self.pool.acquire().await?;
        let Some(room) = load_room_meta(&mut connection, room_id).await? else {
            return Err(DisclosureStoreError::NotFound);
        };
        is_room_meta_expired(&room, now_dt)
    }

    /// Persists an explicit temporary-room promotion privacy confirmation,
    /// prunes unconfirmed temporary messages not listed in `retained_content_ids`,
    /// updates `room_privacy_policies` for the promoted room, and invalidates
    /// pending disclosures created under the temporary-room policy.
    pub async fn record_promotion_confirmation(
        &self,
        caller: &ResolvedCaller,
        room_id: &RoomId,
        req: RecordPromotionConfirmationRequest,
    ) -> Result<RecordPromotionConfirmationOutcome, DisclosureStoreError> {
        let _now_dt = validate_utc_timestamp(&req.now, "now")?;
        if let Some(bot_attr) = caller.bot_attribution() {
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::BotMutationDenied,
                ProtectedSurface::Rest,
                OperationKind::Write,
                Some(caller.initiating_user_id().clone()),
                Some(bot_attr.acting_bot_id().clone()),
                Some(room_id.clone()),
                Some(bot_attr.originating_execution().clone()),
                None,
                initial_revision(),
                req.timestamp_epoch_ms,
            ));
        }
        let mut unique_ids = BTreeSet::new();
        for id in &req.retained_content_ids {
            validate_prefixed_identifier(id, "retained_content_ids")?;
            if !unique_ids.insert(id.as_str()) {
                return Err(DisclosureStoreError::Validation(
                    DisclosureValidationError {
                        field: "retained_content_ids",
                        code: "duplicate_items",
                        detail: "retained_content_ids must not contain duplicates",
                    },
                ));
            }
        }
        if let Some(scope) = req.retained_memory_scope.as_deref() {
            if !VALID_MEMORY_SCOPES.contains(&scope) {
                return Err(DisclosureStoreError::Validation(
                    DisclosureValidationError {
                        field: "retained_memory_scope",
                        code: "invalid_enum",
                        detail: "retained_memory_scope must be user_private, user_bot, room_shared or room_bot",
                    },
                ));
            }
        }

        let owner_id = caller.initiating_user_id().clone();
        let mut connection = self.pool.acquire().await?;
        let mut tx = sqlx::Transaction::<sqlx::Sqlite>::begin(
            &mut *connection,
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await?;

        let room = load_room_meta(&mut tx, room_id)
            .await?
            .ok_or(DisclosureStoreError::NotFound)?;
        if room.owner_principal_id != owner_id.as_str()
            || !caller.role().satisfies(PrincipalRole::Owner)
        {
            let _ = tx.rollback().await;
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::InsufficientRole,
                ProtectedSurface::Rest,
                OperationKind::Write,
                Some(owner_id),
                None,
                Some(room_id.clone()),
                None,
                None,
                initial_revision(),
                req.timestamp_epoch_ms,
            ));
        }

        // Idempotent replay: if a confirmation for this room was already committed,
        // return the existing confirmation and current policy without mutating again.
        let existing_confirmation = sqlx::query(
            "SELECT promotion_id, room_id, confirmed_by_principal_id, retained_content_ids_json,
                    retained_memory_scope, audience_scope, retention_policy,
                    policy_version, confirmed_at
             FROM room_promotion_confirmations
             WHERE room_id = ?
             ORDER BY confirmed_at DESC, promotion_id DESC
             LIMIT 1",
        )
        .bind(room_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(row) = existing_confirmation {
            let retained_json: String = row.try_get("retained_content_ids_json")?;
            let retained_content_ids: Vec<String> =
                serde_json::from_str(&retained_json).map_err(|_| {
                    DisclosureStoreError::CorruptData("invalid retained_content_ids_json")
                })?;
            let audience_raw: String = row.try_get("audience_scope")?;
            let retention_raw: String = row.try_get("retention_policy")?;
            let policy_version_i64: i64 = row.try_get("policy_version")?;
            let confirmation = RoomPromotionConfirmation {
                promotion_id: row.try_get("promotion_id")?,
                room_id: row.try_get("room_id")?,
                confirmed_by_principal_id: row.try_get("confirmed_by_principal_id")?,
                retained_content_ids,
                retained_memory_scope: row.try_get("retained_memory_scope")?,
                audience_scope: DisclosureAudienceScope::parse(&audience_raw)
                    .map_err(|_| DisclosureStoreError::CorruptData("invalid audience_scope"))?,
                retention_policy: PromotionRetentionPolicy::parse(&retention_raw)
                    .map_err(|_| DisclosureStoreError::CorruptData("invalid retention_policy"))?,
                policy_version: u64::try_from(policy_version_i64)
                    .map_err(|_| DisclosureStoreError::CorruptData("invalid policy_version"))?,
                confirmed_at: row.try_get("confirmed_at")?,
            };
            let policy = load_or_default_room_privacy_policy(&mut tx, &room).await?;
            let owner_pv = current_owner_policy_version(&mut tx, &owner_id, &req.now).await?;
            tx.commit().await?;
            return Ok(RecordPromotionConfirmationOutcome {
                confirmation,
                policy,
                owner_policy_version: owner_pv,
                pruned_message_count: 0,
                invalidated_disclosure_events: Vec::new(),
            });
        }

        let current_policy = load_or_default_room_privacy_policy(&mut tx, &room).await?;
        let next_policy_version = current_policy
            .policy_version
            .checked_add(1)
            .ok_or(DisclosureStoreError::CorruptData("policy_version overflow"))?;

        let promotion_id =
            derive_promotion_confirmation_id(room_id, &owner_id, next_policy_version, &req.now);
        let retained_json = serde_json::to_string(&req.retained_content_ids).map_err(|_| {
            DisclosureStoreError::CorruptData("failed to serialize retained_content_ids")
        })?;

        sqlx::query(
            "INSERT INTO room_promotion_confirmations (
                 promotion_id, room_id, confirmed_by_principal_id, retained_content_ids_json,
                 retained_memory_scope, audience_scope, retention_policy,
                 policy_version, confirmed_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&promotion_id)
        .bind(room_id.as_str())
        .bind(owner_id.as_str())
        .bind(&retained_json)
        .bind(req.retained_memory_scope.as_deref())
        .bind(req.audience_scope.as_str())
        .bind(req.retention_policy.as_str())
        .bind(checked_i64(next_policy_version, "policy_version overflow")?)
        .bind(&req.now)
        .execute(&mut *tx)
        .await?;

        // Prune unconfirmed temporary-room messages so promotion retains ONLY
        // explicitly confirmed content.
        let pruned_message_count =
            prune_unconfirmed_room_messages(&mut tx, room_id, &req.retained_content_ids).await?;

        let next_capture_mode = if req.enable_durable_memory {
            MemoryCaptureMode::ExplicitOnly
        } else {
            MemoryCaptureMode::Disabled
        };
        let providers_json = serde_json::to_string(&current_policy.allowed_service_providers)
            .map_err(|_| {
                DisclosureStoreError::CorruptData("failed to serialize allowed_service_providers")
            })?;

        upsert_room_privacy_policy_row(
            &mut tx,
            room_id,
            next_policy_version,
            next_capture_mode,
            current_policy.memory_recall_enabled,
            current_policy.allow_service_invocations,
            &providers_json,
            None,
            owner_id.as_str(),
            &req.now,
        )
        .await?;

        let owner_policy_version =
            advance_owner_policy_version(&mut tx, &owner_id, &req.now).await?;
        let invalidated_seqs = invalidate_pending_room_disclosures(
            &mut tx,
            room_id,
            "temporary_room_promoted",
            next_policy_version,
            &req.now,
        )
        .await?;

        let refreshed_room = load_room_meta(&mut tx, room_id)
            .await?
            .ok_or(DisclosureStoreError::NotFound)?;
        let updated_policy = load_or_default_room_privacy_policy(&mut tx, &refreshed_room).await?;
        tx.commit().await?;

        let mut invalidated_disclosure_events = Vec::with_capacity(invalidated_seqs.len());
        for seq in invalidated_seqs {
            invalidated_disclosure_events
                .push(load_committed_event(&self.pool, room_id, seq).await?);
        }

        Ok(RecordPromotionConfirmationOutcome {
            confirmation: RoomPromotionConfirmation {
                promotion_id,
                room_id: room_id.as_str().to_owned(),
                confirmed_by_principal_id: owner_id.as_str().to_owned(),
                retained_content_ids: req.retained_content_ids,
                retained_memory_scope: req.retained_memory_scope,
                audience_scope: req.audience_scope,
                retention_policy: req.retention_policy,
                policy_version: next_policy_version,
                confirmed_at: req.now,
            },
            policy: updated_policy,
            owner_policy_version,
            pruned_message_count,
            invalidated_disclosure_events,
        })
    }

    /// Lists durable promotion confirmations recorded for `room_id` (owner-only).
    pub async fn list_promotion_confirmations(
        &self,
        caller: &ResolvedCaller,
        room_id: &RoomId,
        timestamp_epoch_ms: u64,
    ) -> Result<Vec<RoomPromotionConfirmation>, DisclosureStoreError> {
        let mut connection = self.pool.acquire().await?;
        let room = load_room_meta(&mut connection, room_id)
            .await?
            .ok_or(DisclosureStoreError::NotFound)?;
        if room.owner_principal_id != caller.initiating_user_id().as_str()
            || caller.bot_attribution().is_some()
        {
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::InsufficientRole,
                ProtectedSurface::Rest,
                OperationKind::Read,
                Some(caller.initiating_user_id().clone()),
                caller.bot_attribution().map(|b| b.acting_bot_id().clone()),
                Some(room_id.clone()),
                None,
                None,
                initial_revision(),
                timestamp_epoch_ms,
            ));
        }

        let rows = sqlx::query(
            "SELECT promotion_id, room_id, confirmed_by_principal_id, retained_content_ids_json,
                    retained_memory_scope, audience_scope, retention_policy,
                    policy_version, confirmed_at
             FROM room_promotion_confirmations
             WHERE room_id = ?
             ORDER BY confirmed_at DESC, promotion_id DESC",
        )
        .bind(room_id.as_str())
        .fetch_all(&mut *connection)
        .await?;

        let mut confirmations = Vec::with_capacity(rows.len());
        for row in rows {
            let retained_json: String = row.try_get("retained_content_ids_json")?;
            let retained_content_ids: Vec<String> =
                serde_json::from_str(&retained_json).map_err(|_| {
                    DisclosureStoreError::CorruptData("invalid retained_content_ids_json")
                })?;
            let audience_raw: String = row.try_get("audience_scope")?;
            let retention_raw: String = row.try_get("retention_policy")?;
            let policy_version: i64 = row.try_get("policy_version")?;
            confirmations.push(RoomPromotionConfirmation {
                promotion_id: row.try_get("promotion_id")?,
                room_id: row.try_get("room_id")?,
                confirmed_by_principal_id: row.try_get("confirmed_by_principal_id")?,
                retained_content_ids,
                retained_memory_scope: row.try_get("retained_memory_scope")?,
                audience_scope: DisclosureAudienceScope::parse(&audience_raw)
                    .map_err(|_| DisclosureStoreError::CorruptData("invalid audience_scope"))?,
                retention_policy: PromotionRetentionPolicy::parse(&retention_raw)
                    .map_err(|_| DisclosureStoreError::CorruptData("invalid retention_policy"))?,
                policy_version: u64::try_from(policy_version)
                    .map_err(|_| DisclosureStoreError::CorruptData("invalid policy_version"))?,
                confirmed_at: row.try_get("confirmed_at")?,
            });
        }
        Ok(confirmations)
    }

    /// Commits a metadata-only durable `service.revoked` event on an ACTIVE,
    /// non-expired `room_id` matching `contracts/events.yaml` and returns the
    /// committed [`PrivacyDurableEvent`] for per-principal authorized SSE
    /// broadcast and replay. Refuses archived or expired rooms.
    #[allow(clippy::too_many_arguments)]
    pub async fn append_service_revoked_event(
        &self,
        room_id: &RoomId,
        owner_principal_id: &PrincipalId,
        binding_id: &str,
        provider: ServiceProviderKind,
        vault_status: VaultStatus,
        status: ServiceConnectionStatus,
        revocation_epoch: u64,
        policy_version: u64,
        revision: u64,
        invalidated_disclosure_count: u64,
        revoked_at: &str,
    ) -> Result<PrivacyDurableEvent, DisclosureStoreError> {
        validate_prefixed_identifier(binding_id, "binding_id")?;
        let now_dt = validate_utc_timestamp(revoked_at, "revoked_at")?;
        let status_str = match status {
            ServiceConnectionStatus::Revoked => "revoked",
            ServiceConnectionStatus::Unavailable => "unavailable",
            _ => "revoked",
        };
        let payload = serde_json::json!({
            "binding_id": binding_id,
            "owner_principal_id": owner_principal_id.as_str(),
            "provider": provider.as_str(),
            "vault_status": vault_status.as_str(),
            "status": status_str,
            "revocation_epoch": revocation_epoch.max(crate::INITIAL_REVOCATION_EPOCH),
            "policy_version": policy_version.max(1),
            "revision": revision.max(1),
            "invalidated_disclosure_count": invalidated_disclosure_count,
            "revoked_at": revoked_at,
        });

        let mut connection = self.pool.acquire().await?;
        let mut tx = sqlx::Transaction::<sqlx::Sqlite>::begin(
            &mut *connection,
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await?;

        let room = load_room_meta(&mut tx, room_id)
            .await?
            .ok_or(DisclosureStoreError::NotFound)?;
        if is_room_meta_expired(&room, now_dt)? {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::RoomExpired);
        }
        if room.room_status != "active" {
            let _ = tx.rollback().await;
            return Err(DisclosureStoreError::conflict(
                PrivacyConflictCode::PolicyChanged,
                "cannot append revocation events to archived or inactive rooms",
            ));
        }

        let seq = append_privacy_durable_event(
            &mut tx,
            room_id,
            binding_id,
            revision.max(1),
            "service.revoked",
            "mutation",
            Some(owner_principal_id),
            revoked_at,
            &payload,
        )
        .await?;
        tx.commit().await?;
        load_committed_event(&self.pool, room_id, seq).await
    }

    /// Returns the latest committed event sequence for `room_id`, or `0` if none.
    pub async fn current_room_event_sequence(
        &self,
        room_id: &RoomId,
    ) -> Result<i64, DisclosureStoreError> {
        let mut connection = self.pool.acquire().await?;
        let seq: Option<i64> = sqlx::query_scalar(
            "SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
        )
        .bind(room_id.as_str())
        .fetch_optional(&mut *connection)
        .await?;
        Ok(seq.unwrap_or(0))
    }

    /// Returns the highest durable `service.revoked` sequence committed in `room_id`,
    /// providing restart-safe and offline-member revocation watermarks.
    pub async fn durable_service_revoked_watermark(
        &self,
        room_id: &RoomId,
    ) -> Result<Option<i64>, DisclosureStoreError> {
        let mut connection = self.pool.acquire().await?;
        let max_seq: Option<i64> = sqlx::query_scalar(
            "SELECT MAX(room_sequence) FROM durable_events
             WHERE room_id = ? AND event_type = 'service.revoked'",
        )
        .bind(room_id.as_str())
        .fetch_one(&mut *connection)
        .await?;
        Ok(max_seq)
    }

    /// Reads committed durable events for `room_id` with `room_sequence > after_sequence`
    /// (bounded by `limit`) together with `(first_retained_sequence, latest_sequence,
    /// events, truncated)` for authorized per-principal SSE replay.
    pub async fn replay_room_events(
        &self,
        room_id: &RoomId,
        after_sequence: i64,
        limit: usize,
    ) -> Result<(i64, i64, Vec<PrivacyDurableEvent>, bool), DisclosureStoreError> {
        let mut connection = self.pool.acquire().await?;
        let head: Option<i64> = sqlx::query_scalar(
            "SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
        )
        .bind(room_id.as_str())
        .fetch_optional(&mut *connection)
        .await?;
        let latest_sequence = head.unwrap_or(0);
        let floor: Option<i64> = sqlx::query_scalar(
            "SELECT first_retained_sequence FROM durable_event_retention_floors WHERE room_id = ?",
        )
        .bind(room_id.as_str())
        .fetch_optional(&mut *connection)
        .await?;
        let first_retained = floor.unwrap_or(1);

        let fetch_limit = checked_i64(
            u64::try_from(limit.saturating_add(1))
                .map_err(|_| DisclosureStoreError::CorruptData("replay limit overflow"))?,
            "replay limit overflow",
        )?;
        let mut rows: Vec<RawDurableEventRow> = sqlx::query_as(
            "SELECT event_id, room_id, room_sequence, event_type, entity_id,
                    entity_revision, cause_kind, actor_principal_id, occurred_at, payload_json
             FROM durable_events
             WHERE room_id = ? AND room_sequence > ?
             ORDER BY room_sequence ASC
             LIMIT ?",
        )
        .bind(room_id.as_str())
        .bind(after_sequence)
        .bind(fetch_limit)
        .fetch_all(&mut *connection)
        .await?;

        let truncated = rows.len() > limit;
        if truncated {
            rows.truncate(limit);
        }

        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            events.push(decode_privacy_durable_event(row)?);
        }
        Ok((first_retained, latest_sequence, events, truncated))
    }

    /// Lists all ACTIVE, non-expired rooms owned by `owner_principal_id` at `now`
    /// (excluding archived and expired temporary rooms).
    pub async fn list_owner_room_ids(
        &self,
        owner_principal_id: &PrincipalId,
        now: &str,
    ) -> Result<Vec<RoomId>, DisclosureStoreError> {
        let now_dt = validate_utc_timestamp(now, "now")?;
        let mut connection = self.pool.acquire().await?;
        let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT r.id,
                    COALESCE(s.room_kind, 'persistent') AS room_kind,
                    COALESCE(s.room_status, 'active') AS room_status,
                    s.expires_at
             FROM rooms r
             LEFT JOIN room_settings s ON s.room_id = r.id
             WHERE r.owner_principal_id = ?
             ORDER BY r.id ASC",
        )
        .bind(owner_principal_id.as_str())
        .fetch_all(&mut *connection)
        .await?;
        let mut active = Vec::new();
        for (id, kind, status, expires_at) in rows {
            if status != "active" {
                continue;
            }
            if kind == "temporary" {
                if let Some(exp) = expires_at.as_deref() {
                    if validate_utc_timestamp(exp, "expires_at")? <= now_dt {
                        continue;
                    }
                }
            }
            active.push(
                RoomId::parse(id)
                    .map_err(|_| DisclosureStoreError::CorruptData("invalid room id"))?,
            );
        }
        Ok(active)
    }

    /// Returns `true` if `room_id` exists, is `active`, and is not an expired
    /// temporary room at `now`.
    pub async fn is_room_active(
        &self,
        room_id: &RoomId,
        now: &str,
    ) -> Result<bool, DisclosureStoreError> {
        let now_dt = validate_utc_timestamp(now, "now")?;
        let mut connection = self.pool.acquire().await?;
        let Some(room) = load_room_meta(&mut connection, room_id).await? else {
            return Ok(false);
        };
        Ok(room.room_status == "active" && !is_room_meta_expired(&room, now_dt)?)
    }
}

// ============================================================================
// Internal helpers
// ============================================================================

struct RoomMeta {
    room_id: String,
    owner_principal_id: String,
    title: String,
    purpose: Option<String>,
    room_kind: String,
    room_status: String,
    expires_at: Option<String>,
    temporary_ttl_hours: Option<i64>,
    purge_within_minutes: Option<i64>,
    durable_memory_enabled: bool,
    policy_revision: u64,
    roster_revision: u64,
    updated_at: String,
}

async fn load_room_meta(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<Option<RoomMeta>, DisclosureStoreError> {
    let row = sqlx::query(
        "SELECT r.id, r.owner_principal_id, r.title, r.created_at,
                s.purpose,
                COALESCE(s.room_kind, 'persistent') AS room_kind,
                COALESCE(s.room_status, 'active') AS room_status,
                s.expires_at,
                s.temporary_ttl_hours,
                s.purge_within_minutes,
                COALESCE(s.durable_memory_enabled, 1) AS durable_memory_enabled,
                COALESCE(s.policy_revision, 0) AS policy_revision,
                COALESCE(s.roster_revision, 0) AS roster_revision,
                COALESCE(s.updated_at, r.created_at) AS updated_at
         FROM rooms r
         LEFT JOIN room_settings s ON s.room_id = r.id
         WHERE r.id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let Some(row) = row else {
        return Ok(None);
    };
    let durable_memory_int: i64 = row.try_get("durable_memory_enabled")?;
    let policy_rev_i64: i64 = row.try_get("policy_revision")?;
    let roster_rev_i64: i64 = row.try_get("roster_revision")?;
    Ok(Some(RoomMeta {
        room_id: row.try_get("id")?,
        owner_principal_id: row.try_get("owner_principal_id")?,
        title: row.try_get("title")?,
        purpose: row.try_get("purpose")?,
        room_kind: row.try_get("room_kind")?,
        room_status: row.try_get("room_status")?,
        expires_at: row.try_get("expires_at")?,
        temporary_ttl_hours: row.try_get("temporary_ttl_hours")?,
        purge_within_minutes: row.try_get("purge_within_minutes")?,
        durable_memory_enabled: durable_memory_int != 0,
        policy_revision: u64::try_from(policy_rev_i64)
            .map_err(|_| DisclosureStoreError::CorruptData("invalid policy_revision"))?,
        roster_revision: u64::try_from(roster_rev_i64)
            .map_err(|_| DisclosureStoreError::CorruptData("invalid roster_revision"))?,
        updated_at: row.try_get("updated_at")?,
    }))
}

async fn load_latest_promotion_confirmation(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<Option<RoomPromotionConfirmation>, DisclosureStoreError> {
    let row = sqlx::query(
        "SELECT promotion_id, room_id, confirmed_by_principal_id, retained_content_ids_json,
                retained_memory_scope, audience_scope, retention_policy,
                policy_version, confirmed_at
         FROM room_promotion_confirmations
         WHERE room_id = ?
         ORDER BY confirmed_at DESC, promotion_id DESC
         LIMIT 1",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let retained_json: String = row.try_get("retained_content_ids_json")?;
    let retained_content_ids: Vec<String> = serde_json::from_str(&retained_json)
        .map_err(|_| DisclosureStoreError::CorruptData("invalid retained_content_ids_json"))?;
    let audience_raw: String = row.try_get("audience_scope")?;
    let retention_raw: String = row.try_get("retention_policy")?;
    let policy_version_i64: i64 = row.try_get("policy_version")?;
    Ok(Some(RoomPromotionConfirmation {
        promotion_id: row.try_get("promotion_id")?,
        room_id: row.try_get("room_id")?,
        confirmed_by_principal_id: row.try_get("confirmed_by_principal_id")?,
        retained_content_ids,
        retained_memory_scope: row.try_get("retained_memory_scope")?,
        audience_scope: DisclosureAudienceScope::parse(&audience_raw)
            .map_err(|_| DisclosureStoreError::CorruptData("invalid audience_scope"))?,
        retention_policy: PromotionRetentionPolicy::parse(&retention_raw)
            .map_err(|_| DisclosureStoreError::CorruptData("invalid retention_policy"))?,
        policy_version: u64::try_from(policy_version_i64)
            .map_err(|_| DisclosureStoreError::CorruptData("invalid policy_version"))?,
        confirmed_at: row.try_get("confirmed_at")?,
    }))
}

fn is_room_meta_expired(
    room: &RoomMeta,
    now_dt: DateTime<Utc>,
) -> Result<bool, DisclosureStoreError> {
    if room.room_status == "expired" {
        return Ok(true);
    }
    if room.room_kind == "temporary" {
        if let Some(expires_at) = room.expires_at.as_deref() {
            let exp_dt = validate_utc_timestamp(expires_at, "expires_at")?;
            return Ok(exp_dt <= now_dt);
        }
    }
    Ok(false)
}

async fn ensure_principal_room_member(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    principal_id: &PrincipalId,
    mode: PolicyMode,
    timestamp_epoch_ms: u64,
) -> Result<(), DisclosureStoreError> {
    let is_member: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM rooms WHERE id = ? AND owner_principal_id = ?
         ) OR EXISTS(
             SELECT 1 FROM room_members WHERE room_id = ? AND principal_id = ?
         )",
    )
    .bind(room_id.as_str())
    .bind(principal_id.as_str())
    .bind(room_id.as_str())
    .bind(principal_id.as_str())
    .fetch_one(&mut *conn)
    .await?;
    if !is_member {
        return Err(deny_direct(
            mode,
            PolicyDenialReason::RoomMembershipDenied,
            ProtectedSurface::Rest,
            OperationKind::Read,
            Some(principal_id.clone()),
            None,
            Some(room_id.clone()),
            None,
            None,
            initial_revision(),
            timestamp_epoch_ms,
        ));
    }
    Ok(())
}

async fn load_or_default_room_privacy_policy(
    conn: &mut SqliteConnection,
    room: &RoomMeta,
) -> Result<RoomPrivacyPolicy, DisclosureStoreError> {
    let row = sqlx::query(
        "SELECT policy_version, memory_capture_mode, memory_recall_enabled,
                allow_service_invocations, allowed_service_providers_json,
                default_disclosure_requires_approval, local_only_processing,
                paid_ai_disabled_in_v1, temporary_survival_notice,
                updated_by_principal_id, updated_at
         FROM room_privacy_policies
         WHERE room_id = ?",
    )
    .bind(&room.room_id)
    .fetch_optional(&mut *conn)
    .await?;

    let temporary_room_rules = if room.room_kind == "temporary" {
        let ttl = room
            .temporary_ttl_hours
            .and_then(|v| u32::try_from(v).ok())
            .map(|v| v.clamp(1, DEFAULT_TEMPORARY_TTL_HOURS))
            .unwrap_or(DEFAULT_TEMPORARY_TTL_HOURS);
        let purge = room
            .purge_within_minutes
            .and_then(|v| u32::try_from(v).ok())
            .map(|v| v.clamp(1, DEFAULT_TEMPORARY_PURGE_TARGET_MINUTES))
            .unwrap_or(DEFAULT_TEMPORARY_PURGE_TARGET_MINUTES);
        let notice = row
            .as_ref()
            .and_then(|r| {
                r.try_get::<Option<String>, _>("temporary_survival_notice")
                    .ok()
                    .flatten()
            })
            .unwrap_or_else(|| DEFAULT_TEMPORARY_SURVIVAL_NOTICE.to_owned());
        Some(TemporaryRoomPrivacyRules {
            default_ttl_hours: ttl,
            renewable: true,
            excluded_from_backups: true,
            purge_target_minutes: purge,
            tombstone_retained: true,
            survival_notice: notice,
        })
    } else {
        None
    };

    if let Some(row) = row {
        let policy_version_i64: i64 = row.try_get("policy_version")?;
        let policy_version = u64::try_from(policy_version_i64)
            .map_err(|_| DisclosureStoreError::CorruptData("invalid policy_version"))?;
        let mode_raw: String = row.try_get("memory_capture_mode")?;
        let stored_mode = MemoryCaptureMode::parse(&mode_raw)
            .map_err(|_| DisclosureStoreError::CorruptData("invalid memory_capture_mode"))?;
        // rooms_default_privacy_policy fires on INSERT INTO rooms before room_settings
        // records room_kind='temporary' and durable_memory_enabled=0. For an unedited
        // temporary room (policy_version == 1 and durable_memory_enabled == false),
        // enforce R016's disabled capture default.
        let memory_capture_mode =
            if room.room_kind == "temporary" && policy_version == 1 && !room.durable_memory_enabled
            {
                MemoryCaptureMode::Disabled
            } else {
                stored_mode
            };
        let recall_i64: i64 = row.try_get("memory_recall_enabled")?;
        let allow_svc_i64: i64 = row.try_get("allow_service_invocations")?;
        let providers_json: String = row.try_get("allowed_service_providers_json")?;
        let providers: Vec<ServiceProviderKind> =
            serde_json::from_str(&providers_json).map_err(|_| {
                DisclosureStoreError::CorruptData("invalid allowed_service_providers_json")
            })?;
        let local_i64: i64 = row.try_get("local_only_processing")?;
        return Ok(RoomPrivacyPolicy {
            room_id: room.room_id.clone(),
            room_kind: room.room_kind.clone(),
            policy_version,
            memory_capture_mode,
            memory_recall_enabled: recall_i64 != 0,
            allow_service_invocations: allow_svc_i64 != 0,
            allowed_service_providers: providers,
            default_disclosure_requires_approval: true,
            local_only_processing: local_i64 != 0,
            paid_ai_disabled_in_v1: true,
            temporary_room_rules,
            updated_by_principal_id: row.try_get("updated_by_principal_id")?,
            updated_at: row.try_get("updated_at")?,
        });
    }

    let default_capture_mode = if room.room_kind == "temporary" || !room.durable_memory_enabled {
        MemoryCaptureMode::Disabled
    } else {
        MemoryCaptureMode::ExplicitOnly
    };
    Ok(RoomPrivacyPolicy {
        room_id: room.room_id.clone(),
        room_kind: room.room_kind.clone(),
        policy_version: 1,
        memory_capture_mode: default_capture_mode,
        memory_recall_enabled: true,
        allow_service_invocations: false,
        allowed_service_providers: Vec::new(),
        default_disclosure_requires_approval: true,
        local_only_processing: true,
        paid_ai_disabled_in_v1: true,
        temporary_room_rules,
        updated_by_principal_id: room.owner_principal_id.clone(),
        updated_at: room.updated_at.clone(),
    })
}

async fn current_owner_policy_version(
    conn: &mut SqliteConnection,
    owner_id: &PrincipalId,
    now: &str,
) -> Result<u64, DisclosureStoreError> {
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT policy_version FROM privacy_policy_epochs WHERE owner_principal_id = ?",
    )
    .bind(owner_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(pv) = existing {
        return u64::try_from(pv)
            .map_err(|_| DisclosureStoreError::CorruptData("invalid policy_version"));
    }
    sqlx::query(
        "INSERT OR IGNORE INTO privacy_policy_epochs (
             owner_principal_id, policy_version, revocation_epoch, updated_at
         ) VALUES (?, 1, 1, ?)",
    )
    .bind(owner_id.as_str())
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(1)
}

async fn advance_owner_policy_version(
    conn: &mut SqliteConnection,
    owner_id: &PrincipalId,
    now: &str,
) -> Result<u64, DisclosureStoreError> {
    let current = current_owner_policy_version(conn, owner_id, now).await?;
    let next = current
        .checked_add(1)
        .ok_or(DisclosureStoreError::CorruptData("policy_version overflow"))?;
    sqlx::query(
        "UPDATE privacy_policy_epochs
         SET policy_version = ?, updated_at = ?
         WHERE owner_principal_id = ?",
    )
    .bind(checked_i64(next, "policy_version overflow")?)
    .bind(now)
    .bind(owner_id.as_str())
    .execute(&mut *conn)
    .await?;
    Ok(next)
}

async fn current_room_policy_version(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<u64, DisclosureStoreError> {
    let existing: Option<i64> =
        sqlx::query_scalar("SELECT policy_version FROM room_privacy_policies WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_optional(&mut *conn)
            .await?;
    match existing {
        Some(v) => u64::try_from(v)
            .map_err(|_| DisclosureStoreError::CorruptData("invalid room policy_version")),
        None => Ok(1),
    }
}

async fn load_proposal_by_id(
    conn: &mut SqliteConnection,
    disclosure_id: &str,
    now_dt: Option<DateTime<Utc>>,
) -> Result<Option<DisclosureProposal>, DisclosureStoreError> {
    let row = sqlx::query(
        "SELECT disclosure_id, owner_principal_id, requester_bot_id, requester_display_name,
                initiating_principal_id, source_binding_id, source_run_id, destination_room_id,
                audience_scope, proposed_summary, content_sha256, non_recallable_notice,
                processing_destination_json, policy_version, status, revision, expires_at,
                decider_principal_id, decision, decision_policy_version,
                non_recallable_acknowledged, decision_note, decided_at,
                published_contribution_id, invalidation_reason, created_at, updated_at
         FROM disclosure_proposals
         WHERE disclosure_id = ?",
    )
    .bind(disclosure_id)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref()
        .map(|r| proposal_from_row(r, now_dt))
        .transpose()
}

fn proposal_from_row(
    row: &sqlx::sqlite::SqliteRow,
    now_dt: Option<DateTime<Utc>>,
) -> Result<DisclosureProposal, DisclosureStoreError> {
    let audience_raw: String = row.try_get("audience_scope")?;
    let status_raw: String = row.try_get("status")?;
    let mut status = DisclosureStatus::parse(&status_raw)
        .map_err(|_| DisclosureStoreError::CorruptData("invalid disclosure status"))?;
    let expires_at: String = row.try_get("expires_at")?;
    if status == DisclosureStatus::Pending {
        if let Some(now) = now_dt {
            let exp_dt = validate_utc_timestamp(&expires_at, "expires_at")?;
            if exp_dt <= now {
                status = DisclosureStatus::Expired;
            }
        }
    }
    let dest_json: String = row.try_get("processing_destination_json")?;
    let processing_destination: ProcessingDestinationWire = serde_json::from_str(&dest_json)
        .map_err(|_| DisclosureStoreError::CorruptData("invalid processing_destination_json"))?;
    let policy_version_i64: i64 = row.try_get("policy_version")?;
    let revision_i64: i64 = row.try_get("revision")?;

    let decider: Option<String> = row.try_get("decider_principal_id")?;
    let decision_raw: Option<String> = row.try_get("decision")?;
    let decision_pv: Option<i64> = row.try_get("decision_policy_version")?;
    let non_rec_ack: i64 = row.try_get("non_recallable_acknowledged")?;
    let decision_note: Option<String> = row.try_get("decision_note")?;
    let decided_at: Option<String> = row.try_get("decided_at")?;

    let decision = match (decider, decision_raw, decided_at) {
        (Some(decider_principal_id), Some(dec_raw), Some(decided_at)) => {
            let decision_kind = DisclosureDecisionKind::parse(&dec_raw)
                .map_err(|_| DisclosureStoreError::CorruptData("invalid disclosure decision"))?;
            let pv = decision_pv
                .and_then(|v| u64::try_from(v).ok())
                .unwrap_or_else(|| u64::try_from(policy_version_i64).unwrap_or(1));
            Some(DisclosureDecisionRecord {
                decider_principal_id,
                decision: decision_kind,
                policy_version: pv,
                non_recallable_acknowledged: non_rec_ack != 0,
                note: decision_note,
                decided_at,
            })
        }
        _ => None,
    };

    Ok(DisclosureProposal {
        disclosure_id: row.try_get("disclosure_id")?,
        owner_principal_id: row.try_get("owner_principal_id")?,
        requester_bot_id: row.try_get("requester_bot_id")?,
        requester_display_name: row.try_get("requester_display_name")?,
        initiating_principal_id: row.try_get("initiating_principal_id")?,
        source_binding_id: row.try_get("source_binding_id")?,
        source_run_id: row.try_get("source_run_id")?,
        destination_room_id: row.try_get("destination_room_id")?,
        audience_scope: DisclosureAudienceScope::parse(&audience_raw)
            .map_err(|_| DisclosureStoreError::CorruptData("invalid audience_scope"))?,
        proposed_summary: row.try_get("proposed_summary")?,
        content_sha256: row.try_get("content_sha256")?,
        non_recallable_notice: row.try_get("non_recallable_notice")?,
        processing_destination,
        policy_version: u64::try_from(policy_version_i64)
            .map_err(|_| DisclosureStoreError::CorruptData("invalid policy_version"))?,
        status,
        revision: u64::try_from(revision_i64)
            .map_err(|_| DisclosureStoreError::CorruptData("invalid revision"))?,
        expires_at,
        decision,
        published_contribution_id: row.try_get("published_contribution_id")?,
        invalidation_reason: row.try_get("invalidation_reason")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn authorize_owner_proposal_access(
    policy: PolicyService,
    caller: &ResolvedCaller,
    proposal: &DisclosureProposal,
    operation: OperationKind,
    timestamp_epoch_ms: u64,
) -> Result<(), DisclosureStoreError> {
    let owner_id = PrincipalId::parse(proposal.owner_principal_id.clone())
        .map_err(|_| DisclosureStoreError::CorruptData("stored owner_principal_id is invalid"))?;
    let resource_id = ResourceId::parse(proposal.disclosure_id.clone())
        .map_err(|_| DisclosureStoreError::CorruptData("stored disclosure_id is invalid"))?;
    let policy_rev = Revision::new(proposal.policy_version)
        .map_err(|_| DisclosureStoreError::CorruptData("invalid proposal policy_version"))?;
    let object = ProtectedObject::private(resource_id, ProtectedSurface::Rest, owner_id);
    policy
        .authorize_object_access(
            caller,
            &object,
            None,
            operation,
            policy_rev,
            timestamp_epoch_ms,
        )
        .map_err(|denial| DisclosureStoreError::Unauthorized(Box::new(denial)))?;
    Ok(())
}

async fn publish_approved_disclosure_message(
    tx: &mut SqliteConnection,
    room_id: &RoomId,
    owner_id: &PrincipalId,
    proposal: &DisclosureProposal,
    now: &str,
) -> Result<(String, Option<i64>), DisclosureStoreError> {
    let requester_row: Option<(String, String)> =
        sqlx::query_as("SELECT kind, display_name FROM principals WHERE id = ?")
            .bind(&proposal.requester_bot_id)
            .fetch_optional(&mut *tx)
            .await?;
    let (author_principal_id, author_kind, author_display_name) = match requester_row {
        Some((kind, display_name)) => (proposal.requester_bot_id.as_str(), kind, display_name),
        None => (
            owner_id.as_str(),
            "human".to_owned(),
            proposal.requester_display_name.clone(),
        ),
    };

    let next_order: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(message_order), 0) + 1 FROM room_messages WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_one(&mut *tx)
    .await?;
    let order_u64 = u64::try_from(next_order.max(1))
        .map_err(|_| DisclosureStoreError::CorruptData("invalid message_order"))?;

    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:disclosure_publish:v1\0");
    hasher.update(proposal.disclosure_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(proposal.content_sha256.as_bytes());
    hasher.update(b"\0");
    hasher.update(next_order.to_be_bytes());
    let digest = hasher.finalize();
    let contribution_id = format!("ctb_{}", encode_hex(&digest[..12]));

    let title = format!(
        "Approved disclosure from {}",
        proposal.requester_display_name
    );

    // OwnerOnly disclosures MUST NOT emit a room-visible `contribution.created`
    // durable event containing `proposed_summary`, which would otherwise broadcast
    // private text to non-owner room members over live SSE or replay. Only
    // RoomMembers / RoomAllParticipants disclosures emit `contribution.created`.
    let (msg_seq, published_event_seq) = match proposal.audience_scope {
        DisclosureAudienceScope::OwnerOnly => {
            let latest_seq: i64 = sqlx::query_scalar(
                "SELECT COALESCE(MAX(room_sequence), 0) FROM durable_events WHERE room_id = ?",
            )
            .bind(room_id.as_str())
            .fetch_one(&mut *tx)
            .await?;
            let owner_seq = latest_seq.saturating_add(1).max(1);
            (owner_seq, None)
        }
        DisclosureAudienceScope::RoomMembers | DisclosureAudienceScope::RoomAllParticipants => {
            let contribution_payload = serde_json::json!({
                "contribution_id": contribution_id,
                "order": order_u64,
                "author": {
                    "principal_id": author_principal_id,
                    "kind": author_kind,
                    "display_name": author_display_name,
                },
                "contribution_kind": "synthesis",
                "title": title,
                "summary": proposal.proposed_summary,
                "status": "filed",
            });
            let seq = append_privacy_durable_event(
                tx,
                room_id,
                &contribution_id,
                1,
                "contribution.created",
                "mutation",
                Some(owner_id),
                now,
                &contribution_payload,
            )
            .await?;
            (seq, Some(seq))
        }
    };

    let audience_json = match proposal.audience_scope {
        DisclosureAudienceScope::OwnerOnly => serde_json::json!([owner_id.as_str()]).to_string(),
        DisclosureAudienceScope::RoomMembers => serde_json::json!(["room_members"]).to_string(),
        DisclosureAudienceScope::RoomAllParticipants => {
            serde_json::json!(["room_all_participants"]).to_string()
        }
    };

    let (linked_turn_id, stored_root_id, stored_parent_id) =
        resolve_disclosure_reply_target_tx(tx, room_id, &proposal.source_run_id).await?;
    let valid_turn_id = match linked_turn_id.as_deref() {
        Some(tid) => {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM room_turns WHERE turn_id = ? AND room_id = ?)",
            )
            .bind(tid)
            .bind(room_id.as_str())
            .fetch_one(&mut *tx)
            .await?;
            if exists { Some(tid) } else { None }
        }
        None => None,
    };
    let has_room_bot_run: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM room_bot_runs WHERE run_id = ? AND room_id = ?)",
    )
    .bind(&proposal.source_run_id)
    .bind(room_id.as_str())
    .fetch_one(&mut *tx)
    .await?;
    let valid_bot_run_id = if has_room_bot_run {
        Some(proposal.source_run_id.as_str())
    } else {
        None
    };

    sqlx::query(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, revision,
             author_principal_id, contribution_kind, title, body, summary,
             status, root_contribution_id, parent_contribution_id,
             audience_json, turn_id, bot_run_id, created_at
         ) VALUES (?, ?, ?, ?, 1, ?, 'synthesis', ?, ?, ?, 'filed', ?, ?, ?, ?, ?, ?)",
    )
    .bind(&contribution_id)
    .bind(room_id.as_str())
    .bind(msg_seq)
    .bind(next_order.max(1))
    .bind(author_principal_id)
    .bind(&title)
    .bind(&proposal.proposed_summary)
    .bind(&proposal.proposed_summary)
    .bind(stored_root_id.as_deref())
    .bind(stored_parent_id.as_deref())
    .bind(&audience_json)
    .bind(valid_turn_id)
    .bind(valid_bot_run_id)
    .bind(now)
    .execute(&mut *tx)
    .await?;

    Ok((contribution_id, published_event_seq))
}

async fn resolve_disclosure_reply_target_tx(
    tx: &mut SqliteConnection,
    room_id: &RoomId,
    source_run_id: &str,
) -> Result<(Option<String>, Option<String>, Option<String>), DisclosureStoreError> {
    // 1. Resolve `turn_id` from `room_bot_runs` or `bot_runs` if present.
    let room_run_turn: Option<String> =
        sqlx::query_scalar("SELECT turn_id FROM room_bot_runs WHERE room_id = ? AND run_id = ?")
            .bind(room_id.as_str())
            .bind(source_run_id)
            .fetch_optional(&mut *tx)
            .await?;
    let turn_id = match room_run_turn {
        Some(tid) => Some(tid),
        None => {
            sqlx::query_scalar("SELECT turn_id FROM bot_runs WHERE room_id = ? AND run_id = ?")
                .bind(room_id.as_str())
                .bind(source_run_id)
                .fetch_optional(&mut *tx)
                .await?
        }
    };

    // 2. Prefer an existing contribution associated with `source_run_id` in this room.
    let run_msg: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT contribution_id, root_contribution_id, turn_id
         FROM room_messages
         WHERE room_id = ? AND bot_run_id = ?
         ORDER BY message_order DESC
         LIMIT 1",
    )
    .bind(room_id.as_str())
    .bind(source_run_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((parent_id, parent_root, msg_turn_id)) = run_msg {
        let root_id = parent_root.unwrap_or_else(|| parent_id.clone());
        return Ok((turn_id.or(msg_turn_id), Some(root_id), Some(parent_id)));
    }

    // 3. Otherwise link to the turn's trigger message if `room_turns` has one.
    if let Some(ref tid) = turn_id {
        let turn_trigger: Option<(String, String)> = sqlx::query_as(
            "SELECT trigger_contribution_id, root_contribution_id
             FROM room_turns
             WHERE room_id = ? AND turn_id = ?",
        )
        .bind(room_id.as_str())
        .bind(tid)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((trigger_id, turn_root_id)) = turn_trigger {
            let trigger_exists: Option<(String, Option<String>)> = sqlx::query_as(
                "SELECT contribution_id, root_contribution_id
                 FROM room_messages
                 WHERE room_id = ? AND contribution_id = ?",
            )
            .bind(room_id.as_str())
            .bind(&trigger_id)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some((parent_id, parent_root)) = trigger_exists {
                let root_id = parent_root.unwrap_or(turn_root_id);
                let root_exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM room_messages WHERE room_id = ? AND contribution_id = ?)",
                )
                .bind(room_id.as_str())
                .bind(&root_id)
                .fetch_one(&mut *tx)
                .await?;
                let effective_root = if root_exists {
                    root_id
                } else {
                    parent_id.clone()
                };
                return Ok((Some(tid.clone()), Some(effective_root), Some(parent_id)));
            }
        }

        let turn_msg: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT contribution_id, root_contribution_id
             FROM room_messages
             WHERE room_id = ? AND turn_id = ?
             ORDER BY message_order DESC
             LIMIT 1",
        )
        .bind(room_id.as_str())
        .bind(tid)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((parent_id, parent_root)) = turn_msg {
            let root_id = parent_root.unwrap_or_else(|| parent_id.clone());
            return Ok((Some(tid.clone()), Some(root_id), Some(parent_id)));
        }
    }

    Ok((turn_id, None, None))
}

async fn invalidate_pending_room_disclosures(
    tx: &mut SqliteConnection,
    room_id: &RoomId,
    reason: &str,
    policy_version: u64,
    now: &str,
) -> Result<Vec<i64>, DisclosureStoreError> {
    let pending: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT disclosure_id, owner_principal_id, revision
         FROM disclosure_proposals
         WHERE destination_room_id = ? AND status = 'pending'
         ORDER BY disclosure_id ASC",
    )
    .bind(room_id.as_str())
    .fetch_all(&mut *tx)
    .await?;

    let mut emitted_seqs = Vec::with_capacity(pending.len());
    for (disclosure_id, owner_principal_id, rev) in pending {
        let next_rev = u64::try_from(rev)
            .map_err(|_| DisclosureStoreError::CorruptData("invalid disclosure revision"))?
            .checked_add(1)
            .ok_or(DisclosureStoreError::CorruptData("revision overflow"))?;
        sqlx::query(
            "UPDATE disclosure_proposals
             SET status = 'invalidated',
                 invalidation_reason = ?,
                 revision = ?,
                 updated_at = ?
             WHERE disclosure_id = ?",
        )
        .bind(reason)
        .bind(checked_i64(next_rev, "revision overflow")?)
        .bind(now)
        .bind(&disclosure_id)
        .execute(&mut *tx)
        .await?;

        let payload = build_disclosure_resolved_payload(
            &disclosure_id,
            &owner_principal_id,
            room_id.as_str(),
            DisclosureStatus::Invalidated,
            None,
            None,
            None,
            Some(reason),
            policy_version,
            next_rev,
            now,
        );
        let seq = append_privacy_durable_event(
            tx,
            room_id,
            &disclosure_id,
            next_rev,
            "disclosure.resolved",
            "system",
            None,
            now,
            &payload,
        )
        .await?;
        emitted_seqs.push(seq);
    }
    Ok(emitted_seqs)
}

async fn prune_unconfirmed_room_messages(
    tx: &mut SqliteConnection,
    room_id: &RoomId,
    retained_content_ids: &[String],
) -> Result<u64, DisclosureStoreError> {
    let retained_set: BTreeSet<&str> = retained_content_ids.iter().map(String::as_str).collect();
    let all_ids: Vec<String> =
        sqlx::query_scalar("SELECT contribution_id FROM room_messages WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_all(&mut *tx)
            .await?;

    let unconfirmed: Vec<String> = all_ids
        .into_iter()
        .filter(|id| !retained_set.contains(id.as_str()))
        .collect();
    if unconfirmed.is_empty() {
        return Ok(0);
    }

    // Clear references to unconfirmed messages from retained messages & auxiliary tables
    // before deleting unconfirmed messages so ON DELETE RESTRICT FKs stay satisfied.
    for id in &unconfirmed {
        sqlx::query(
            "UPDATE room_messages
             SET parent_contribution_id = NULL,
                 root_contribution_id = NULL
             WHERE room_id = ?
               AND (parent_contribution_id = ? OR root_contribution_id = ?)",
        )
        .bind(room_id.as_str())
        .bind(id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE room_read_states SET reading_position_contribution_id = NULL
             WHERE room_id = ? AND reading_position_contribution_id = ?",
        )
        .bind(room_id.as_str())
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE room_drafts SET parent_contribution_id = NULL
             WHERE room_id = ? AND parent_contribution_id = ?",
        )
        .bind(room_id.as_str())
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM room_search_documents WHERE room_id = ? AND entity_id = ?")
            .bind(room_id.as_str())
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "DELETE FROM room_rebrief_links
             WHERE room_id = ?
               AND turn_id IN (
                   SELECT turn_id FROM room_turns
                   WHERE room_id = ?
                     AND (trigger_contribution_id = ? OR root_contribution_id = ?)
               )",
        )
        .bind(room_id.as_str())
        .bind(room_id.as_str())
        .bind(id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM room_handoffs
             WHERE room_id = ?
               AND (
                   originating_message_id = ?
                   OR result_contribution_id = ?
                   OR turn_id IN (
                       SELECT turn_id FROM room_turns
                       WHERE room_id = ?
                         AND (trigger_contribution_id = ? OR root_contribution_id = ?)
                   )
               )",
        )
        .bind(room_id.as_str())
        .bind(id)
        .bind(id)
        .bind(room_id.as_str())
        .bind(id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE room_bot_runs SET contribution_id = NULL
             WHERE room_id = ? AND contribution_id = ?",
        )
        .bind(room_id.as_str())
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE room_turns SET coordinator_synthesis_contribution_id = NULL
             WHERE room_id = ? AND coordinator_synthesis_contribution_id = ?",
        )
        .bind(room_id.as_str())
        .bind(id)
        .execute(&mut *tx)
        .await?;
        loop {
            let affected = sqlx::query(
                "DELETE FROM room_bot_runs
                 WHERE room_id = ?
                   AND turn_id IN (
                       SELECT turn_id FROM room_turns
                       WHERE room_id = ?
                         AND (trigger_contribution_id = ? OR root_contribution_id = ?)
                   )
                   AND run_id NOT IN (
                       SELECT parent_run_id FROM room_bot_runs
                       WHERE room_id = ? AND parent_run_id IS NOT NULL
                   )",
            )
            .bind(room_id.as_str())
            .bind(room_id.as_str())
            .bind(id)
            .bind(id)
            .bind(room_id.as_str())
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if affected == 0 {
                break;
            }
        }
        sqlx::query(
            "DELETE FROM room_turns
             WHERE room_id = ? AND (trigger_contribution_id = ? OR root_contribution_id = ?)",
        )
        .bind(room_id.as_str())
        .bind(id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }

    let mut deleted_total = 0_u64;
    for id in &unconfirmed {
        let affected =
            sqlx::query("DELETE FROM room_messages WHERE room_id = ? AND contribution_id = ?")
                .bind(room_id.as_str())
                .bind(id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        deleted_total = deleted_total.saturating_add(affected);
    }
    Ok(deleted_total)
}

#[allow(clippy::too_many_arguments)]
fn build_disclosure_resolved_payload(
    disclosure_id: &str,
    owner_principal_id: &str,
    destination_room_id: &str,
    status: DisclosureStatus,
    decision: Option<DisclosureDecisionKind>,
    published_contribution_id: Option<&str>,
    resumed_run_id: Option<&str>,
    invalidation_reason: Option<&str>,
    policy_version: u64,
    revision: u64,
    resolved_at: &str,
) -> serde_json::Value {
    serde_json::json!({
        "disclosure_id": disclosure_id,
        "owner_principal_id": owner_principal_id,
        "destination_room_id": destination_room_id,
        "status": status.as_str(),
        "decision": decision.map(DisclosureDecisionKind::as_str),
        "published_contribution_id": published_contribution_id,
        "resumed_run_id": resumed_run_id,
        "invalidation_reason": invalidation_reason,
        "policy_version": policy_version.max(1),
        "revision": revision.max(1),
        "resolved_at": resolved_at,
    })
}

async fn ensure_room_resource_row(
    tx: &mut SqliteConnection,
    room_id: &RoomId,
    resource_id: &str,
    now: &str,
) -> Result<(), DisclosureStoreError> {
    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at)
         VALUES (?, NULL, ?, ?)",
    )
    .bind(resource_id)
    .bind(room_id.as_str())
    .bind(now)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn advance_room_head_tx(
    tx: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<(i64, i64), DisclosureStoreError> {
    let current: Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    let (next_rev, next_seq) = match current {
        Some((rev, seq)) => (
            rev.checked_add(1)
                .ok_or(DisclosureStoreError::CorruptData("room revision overflow"))?,
            seq.checked_add(1).ok_or(DisclosureStoreError::CorruptData(
                "room event sequence overflow",
            ))?,
        ),
        None => (1, 1),
    };
    if current.is_some() {
        sqlx::query(
            "UPDATE room_mutation_heads SET revision = ?, last_event_sequence = ? WHERE room_id = ?",
        )
        .bind(next_rev)
        .bind(next_seq)
        .bind(room_id.as_str())
        .execute(&mut *tx)
        .await?;
    } else {
        sqlx::query(
            "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence) VALUES (?, ?, ?)",
        )
        .bind(room_id.as_str())
        .bind(next_rev)
        .bind(next_seq)
        .execute(&mut *tx)
        .await?;
    }
    Ok((next_rev, next_seq))
}

async fn current_room_head_revision_raw(
    tx: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<u64, DisclosureStoreError> {
    let rev: Option<i64> =
        sqlx::query_scalar("SELECT revision FROM room_mutation_heads WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_optional(&mut *tx)
            .await?;
    u64::try_from(rev.unwrap_or(0))
        .map_err(|_| DisclosureStoreError::CorruptData("invalid room revision"))
}

async fn current_room_head_revision(
    tx: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<u64, DisclosureStoreError> {
    let rev = current_room_head_revision_raw(tx, room_id).await?;
    Ok(rev.max(1))
}

#[allow(clippy::too_many_arguments)]
async fn insert_raw_durable_event(
    tx: &mut SqliteConnection,
    room_id: &RoomId,
    seq: i64,
    entity_id: &str,
    entity_revision: u64,
    event_type: &str,
    cause_kind: &str,
    actor_principal_id: Option<&PrincipalId>,
    occurred_at: &str,
    payload: &serde_json::Value,
) -> Result<(), DisclosureStoreError> {
    let event_id_str = derive_event_id(room_id, seq, event_type, entity_id, occurred_at);
    let payload_json = serde_json::to_string(payload)
        .map_err(|_| DisclosureStoreError::CorruptData("failed to serialize event payload"))?;
    sqlx::query(
        "INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&event_id_str)
    .bind(room_id.as_str())
    .bind(seq)
    .bind(event_type)
    .bind(entity_id)
    .bind(checked_i64(
        entity_revision.max(1),
        "entity_revision overflow",
    )?)
    .bind(cause_kind)
    .bind(actor_principal_id.map(PrincipalId::as_str))
    .bind(occurred_at)
    .bind(&payload_json)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn append_privacy_durable_event(
    tx: &mut SqliteConnection,
    room_id: &RoomId,
    entity_id: &str,
    entity_revision: u64,
    event_type: &str,
    cause_kind: &str,
    actor_principal_id: Option<&PrincipalId>,
    occurred_at: &str,
    payload: &serde_json::Value,
) -> Result<i64, DisclosureStoreError> {
    ensure_room_resource_row(tx, room_id, entity_id, occurred_at).await?;
    let (_room_rev, seq) = advance_room_head_tx(tx, room_id).await?;
    let event_id_str = derive_event_id(room_id, seq, event_type, entity_id, occurred_at);
    let payload_json = serde_json::to_string(payload)
        .map_err(|_| DisclosureStoreError::CorruptData("failed to serialize event payload"))?;

    // Validate against contracts/events.yaml via tx::NewEvent before writing.
    let event_id = EventId::parse(event_id_str.clone())
        .map_err(|_| DisclosureStoreError::CorruptData("derived event_id invalid"))?;
    let _validated =
        NewEvent::new(event_id, event_type, &payload_json, occurred_at).map_err(|_| {
            DisclosureStoreError::CorruptData("privacy event failed contract validation")
        })?;

    sqlx::query(
        "INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&event_id_str)
    .bind(room_id.as_str())
    .bind(seq)
    .bind(event_type)
    .bind(entity_id)
    .bind(checked_i64(
        entity_revision.max(1),
        "entity_revision overflow",
    )?)
    .bind(cause_kind)
    .bind(actor_principal_id.map(PrincipalId::as_str))
    .bind(occurred_at)
    .bind(&payload_json)
    .execute(&mut *tx)
    .await?;
    Ok(seq)
}

type RawDurableEventRow = (
    String,
    String,
    i64,
    String,
    String,
    i64,
    String,
    Option<String>,
    String,
    String,
);

fn decode_privacy_durable_event(
    row: RawDurableEventRow,
) -> Result<PrivacyDurableEvent, DisclosureStoreError> {
    let (
        event_id,
        room_id,
        room_sequence,
        event_type,
        entity_id,
        entity_revision,
        cause_kind,
        actor_principal_id,
        occurred_at,
        payload_json,
    ) = row;
    let room_id = RoomId::parse(room_id)
        .map_err(|_| DisclosureStoreError::CorruptData("invalid durable event room_id"))?;
    let entity_id = ResourceId::parse(entity_id)
        .map_err(|_| DisclosureStoreError::CorruptData("invalid durable event entity_id"))?;
    let entity_revision = Revision::from_i64(entity_revision)
        .map_err(|_| DisclosureStoreError::CorruptData("invalid durable event entity_revision"))?;
    let actor_principal_id = actor_principal_id
        .map(PrincipalId::parse)
        .transpose()
        .map_err(|_| DisclosureStoreError::CorruptData("invalid durable event actor"))?;
    Ok(PrivacyDurableEvent {
        event_id,
        room_id,
        room_sequence,
        event_type,
        entity_id,
        entity_revision,
        cause_kind,
        actor_principal_id,
        occurred_at,
        payload_json,
    })
}

#[allow(clippy::too_many_arguments)]
async fn upsert_room_privacy_policy_row(
    tx: &mut SqliteConnection,
    room_id: &RoomId,
    policy_version: u64,
    memory_capture_mode: MemoryCaptureMode,
    memory_recall_enabled: bool,
    allow_service_invocations: bool,
    allowed_service_providers_json: &str,
    temporary_survival_notice: Option<&str>,
    updated_by_principal_id: &str,
    updated_at: &str,
) -> Result<(), DisclosureStoreError> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM room_privacy_policies WHERE room_id = ?)")
            .bind(room_id.as_str())
            .fetch_one(&mut *tx)
            .await?;
    if exists {
        sqlx::query(
            "UPDATE room_privacy_policies
             SET policy_version = ?,
                 memory_capture_mode = ?,
                 memory_recall_enabled = ?,
                 allow_service_invocations = ?,
                 allowed_service_providers_json = ?,
                 local_only_processing = 1,
                 temporary_survival_notice = ?,
                 updated_by_principal_id = ?,
                 updated_at = ?
             WHERE room_id = ?",
        )
        .bind(checked_i64(policy_version, "policy_version overflow")?)
        .bind(memory_capture_mode.as_str())
        .bind(if memory_recall_enabled { 1_i64 } else { 0_i64 })
        .bind(if allow_service_invocations {
            1_i64
        } else {
            0_i64
        })
        .bind(allowed_service_providers_json)
        .bind(temporary_survival_notice)
        .bind(updated_by_principal_id)
        .bind(updated_at)
        .bind(room_id.as_str())
        .execute(&mut *tx)
        .await?;
    } else {
        sqlx::query(
            "INSERT INTO room_privacy_policies (
                 room_id, policy_version, memory_capture_mode, memory_recall_enabled,
                 allow_service_invocations, allowed_service_providers_json,
                 default_disclosure_requires_approval, local_only_processing,
                 paid_ai_disabled_in_v1, temporary_survival_notice,
                 updated_by_principal_id, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, 1, 1, 1, ?, ?, ?)",
        )
        .bind(room_id.as_str())
        .bind(checked_i64(policy_version, "policy_version overflow")?)
        .bind(memory_capture_mode.as_str())
        .bind(if memory_recall_enabled { 1_i64 } else { 0_i64 })
        .bind(if allow_service_invocations {
            1_i64
        } else {
            0_i64
        })
        .bind(allowed_service_providers_json)
        .bind(temporary_survival_notice)
        .bind(updated_by_principal_id)
        .bind(updated_at)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

async fn load_committed_event(
    pool: &SqlitePool,
    room_id: &RoomId,
    seq: i64,
) -> Result<PrivacyDurableEvent, DisclosureStoreError> {
    let row: Option<RawDurableEventRow> = sqlx::query_as(
        "SELECT event_id, room_id, room_sequence, event_type, entity_id,
                entity_revision, cause_kind, actor_principal_id, occurred_at, payload_json
         FROM durable_events
         WHERE room_id = ? AND room_sequence = ?",
    )
    .bind(room_id.as_str())
    .bind(seq)
    .fetch_optional(pool)
    .await?;
    let row = row.ok_or(DisclosureStoreError::CorruptData(
        "committed privacy event missing",
    ))?;
    decode_privacy_durable_event(row)
}

async fn load_idempotency_record(
    tx: &mut SqliteConnection,
    principal_id: &PrincipalId,
    operation: &str,
    key: &IdempotencyKey,
) -> Result<Option<(Vec<u8>, String, i64)>, DisclosureStoreError> {
    let row: Option<(Vec<u8>, String, i64)> = sqlx::query_as(
        "SELECT request_fingerprint, room_id, last_event_sequence
         FROM idempotency_records
         WHERE principal_id = ? AND operation = ? AND idempotency_key = ?",
    )
    .bind(principal_id.as_str())
    .bind(operation)
    .bind(key.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    Ok(row)
}

#[allow(clippy::too_many_arguments)]
async fn record_idempotency(
    tx: &mut SqliteConnection,
    principal_id: &PrincipalId,
    room_id: &RoomId,
    operation: &str,
    key: &IdempotencyKey,
    fingerprint: &[u8; 32],
    resource_id: &str,
    room_revision: u64,
    entity_revision: u64,
    event_seq: i64,
    created_at: &str,
) -> Result<(), DisclosureStoreError> {
    sqlx::query(
        "INSERT INTO idempotency_records (
             principal_id, room_id, operation, idempotency_key, request_fingerprint,
             resource_id, room_revision, entity_revision,
             first_event_sequence, last_event_sequence, created_at
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(principal_id.as_str())
    .bind(room_id.as_str())
    .bind(operation)
    .bind(key.as_str())
    .bind(fingerprint.as_slice())
    .bind(resource_id)
    .bind(checked_i64(room_revision.max(1), "room_revision overflow")?)
    .bind(checked_i64(
        entity_revision.max(1),
        "entity_revision overflow",
    )?)
    .bind(event_seq.max(1))
    .bind(event_seq.max(1))
    .bind(created_at)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

fn fingerprint_atomic_promotion(room_id: &RoomId, req: &AtomicPromotionRequest) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:room_promote_atomic:v1\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update([
        u8::from(req.confirm_promotion),
        u8::from(req.enable_durable_memory),
    ]);
    hasher.update(req.expected_revision.to_be_bytes());
    hasher.update((req.retained_content_ids.len() as u64).to_be_bytes());
    for id in &req.retained_content_ids {
        hasher.update((id.len() as u64).to_be_bytes());
        hasher.update(id.as_bytes());
    }
    match req.retained_memory_scope.as_deref() {
        Some(scope) => {
            hasher.update([1_u8]);
            hasher.update((scope.len() as u64).to_be_bytes());
            hasher.update(scope.as_bytes());
        }
        None => hasher.update([0_u8]),
    }
    hasher.update(req.audience_scope.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(req.retention_policy.as_str().as_bytes());
    hasher.finalize().into()
}

fn fingerprint_decide_disclosure(disclosure_id: &str, req: &DecideDisclosureRequest) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:disclosure_decide:v1\0");
    hasher.update(disclosure_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(req.decision.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(req.expected_revision.get().to_be_bytes());
    hasher.update(b"\0");
    hasher.update(req.expected_content_sha256.as_bytes());
    hasher.update(b"\0");
    hasher.update(req.expected_destination_room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(req.expected_audience_scope.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(req.expected_policy_version.to_be_bytes());
    hasher.update(b"\0");
    hasher.update([u8::from(req.acknowledge_non_recallable.unwrap_or(false))]);
    hasher.update(b"\0");
    if let Some(note) = req.note.as_deref() {
        hasher.update(note.as_bytes());
    }
    hasher.finalize().into()
}

fn fingerprint_room_privacy_update(
    room_id: &RoomId,
    req: &UpdateRoomPrivacyPolicyRequest,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:room_privacy_update:v1\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(req.expected_policy_version.to_be_bytes());
    hasher.update(b"\0");
    hasher.update(req.memory_capture_mode.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update([u8::from(req.memory_recall_enabled)]);
    hasher.update([u8::from(req.allow_service_invocations)]);
    for provider in &req.allowed_service_providers {
        hasher.update(b"\0");
        hasher.update(provider.as_str().as_bytes());
    }
    hasher.update(b"\0");
    hasher.update([u8::from(req.local_only_processing.unwrap_or(true))]);
    hasher.finalize().into()
}

fn default_local_dest() -> ProcessingDestinationWire {
    ProcessingDestinationWire {
        kind: "local".to_owned(),
        endpoint_id: Some("local_anvil".to_owned()),
        destination_id: None,
        provider_id: None,
    }
}

fn validate_local_processing_destination(
    dest: &ProcessingDestinationWire,
) -> Result<(), DisclosureStoreError> {
    if dest.kind != "local" {
        return Err(DisclosureStoreError::Validation(
            DisclosureValidationError {
                field: "processing_destination",
                code: "local_only_required",
                detail: "only local processing destinations are permitted in v1",
            },
        ));
    }
    let Some(endpoint_id) = dest.endpoint_id.as_deref() else {
        return Err(DisclosureStoreError::Validation(
            DisclosureValidationError {
                field: "processing_destination.endpoint_id",
                code: "missing_endpoint_id",
                detail: "local processing destination requires endpoint_id",
            },
        ));
    };
    if endpoint_id.is_empty()
        || endpoint_id.len() > MAX_IDENTIFIER_LEN
        || dest.destination_id.is_some()
        || dest.provider_id.is_some()
    {
        return Err(DisclosureStoreError::Validation(
            DisclosureValidationError {
                field: "processing_destination",
                code: "invalid_destination",
                detail: "local processing destination must set endpoint_id only",
            },
        ));
    }
    Ok(())
}

fn validate_prefixed_identifier(
    value: &str,
    field: &'static str,
) -> Result<(), DisclosureStoreError> {
    let bytes = value.as_bytes();
    let Some(underscore) = value.find('_') else {
        return Err(DisclosureStoreError::Validation(
            DisclosureValidationError {
                field,
                code: "invalid_identifier",
                detail: "identifier must match ^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
            },
        ));
    };
    let valid_len = (3..=MAX_IDENTIFIER_LEN).contains(&bytes.len());
    let valid_prefix = underscore >= 1
        && bytes[0].is_ascii_lowercase()
        && bytes[1..underscore]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let suffix = &bytes[underscore + 1..];
    let valid_suffix = !suffix.is_empty()
        && (suffix[0].is_ascii_lowercase() || suffix[0].is_ascii_digit())
        && suffix.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        });
    if !(valid_len && valid_prefix && valid_suffix) {
        return Err(DisclosureStoreError::Validation(
            DisclosureValidationError {
                field,
                code: "invalid_identifier",
                detail: "identifier must match ^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
            },
        ));
    }
    Ok(())
}

fn validate_display_name(value: &str) -> Result<(), DisclosureStoreError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || value.chars().count() > MAX_DISPLAY_NAME_LEN || value.contains('\0') {
        return Err(DisclosureStoreError::Validation(
            DisclosureValidationError {
                field: "requester_display_name",
                code: "invalid_length",
                detail: "requester_display_name must be non-blank and at most 120 characters",
            },
        ));
    }
    Ok(())
}

fn validate_summary(value: &str) -> Result<(), DisclosureStoreError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || value.chars().count() > MAX_SUMMARY_LEN || value.contains('\0') {
        return Err(DisclosureStoreError::Validation(
            DisclosureValidationError {
                field: "proposed_summary",
                code: "invalid_length",
                detail: "proposed_summary must be non-blank and at most 4000 characters",
            },
        ));
    }
    Ok(())
}

fn validate_notice(value: &str, field: &'static str) -> Result<(), DisclosureStoreError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || value.chars().count() > MAX_NOTICE_LEN || value.contains('\0') {
        return Err(DisclosureStoreError::Validation(
            DisclosureValidationError {
                field,
                code: "invalid_length",
                detail: "notice must be non-blank and at most 300 characters",
            },
        ));
    }
    let _ = MAX_INVALIDATION_REASON_LEN;
    Ok(())
}

fn validate_sha256_hex(value: &str, field: &'static str) -> Result<(), DisclosureStoreError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(DisclosureStoreError::Validation(
            DisclosureValidationError {
                field,
                code: "invalid_sha256",
                detail: "digest must be a 64-character lowercase hexadecimal SHA-256 string",
            },
        ));
    }
    Ok(())
}

fn validate_utc_timestamp(
    value: &str,
    field: &'static str,
) -> Result<DateTime<Utc>, DisclosureStoreError> {
    if !value.ends_with('Z') || value.len() < 20 {
        return Err(DisclosureStoreError::Validation(
            DisclosureValidationError {
                field,
                code: "invalid_timestamp",
                detail: "timestamp must be an RFC 3339 UTC timestamp ending in Z",
            },
        ));
    }
    DateTime::parse_from_rfc3339(value)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| {
            DisclosureStoreError::Validation(DisclosureValidationError {
                field,
                code: "invalid_timestamp",
                detail: "timestamp must be a valid RFC 3339 UTC timestamp ending in Z",
            })
        })
}

fn parse_offset_cursor(raw: &str) -> Result<usize, DisclosureStoreError> {
    let Some(rest) = raw.strip_prefix("off_") else {
        return Err(DisclosureStoreError::Validation(
            DisclosureValidationError {
                field: "cursor",
                code: "invalid_cursor",
                detail: "cursor format is invalid",
            },
        ));
    };
    rest.parse::<usize>().map_err(|_| {
        DisclosureStoreError::Validation(DisclosureValidationError {
            field: "cursor",
            code: "invalid_cursor",
            detail: "cursor format is invalid",
        })
    })
}

fn derive_event_id(
    room_id: &RoomId,
    seq: i64,
    event_type: &str,
    entity_id: &str,
    occurred_at: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:privacy_event:v1\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(seq.to_be_bytes());
    hasher.update(b"\0");
    hasher.update(event_type.as_bytes());
    hasher.update(b"\0");
    hasher.update(entity_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(occurred_at.as_bytes());
    let digest = hasher.finalize();
    format!("evt_{}", encode_hex(&digest[..12]))
}

fn derive_promotion_confirmation_id(
    room_id: &RoomId,
    owner_id: &PrincipalId,
    policy_version: u64,
    confirmed_at: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:room_promotion_confirm:v1\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(owner_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(policy_version.to_be_bytes());
    hasher.update(b"\0");
    hasher.update(confirmed_at.as_bytes());
    let digest = hasher.finalize();
    format!("prm_{}", encode_hex(&digest[..12]))
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn deny_direct(
    mode: PolicyMode,
    reason: PolicyDenialReason,
    surface: ProtectedSurface,
    operation: OperationKind,
    principal_id: Option<PrincipalId>,
    acting_bot_id: Option<terminalq_domain::bot::BotId>,
    room_id: Option<RoomId>,
    originating_execution: Option<terminalq_domain::bot_run::BotRunId>,
    object_id: Option<ResourceId>,
    policy_revision: Revision,
    timestamp_epoch_ms: u64,
) -> DisclosureStoreError {
    DisclosureStoreError::Unauthorized(Box::new(PolicyDenial::new(
        reason,
        PolicyAuditRecord {
            outcome: PolicyOutcome::Deny,
            reason: Some(reason),
            mode,
            surface,
            operation,
            principal_id,
            acting_bot_id,
            room_id,
            originating_execution,
            object_id,
            destination_kind: None,
            policy_revision,
            timestamp_epoch_ms,
        },
    )))
}
