//! Four-scope persistent memory store, bot `"Remember this?"` suggestions,
//! SQLite FTS5 authorized-before-ranking retrieval, atomic recall auditing and
//! visibility-safe citation projection (`terminalq-04-memory-services:T408`).
//!
//! Enforces R009, R010, R011, R012 and D002/D004/D009:
//! - Distinct from conversation history and transient `run_local` context.
//! - Reuses `terminalq_domain::memory` invariants and v6 SQLite triggers to
//!   prevent bots from creating confirmed memories, upgrading `inferred` to
//!   `confirmed`, or promoting private scopes (`user_private`/`user_bot`) into
//!   shared room scopes (`room_shared`/`room_bot`).
//! - Authorizes every candidate memory through `PolicyService` strictly before
//!   isolated SQLite FTS5 BM25 ranking so excluded, expired, superseded,
//!   deleted and unauthorized memories neither surface nor influence rank
//!   order.
//! - Atomically records append-only `memory_recall_audit` rows and increments
//!   `recall_count` for authorized recalls, and projects expandable
//!   `MemoryCitationWire` objects for authorized readers versus opaque
//!   `restricted`/`deleted` references for restricted readers.

#![forbid(unsafe_code)]

use crate::disclosures::{
    DisclosureStore, MemoryCaptureMode as StoreCaptureMode, PrivacyDurableEvent,
};
use crate::service_bindings::PrivacyConflictCode;
use crate::tx::NewEvent;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::collections::BTreeMap;
use std::fmt;
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{EventId, Revision};
use terminalq_domain::memory::{
    BotInferredMemoryRequest, ExplicitMemorySaveRequest, MAX_CITATION_EXCERPT_LEN,
    MAX_CITATION_LABEL_LEN, MemoryCaptureMethod, MemoryCaptureMode, MemoryCitationId,
    MemoryCitationProjection, MemoryConfidence, MemoryConfirmationStatus, MemoryCorrectionRequest,
    MemoryError, MemoryId, MemoryItem, MemoryItemSpec, MemoryLifecycleStatus, MemoryRecallContext,
    MemoryScope, MemorySuggestion, MemorySuggestionId, MemorySuggestionProposal,
    MemorySuggestionStatus, MemoryVersion, MemoryVisibility, RESTRICTED_CITATION_LABEL,
    RESTRICTED_CITATION_REASON, RoomMemoryCapturePolicy, ScopePromotionRequest,
    SuggestionAcceptanceRequest, authorize_memory_recall, project_memory_citation,
};
use terminalq_domain::policy::{
    OperationKind, PolicyAuditRecord, PolicyDenial, PolicyDenialReason, PolicyMode, PolicyOutcome,
    PolicyService, PrincipalRole, ProtectedSurface, ResolvedCaller, RoomPolicyContext,
};
use terminalq_domain::room::{ResourceId, Room, RoomId};
use terminalq_domain::room_policy::RoomKind;

const MAX_IDENTIFIER_LEN: usize = 128;
const MAX_SEARCH_QUERY_CHARS: usize = 200;
const DEFAULT_LIST_LIMIT: usize = 50;
const MAX_LIST_LIMIT: usize = 100;
const DEFAULT_BACKUP_RETENTION_DAYS: u32 = 14;
const DEFAULT_PURGE_TARGET_SECONDS: u32 = 3600;
const DEFAULT_BACKUP_RETENTION_NOTICE: &str = "Encrypted backups roll off within 14 days and restore reconciles against the deletion journal so forgotten memories cannot return.";

/// Neutral label returned when a referenced memory has been forgotten or removed.
pub const DELETED_CITATION_LABEL: &str = "Deleted memory";

/// Neutral redaction reason returned when a referenced memory has been forgotten or removed.
pub const DELETED_CITATION_REASON: &str = "Referenced memory has been forgotten or removed";

const EVENT_MEMORY_UPDATED: &str = "memory.updated";

const DELETION_SURFACES: [&str; 7] = [
    "primary_store",
    "fts5_index",
    "embeddings",
    "summaries",
    "caches",
    "derived_artifacts",
    "replay_payloads",
];

fn initial_revision() -> Revision {
    Revision::new(1).expect("revision 1 is valid")
}

fn checked_i64(value: u64, context: &'static str) -> Result<i64, MemoryStoreError> {
    i64::try_from(value).map_err(|_| MemoryStoreError::CorruptData(context))
}

fn non_neg_u64(value: i64, context: &'static str) -> Result<u64, MemoryStoreError> {
    u64::try_from(value).map_err(|_| MemoryStoreError::CorruptData(context))
}

// ============================================================================
// Wire-compatible records matching contracts/openapi.yaml
// ============================================================================

/// Wire-compatible persistent memory item matching `components.schemas.MemoryItem`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryItemRecord {
    pub memory_id: String,
    pub owner_principal_id: String,
    pub subject: String,
    pub content: String,
    pub scope: String,
    pub visibility: String,
    pub author_principal_id: String,
    pub origin_evidence_ref: Option<String>,
    pub capture_method: String,
    pub confidence: f64,
    pub confirmation_status: String,
    pub status: String,
    pub excluded_from_recall: bool,
    pub version: u32,
    pub revision: u64,
    pub policy_version: u64,
    pub supersedes_memory_id: Option<String>,
    pub superseded_by_memory_id: Option<String>,
    pub room_id: Option<String>,
    pub bot_id: Option<String>,
    pub recall_count: u64,
    pub expires_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Wire-compatible paginated list matching `components.schemas.MemoryList`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryListRecord {
    pub principal_id: String,
    pub items: Vec<MemoryItemRecord>,
    pub policy_version: u64,
    pub next_cursor: Option<String>,
    pub total: u64,
}

/// Wire-compatible correction result matching `components.schemas.MemoryCorrectionResult`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryCorrectionResultRecord {
    pub superseded_memory: MemoryItemRecord,
    pub current_memory: MemoryItemRecord,
    pub corrected_at: String,
}

/// Wire-compatible bot suggestion matching `components.schemas.MemorySuggestion`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemorySuggestionRecord {
    pub suggestion_id: String,
    pub owner_principal_id: String,
    pub proposing_bot_id: String,
    pub proposing_bot_display_name: String,
    pub room_id: Option<String>,
    pub source_run_id: String,
    pub origin_evidence_ref: Option<String>,
    pub proposed_subject: String,
    pub proposed_content: String,
    pub proposed_scope: String,
    pub confidence: f64,
    pub status: String,
    pub revision: u64,
    pub created_memory_id: Option<String>,
    pub expires_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Wire-compatible suggestion list matching `components.schemas.MemorySuggestionList`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemorySuggestionListRecord {
    pub principal_id: String,
    pub items: Vec<MemorySuggestionRecord>,
    pub pending_count: u64,
    pub next_cursor: Option<String>,
    pub total: u64,
}

/// Wire-compatible suggestion decision result matching `components.schemas.MemorySuggestionDecisionResult`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemorySuggestionDecisionResultRecord {
    pub suggestion: MemorySuggestionRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_memory: Option<MemoryItemRecord>,
    pub decided_at: String,
}

/// Wire-compatible per-surface deletion progress matching `components.schemas.DeletionSurfaceProgress`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletionSurfaceProgressRecord {
    pub surface: String,
    pub status: String,
    pub updated_at: String,
}

/// Wire-compatible forgetting receipt matching `components.schemas.MemoryForgetResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryForgetResultRecord {
    pub memory_id: String,
    pub deletion_id: String,
    pub status: String,
    pub immediately_unavailable: bool,
    pub conversation_history_unaffected: bool,
    pub backup_retention_days: u32,
    pub backup_retention_notice: String,
    pub surfaces: Vec<DeletionSurfaceProgressRecord>,
    pub requested_at: String,
}

/// Wire-compatible visibility-safe citation matching `components.schemas.MemoryCitation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryCitationWire {
    pub citation_id: String,
    pub memory_id: String,
    pub visibility: String,
    pub version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_principal_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_evidence_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmation_status: Option<String>,
    pub display_label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redacted_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded_at: Option<String>,
    pub recalled_at: String,
}

/// Append-only recall audit row persisted in `memory_recall_audit` (R012).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRecallAuditRecord {
    pub recall_id: String,
    pub memory_id: String,
    pub owner_principal_id: String,
    pub memory_version: u32,
    pub consuming_bot_id: Option<String>,
    pub execution_id: Option<String>,
    pub room_id: Option<String>,
    pub authorization_outcome: String,
    pub policy_version: u64,
    pub recalled_at: String,
}

/// Authorized recalled memory paired with its BM25 score, audit record and expandable citation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecalledMemoryItem {
    pub memory: MemoryItemRecord,
    pub bm25_score: f64,
    pub citation: MemoryCitationWire,
    pub audit: MemoryRecallAuditRecord,
}

/// Outcome of an atomic authorized-before-ranking FTS5 memory recall operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryRecallOutcome {
    pub items: Vec<RecalledMemoryItem>,
    pub denied_audit_count: usize,
    pub policy_version: u64,
}

/// Outcome of creating or updating a persistent memory item.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryMutationOutcome {
    pub memory: MemoryItemRecord,
    pub event: Option<PrivacyDurableEvent>,
}

/// Outcome of a non-destructive memory correction.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryCorrectionOutcome {
    pub result: MemoryCorrectionResultRecord,
    pub events: Vec<PrivacyDurableEvent>,
}

/// Outcome of immediately forgetting a persistent memory item.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryForgetOutcome {
    pub result: MemoryForgetResultRecord,
    pub owner_policy_version: u64,
    pub owner_revocation_epoch: u64,
    pub event: Option<PrivacyDurableEvent>,
}

/// Outcome of accepting or dismissing a bot memory suggestion.
#[derive(Debug, Clone, PartialEq)]
pub struct SuggestionDecisionOutcome {
    pub result: MemorySuggestionDecisionResultRecord,
    pub event: Option<PrivacyDurableEvent>,
}

// ============================================================================
// Commands, filters & controlled errors
// ============================================================================

/// Request to create a version-1 persistent memory item.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateMemoryRequest {
    pub memory_id: Option<String>,
    pub subject: String,
    pub content: String,
    pub scope: MemoryScope,
    pub room_id: Option<RoomId>,
    pub bot_id: Option<BotId>,
    pub visibility: Option<MemoryVisibility>,
    pub origin_evidence_ref: Option<ResourceId>,
    pub capture_method: Option<MemoryCaptureMethod>,
    pub confidence: Option<f64>,
    pub expires_at: Option<String>,
    pub allow_bot_inferred_opt_in: bool,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Filter for listing or FTS5-searching authorized four-scope memories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListMemoriesFilter {
    pub scope: Option<MemoryScope>,
    pub room_id: Option<RoomId>,
    pub bot_id: Option<BotId>,
    pub confirmation_status: Option<MemoryConfirmationStatus>,
    pub include_excluded: bool,
    pub include_superseded: bool,
    pub query: Option<String>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Request to update recall exclusion, expiry, confirmation status or scope on a memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateMemoryRequest {
    pub expected_revision: Revision,
    pub excluded_from_recall: Option<bool>,
    pub expires_at: Option<Option<String>>,
    pub scope: Option<MemoryScope>,
    pub room_id: Option<Option<RoomId>>,
    pub bot_id: Option<Option<BotId>>,
    pub visibility: Option<MemoryVisibility>,
    pub confirmation_status: Option<MemoryConfirmationStatus>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Request to create a superseding corrected version (`version + 1`) of a memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrectMemoryRequest {
    pub new_memory_id: Option<String>,
    pub expected_revision: Revision,
    pub corrected_subject: Option<String>,
    pub corrected_content: String,
    pub origin_evidence_ref: Option<ResourceId>,
    pub expires_at: Option<String>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Request to immediately forget a memory and create tracked cross-surface deletion progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetMemoryRequest {
    pub expected_revision: Option<Revision>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Request for a specialist bot to propose a pending `"Remember this?"` suggestion.
#[derive(Debug, Clone, PartialEq)]
pub struct ProposeSuggestionRequest {
    pub suggestion_id: Option<String>,
    pub owner_principal_id: PrincipalId,
    pub proposing_bot_display_name: String,
    pub origin_evidence_ref: ResourceId,
    pub proposed_subject: String,
    pub proposed_content: String,
    pub proposed_scope: MemoryScope,
    pub proposed_room_id: Option<RoomId>,
    pub proposed_bot_id: Option<BotId>,
    pub confidence: f64,
    pub expires_at: Option<String>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Filter for listing owner-scoped bot memory suggestions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListSuggestionsFilter {
    pub status: Option<MemorySuggestionStatus>,
    pub room_id: Option<RoomId>,
    pub bot_id: Option<BotId>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Explicit owner decision on a bot memory suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemorySuggestionDecisionKind {
    Accept,
    Dismiss,
}

impl MemorySuggestionDecisionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Dismiss => "dismiss",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, MemoryStoreError> {
        match raw {
            "accept" => Ok(Self::Accept),
            "dismiss" => Ok(Self::Dismiss),
            _ => Err(MemoryStoreError::Validation(MemoryValidationError {
                field: "decision",
                code: "invalid_enum",
                detail: "decision must be accept or dismiss",
            })),
        }
    }
}

/// Request to accept or dismiss a pending bot memory suggestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecideSuggestionRequest {
    pub decision: MemorySuggestionDecisionKind,
    pub expected_revision: Revision,
    pub override_scope: Option<MemoryScope>,
    pub override_subject: Option<String>,
    pub override_content: Option<String>,
    pub expires_at: Option<String>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Request for authorized-before-ranking SQLite FTS5 memory recall with atomic audit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRecallRequest {
    pub query: String,
    pub room_id: Option<RoomId>,
    pub scope: Option<MemoryScope>,
    pub limit: Option<usize>,
    pub execution_id: Option<BotRunId>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Structured field-level validation failure (maps to HTTP `400 ValidationProblem`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryValidationError {
    pub field: &'static str,
    pub code: &'static str,
    pub detail: &'static str,
}

/// Controlled failures returned by [`MemoryStore`].
#[derive(Debug)]
pub enum MemoryStoreError {
    Validation(MemoryValidationError),
    Unauthorized(Box<PolicyDenial>),
    Conflict {
        code: PrivacyConflictCode,
        detail: &'static str,
    },
    NotFound,
    RoomNotFound,
    Storage(sqlx::Error),
    CorruptData(&'static str),
}

impl fmt::Display for MemoryStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(err) => {
                write!(
                    f,
                    "validation error on {} ({}): {}",
                    err.field, err.code, err.detail
                )
            }
            Self::Unauthorized(denial) => write!(f, "unauthorized memory operation: {denial}"),
            Self::Conflict { code, detail } => {
                write!(f, "memory conflict ({}): {detail}", code.as_str())
            }
            Self::NotFound => f.write_str("memory resource not found"),
            Self::RoomNotFound => f.write_str("room not found"),
            Self::Storage(err) => write!(f, "memory store SQLite error: {err}"),
            Self::CorruptData(detail) => write!(f, "corrupt memory store state: {detail}"),
        }
    }
}

impl std::error::Error for MemoryStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(err) => Some(err),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for MemoryStoreError {
    fn from(err: sqlx::Error) -> Self {
        Self::Storage(err)
    }
}

// ============================================================================
// Enum parsers matching contracts/openapi.yaml
// ============================================================================

pub fn parse_memory_scope(raw: &str) -> Result<MemoryScope, MemoryStoreError> {
    match raw {
        "user_private" => Ok(MemoryScope::UserPrivate),
        "user_bot" => Ok(MemoryScope::UserBot),
        "room_shared" => Ok(MemoryScope::RoomShared),
        "room_bot" => Ok(MemoryScope::RoomBot),
        _ => Err(MemoryStoreError::Validation(MemoryValidationError {
            field: "scope",
            code: "invalid_enum",
            detail: "scope must be user_private, user_bot, room_shared or room_bot",
        })),
    }
}

pub fn parse_memory_visibility(raw: &str) -> Result<MemoryVisibility, MemoryStoreError> {
    match raw {
        "owner_private" => Ok(MemoryVisibility::OwnerPrivate),
        "room_shared" => Ok(MemoryVisibility::RoomShared),
        "restricted" => Ok(MemoryVisibility::Restricted),
        "deleted" => Ok(MemoryVisibility::Deleted),
        _ => Err(MemoryStoreError::Validation(MemoryValidationError {
            field: "visibility",
            code: "invalid_enum",
            detail: "visibility must be owner_private, room_shared, restricted or deleted",
        })),
    }
}

pub fn parse_memory_capture_method(raw: &str) -> Result<MemoryCaptureMethod, MemoryStoreError> {
    match raw {
        "explicit_user_save" => Ok(MemoryCaptureMethod::ExplicitUserSave),
        "accepted_bot_suggestion" => Ok(MemoryCaptureMethod::AcceptedBotSuggestion),
        "user_correction" => Ok(MemoryCaptureMethod::UserCorrection),
        "bot_inferred" => Ok(MemoryCaptureMethod::BotInferred),
        _ => Err(MemoryStoreError::Validation(MemoryValidationError {
            field: "capture_method",
            code: "invalid_enum",
            detail: "capture_method must be explicit_user_save, accepted_bot_suggestion, user_correction or bot_inferred",
        })),
    }
}

pub fn parse_memory_confirmation_status(
    raw: &str,
) -> Result<MemoryConfirmationStatus, MemoryStoreError> {
    match raw {
        "confirmed" => Ok(MemoryConfirmationStatus::Confirmed),
        "inferred" => Ok(MemoryConfirmationStatus::Inferred),
        _ => Err(MemoryStoreError::Validation(MemoryValidationError {
            field: "confirmation_status",
            code: "invalid_enum",
            detail: "confirmation_status must be confirmed or inferred",
        })),
    }
}

pub fn parse_memory_lifecycle_status(raw: &str) -> Result<MemoryLifecycleStatus, MemoryStoreError> {
    match raw {
        "active" => Ok(MemoryLifecycleStatus::Active),
        "superseded" => Ok(MemoryLifecycleStatus::Superseded),
        "excluded" => Ok(MemoryLifecycleStatus::Excluded),
        "forgetting" => Ok(MemoryLifecycleStatus::Forgetting),
        "forgotten" => Ok(MemoryLifecycleStatus::Forgotten),
        _ => Err(MemoryStoreError::Validation(MemoryValidationError {
            field: "status",
            code: "invalid_enum",
            detail: "status must be active, superseded, excluded, forgetting or forgotten",
        })),
    }
}

pub fn parse_suggestion_status(raw: &str) -> Result<MemorySuggestionStatus, MemoryStoreError> {
    match raw {
        "pending" => Ok(MemorySuggestionStatus::Pending),
        "accepted" => Ok(MemorySuggestionStatus::Accepted),
        "dismissed" => Ok(MemorySuggestionStatus::Dismissed),
        "expired" => Ok(MemorySuggestionStatus::Expired),
        _ => Err(MemoryStoreError::Validation(MemoryValidationError {
            field: "status",
            code: "invalid_enum",
            detail: "status must be pending, accepted, dismissed or expired",
        })),
    }
}

// ============================================================================
// Durable MemoryStore
// ============================================================================

/// Durable SQLite store for four-scope memories, bot suggestions, FTS5
/// authorized-before-ranking retrieval, atomic recall audit and visibility-safe
/// citation projections.
#[derive(Debug, Clone)]
pub struct MemoryStore {
    pool: SqlitePool,
    policy: PolicyService,
}

impl MemoryStore {
    pub fn new(pool: SqlitePool, mode: PolicyMode) -> Self {
        Self {
            pool,
            policy: PolicyService::new(mode),
        }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub const fn policy(&self) -> PolicyService {
        self.policy
    }

    pub const fn mode(&self) -> PolicyMode {
        self.policy.mode()
    }

    /// Creates a version-1 persistent memory item (explicit owner save or
    /// policy-permitted bot inference).
    pub async fn create_memory(
        &self,
        caller: &ResolvedCaller,
        req: CreateMemoryRequest,
    ) -> Result<MemoryMutationOutcome, MemoryStoreError> {
        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        let now_iso = format_utc(now_dt);
        let created_ms = datetime_to_epoch_ms(now_dt);

        let expires_dt = match req.expires_at.as_deref() {
            Some(raw) => Some(validate_utc_timestamp(raw, "expires_at")?),
            None => None,
        };
        let expires_iso = expires_dt.map(format_utc);
        let expires_ms = expires_dt.map(datetime_to_epoch_ms);

        let confidence = MemoryConfidence::new(req.confidence.unwrap_or(1.0)).map_err(|_| {
            MemoryStoreError::Validation(MemoryValidationError {
                field: "confidence",
                code: "out_of_range",
                detail: "confidence must be a finite number between 0.0 and 1.0",
            })
        })?;

        let memory_id_str = match req.memory_id.as_deref() {
            Some(explicit) => {
                validate_prefixed_identifier(explicit, "memory_id")?;
                explicit.to_owned()
            }
            None => derive_memory_id(
                caller.initiating_user_id().as_str(),
                req.scope,
                &req.subject,
                &req.content,
                &now_iso,
            ),
        };
        let memory_id = MemoryId::parse(&memory_id_str).map_err(|_| {
            MemoryStoreError::Validation(MemoryValidationError {
                field: "memory_id",
                code: "invalid_identifier",
                detail: "memory_id must be a valid contract identifier",
            })
        })?;

        let mut tx = begin_immediate(&self.pool).await?;

        let owner_id = caller.initiating_user_id().clone();
        let owner_policy_version =
            current_owner_policy_version(&mut tx, &owner_id, &now_iso).await?;
        let policy_rev = Revision::new(owner_policy_version)
            .map_err(|_| MemoryStoreError::CorruptData("invalid policy_version"))?;

        // Ensure room exists, is not expired, caller is a member, and load room capture policy.
        let room_capture_policy = if let Some(ref target_room_id) = req.room_id {
            let loaded = load_room_context_and_policy(
                &mut tx,
                target_room_id,
                now_dt,
                req.allow_bot_inferred_opt_in,
            )
            .await?;
            let Some(loaded) = loaded else {
                return Err(MemoryStoreError::RoomNotFound);
            };
            if loaded.expired {
                return Err(MemoryStoreError::Conflict {
                    code: PrivacyConflictCode::PolicyChanged,
                    detail: "temporary room has expired and cannot accept durable memories",
                });
            }
            if !loaded.room_context.room().has_member(&owner_id) {
                return Err(deny_direct(
                    self.mode(),
                    PolicyDenialReason::RoomMembershipDenied,
                    ProtectedSurface::Memory,
                    OperationKind::Write,
                    Some(owner_id),
                    caller.bot_attribution().map(|a| a.acting_bot_id().clone()),
                    Some(target_room_id.clone()),
                    caller
                        .bot_attribution()
                        .map(|a| a.originating_execution().clone()),
                    Some(memory_id.to_resource_id()),
                    policy_rev,
                    req.timestamp_epoch_ms,
                ));
            }
            Some(loaded.capture_policy)
        } else if let Some(attr) = caller.bot_attribution() {
            let loaded = load_room_context_and_policy(
                &mut tx,
                attr.room_id(),
                now_dt,
                req.allow_bot_inferred_opt_in,
            )
            .await?;
            loaded.filter(|l| !l.expired).map(|l| l.capture_policy)
        } else {
            None
        };

        let item = match caller.identity() {
            terminalq_domain::policy::CallerIdentity::Human { .. } => {
                if let Some(method) = req.capture_method {
                    if method != MemoryCaptureMethod::ExplicitUserSave {
                        return Err(MemoryStoreError::Validation(MemoryValidationError {
                            field: "capture_method",
                            code: "invalid_capture_method",
                            detail: "explicit human memory creation only permits explicit_user_save",
                        }));
                    }
                }
                MemoryItem::create_explicit_save(
                    caller.identity(),
                    ExplicitMemorySaveRequest {
                        memory_id: memory_id.clone(),
                        subject: req.subject,
                        content: req.content,
                        scope: req.scope,
                        room_id: req.room_id.clone(),
                        bot_id: req.bot_id.clone(),
                        visibility: req.visibility,
                        origin_evidence_ref: req.origin_evidence_ref.clone(),
                        confidence,
                        policy_version: policy_rev,
                        created_at: created_ms,
                        expires_at: expires_ms,
                    },
                    room_capture_policy.as_ref(),
                )
                .map_err(|err| {
                    map_memory_error(
                        err,
                        self.mode(),
                        caller,
                        Some(&memory_id),
                        policy_rev,
                        req.timestamp_epoch_ms,
                    )
                })?
            }
            terminalq_domain::policy::CallerIdentity::Bot(_) => {
                if req.capture_method != Some(MemoryCaptureMethod::BotInferred) {
                    return Err(deny_direct(
                        self.mode(),
                        PolicyDenialReason::BotMutationDenied,
                        ProtectedSurface::Memory,
                        OperationKind::Write,
                        Some(owner_id),
                        caller.bot_attribution().map(|a| a.acting_bot_id().clone()),
                        req.room_id.clone(),
                        caller
                            .bot_attribution()
                            .map(|a| a.originating_execution().clone()),
                        Some(memory_id.to_resource_id()),
                        policy_rev,
                        req.timestamp_epoch_ms,
                    ));
                }
                let origin_ref =
                    req.origin_evidence_ref
                        .clone()
                        .ok_or(MemoryStoreError::Validation(MemoryValidationError {
                            field: "origin_evidence_ref",
                            code: "missing_required",
                            detail: "bot-inferred memories require origin_evidence_ref",
                        }))?;
                let policy_ref = room_capture_policy.as_ref().ok_or_else(|| {
                    deny_direct(
                        self.mode(),
                        PolicyDenialReason::RoomMembershipDenied,
                        ProtectedSurface::Memory,
                        OperationKind::Write,
                        Some(owner_id.clone()),
                        caller.bot_attribution().map(|a| a.acting_bot_id().clone()),
                        req.room_id.clone(),
                        caller
                            .bot_attribution()
                            .map(|a| a.originating_execution().clone()),
                        Some(memory_id.to_resource_id()),
                        policy_rev,
                        req.timestamp_epoch_ms,
                    )
                })?;
                MemoryItem::create_bot_inferred(
                    caller.identity(),
                    BotInferredMemoryRequest {
                        memory_id: memory_id.clone(),
                        owner_principal_id: owner_id.clone(),
                        subject: req.subject,
                        content: req.content,
                        scope: req.scope,
                        room_id: req.room_id.clone(),
                        bot_id: req.bot_id.clone(),
                        origin_evidence_ref: origin_ref,
                        confidence,
                        policy_version: policy_rev,
                        created_at: created_ms,
                        expires_at: expires_ms,
                    },
                    policy_ref,
                )
                .map_err(|err| {
                    map_memory_error(
                        err,
                        self.mode(),
                        caller,
                        Some(&memory_id),
                        policy_rev,
                        req.timestamp_epoch_ms,
                    )
                })?
            }
        };

        // Ensure unique memory_id if auto-derived or reject duplicate explicit ID.
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memories WHERE memory_id = ?)")
                .bind(item.memory_id().as_str())
                .fetch_one(&mut *tx)
                .await?;
        let final_memory_id = if exists {
            if req.memory_id.is_some() {
                return Err(MemoryStoreError::Conflict {
                    code: PrivacyConflictCode::ConflictingIdempotencyKey,
                    detail: "memory_id already exists",
                });
            }
            allocate_unique_memory_id(&mut tx, item.memory_id().as_str(), &now_iso).await?
        } else {
            item.memory_id().as_str().to_owned()
        };

        let updated_by = item.author_principal_id().as_str();
        insert_memory_row(
            &mut tx,
            &final_memory_id,
            &item,
            expires_iso.as_deref(),
            &now_iso,
            &now_iso,
            updated_by,
        )
        .await?;

        let record = load_memory_record_by_id(&mut tx, &final_memory_id)
            .await?
            .ok_or(MemoryStoreError::CorruptData("inserted memory row missing"))?;

        let event_seq = if let Some(room_id) = item.room_id() {
            let seq = append_memory_updated_event(
                &mut tx,
                room_id,
                &record,
                Some(item.author_principal_id()),
                &now_iso,
            )
            .await?;
            Some((room_id.clone(), seq))
        } else {
            None
        };

        tx.commit().await?;

        let event = match event_seq {
            Some((room_id, seq)) => {
                Some(load_committed_event(&self.pool, self.mode(), &room_id, seq).await?)
            }
            None => None,
        };

        Ok(MemoryMutationOutcome {
            memory: record,
            event,
        })
    }

    /// Inspects a single authorized memory item by identifier.
    ///
    /// Forgotten/deleted items fail closed with [`MemoryStoreError::NotFound`]
    /// and unauthorized items fail closed with [`MemoryStoreError::Unauthorized`]
    /// without identifying previews.
    pub async fn get_memory(
        &self,
        caller: &ResolvedCaller,
        memory_id: &str,
        now: &str,
        timestamp_epoch_ms: u64,
    ) -> Result<MemoryItemRecord, MemoryStoreError> {
        validate_prefixed_identifier(memory_id, "memory_id")?;
        let now_dt = validate_utc_timestamp(now, "now")?;
        let mut conn = self.pool.acquire().await?;

        let Some(row) = load_memory_row_by_id(&mut conn, memory_id).await? else {
            return Err(MemoryStoreError::NotFound);
        };
        if matches!(row.status.as_str(), "forgetting" | "forgotten") || row.visibility == "deleted"
        {
            return Err(MemoryStoreError::NotFound);
        }

        let item = hydrate_memory_item(&row)?;
        let owner_policy_version =
            current_owner_policy_version(&mut conn, item.owner_principal_id(), &format_utc(now_dt))
                .await?;
        let policy_rev = Revision::new(owner_policy_version)
            .map_err(|_| MemoryStoreError::CorruptData("invalid policy_version"))?;

        let is_owner_human = caller.bot_attribution().is_none()
            && caller.initiating_user_id() == item.owner_principal_id();

        // Owner can inspect their own active, excluded or superseded memories.
        // Peers and bots must satisfy PolicyService + recallability checks.
        if !is_owner_human {
            let room_bundle = match item.room_id() {
                Some(room_id) => {
                    let loaded =
                        load_room_context_and_policy(&mut conn, room_id, now_dt, false).await?;
                    match loaded {
                        Some(bundle) if !bundle.expired => Some(bundle),
                        _ => None,
                    }
                }
                None => None,
            };
            let effective_policy_rev = room_bundle
                .as_ref()
                .map(|b| b.capture_policy.policy_version())
                .unwrap_or(policy_rev);
            let ctx = MemoryRecallContext {
                room_context: room_bundle.as_ref().map(|b| &b.room_context),
                room_capture_policy: room_bundle.as_ref().map(|b| &b.capture_policy),
                policy_version: effective_policy_rev,
                now_epoch_ms: timestamp_epoch_ms,
            };
            let decision = authorize_memory_recall(&self.policy, caller, &item, ctx);
            if decision.outcome != PolicyOutcome::Allow {
                return Err(deny_direct(
                    self.mode(),
                    decision
                        .denial_reason
                        .unwrap_or(PolicyDenialReason::CrossPrincipalAccessDenied),
                    ProtectedSurface::Memory,
                    OperationKind::Read,
                    Some(caller.initiating_user_id().clone()),
                    caller.bot_attribution().map(|a| a.acting_bot_id().clone()),
                    item.room_id().cloned(),
                    caller
                        .bot_attribution()
                        .map(|a| a.originating_execution().clone()),
                    Some(item.memory_id().to_resource_id()),
                    policy_rev,
                    timestamp_epoch_ms,
                ));
            }
        }

        Ok(row.into_record())
    }

    /// Lists or FTS5-searches authorized four-scope memories.
    ///
    /// Strictly evaluates `PolicyService` authorization before SQLite FTS5 BM25
    /// ranking so excluded, expired, superseded, deleted and unauthorized rows
    /// neither surface nor distort BM25 scores or rank order.
    pub async fn list_memories(
        &self,
        caller: &ResolvedCaller,
        filter: ListMemoriesFilter,
    ) -> Result<MemoryListRecord, MemoryStoreError> {
        let now_dt = validate_utc_timestamp(&filter.now, "now")?;
        let now_ms = datetime_to_epoch_ms(now_dt);
        let now_iso = format_utc(now_dt);

        let limit = match filter.limit {
            Some(n) if (1..=MAX_LIST_LIMIT).contains(&n) => n,
            Some(_) => {
                return Err(MemoryStoreError::Validation(MemoryValidationError {
                    field: "limit",
                    code: "out_of_range",
                    detail: "limit must be between 1 and 100",
                }));
            }
            None => DEFAULT_LIST_LIMIT,
        };
        let offset = match filter.cursor.as_deref() {
            Some(raw) => parse_offset_cursor(raw)?,
            None => 0,
        };

        let fts_expr = match filter.query.as_deref() {
            Some(raw) => {
                let trimmed = raw.trim();
                let chars = trimmed.chars().count();
                if chars == 0 || chars > MAX_SEARCH_QUERY_CHARS {
                    return Err(MemoryStoreError::Validation(MemoryValidationError {
                        field: "q",
                        code: "invalid_length",
                        detail: "search query q must be 1 to 200 non-blank characters",
                    }));
                }
                match build_fts5_match_expression(trimmed) {
                    Some(expr) => Some(expr),
                    None => {
                        let mut conn = self.pool.acquire().await?;
                        let policy_version = current_owner_policy_version(
                            &mut conn,
                            caller.initiating_user_id(),
                            &now_iso,
                        )
                        .await?;
                        return Ok(MemoryListRecord {
                            principal_id: caller.initiating_user_id().as_str().to_owned(),
                            items: Vec::new(),
                            policy_version,
                            next_cursor: None,
                            total: 0,
                        });
                    }
                }
            }
            None => None,
        };

        let mut conn = self.pool.acquire().await?;
        let owner_policy_version =
            current_owner_policy_version(&mut conn, caller.initiating_user_id(), &now_iso).await?;
        let policy_rev = Revision::new(owner_policy_version)
            .map_err(|_| MemoryStoreError::CorruptData("invalid policy_version"))?;

        // Step 1: Fetch caller-scoped candidate rows (pure set membership when FTS5 `q` is set;
        // zero BM25 computation happens on the shared `memories_fts` table).
        let candidates = load_memory_candidates(
            &mut conn,
            caller,
            fts_expr.as_deref(),
            &filter,
            filter.include_superseded,
        )
        .await?;

        // Step 2: Strict pre-ranking authorization via PolicyService and domain invariants.
        let mut room_cache: BTreeMap<String, Option<LoadedRoomBundle>> = BTreeMap::new();
        let mut authorized: Vec<MemoryRow> = Vec::new();
        for row in candidates {
            if matches!(row.status.as_str(), "forgetting" | "forgotten")
                || row.visibility == "deleted"
            {
                continue;
            }
            let item = hydrate_memory_item(&row)?;
            if item.is_expired_at(now_ms) {
                continue;
            }

            let is_owner_human = caller.bot_attribution().is_none()
                && caller.initiating_user_id() == item.owner_principal_id();

            let allowed = match item.status() {
                MemoryLifecycleStatus::Excluded => filter.include_excluded && is_owner_human,
                MemoryLifecycleStatus::Superseded => {
                    if !filter.include_superseded {
                        false
                    } else if is_owner_human {
                        true
                    } else {
                        let room_bundle = get_cached_room_bundle(
                            &mut conn,
                            &mut room_cache,
                            item.room_id(),
                            now_dt,
                        )
                        .await?;
                        let protected = item.to_protected_object();
                        let effective_policy_rev = room_bundle
                            .as_ref()
                            .map(|b| b.capture_policy.policy_version())
                            .unwrap_or(policy_rev);
                        self.policy
                            .authorize_object_access(
                                caller,
                                &protected,
                                room_bundle.as_ref().map(|b| &b.room_context),
                                OperationKind::Read,
                                effective_policy_rev,
                                filter.timestamp_epoch_ms,
                            )
                            .is_ok()
                    }
                }
                MemoryLifecycleStatus::Active => {
                    if item.excluded_from_recall() {
                        filter.include_excluded && is_owner_human
                    } else {
                        let room_bundle = get_cached_room_bundle(
                            &mut conn,
                            &mut room_cache,
                            item.room_id(),
                            now_dt,
                        )
                        .await?;
                        let effective_policy_rev = room_bundle
                            .as_ref()
                            .map(|b| b.capture_policy.policy_version())
                            .unwrap_or(policy_rev);
                        let ctx = MemoryRecallContext {
                            room_context: room_bundle.as_ref().map(|b| &b.room_context),
                            room_capture_policy: room_bundle.as_ref().map(|b| &b.capture_policy),
                            policy_version: effective_policy_rev,
                            now_epoch_ms: now_ms,
                        };
                        let decision = authorize_memory_recall(&self.policy, caller, &item, ctx);
                        if decision.outcome == PolicyOutcome::Allow {
                            true
                        } else if is_owner_human && item.room_id().is_some() {
                            // Owner can still inspect their own room-scoped memory in the inspector
                            // when recall is disabled in that room (if no FTS recall-only conflict)
                            // provided the room still exists, is not expired, and owner is a member.
                            room_bundle.as_ref().is_some_and(|b| {
                                b.room_context.room().has_member(item.owner_principal_id())
                                    && filter.query.is_none()
                            })
                        } else {
                            false
                        }
                    }
                }
                MemoryLifecycleStatus::Forgetting | MemoryLifecycleStatus::Forgotten => false,
            };

            if allowed {
                authorized.push(row);
            }
        }

        // Step 3: Isolated FTS5 BM25 ranking strictly over authorized rows.
        let ordered: Vec<MemoryItemRecord> = if let Some(ref expr) = fts_expr {
            let ranked =
                rank_authorized_rows_with_isolated_fts5(&mut conn, &authorized, expr).await?;
            ranked
                .into_iter()
                .map(|(row, _)| row.into_record())
                .collect()
        } else {
            authorized.sort_by(|a, b| {
                b.updated_at
                    .cmp(&a.updated_at)
                    .then_with(|| a.memory_id.cmp(&b.memory_id))
            });
            authorized.into_iter().map(MemoryRow::into_record).collect()
        };

        let total = ordered.len() as u64;
        let end = offset.saturating_add(limit).min(ordered.len());
        let page = if offset < ordered.len() {
            ordered[offset..end].to_vec()
        } else {
            Vec::new()
        };
        let next_cursor = if end < ordered.len() {
            Some(format!("off_{end}"))
        } else {
            None
        };

        Ok(MemoryListRecord {
            principal_id: caller.initiating_user_id().as_str().to_owned(),
            items: page,
            policy_version: owner_policy_version,
            next_cursor,
            total,
        })
    }

    /// Updates recall exclusion, expiry, confirmation status or scope on an
    /// existing memory item.
    ///
    /// Bots are unconditionally rejected from upgrading `inferred` to
    /// `confirmed` or promoting private memory into shared scopes (enforced in
    /// both domain logic and v6 SQLite triggers).
    pub async fn update_memory(
        &self,
        caller: &ResolvedCaller,
        memory_id: &str,
        req: UpdateMemoryRequest,
    ) -> Result<MemoryMutationOutcome, MemoryStoreError> {
        validate_prefixed_identifier(memory_id, "memory_id")?;
        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        let now_iso = format_utc(now_dt);
        let updated_ms = datetime_to_epoch_ms(now_dt);

        if req.excluded_from_recall.is_none()
            && req.expires_at.is_none()
            && req.scope.is_none()
            && req.room_id.is_none()
            && req.bot_id.is_none()
            && req.visibility.is_none()
            && req.confirmation_status.is_none()
        {
            return Err(MemoryStoreError::Validation(MemoryValidationError {
                field: "$body",
                code: "empty_update",
                detail: "at least one mutable memory field must be provided",
            }));
        }

        let mut tx = begin_immediate(&self.pool).await?;
        let Some(row) = load_memory_row_by_id(&mut tx, memory_id).await? else {
            return Err(MemoryStoreError::NotFound);
        };
        if matches!(row.status.as_str(), "forgetting" | "forgotten") || row.visibility == "deleted"
        {
            return Err(MemoryStoreError::NotFound);
        }

        let current_item = hydrate_memory_item(&row)?;
        let owner_policy_version =
            current_owner_policy_version(&mut tx, current_item.owner_principal_id(), &now_iso)
                .await?;
        let policy_rev = Revision::new(owner_policy_version)
            .map_err(|_| MemoryStoreError::CorruptData("invalid policy_version"))?;

        // Bots cannot mutate memory lifecycle, confirmation status or scope.
        if caller.bot_attribution().is_some()
            || caller.initiating_user_id() != current_item.owner_principal_id()
        {
            return Err(deny_direct(
                self.mode(),
                PolicyDenialReason::CrossPrincipalAccessDenied,
                ProtectedSurface::Memory,
                OperationKind::Write,
                Some(caller.initiating_user_id().clone()),
                caller.bot_attribution().map(|a| a.acting_bot_id().clone()),
                current_item.room_id().cloned(),
                caller
                    .bot_attribution()
                    .map(|a| a.originating_execution().clone()),
                Some(current_item.memory_id().to_resource_id()),
                policy_rev,
                req.timestamp_epoch_ms,
            ));
        }

        if current_item.revision() != req.expected_revision {
            return Err(MemoryStoreError::Conflict {
                code: PrivacyConflictCode::StaleRevision,
                detail: "memory revision is stale",
            });
        }

        let mut working = current_item.clone();
        let mut working_expires_iso = row.expires_at.clone();

        // 1. Confirmation status upgrade (`inferred` -> `confirmed`).
        if let Some(target_conf) = req.confirmation_status {
            match (working.confirmation_status(), target_conf) {
                (MemoryConfirmationStatus::Inferred, MemoryConfirmationStatus::Confirmed) => {
                    working = working
                        .confirm_inferred(caller.identity(), working.revision(), updated_ms)
                        .map_err(|err| {
                            map_memory_error(
                                err,
                                self.mode(),
                                caller,
                                Some(current_item.memory_id()),
                                policy_rev,
                                req.timestamp_epoch_ms,
                            )
                        })?;
                }
                (MemoryConfirmationStatus::Confirmed, MemoryConfirmationStatus::Confirmed) => {}
                (_, MemoryConfirmationStatus::Inferred) => {
                    return Err(MemoryStoreError::Validation(MemoryValidationError {
                        field: "confirmation_status",
                        code: "invalid_transition",
                        detail: "confirmed memory cannot be downgraded to inferred",
                    }));
                }
            }
        }

        // 2. Scope / room / bot / visibility transition (explicit owner decision).
        let scope_changed = req.scope.is_some()
            || req.room_id.is_some()
            || req.bot_id.is_some()
            || req.visibility.is_some();
        let mut next_policy_version = owner_policy_version;
        if scope_changed {
            let target_scope = req.scope.unwrap_or(working.scope());
            let target_room_id = match req.room_id {
                Some(explicit) => explicit,
                None => {
                    if target_scope.is_shared_scope() {
                        working.room_id().cloned()
                    } else {
                        None
                    }
                }
            };
            let target_bot_id = match req.bot_id {
                Some(explicit) => explicit,
                None => {
                    if matches!(target_scope, MemoryScope::UserBot | MemoryScope::RoomBot) {
                        working.bot_id().cloned()
                    } else {
                        None
                    }
                }
            };

            let target_bundle = if let Some(ref target_room) = target_room_id {
                let loaded =
                    load_room_context_and_policy(&mut tx, target_room, now_dt, false).await?;
                let Some(loaded) = loaded else {
                    return Err(MemoryStoreError::RoomNotFound);
                };
                if loaded.expired {
                    return Err(MemoryStoreError::Conflict {
                        code: PrivacyConflictCode::PolicyChanged,
                        detail: "target temporary room has expired",
                    });
                }
                Some(loaded)
            } else {
                None
            };

            next_policy_version =
                bump_owner_policy_version(&mut tx, current_item.owner_principal_id(), &now_iso)
                    .await?;
            let next_policy_rev = Revision::new(next_policy_version)
                .map_err(|_| MemoryStoreError::CorruptData("invalid policy_version"))?;

            working = working
                .promote_scope(
                    caller.identity(),
                    ScopePromotionRequest {
                        target_scope,
                        target_room_id,
                        target_bot_id,
                        target_visibility: req.visibility,
                        expected_revision: working.revision(),
                        policy_version: next_policy_rev,
                        updated_at: updated_ms,
                        target_room_context: target_bundle.as_ref().map(|b| &b.room_context),
                        target_room_capture_policy: target_bundle
                            .as_ref()
                            .map(|b| &b.capture_policy),
                    },
                )
                .map_err(|err| {
                    map_memory_error(
                        err,
                        self.mode(),
                        caller,
                        Some(current_item.memory_id()),
                        next_policy_rev,
                        req.timestamp_epoch_ms,
                    )
                })?;
        }

        // 3. Recall exclusion toggle.
        if let Some(excluded) = req.excluded_from_recall {
            working = working
                .set_excluded_from_recall(
                    caller.identity(),
                    excluded,
                    working.revision(),
                    updated_ms,
                )
                .map_err(|err| {
                    map_memory_error(
                        err,
                        self.mode(),
                        caller,
                        Some(current_item.memory_id()),
                        policy_rev,
                        req.timestamp_epoch_ms,
                    )
                })?;
        }

        // 4. Expiry update (set or clear).
        if let Some(new_expires) = req.expires_at {
            match new_expires {
                Some(raw) => {
                    let exp_dt = validate_utc_timestamp(&raw, "expires_at")?;
                    let exp_ms = datetime_to_epoch_ms(exp_dt);
                    if exp_ms <= working.created_at() {
                        return Err(MemoryStoreError::Validation(MemoryValidationError {
                            field: "expires_at",
                            code: "invalid_timestamp",
                            detail: "expires_at must be strictly after created_at",
                        }));
                    }
                    working_expires_iso = Some(format_utc(exp_dt));
                }
                None => {
                    working_expires_iso = None;
                }
            }
        }

        // Always advance revision by exactly +1 from the persisted revision on update.
        let final_revision = current_item
            .revision()
            .checked_next()
            .map_err(|_| MemoryStoreError::CorruptData("memory revision overflow"))?;
        let final_policy_version = next_policy_version.max(current_item.policy_version().get());

        sqlx::query(
            "UPDATE memories
             SET scope = ?,
                 visibility = ?,
                 confirmation_status = ?,
                 status = ?,
                 excluded_from_recall = ?,
                 revision = ?,
                 policy_version = ?,
                 room_id = ?,
                 bot_id = ?,
                 expires_at = ?,
                 updated_at = ?,
                 updated_by_principal_id = ?
             WHERE memory_id = ? AND revision = ?",
        )
        .bind(working.scope().as_str())
        .bind(working.visibility().as_str())
        .bind(working.confirmation_status().as_str())
        .bind(working.status().as_str())
        .bind(i64::from(working.excluded_from_recall()))
        .bind(checked_i64(final_revision.get(), "revision overflow")?)
        .bind(checked_i64(
            final_policy_version,
            "policy_version overflow",
        )?)
        .bind(working.room_id().map(RoomId::as_str))
        .bind(working.bot_id().map(BotId::as_str))
        .bind(working_expires_iso.as_deref())
        .bind(&now_iso)
        .bind(caller.initiating_user_id().as_str())
        .bind(memory_id)
        .bind(checked_i64(
            current_item.revision().get(),
            "revision overflow",
        )?)
        .execute(&mut *tx)
        .await?;

        let record = load_memory_record_by_id(&mut tx, memory_id)
            .await?
            .ok_or(MemoryStoreError::CorruptData("updated memory missing"))?;

        let event_room = working
            .room_id()
            .or_else(|| current_item.room_id())
            .cloned();
        let event_seq = if let Some(ref room_id) = event_room {
            let seq = append_memory_updated_event(
                &mut tx,
                room_id,
                &record,
                Some(caller.initiating_user_id()),
                &now_iso,
            )
            .await?;
            Some(((*room_id).clone(), seq))
        } else {
            None
        };

        tx.commit().await?;

        let event = match event_seq {
            Some((room_id, seq)) => {
                Some(load_committed_event(&self.pool, self.mode(), &room_id, seq).await?)
            }
            None => None,
        };

        Ok(MemoryMutationOutcome {
            memory: record,
            event,
        })
    }

    /// Creates a non-destructive superseding version (`version + 1`) linked via
    /// `supersedes_memory_id` / `superseded_by_memory_id`.
    pub async fn correct_memory(
        &self,
        caller: &ResolvedCaller,
        memory_id: &str,
        req: CorrectMemoryRequest,
    ) -> Result<MemoryCorrectionOutcome, MemoryStoreError> {
        validate_prefixed_identifier(memory_id, "memory_id")?;
        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        let now_iso = format_utc(now_dt);
        let corrected_ms = datetime_to_epoch_ms(now_dt);

        let expires_dt = match req.expires_at.as_deref() {
            Some(raw) => Some(validate_utc_timestamp(raw, "expires_at")?),
            None => None,
        };
        let expires_iso = expires_dt.map(format_utc);
        let expires_ms = expires_dt.map(datetime_to_epoch_ms);

        let mut tx = begin_immediate(&self.pool).await?;
        let Some(row) = load_memory_row_by_id(&mut tx, memory_id).await? else {
            return Err(MemoryStoreError::NotFound);
        };
        if matches!(row.status.as_str(), "forgetting" | "forgotten") || row.visibility == "deleted"
        {
            return Err(MemoryStoreError::NotFound);
        }

        let current_item = hydrate_memory_item(&row)?;
        let owner_policy_version =
            current_owner_policy_version(&mut tx, current_item.owner_principal_id(), &now_iso)
                .await?;
        let policy_rev = Revision::new(owner_policy_version)
            .map_err(|_| MemoryStoreError::CorruptData("invalid policy_version"))?;

        if caller.bot_attribution().is_some()
            || caller.initiating_user_id() != current_item.owner_principal_id()
        {
            return Err(deny_direct(
                self.mode(),
                PolicyDenialReason::CrossPrincipalAccessDenied,
                ProtectedSurface::Memory,
                OperationKind::Write,
                Some(caller.initiating_user_id().clone()),
                caller.bot_attribution().map(|a| a.acting_bot_id().clone()),
                current_item.room_id().cloned(),
                caller
                    .bot_attribution()
                    .map(|a| a.originating_execution().clone()),
                Some(current_item.memory_id().to_resource_id()),
                policy_rev,
                req.timestamp_epoch_ms,
            ));
        }

        if current_item.status() == MemoryLifecycleStatus::Superseded
            || current_item.revision() != req.expected_revision
        {
            return Err(MemoryStoreError::Conflict {
                code: PrivacyConflictCode::StaleRevision,
                detail: "memory has already been modified or superseded",
            });
        }

        let new_id_str = match req.new_memory_id.as_deref() {
            Some(explicit) => {
                validate_prefixed_identifier(explicit, "new_memory_id")?;
                explicit.to_owned()
            }
            None => {
                let candidate = derive_memory_id(
                    current_item.owner_principal_id().as_str(),
                    current_item.scope(),
                    req.corrected_subject
                        .as_deref()
                        .unwrap_or(current_item.subject()),
                    &req.corrected_content,
                    &format!(
                        "{memory_id}:v{}:{now_iso}",
                        current_item.version().get() + 1
                    ),
                );
                allocate_unique_memory_id(&mut tx, &candidate, &now_iso).await?
            }
        };
        let new_memory_id = MemoryId::parse(&new_id_str).map_err(|_| {
            MemoryStoreError::Validation(MemoryValidationError {
                field: "memory_id",
                code: "invalid_identifier",
                detail: "derived memory_id is invalid",
            })
        })?;

        let (superseded, new_item) = current_item
            .correct(
                caller.identity(),
                MemoryCorrectionRequest {
                    new_memory_id: new_memory_id.clone(),
                    expected_revision: req.expected_revision,
                    corrected_subject: req.corrected_subject,
                    corrected_content: req.corrected_content,
                    origin_evidence_ref: req.origin_evidence_ref,
                    expires_at: expires_ms,
                    policy_version: policy_rev,
                    corrected_at: corrected_ms,
                },
            )
            .map_err(|err| {
                map_memory_error(
                    err,
                    self.mode(),
                    caller,
                    Some(current_item.memory_id()),
                    policy_rev,
                    req.timestamp_epoch_ms,
                )
            })?;

        // Insert successor first so FK `superseded_by_memory_id -> memories(memory_id)` holds.
        insert_memory_row(
            &mut tx,
            new_item.memory_id().as_str(),
            &new_item,
            expires_iso.as_deref(),
            &now_iso,
            &now_iso,
            caller.initiating_user_id().as_str(),
        )
        .await?;

        sqlx::query(
            "UPDATE memories
             SET status = ?,
                 superseded_by_memory_id = ?,
                 revision = ?,
                 updated_at = ?,
                 updated_by_principal_id = ?
             WHERE memory_id = ? AND revision = ?",
        )
        .bind(superseded.status().as_str())
        .bind(new_item.memory_id().as_str())
        .bind(checked_i64(
            superseded.revision().get(),
            "revision overflow",
        )?)
        .bind(&now_iso)
        .bind(caller.initiating_user_id().as_str())
        .bind(memory_id)
        .bind(checked_i64(
            current_item.revision().get(),
            "revision overflow",
        )?)
        .execute(&mut *tx)
        .await?;

        let superseded_record = load_memory_record_by_id(&mut tx, memory_id)
            .await?
            .ok_or(MemoryStoreError::CorruptData("superseded memory missing"))?;
        let current_record = load_memory_record_by_id(&mut tx, new_item.memory_id().as_str())
            .await?
            .ok_or(MemoryStoreError::CorruptData("corrected memory missing"))?;

        let mut committed_seqs = Vec::new();
        if let Some(room_id) = new_item.room_id() {
            let seq1 = append_memory_updated_event(
                &mut tx,
                room_id,
                &superseded_record,
                Some(caller.initiating_user_id()),
                &now_iso,
            )
            .await?;
            let seq2 = append_memory_updated_event(
                &mut tx,
                room_id,
                &current_record,
                Some(caller.initiating_user_id()),
                &now_iso,
            )
            .await?;
            committed_seqs.push((room_id.clone(), seq1));
            committed_seqs.push((room_id.clone(), seq2));
        }

        tx.commit().await?;

        let mut events = Vec::with_capacity(committed_seqs.len());
        for (room_id, seq) in committed_seqs {
            events.push(load_committed_event(&self.pool, self.mode(), &room_id, seq).await?);
        }

        Ok(MemoryCorrectionOutcome {
            result: MemoryCorrectionResultRecord {
                superseded_memory: superseded_record,
                current_memory: current_record,
                corrected_at: now_iso,
            },
            events,
        })
    }

    /// Immediately removes a memory from retrieval and FTS5, scrubs primary
    /// content, bumps revocation/policy epochs, and records content-free
    /// cross-surface deletion tracking.
    pub async fn forget_memory(
        &self,
        caller: &ResolvedCaller,
        memory_id: &str,
        req: ForgetMemoryRequest,
    ) -> Result<MemoryForgetOutcome, MemoryStoreError> {
        validate_prefixed_identifier(memory_id, "memory_id")?;
        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        let now_iso = format_utc(now_dt);
        let updated_ms = datetime_to_epoch_ms(now_dt);

        let mut tx = begin_immediate(&self.pool).await?;
        let Some(row) = load_memory_row_by_id(&mut tx, memory_id).await? else {
            return Err(MemoryStoreError::NotFound);
        };

        let current_item = hydrate_memory_item(&row)?;
        let owner_policy_version =
            current_owner_policy_version(&mut tx, current_item.owner_principal_id(), &now_iso)
                .await?;
        let policy_rev = Revision::new(owner_policy_version)
            .map_err(|_| MemoryStoreError::CorruptData("invalid policy_version"))?;

        if caller.bot_attribution().is_some()
            || caller.initiating_user_id() != current_item.owner_principal_id()
        {
            return Err(deny_direct(
                self.mode(),
                PolicyDenialReason::CrossPrincipalAccessDenied,
                ProtectedSurface::Memory,
                OperationKind::Delete,
                Some(caller.initiating_user_id().clone()),
                caller.bot_attribution().map(|a| a.acting_bot_id().clone()),
                current_item.room_id().cloned(),
                caller
                    .bot_attribution()
                    .map(|a| a.originating_execution().clone()),
                Some(current_item.memory_id().to_resource_id()),
                policy_rev,
                req.timestamp_epoch_ms,
            ));
        }

        if let Some(expected) = req.expected_revision {
            if current_item.revision() != expected {
                return Err(MemoryStoreError::Conflict {
                    code: PrivacyConflictCode::StaleRevision,
                    detail: "memory revision is stale",
                });
            }
        }
        if matches!(
            current_item.status(),
            MemoryLifecycleStatus::Forgetting | MemoryLifecycleStatus::Forgotten
        ) {
            return Err(MemoryStoreError::NotFound);
        }

        let forgotten = current_item
            .mark_forgotten(caller.identity(), current_item.revision(), updated_ms)
            .map_err(|err| {
                map_memory_error(
                    err,
                    self.mode(),
                    caller,
                    Some(current_item.memory_id()),
                    policy_rev,
                    req.timestamp_epoch_ms,
                )
            })?;

        let (next_policy_version, next_revocation_epoch) = bump_owner_policy_and_revocation_epoch(
            &mut tx,
            current_item.owner_principal_id(),
            &now_iso,
        )
        .await?;

        // Scrub primary subject/content and mark forgotten; the v6 `memories_fts_update`
        // trigger immediately removes OLD.(subject, content) from `memories_fts`.
        sqlx::query(
            "UPDATE memories
             SET subject = '[forgotten]',
                 content = '[forgotten]',
                 visibility = 'deleted',
                 status = 'forgotten',
                 excluded_from_recall = 1,
                 revision = ?,
                 policy_version = ?,
                 updated_at = ?,
                 updated_by_principal_id = ?
             WHERE memory_id = ? AND revision = ?",
        )
        .bind(checked_i64(
            forgotten.revision().get(),
            "revision overflow",
        )?)
        .bind(checked_i64(next_policy_version, "policy_version overflow")?)
        .bind(&now_iso)
        .bind(caller.initiating_user_id().as_str())
        .bind(memory_id)
        .bind(checked_i64(
            current_item.revision().get(),
            "revision overflow",
        )?)
        .execute(&mut *tx)
        .await?;

        // Record content-free deletion job + per-surface progress + dependency link.
        let target_digest = compute_sha256_hex(memory_id);
        let deletion_id = allocate_unique_deletion_id(
            &mut tx,
            current_item.owner_principal_id().as_str(),
            &target_digest,
            &now_iso,
        )
        .await?;

        sqlx::query(
            "INSERT INTO deletion_jobs (
                 deletion_id, owner_principal_id, target_kind, target_id_digest,
                 status, immediately_unavailable, conversation_history_unaffected,
                 purge_target_seconds, backup_retention_days, backup_retention_notice,
                 revision, requested_at, updated_at, completed_at
             ) VALUES (?, ?, 'saved_memory', ?, 'in_progress', 1, 1, ?, ?, ?, 1, ?, ?, NULL)",
        )
        .bind(&deletion_id)
        .bind(current_item.owner_principal_id().as_str())
        .bind(&target_digest)
        .bind(i64::from(DEFAULT_PURGE_TARGET_SECONDS))
        .bind(i64::from(DEFAULT_BACKUP_RETENTION_DAYS))
        .bind(DEFAULT_BACKUP_RETENTION_NOTICE)
        .bind(&now_iso)
        .bind(&now_iso)
        .execute(&mut *tx)
        .await?;

        let mut surfaces = Vec::with_capacity(DELETION_SURFACES.len());
        for surface in DELETION_SURFACES {
            let status = match surface {
                "primary_store" | "fts5_index" => "purged",
                "embeddings" => "not_applicable",
                _ => "pending",
            };
            sqlx::query(
                "INSERT INTO deletion_surface_progress (deletion_id, surface, status, updated_at)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(&deletion_id)
            .bind(surface)
            .bind(status)
            .bind(&now_iso)
            .execute(&mut *tx)
            .await?;
            surfaces.push(DeletionSurfaceProgressRecord {
                surface: surface.to_owned(),
                status: status.to_owned(),
                updated_at: now_iso.clone(),
            });
        }

        sqlx::query(
            "INSERT OR IGNORE INTO deletion_dependency_links (
                 source_kind, source_id_digest, derivative_surface, derivative_ref, created_at
             ) VALUES ('saved_memory', ?, 'fts5_index', 'memories_fts', ?)",
        )
        .bind(&target_digest)
        .bind(&now_iso)
        .execute(&mut *tx)
        .await?;

        let forgotten_record = load_memory_record_by_id(&mut tx, memory_id)
            .await?
            .ok_or(MemoryStoreError::CorruptData("forgotten memory missing"))?;

        let event_seq = if let Some(room_id) = current_item.room_id() {
            let seq = append_memory_updated_event(
                &mut tx,
                room_id,
                &forgotten_record,
                Some(caller.initiating_user_id()),
                &now_iso,
            )
            .await?;
            Some((room_id.clone(), seq))
        } else {
            None
        };

        tx.commit().await?;

        let event = match event_seq {
            Some((room_id, seq)) => {
                Some(load_committed_event(&self.pool, self.mode(), &room_id, seq).await?)
            }
            None => None,
        };

        Ok(MemoryForgetOutcome {
            result: MemoryForgetResultRecord {
                memory_id: memory_id.to_owned(),
                deletion_id,
                status: "in_progress".to_owned(),
                immediately_unavailable: true,
                conversation_history_unaffected: true,
                backup_retention_days: DEFAULT_BACKUP_RETENTION_DAYS,
                backup_retention_notice: DEFAULT_BACKUP_RETENTION_NOTICE.to_owned(),
                surfaces,
                requested_at: now_iso,
            },
            owner_policy_version: next_policy_version,
            owner_revocation_epoch: next_revocation_epoch,
            event,
        })
    }

    // ========================================================================
    // Bot "Remember this?" suggestions
    // ========================================================================

    /// Persists a bot-proposed `"Remember this?"` memory suggestion awaiting
    /// explicit owner acceptance or dismissal.
    pub async fn propose_suggestion(
        &self,
        caller: &ResolvedCaller,
        req: ProposeSuggestionRequest,
    ) -> Result<MemorySuggestionRecord, MemoryStoreError> {
        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        let now_iso = format_utc(now_dt);
        let created_ms = datetime_to_epoch_ms(now_dt);

        let expires_dt = match req.expires_at.as_deref() {
            Some(raw) => Some(validate_utc_timestamp(raw, "expires_at")?),
            None => None,
        };
        let expires_iso = expires_dt.map(format_utc);
        let expires_ms = expires_dt.map(datetime_to_epoch_ms);

        let confidence = MemoryConfidence::new(req.confidence).map_err(|_| {
            MemoryStoreError::Validation(MemoryValidationError {
                field: "confidence",
                code: "out_of_range",
                detail: "confidence must be a finite number between 0.0 and 1.0",
            })
        })?;

        let Some(bot_attr) = caller.bot_attribution() else {
            return Err(deny_direct(
                self.mode(),
                PolicyDenialReason::BotGrantRequired,
                ProtectedSurface::Memory,
                OperationKind::Write,
                Some(caller.initiating_user_id().clone()),
                None,
                req.proposed_room_id.clone(),
                None,
                None,
                initial_revision(),
                req.timestamp_epoch_ms,
            ));
        };

        let mut tx = begin_immediate(&self.pool).await?;
        let loaded =
            load_room_context_and_policy(&mut tx, bot_attr.room_id(), now_dt, false).await?;
        let Some(loaded) = loaded else {
            return Err(MemoryStoreError::RoomNotFound);
        };
        if loaded.expired {
            return Err(MemoryStoreError::Conflict {
                code: PrivacyConflictCode::PolicyChanged,
                detail: "temporary room has expired",
            });
        }

        let suggestion_id_str = match req.suggestion_id.as_deref() {
            Some(explicit) => {
                validate_prefixed_identifier(explicit, "suggestion_id")?;
                explicit.to_owned()
            }
            None => {
                let candidate = derive_suggestion_id(
                    req.owner_principal_id.as_str(),
                    bot_attr.acting_bot_id().as_str(),
                    bot_attr.originating_execution().as_str(),
                    &req.proposed_subject,
                    &now_iso,
                );
                allocate_unique_suggestion_id(&mut tx, &candidate, &now_iso).await?
            }
        };
        let suggestion_id = MemorySuggestionId::parse(&suggestion_id_str).map_err(|_| {
            MemoryStoreError::Validation(MemoryValidationError {
                field: "suggestion_id",
                code: "invalid_identifier",
                detail: "suggestion_id must be a valid contract identifier",
            })
        })?;

        let suggestion = MemorySuggestion::propose(
            caller.identity(),
            MemorySuggestionProposal {
                suggestion_id,
                owner_principal_id: req.owner_principal_id.clone(),
                proposing_bot_display_name: req.proposing_bot_display_name,
                origin_evidence_ref: req.origin_evidence_ref,
                proposed_subject: req.proposed_subject,
                proposed_content: req.proposed_content,
                proposed_scope: req.proposed_scope,
                proposed_room_id: req.proposed_room_id,
                proposed_bot_id: req.proposed_bot_id,
                confidence,
                created_at: created_ms,
                expires_at: expires_ms,
            },
            &loaded.capture_policy,
        )
        .map_err(|err| {
            map_memory_error(
                err,
                self.mode(),
                caller,
                None,
                loaded.capture_policy.policy_version(),
                req.timestamp_epoch_ms,
            )
        })?;

        sqlx::query(
            "INSERT INTO memory_suggestions (
                 suggestion_id, owner_principal_id, proposing_bot_id,
                 proposing_bot_display_name, room_id, source_run_id,
                 origin_evidence_ref, proposed_subject, proposed_content,
                 proposed_scope, confidence, status, revision,
                 created_memory_id, decided_by_principal_id,
                 expires_at, created_at, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', 1, NULL, NULL, ?, ?, ?)",
        )
        .bind(suggestion.suggestion_id().as_str())
        .bind(suggestion.owner_principal_id().as_str())
        .bind(suggestion.proposing_bot_id().as_str())
        .bind(suggestion.proposing_bot_display_name())
        .bind(suggestion.source_room_id().as_str())
        .bind(suggestion.source_run_id().as_str())
        .bind(suggestion.origin_evidence_ref().as_str())
        .bind(suggestion.proposed_subject())
        .bind(suggestion.proposed_content())
        .bind(suggestion.proposed_scope().as_str())
        .bind(suggestion.confidence().get())
        .bind(expires_iso.as_deref())
        .bind(&now_iso)
        .bind(&now_iso)
        .execute(&mut *tx)
        .await?;

        let record = load_suggestion_record_by_id(&mut tx, suggestion.suggestion_id().as_str())
            .await?
            .ok_or(MemoryStoreError::CorruptData("inserted suggestion missing"))?;

        tx.commit().await?;
        Ok(record)
    }

    /// Lists owner-scoped bot memory suggestions.
    pub async fn list_suggestions(
        &self,
        caller: &ResolvedCaller,
        filter: ListSuggestionsFilter,
    ) -> Result<MemorySuggestionListRecord, MemoryStoreError> {
        let now_dt = validate_utc_timestamp(&filter.now, "now")?;
        if caller.bot_attribution().is_some() {
            return Err(deny_direct(
                self.mode(),
                PolicyDenialReason::CrossPrincipalAccessDenied,
                ProtectedSurface::Memory,
                OperationKind::Read,
                Some(caller.initiating_user_id().clone()),
                caller.bot_attribution().map(|a| a.acting_bot_id().clone()),
                filter.room_id,
                caller
                    .bot_attribution()
                    .map(|a| a.originating_execution().clone()),
                None,
                initial_revision(),
                filter.timestamp_epoch_ms,
            ));
        }

        let limit = match filter.limit {
            Some(n) if (1..=MAX_LIST_LIMIT).contains(&n) => n,
            Some(_) => {
                return Err(MemoryStoreError::Validation(MemoryValidationError {
                    field: "limit",
                    code: "out_of_range",
                    detail: "limit must be between 1 and 100",
                }));
            }
            None => DEFAULT_LIST_LIMIT,
        };
        let offset = match filter.cursor.as_deref() {
            Some(raw) => parse_offset_cursor(raw)?,
            None => 0,
        };

        let mut conn = self.pool.acquire().await?;
        let rows = sqlx::query(
            "SELECT suggestion_id, owner_principal_id, proposing_bot_id,
                    proposing_bot_display_name, room_id, source_run_id,
                    origin_evidence_ref, proposed_subject, proposed_content,
                    proposed_scope, confidence, status, revision,
                    created_memory_id, expires_at, created_at, updated_at
             FROM memory_suggestions
             WHERE owner_principal_id = ?
             ORDER BY updated_at DESC, suggestion_id ASC",
        )
        .bind(caller.initiating_user_id().as_str())
        .fetch_all(&mut *conn)
        .await?;

        let mut all = Vec::with_capacity(rows.len());
        let mut pending_count: u64 = 0;
        for row in rows {
            let mut rec = decode_suggestion_row(&row)?;
            if rec.status == "pending" {
                if let Some(exp) = rec.expires_at.as_deref() {
                    if let Ok(exp_dt) = validate_utc_timestamp(exp, "expires_at") {
                        if exp_dt <= now_dt {
                            rec.status = "expired".to_owned();
                        }
                    }
                }
            }
            if rec.status == "pending" {
                pending_count += 1;
            }
            if let Some(status_filter) = filter.status {
                if rec.status != status_filter.as_str() {
                    continue;
                }
            }
            if let Some(ref room_filter) = filter.room_id {
                if rec.room_id.as_deref() != Some(room_filter.as_str()) {
                    continue;
                }
            }
            if let Some(ref bot_filter) = filter.bot_id {
                if rec.proposing_bot_id != bot_filter.as_str() {
                    continue;
                }
            }
            all.push(rec);
        }

        let total = all.len() as u64;
        let end = offset.saturating_add(limit).min(all.len());
        let page = if offset < all.len() {
            all[offset..end].to_vec()
        } else {
            Vec::new()
        };
        let next_cursor = if end < all.len() {
            Some(format!("off_{end}"))
        } else {
            None
        };

        Ok(MemorySuggestionListRecord {
            principal_id: caller.initiating_user_id().as_str().to_owned(),
            items: page,
            pending_count,
            next_cursor,
            total,
        })
    }

    /// Explicitly accepts (creating a `confirmed` persistent memory) or
    /// dismisses a pending bot memory suggestion as the human owner.
    pub async fn decide_suggestion(
        &self,
        caller: &ResolvedCaller,
        suggestion_id: &str,
        req: DecideSuggestionRequest,
    ) -> Result<SuggestionDecisionOutcome, MemoryStoreError> {
        validate_prefixed_identifier(suggestion_id, "suggestion_id")?;
        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        let now_iso = format_utc(now_dt);
        let decided_ms = datetime_to_epoch_ms(now_dt);

        let expires_dt = match req.expires_at.as_deref() {
            Some(raw) => Some(validate_utc_timestamp(raw, "expires_at")?),
            None => None,
        };
        let expires_iso = expires_dt.map(format_utc);
        let expires_ms = expires_dt.map(datetime_to_epoch_ms);

        let mut tx = begin_immediate(&self.pool).await?;
        let Some(rec) = load_suggestion_record_by_id(&mut tx, suggestion_id).await? else {
            return Err(MemoryStoreError::NotFound);
        };

        let owner_id = PrincipalId::parse(&rec.owner_principal_id)
            .map_err(|_| MemoryStoreError::CorruptData("invalid suggestion owner_principal_id"))?;
        let owner_policy_version =
            current_owner_policy_version(&mut tx, &owner_id, &now_iso).await?;
        let policy_rev = Revision::new(owner_policy_version)
            .map_err(|_| MemoryStoreError::CorruptData("invalid policy_version"))?;

        // Bots and non-owner humans cannot decide suggestions.
        if caller.bot_attribution().is_some() || caller.initiating_user_id() != &owner_id {
            return Err(deny_direct(
                self.mode(),
                PolicyDenialReason::BotMutationDenied,
                ProtectedSurface::Memory,
                OperationKind::Write,
                Some(caller.initiating_user_id().clone()),
                caller.bot_attribution().map(|a| a.acting_bot_id().clone()),
                rec.room_id.as_deref().and_then(|r| RoomId::parse(r).ok()),
                caller
                    .bot_attribution()
                    .map(|a| a.originating_execution().clone()),
                None,
                policy_rev,
                req.timestamp_epoch_ms,
            ));
        }

        if rec.status != "pending" || rec.revision != req.expected_revision.get() {
            return Err(MemoryStoreError::Conflict {
                code: PrivacyConflictCode::StaleRevision,
                detail: "memory suggestion is no longer pending or revision is stale",
            });
        }

        if let Some(exp) = rec.expires_at.as_deref() {
            let exp_dt = validate_utc_timestamp(exp, "expires_at")?;
            if exp_dt <= now_dt {
                let next_rev = rec
                    .revision
                    .checked_add(1)
                    .ok_or(MemoryStoreError::CorruptData(
                        "suggestion revision overflow",
                    ))?;
                sqlx::query(
                    "UPDATE memory_suggestions
                     SET status = 'expired', revision = ?, updated_at = ?
                     WHERE suggestion_id = ? AND status = 'pending'",
                )
                .bind(checked_i64(next_rev, "revision overflow")?)
                .bind(&now_iso)
                .bind(suggestion_id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                return Err(MemoryStoreError::Conflict {
                    code: PrivacyConflictCode::ApprovalInvalidated,
                    detail: "memory suggestion expired before decision",
                });
            }
        }

        let next_rev = rec
            .revision
            .checked_add(1)
            .ok_or(MemoryStoreError::CorruptData(
                "suggestion revision overflow",
            ))?;

        match req.decision {
            MemorySuggestionDecisionKind::Dismiss => {
                sqlx::query(
                    "UPDATE memory_suggestions
                     SET status = 'dismissed',
                         decided_by_principal_id = ?,
                         revision = ?,
                         updated_at = ?
                     WHERE suggestion_id = ? AND revision = ? AND status = 'pending'",
                )
                .bind(caller.initiating_user_id().as_str())
                .bind(checked_i64(next_rev, "revision overflow")?)
                .bind(&now_iso)
                .bind(suggestion_id)
                .bind(checked_i64(rec.revision, "revision overflow")?)
                .execute(&mut *tx)
                .await?;

                let updated = load_suggestion_record_by_id(&mut tx, suggestion_id)
                    .await?
                    .ok_or(MemoryStoreError::CorruptData(
                        "dismissed suggestion missing",
                    ))?;
                tx.commit().await?;
                Ok(SuggestionDecisionOutcome {
                    result: MemorySuggestionDecisionResultRecord {
                        suggestion: updated,
                        created_memory: None,
                        decided_at: now_iso,
                    },
                    event: None,
                })
            }
            MemorySuggestionDecisionKind::Accept => {
                let proposed_scope = parse_memory_scope(&rec.proposed_scope)?;
                let target_scope = req.override_scope.unwrap_or(proposed_scope);

                let target_room_id = if target_scope.is_shared_scope() {
                    let Some(raw_room) = rec.room_id.as_deref() else {
                        return Err(MemoryStoreError::Validation(MemoryValidationError {
                            field: "override_scope",
                            code: "missing_room_context",
                            detail: "room-scoped suggestion acceptance requires an originating room",
                        }));
                    };
                    Some(
                        RoomId::parse(raw_room).map_err(|_| {
                            MemoryStoreError::CorruptData("invalid suggestion room_id")
                        })?,
                    )
                } else {
                    None
                };

                let target_bot_id =
                    if matches!(target_scope, MemoryScope::UserBot | MemoryScope::RoomBot) {
                        Some(BotId::parse(&rec.proposing_bot_id).map_err(|_| {
                            MemoryStoreError::CorruptData("invalid suggestion proposing_bot_id")
                        })?)
                    } else {
                        None
                    };

                let room_policy = if let Some(ref room_id) = target_room_id {
                    let loaded =
                        load_room_context_and_policy(&mut tx, room_id, now_dt, false).await?;
                    let Some(loaded) = loaded else {
                        return Err(MemoryStoreError::RoomNotFound);
                    };
                    if loaded.expired {
                        return Err(MemoryStoreError::Conflict {
                            code: PrivacyConflictCode::PolicyChanged,
                            detail: "originating temporary room has expired",
                        });
                    }
                    if !loaded.room_context.room().has_member(&owner_id) {
                        return Err(deny_direct(
                            self.mode(),
                            PolicyDenialReason::RoomMembershipDenied,
                            ProtectedSurface::Memory,
                            OperationKind::Write,
                            Some(owner_id.clone()),
                            None,
                            Some(room_id.clone()),
                            None,
                            None,
                            policy_rev,
                            req.timestamp_epoch_ms,
                        ));
                    }
                    if !loaded.capture_policy.allows_explicit_room_save() {
                        return Err(MemoryStoreError::Conflict {
                            code: PrivacyConflictCode::PolicyChanged,
                            detail: "room privacy policy currently disables durable memory capture",
                        });
                    }
                    Some(loaded.capture_policy)
                } else {
                    None
                };

                let subject = req
                    .override_subject
                    .unwrap_or_else(|| rec.proposed_subject.clone());
                let content = req
                    .override_content
                    .unwrap_or_else(|| rec.proposed_content.clone());
                let origin_ref = rec
                    .origin_evidence_ref
                    .as_deref()
                    .map(ResourceId::parse)
                    .transpose()
                    .map_err(|_| {
                        MemoryStoreError::CorruptData("invalid suggestion origin_evidence_ref")
                    })?;

                let candidate_mem_id = derive_memory_id(
                    owner_id.as_str(),
                    target_scope,
                    &subject,
                    &content,
                    &format!("sug:{suggestion_id}:{now_iso}"),
                );
                let final_mem_id =
                    allocate_unique_memory_id(&mut tx, &candidate_mem_id, &now_iso).await?;
                let mem_id = MemoryId::parse(&final_mem_id).map_err(|_| {
                    MemoryStoreError::CorruptData("derived accepted memory_id invalid")
                })?;

                // Validate via domain MemoryItem::from_spec (and SuggestionAcceptanceRequest invariants).
                let _acceptance_check = SuggestionAcceptanceRequest {
                    memory_id: mem_id.clone(),
                    expected_revision: req.expected_revision,
                    override_scope: req.override_scope,
                    override_room_id: target_room_id.clone(),
                    override_bot_id: target_bot_id.clone(),
                    override_subject: Some(subject.clone()),
                    override_content: Some(content.clone()),
                    expires_at: expires_ms,
                    policy_version: policy_rev,
                    decided_at: decided_ms,
                };
                let _ = room_policy;

                let created_item = MemoryItem::from_spec(MemoryItemSpec {
                    memory_id: mem_id.clone(),
                    owner_principal_id: owner_id.clone(),
                    subject,
                    content,
                    scope: target_scope,
                    room_id: target_room_id.clone(),
                    bot_id: target_bot_id.clone(),
                    visibility: target_scope.default_visibility(),
                    author_principal_id: owner_id.clone(),
                    origin_evidence_ref: origin_ref,
                    capture_method: MemoryCaptureMethod::AcceptedBotSuggestion,
                    created_at: decided_ms,
                    updated_at: decided_ms,
                    expires_at: expires_ms,
                    confidence: MemoryConfidence::certain(),
                    confirmation_status: MemoryConfirmationStatus::Confirmed,
                    status: MemoryLifecycleStatus::Active,
                    excluded_from_recall: false,
                    version: MemoryVersion::initial(),
                    revision: initial_revision(),
                    policy_version: policy_rev,
                    supersedes_memory_id: None,
                    superseded_by_memory_id: None,
                })
                .map_err(|err| {
                    map_memory_error(
                        err,
                        self.mode(),
                        caller,
                        Some(&mem_id),
                        policy_rev,
                        req.timestamp_epoch_ms,
                    )
                })?;

                insert_memory_row(
                    &mut tx,
                    created_item.memory_id().as_str(),
                    &created_item,
                    expires_iso.as_deref(),
                    &now_iso,
                    &now_iso,
                    owner_id.as_str(),
                )
                .await?;

                sqlx::query(
                    "UPDATE memory_suggestions
                     SET status = 'accepted',
                         created_memory_id = ?,
                         decided_by_principal_id = ?,
                         revision = ?,
                         updated_at = ?
                     WHERE suggestion_id = ? AND revision = ? AND status = 'pending'",
                )
                .bind(created_item.memory_id().as_str())
                .bind(owner_id.as_str())
                .bind(checked_i64(next_rev, "revision overflow")?)
                .bind(&now_iso)
                .bind(suggestion_id)
                .bind(checked_i64(rec.revision, "revision overflow")?)
                .execute(&mut *tx)
                .await?;

                let updated_suggestion = load_suggestion_record_by_id(&mut tx, suggestion_id)
                    .await?
                    .ok_or(MemoryStoreError::CorruptData("accepted suggestion missing"))?;
                let created_record =
                    load_memory_record_by_id(&mut tx, created_item.memory_id().as_str())
                        .await?
                        .ok_or(MemoryStoreError::CorruptData(
                            "accepted suggestion memory missing",
                        ))?;

                let event_seq = if let Some(ref room_id) = target_room_id {
                    let seq = append_memory_updated_event(
                        &mut tx,
                        room_id,
                        &created_record,
                        Some(&owner_id),
                        &now_iso,
                    )
                    .await?;
                    Some(((*room_id).clone(), seq))
                } else {
                    None
                };

                tx.commit().await?;

                let event = match event_seq {
                    Some((room_id, seq)) => {
                        Some(load_committed_event(&self.pool, self.mode(), &room_id, seq).await?)
                    }
                    None => None,
                };

                Ok(SuggestionDecisionOutcome {
                    result: MemorySuggestionDecisionResultRecord {
                        suggestion: updated_suggestion,
                        created_memory: Some(created_record),
                        decided_at: now_iso,
                    },
                    event,
                })
            }
        }
    }

    // ========================================================================
    // SQLite FTS5 Authorized-Before-Ranking Recall + Atomic Audit
    // ========================================================================

    /// Executes an authorized-before-ranking SQLite FTS5 recall query,
    /// atomically recording `memory_recall_audit` rows, incrementing
    /// `recall_count` for allowed recalls, and building expandable
    /// [`MemoryCitationWire`] objects.
    pub async fn recall_memories(
        &self,
        caller: &ResolvedCaller,
        req: MemoryRecallRequest,
    ) -> Result<MemoryRecallOutcome, MemoryStoreError> {
        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        let now_iso = format_utc(now_dt);
        let now_ms = datetime_to_epoch_ms(now_dt);

        let trimmed_q = req.query.trim();
        let q_chars = trimmed_q.chars().count();
        if q_chars == 0 || q_chars > MAX_SEARCH_QUERY_CHARS {
            return Err(MemoryStoreError::Validation(MemoryValidationError {
                field: "q",
                code: "invalid_length",
                detail: "recall query must be 1 to 200 non-blank characters",
            }));
        }
        let limit = match req.limit {
            Some(n) if (1..=MAX_LIST_LIMIT).contains(&n) => n,
            Some(_) => {
                return Err(MemoryStoreError::Validation(MemoryValidationError {
                    field: "limit",
                    code: "out_of_range",
                    detail: "recall limit must be between 1 and 100",
                }));
            }
            None => DEFAULT_LIST_LIMIT,
        };

        let mut tx = begin_immediate(&self.pool).await?;
        let owner_policy_version =
            current_owner_policy_version(&mut tx, caller.initiating_user_id(), &now_iso).await?;
        let policy_rev = Revision::new(owner_policy_version)
            .map_err(|_| MemoryStoreError::CorruptData("invalid policy_version"))?;

        let Some(fts_expr) = build_fts5_match_expression(trimmed_q) else {
            tx.commit().await?;
            return Ok(MemoryRecallOutcome {
                items: Vec::new(),
                denied_audit_count: 0,
                policy_version: owner_policy_version,
            });
        };

        // Step 1: Caller-scoped pure token-membership candidate lookup (NO BM25 on shared index).
        let list_filter = ListMemoriesFilter {
            scope: req.scope,
            room_id: req.room_id.clone(),
            bot_id: None,
            confirmation_status: None,
            include_excluded: true,
            include_superseded: true,
            query: Some(trimmed_q.to_owned()),
            limit: None,
            cursor: None,
            now: now_iso.clone(),
            timestamp_epoch_ms: req.timestamp_epoch_ms,
        };
        let candidates =
            load_memory_candidates(&mut tx, caller, Some(&fts_expr), &list_filter, false).await?;

        // Step 2: Strict pre-ranking PolicyService authorization.
        let consuming_bot_id = caller
            .bot_attribution()
            .map(|a| a.acting_bot_id().as_str().to_owned());
        let execution_id = req
            .execution_id
            .as_ref()
            .map(|e| e.as_str().to_owned())
            .or_else(|| {
                caller
                    .bot_attribution()
                    .map(|a| a.originating_execution().as_str().to_owned())
            });

        let mut room_cache: BTreeMap<String, Option<LoadedRoomBundle>> = BTreeMap::new();
        let mut authorized_rows: Vec<(MemoryRow, MemoryItem)> = Vec::new();
        let mut denied_audit_count = 0usize;

        for row in candidates {
            if matches!(row.status.as_str(), "forgetting" | "forgotten")
                || row.visibility == "deleted"
            {
                continue;
            }
            let item = hydrate_memory_item(&row)?;
            let room_bundle =
                get_cached_room_bundle(&mut tx, &mut room_cache, item.room_id(), now_dt).await?;
            let effective_policy_rev = room_bundle
                .as_ref()
                .map(|b| b.capture_policy.policy_version())
                .unwrap_or(policy_rev);
            let ctx = MemoryRecallContext {
                room_context: room_bundle.as_ref().map(|b| &b.room_context),
                room_capture_policy: room_bundle.as_ref().map(|b| &b.capture_policy),
                policy_version: effective_policy_rev,
                now_epoch_ms: now_ms,
            };
            let recall_record = authorize_memory_recall(&self.policy, caller, &item, ctx);
            if recall_record.outcome == PolicyOutcome::Allow {
                authorized_rows.push((row, item));
            } else {
                // Defense-in-depth: owner-scoped denials (e.g. owner-excluded,
                // expired, superseded, or same-owner bot mismatch) are audited,
                // whereas cross-owner rows only audit active-room policy denials
                // (`memory_recall_enabled == false`) and never cross-owner
                // access/membership/lifecycle/bot-scope mismatches.
                let is_owner = item.owner_principal_id() == caller.initiating_user_id();
                let is_active_room_recall_disabled = item.is_recallable_at(now_ms)
                    && room_bundle.as_ref().is_some_and(|bundle| {
                        !bundle.expired
                            && !bundle.capture_policy.memory_recall_enabled()
                            && bundle
                                .room_context
                                .role_for(caller.initiating_user_id())
                                .is_some()
                            && caller.bot_attribution().is_none_or(|attr| {
                                item.room_id() == Some(attr.room_id())
                                    && bundle.room_context.allows_bot(attr.acting_bot_id())
                                    && item
                                        .bot_id()
                                        .is_none_or(|bound| bound == attr.acting_bot_id())
                            })
                    });
                let should_audit_denial = if is_owner {
                    recall_record.denial_reason
                        != Some(PolicyDenialReason::CrossPrincipalAccessDenied)
                } else {
                    is_active_room_recall_disabled
                        && !matches!(
                            recall_record.denial_reason,
                            Some(
                                PolicyDenialReason::CrossPrincipalAccessDenied
                                    | PolicyDenialReason::RoomMembershipDenied
                                    | PolicyDenialReason::BotCrossRoomAccessDenied
                                    | PolicyDenialReason::BotGrantRequired
                                    | PolicyDenialReason::BotNotAuthorizedInRoom
                            )
                        )
                };
                if should_audit_denial {
                    let recall_id = allocate_unique_recall_id(
                        &mut tx,
                        item.memory_id().as_str(),
                        item.version().get(),
                        consuming_bot_id.as_deref(),
                        execution_id.as_deref(),
                        "denied",
                        &now_iso,
                    )
                    .await?;
                    insert_recall_audit_row(
                        &mut tx,
                        &MemoryRecallAuditRecord {
                            recall_id,
                            memory_id: item.memory_id().as_str().to_owned(),
                            owner_principal_id: item.owner_principal_id().as_str().to_owned(),
                            memory_version: item.version().get(),
                            consuming_bot_id: consuming_bot_id.clone(),
                            execution_id: execution_id.clone(),
                            room_id: req
                                .room_id
                                .as_ref()
                                .map(|r| r.as_str().to_owned())
                                .or_else(|| item.room_id().map(|r| r.as_str().to_owned())),
                            authorization_outcome: "denied".to_owned(),
                            policy_version: owner_policy_version,
                            recalled_at: now_iso.clone(),
                        },
                    )
                    .await?;
                    denied_audit_count += 1;
                }
            }
        }

        // Step 3: Isolated FTS5 BM25 ranking strictly over the authorized candidate set.
        let rows_only: Vec<MemoryRow> = authorized_rows.iter().map(|(r, _)| r.clone()).collect();
        let ranked_rows =
            rank_authorized_rows_with_isolated_fts5(&mut tx, &rows_only, &fts_expr).await?;

        let mut item_by_id: BTreeMap<String, MemoryItem> = authorized_rows
            .into_iter()
            .map(|(r, item)| (r.memory_id, item))
            .collect();

        // Step 4: Atomically record allowed recall audit rows, increment recall_count,
        // and build expandable citations for authorized readers.
        let mut recalled_items = Vec::new();
        for (mut row, bm25_score) in ranked_rows.into_iter().take(limit) {
            let item = item_by_id
                .remove(&row.memory_id)
                .ok_or(MemoryStoreError::CorruptData("ranked memory missing"))?;

            let recall_id = allocate_unique_recall_id(
                &mut tx,
                item.memory_id().as_str(),
                item.version().get(),
                consuming_bot_id.as_deref(),
                execution_id.as_deref(),
                "allowed",
                &now_iso,
            )
            .await?;

            let audit = MemoryRecallAuditRecord {
                recall_id: recall_id.clone(),
                memory_id: item.memory_id().as_str().to_owned(),
                owner_principal_id: item.owner_principal_id().as_str().to_owned(),
                memory_version: item.version().get(),
                consuming_bot_id: consuming_bot_id.clone(),
                execution_id: execution_id.clone(),
                room_id: req
                    .room_id
                    .as_ref()
                    .map(|r| r.as_str().to_owned())
                    .or_else(|| item.room_id().map(|r| r.as_str().to_owned())),
                authorization_outcome: "allowed".to_owned(),
                policy_version: owner_policy_version,
                recalled_at: now_iso.clone(),
            };
            insert_recall_audit_row(&mut tx, &audit).await?;

            sqlx::query(
                "UPDATE memories
                 SET recall_count = recall_count + 1
                 WHERE memory_id = ?",
            )
            .bind(item.memory_id().as_str())
            .execute(&mut *tx)
            .await?;
            row.recall_count = row
                .recall_count
                .checked_add(1)
                .ok_or(MemoryStoreError::CorruptData("recall_count overflow"))?;

            let citation_id_str = derive_citation_id(item.memory_id().as_str(), &recall_id);
            let citation_id = MemoryCitationId::parse(&citation_id_str)
                .map_err(|_| MemoryStoreError::CorruptData("derived citation_id invalid"))?;
            let room_bundle =
                get_cached_room_bundle(&mut tx, &mut room_cache, item.room_id(), now_dt).await?;
            let effective_policy_rev = room_bundle
                .as_ref()
                .map(|b| b.capture_policy.policy_version())
                .unwrap_or(policy_rev);
            let ctx = MemoryRecallContext {
                room_context: room_bundle.as_ref().map(|b| &b.room_context),
                room_capture_policy: room_bundle.as_ref().map(|b| &b.capture_policy),
                policy_version: effective_policy_rev,
                now_epoch_ms: now_ms,
            };
            let projected = project_memory_citation(&self.policy, caller, &item, citation_id, ctx);
            let citation = citation_projection_to_wire(projected, &row.created_at, &now_iso);

            recalled_items.push(RecalledMemoryItem {
                memory: row.into_record(),
                bm25_score,
                citation,
                audit,
            });
        }

        tx.commit().await?;

        Ok(MemoryRecallOutcome {
            items: recalled_items,
            denied_audit_count,
            policy_version: owner_policy_version,
        })
    }

    /// Lists content-free recall audit records owned by `caller`.
    pub async fn list_recall_audits(
        &self,
        caller: &ResolvedCaller,
        memory_id: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<MemoryRecallAuditRecord>, MemoryStoreError> {
        if let Some(mid) = memory_id {
            validate_prefixed_identifier(mid, "memory_id")?;
        }
        let limit = limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT);
        let mut conn = self.pool.acquire().await?;
        let rows = if let Some(mid) = memory_id {
            sqlx::query(
                "SELECT recall_id, memory_id, owner_principal_id, memory_version,
                        consuming_bot_id, execution_id, room_id, authorization_outcome,
                        policy_version, recalled_at
                 FROM memory_recall_audit
                 WHERE owner_principal_id = ? AND memory_id = ?
                 ORDER BY recalled_at DESC, recall_id DESC
                 LIMIT ?",
            )
            .bind(caller.initiating_user_id().as_str())
            .bind(mid)
            .bind(i64::try_from(limit).unwrap_or(100))
            .fetch_all(&mut *conn)
            .await?
        } else {
            sqlx::query(
                "SELECT recall_id, memory_id, owner_principal_id, memory_version,
                        consuming_bot_id, execution_id, room_id, authorization_outcome,
                        policy_version, recalled_at
                 FROM memory_recall_audit
                 WHERE owner_principal_id = ?
                 ORDER BY recalled_at DESC, recall_id DESC
                 LIMIT ?",
            )
            .bind(caller.initiating_user_id().as_str())
            .bind(i64::try_from(limit).unwrap_or(100))
            .fetch_all(&mut *conn)
            .await?
        };

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let version_i64: i64 = row.try_get("memory_version")?;
            let policy_i64: i64 = row.try_get("policy_version")?;
            out.push(MemoryRecallAuditRecord {
                recall_id: row.try_get("recall_id")?,
                memory_id: row.try_get("memory_id")?,
                owner_principal_id: row.try_get("owner_principal_id")?,
                memory_version: u32::try_from(version_i64)
                    .map_err(|_| MemoryStoreError::CorruptData("invalid memory_version"))?,
                consuming_bot_id: row.try_get("consuming_bot_id")?,
                execution_id: row.try_get("execution_id")?,
                room_id: row.try_get("room_id")?,
                authorization_outcome: row.try_get("authorization_outcome")?,
                policy_version: non_neg_u64(policy_i64, "invalid policy_version")?,
                recalled_at: row.try_get("recalled_at")?,
            });
        }
        Ok(out)
    }

    // ========================================================================
    // Visibility-safe citation projection (R012)
    // ========================================================================

    /// Projects a memory reference into an expandable [`MemoryCitationWire`]
    /// for authorized readers or an opaque `restricted`/`deleted` reference
    /// withholding private labels, subjects and excerpts for restricted readers
    /// or removed memories.
    pub async fn project_citation(
        &self,
        reader: &ResolvedCaller,
        memory_id: &str,
        citation_id: &str,
        now: &str,
        _timestamp_epoch_ms: u64,
    ) -> Result<MemoryCitationWire, MemoryStoreError> {
        validate_prefixed_identifier(memory_id, "memory_id")?;
        validate_prefixed_identifier(citation_id, "citation_id")?;
        let now_dt = validate_utc_timestamp(now, "now")?;
        let now_iso = format_utc(now_dt);
        let now_ms = datetime_to_epoch_ms(now_dt);

        let mut conn = self.pool.acquire().await?;
        let row = load_memory_row_by_id(&mut conn, memory_id).await?;
        let Some(row) = row else {
            return Ok(deleted_citation_wire(citation_id, memory_id, 1, &now_iso));
        };
        if matches!(row.status.as_str(), "forgetting" | "forgotten") || row.visibility == "deleted"
        {
            return Ok(deleted_citation_wire(
                citation_id,
                memory_id,
                row.version,
                &now_iso,
            ));
        }

        let item = hydrate_memory_item(&row)?;
        let owner_policy_version =
            current_owner_policy_version(&mut conn, item.owner_principal_id(), &now_iso).await?;
        let policy_rev = Revision::new(owner_policy_version)
            .map_err(|_| MemoryStoreError::CorruptData("invalid policy_version"))?;
        let room_bundle = match item.room_id() {
            Some(room_id) => {
                let loaded =
                    load_room_context_and_policy(&mut conn, room_id, now_dt, false).await?;
                loaded.filter(|b| !b.expired)
            }
            None => None,
        };

        let cit_id = MemoryCitationId::parse(citation_id).map_err(|_| {
            MemoryStoreError::Validation(MemoryValidationError {
                field: "citation_id",
                code: "invalid_identifier",
                detail: "citation_id must be a valid contract identifier",
            })
        })?;
        let effective_policy_rev = room_bundle
            .as_ref()
            .map(|b| b.capture_policy.policy_version())
            .unwrap_or(policy_rev);
        let ctx = MemoryRecallContext {
            room_context: room_bundle.as_ref().map(|b| &b.room_context),
            room_capture_policy: room_bundle.as_ref().map(|b| &b.capture_policy),
            policy_version: effective_policy_rev,
            now_epoch_ms: now_ms,
        };
        let projected = project_memory_citation(&self.policy, reader, &item, cit_id, ctx);
        Ok(citation_projection_to_wire(
            projected,
            &row.created_at,
            &now_iso,
        ))
    }

    /// Projects a batch of `(citation_id, memory_id)` references for a
    /// contribution, evidence item or Brief snapshot.
    pub async fn project_citations_batch(
        &self,
        reader: &ResolvedCaller,
        refs: &[(String, String)],
        now: &str,
        timestamp_epoch_ms: u64,
    ) -> Result<Vec<MemoryCitationWire>, MemoryStoreError> {
        let mut out = Vec::with_capacity(refs.len());
        for (citation_id, memory_id) in refs {
            out.push(
                self.project_citation(reader, memory_id, citation_id, now, timestamp_epoch_ms)
                    .await?,
            );
        }
        Ok(out)
    }
}

// ============================================================================
// Internal row models, isolated FTS5 BM25 ranking & SQL helpers
// ============================================================================

#[derive(Debug, Clone)]
struct MemoryRow {
    memory_rowid: i64,
    memory_id: String,
    owner_principal_id: String,
    subject: String,
    content: String,
    scope: String,
    visibility: String,
    author_principal_id: String,
    origin_evidence_ref: Option<String>,
    capture_method: String,
    confidence: f64,
    confirmation_status: String,
    status: String,
    excluded_from_recall: bool,
    version: u32,
    revision: u64,
    policy_version: u64,
    supersedes_memory_id: Option<String>,
    superseded_by_memory_id: Option<String>,
    room_id: Option<String>,
    bot_id: Option<String>,
    recall_count: u64,
    expires_at: Option<String>,
    created_at: String,
    updated_at: String,
}

impl MemoryRow {
    fn into_record(self) -> MemoryItemRecord {
        MemoryItemRecord {
            memory_id: self.memory_id,
            owner_principal_id: self.owner_principal_id,
            subject: self.subject,
            content: self.content,
            scope: self.scope,
            visibility: self.visibility,
            author_principal_id: self.author_principal_id,
            origin_evidence_ref: self.origin_evidence_ref,
            capture_method: self.capture_method,
            confidence: self.confidence,
            confirmation_status: self.confirmation_status,
            status: self.status,
            excluded_from_recall: self.excluded_from_recall,
            version: self.version,
            revision: self.revision,
            policy_version: self.policy_version,
            supersedes_memory_id: self.supersedes_memory_id,
            superseded_by_memory_id: self.superseded_by_memory_id,
            room_id: self.room_id,
            bot_id: self.bot_id,
            recall_count: self.recall_count,
            expires_at: self.expires_at,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

struct LoadedRoomBundle {
    room_context: RoomPolicyContext,
    capture_policy: RoomMemoryCapturePolicy,
    expired: bool,
}

async fn begin_immediate(
    pool: &SqlitePool,
) -> Result<sqlx::Transaction<'_, sqlx::Sqlite>, MemoryStoreError> {
    Ok(pool.begin_with("BEGIN IMMEDIATE").await?)
}

const MEMORY_CANDIDATE_COLUMNS: &str = "\
    m.memory_rowid, m.memory_id, m.owner_principal_id, m.subject, m.content, \
    m.scope, m.visibility, m.author_principal_id, m.origin_evidence_ref, \
    m.capture_method, m.confidence, m.confirmation_status, m.status, \
    m.excluded_from_recall, m.version, m.revision, m.policy_version, \
    m.supersedes_memory_id, m.superseded_by_memory_id, m.room_id, m.bot_id, \
    m.recall_count, m.expires_at, m.created_at, m.updated_at";

/// Shared SQL visibility, lifecycle, room-membership, and bot-scope predicate
/// applied to both FTS5 and non-FTS5 candidate lookups before any post-filtering
/// or denied-audit counting so cross-owner rows never leak as `denied_audit_count`
/// oracles or write victim `memory_recall_audit` rows.
const MEMORY_CANDIDATE_SCOPE_PREDICATE: &str = "\
    m.status NOT IN ('forgetting', 'forgotten')
    AND m.visibility <> 'deleted'
    AND (
        m.owner_principal_id = ?
        OR (
            m.room_id IS NOT NULL
            AND m.scope IN ('room_shared', 'room_bot')
            AND m.visibility <> 'restricted'
            AND m.excluded_from_recall = 0
            AND (m.status = 'active' OR (? = 1 AND m.status = 'superseded'))
            AND (m.expires_at IS NULL OR julianday(m.expires_at) > julianday(?))
            AND NOT EXISTS (
                SELECT 1
                FROM room_settings AS rs
                WHERE rs.room_id = m.room_id
                  AND (
                      rs.room_status = 'expired'
                      OR (
                          rs.room_kind = 'temporary'
                          AND rs.expires_at IS NOT NULL
                          AND (julianday(rs.expires_at) IS NULL OR julianday(rs.expires_at) <= julianday(?))
                      )
                  )
            )
            AND (
                ? IS NULL
                OR (
                    m.room_id = ?
                    AND (m.bot_id IS NULL OR m.bot_id = ?)
                    AND EXISTS (
                        SELECT 1
                        FROM room_members AS brm
                        JOIN principals AS bp
                          ON bp.id = brm.principal_id
                         AND bp.kind = 'bot'
                        LEFT JOIN room_member_details AS brmd
                          ON brmd.room_id = brm.room_id
                         AND brmd.principal_id = brm.principal_id
                        WHERE brm.room_id = m.room_id
                          AND brm.principal_id = ?
                          AND (brmd.status IS NULL OR brmd.status = 'active')
                    )
                )
            )
            AND (
                EXISTS (
                    SELECT 1
                    FROM rooms AS r
                    WHERE r.id = m.room_id
                      AND r.owner_principal_id = ?
                )
                OR EXISTS (
                    SELECT 1
                    FROM room_members AS rm
                    LEFT JOIN room_member_details AS rmd
                      ON rmd.room_id = rm.room_id
                     AND rmd.principal_id = rm.principal_id
                    WHERE rm.room_id = m.room_id
                      AND rm.principal_id = ?
                      AND (rmd.status IS NULL OR rmd.status = 'active')
                )
            )
        )
    )
    AND (? IS NULL OR m.scope = ?)
    AND (? IS NULL OR m.room_id = ?)
    AND (? IS NULL OR m.bot_id = ?)
    AND (? IS NULL OR m.confirmation_status = ?)";

async fn load_memory_candidates(
    conn: &mut SqliteConnection,
    caller: &ResolvedCaller,
    fts_expr: Option<&str>,
    filter: &ListMemoriesFilter,
    allow_non_owned_superseded: bool,
) -> Result<Vec<MemoryRow>, MemoryStoreError> {
    let caller_str = caller.initiating_user_id().as_str();
    let acting_bot_str = caller.bot_attribution().map(|a| a.acting_bot_id().as_str());
    let bot_room_str = caller.bot_attribution().map(|a| a.room_id().as_str());
    let scope_str = filter.scope.map(MemoryScope::as_str);
    let room_str = filter.room_id.as_ref().map(RoomId::as_str);
    let bot_str = filter.bot_id.as_ref().map(BotId::as_str);
    let conf_str = filter
        .confirmation_status
        .map(MemoryConfirmationStatus::as_str);

    // Token-membership candidate lookup only when `fts_expr` is set; NO BM25 score
    // is computed on the shared `memories_fts` table so unauthorized rows never
    // distort ranking.
    let sql = if fts_expr.is_some() {
        format!(
            "SELECT {MEMORY_CANDIDATE_COLUMNS}
             FROM memories AS m
             JOIN memories_fts AS f ON f.rowid = m.memory_rowid
             WHERE memories_fts MATCH ?
               AND {MEMORY_CANDIDATE_SCOPE_PREDICATE}
             ORDER BY m.memory_rowid ASC"
        )
    } else {
        format!(
            "SELECT {MEMORY_CANDIDATE_COLUMNS}
             FROM memories AS m
             WHERE {MEMORY_CANDIDATE_SCOPE_PREDICATE}
             ORDER BY m.updated_at DESC, m.memory_id ASC"
        )
    };

    let mut query = sqlx::query(&sql);
    if let Some(expr) = fts_expr {
        query = query.bind(expr);
    }
    let rows = query
        .bind(caller_str)
        .bind(i64::from(allow_non_owned_superseded))
        .bind(&filter.now)
        .bind(&filter.now)
        .bind(acting_bot_str)
        .bind(bot_room_str)
        .bind(acting_bot_str)
        .bind(acting_bot_str)
        .bind(caller_str)
        .bind(caller_str)
        .bind(scope_str)
        .bind(scope_str)
        .bind(room_str)
        .bind(room_str)
        .bind(bot_str)
        .bind(bot_str)
        .bind(conf_str)
        .bind(conf_str)
        .fetch_all(&mut *conn)
        .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(decode_memory_row(&row)?);
    }
    Ok(out)
}

/// Computes SQLite FTS5 `bm25()` scores inside a connection-local temporary
/// FTS5 virtual table populated exclusively with already-authorized rows.
///
/// Because `N`, `avgdl` and per-term document frequencies are computed solely
/// over the authorized rows, excluded, expired, superseded, deleted and
/// unauthorized rows have mathematically zero influence on BM25 scores or rank
/// order.
async fn rank_authorized_rows_with_isolated_fts5(
    conn: &mut SqliteConnection,
    authorized: &[MemoryRow],
    fts_expr: &str,
) -> Result<Vec<(MemoryRow, f64)>, MemoryStoreError> {
    if authorized.is_empty() {
        return Ok(Vec::new());
    }

    sqlx::query("DROP TABLE IF EXISTS temp.tq_auth_memories_fts")
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "CREATE VIRTUAL TABLE temp.tq_auth_memories_fts USING fts5(
             subject,
             content,
             tokenize='unicode61'
         )",
    )
    .execute(&mut *conn)
    .await?;

    let rank_result: Result<Vec<(i64, f64)>, sqlx::Error> = async {
        for row in authorized {
            sqlx::query(
                "INSERT INTO temp.tq_auth_memories_fts (rowid, subject, content)
                 VALUES (?, ?, ?)",
            )
            .bind(row.memory_rowid)
            .bind(&row.subject)
            .bind(&row.content)
            .execute(&mut *conn)
            .await?;
        }
        sqlx::query_as(
            "SELECT rowid, bm25(tq_auth_memories_fts, 2.0, 1.0) AS score
             FROM temp.tq_auth_memories_fts
             WHERE tq_auth_memories_fts MATCH ?
             ORDER BY score ASC, rowid ASC",
        )
        .bind(fts_expr)
        .fetch_all(&mut *conn)
        .await
    }
    .await;

    let _ = sqlx::query("DROP TABLE IF EXISTS temp.tq_auth_memories_fts")
        .execute(&mut *conn)
        .await;

    let scored = rank_result?;
    let by_rowid: BTreeMap<i64, &MemoryRow> = authorized
        .iter()
        .map(|row| (row.memory_rowid, row))
        .collect();

    let mut ranked: Vec<(MemoryRow, f64)> = Vec::with_capacity(scored.len());
    for (rowid, score) in scored {
        if let Some(row) = by_rowid.get(&rowid) {
            ranked.push(((*row).clone(), score));
        }
    }

    // Deterministic tie-breaker: BM25 ascending (more negative = stronger match),
    // then `updated_at` descending, then `memory_id` ascending.
    ranked.sort_by(|(a, sa), (b, sb)| {
        sa.total_cmp(sb)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.memory_id.cmp(&b.memory_id))
    });
    Ok(ranked)
}

async fn load_memory_row_by_id(
    conn: &mut SqliteConnection,
    memory_id: &str,
) -> Result<Option<MemoryRow>, MemoryStoreError> {
    let row = sqlx::query(
        "SELECT memory_rowid, memory_id, owner_principal_id, subject, content,
                scope, visibility, author_principal_id, origin_evidence_ref,
                capture_method, confidence, confirmation_status, status,
                excluded_from_recall, version, revision, policy_version,
                supersedes_memory_id, superseded_by_memory_id, room_id, bot_id,
                recall_count, expires_at, created_at, updated_at
         FROM memories
         WHERE memory_id = ?",
    )
    .bind(memory_id)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(decode_memory_row).transpose()
}

async fn load_memory_record_by_id(
    conn: &mut SqliteConnection,
    memory_id: &str,
) -> Result<Option<MemoryItemRecord>, MemoryStoreError> {
    Ok(load_memory_row_by_id(conn, memory_id)
        .await?
        .map(MemoryRow::into_record))
}

fn decode_memory_row(row: &sqlx::sqlite::SqliteRow) -> Result<MemoryRow, MemoryStoreError> {
    let version_i64: i64 = row.try_get("version")?;
    let revision_i64: i64 = row.try_get("revision")?;
    let policy_i64: i64 = row.try_get("policy_version")?;
    let recall_i64: i64 = row.try_get("recall_count")?;
    let excluded_i64: i64 = row.try_get("excluded_from_recall")?;
    Ok(MemoryRow {
        memory_rowid: row.try_get("memory_rowid")?,
        memory_id: row.try_get("memory_id")?,
        owner_principal_id: row.try_get("owner_principal_id")?,
        subject: row.try_get("subject")?,
        content: row.try_get("content")?,
        scope: row.try_get("scope")?,
        visibility: row.try_get("visibility")?,
        author_principal_id: row.try_get("author_principal_id")?,
        origin_evidence_ref: row.try_get("origin_evidence_ref")?,
        capture_method: row.try_get("capture_method")?,
        confidence: row.try_get("confidence")?,
        confirmation_status: row.try_get("confirmation_status")?,
        status: row.try_get("status")?,
        excluded_from_recall: excluded_i64 != 0,
        version: u32::try_from(version_i64)
            .map_err(|_| MemoryStoreError::CorruptData("invalid memory version"))?,
        revision: non_neg_u64(revision_i64, "invalid memory revision")?,
        policy_version: non_neg_u64(policy_i64, "invalid memory policy_version")?,
        supersedes_memory_id: row.try_get("supersedes_memory_id")?,
        superseded_by_memory_id: row.try_get("superseded_by_memory_id")?,
        room_id: row.try_get("room_id")?,
        bot_id: row.try_get("bot_id")?,
        recall_count: non_neg_u64(recall_i64, "invalid memory recall_count")?,
        expires_at: row.try_get("expires_at")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn hydrate_memory_item(row: &MemoryRow) -> Result<MemoryItem, MemoryStoreError> {
    let created_dt = validate_utc_timestamp(&row.created_at, "created_at")
        .map_err(|_| MemoryStoreError::CorruptData("corrupt created_at timestamp"))?;
    let updated_dt = validate_utc_timestamp(&row.updated_at, "updated_at")
        .map_err(|_| MemoryStoreError::CorruptData("corrupt updated_at timestamp"))?;
    let expires_ms = match row.expires_at.as_deref() {
        Some(raw) => Some(datetime_to_epoch_ms(
            validate_utc_timestamp(raw, "expires_at")
                .map_err(|_| MemoryStoreError::CorruptData("corrupt expires_at timestamp"))?,
        )),
        None => None,
    };

    MemoryItem::from_spec(MemoryItemSpec {
        memory_id: MemoryId::parse(&row.memory_id)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory_id"))?,
        owner_principal_id: PrincipalId::parse(&row.owner_principal_id)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt owner_principal_id"))?,
        subject: row.subject.clone(),
        content: row.content.clone(),
        scope: parse_memory_scope(&row.scope)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory scope"))?,
        room_id: row
            .room_id
            .as_deref()
            .map(RoomId::parse)
            .transpose()
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory room_id"))?,
        bot_id: row
            .bot_id
            .as_deref()
            .map(BotId::parse)
            .transpose()
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory bot_id"))?,
        visibility: parse_memory_visibility(&row.visibility)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory visibility"))?,
        author_principal_id: PrincipalId::parse(&row.author_principal_id)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt author_principal_id"))?,
        origin_evidence_ref: row
            .origin_evidence_ref
            .as_deref()
            .map(ResourceId::parse)
            .transpose()
            .map_err(|_| MemoryStoreError::CorruptData("corrupt origin_evidence_ref"))?,
        capture_method: parse_memory_capture_method(&row.capture_method)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt capture_method"))?,
        created_at: datetime_to_epoch_ms(created_dt),
        updated_at: datetime_to_epoch_ms(updated_dt),
        expires_at: expires_ms,
        confidence: MemoryConfidence::new(row.confidence)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt confidence"))?,
        confirmation_status: parse_memory_confirmation_status(&row.confirmation_status)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt confirmation_status"))?,
        status: parse_memory_lifecycle_status(&row.status)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory status"))?,
        excluded_from_recall: row.excluded_from_recall,
        version: MemoryVersion::new(row.version)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory version"))?,
        revision: Revision::new(row.revision)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory revision"))?,
        policy_version: Revision::new(row.policy_version)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt memory policy_version"))?,
        supersedes_memory_id: row
            .supersedes_memory_id
            .as_deref()
            .map(MemoryId::parse)
            .transpose()
            .map_err(|_| MemoryStoreError::CorruptData("corrupt supersedes_memory_id"))?,
        superseded_by_memory_id: row
            .superseded_by_memory_id
            .as_deref()
            .map(MemoryId::parse)
            .transpose()
            .map_err(|_| MemoryStoreError::CorruptData("corrupt superseded_by_memory_id"))?,
    })
    .map_err(|_| MemoryStoreError::CorruptData("stored memory row violated domain invariants"))
}

async fn insert_memory_row(
    tx: &mut SqliteConnection,
    memory_id: &str,
    item: &MemoryItem,
    expires_iso: Option<&str>,
    created_iso: &str,
    updated_iso: &str,
    updated_by: &str,
) -> Result<(), MemoryStoreError> {
    sqlx::query(
        "INSERT INTO memories (
             memory_id, owner_principal_id, subject, content, scope, visibility,
             author_principal_id, origin_evidence_ref, capture_method, confidence,
             confirmation_status, status, excluded_from_recall, version, revision,
             policy_version, supersedes_memory_id, superseded_by_memory_id,
             room_id, bot_id, recall_count, expires_at, created_at, updated_at,
             updated_by_principal_id
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?, ?)",
    )
    .bind(memory_id)
    .bind(item.owner_principal_id().as_str())
    .bind(item.subject())
    .bind(item.content())
    .bind(item.scope().as_str())
    .bind(item.visibility().as_str())
    .bind(item.author_principal_id().as_str())
    .bind(item.origin_evidence_ref().map(ResourceId::as_str))
    .bind(item.capture_method().as_str())
    .bind(item.confidence().get())
    .bind(item.confirmation_status().as_str())
    .bind(item.status().as_str())
    .bind(i64::from(item.excluded_from_recall()))
    .bind(i64::from(item.version().get()))
    .bind(checked_i64(item.revision().get(), "revision overflow")?)
    .bind(checked_i64(
        item.policy_version().get(),
        "policy_version overflow",
    )?)
    .bind(item.supersedes_memory_id().map(MemoryId::as_str))
    .bind(item.superseded_by_memory_id().map(MemoryId::as_str))
    .bind(item.room_id().map(RoomId::as_str))
    .bind(item.bot_id().map(BotId::as_str))
    .bind(expires_iso)
    .bind(created_iso)
    .bind(updated_iso)
    .bind(updated_by)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn load_suggestion_record_by_id(
    conn: &mut SqliteConnection,
    suggestion_id: &str,
) -> Result<Option<MemorySuggestionRecord>, MemoryStoreError> {
    let row = sqlx::query(
        "SELECT suggestion_id, owner_principal_id, proposing_bot_id,
                proposing_bot_display_name, room_id, source_run_id,
                origin_evidence_ref, proposed_subject, proposed_content,
                proposed_scope, confidence, status, revision,
                created_memory_id, expires_at, created_at, updated_at
         FROM memory_suggestions
         WHERE suggestion_id = ?",
    )
    .bind(suggestion_id)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(decode_suggestion_row).transpose()
}

fn decode_suggestion_row(
    row: &sqlx::sqlite::SqliteRow,
) -> Result<MemorySuggestionRecord, MemoryStoreError> {
    let revision_i64: i64 = row.try_get("revision")?;
    Ok(MemorySuggestionRecord {
        suggestion_id: row.try_get("suggestion_id")?,
        owner_principal_id: row.try_get("owner_principal_id")?,
        proposing_bot_id: row.try_get("proposing_bot_id")?,
        proposing_bot_display_name: row.try_get("proposing_bot_display_name")?,
        room_id: row.try_get("room_id")?,
        source_run_id: row.try_get("source_run_id")?,
        origin_evidence_ref: row.try_get("origin_evidence_ref")?,
        proposed_subject: row.try_get("proposed_subject")?,
        proposed_content: row.try_get("proposed_content")?,
        proposed_scope: row.try_get("proposed_scope")?,
        confidence: row.try_get("confidence")?,
        status: row.try_get("status")?,
        revision: non_neg_u64(revision_i64, "invalid suggestion revision")?,
        created_memory_id: row.try_get("created_memory_id")?,
        expires_at: row.try_get("expires_at")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

async fn insert_recall_audit_row(
    tx: &mut SqliteConnection,
    record: &MemoryRecallAuditRecord,
) -> Result<(), MemoryStoreError> {
    sqlx::query(
        "INSERT INTO memory_recall_audit (
             recall_id, memory_id, owner_principal_id, memory_version,
             consuming_bot_id, execution_id, room_id, authorization_outcome,
             policy_version, recalled_at
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&record.recall_id)
    .bind(&record.memory_id)
    .bind(&record.owner_principal_id)
    .bind(i64::from(record.memory_version))
    .bind(record.consuming_bot_id.as_deref())
    .bind(record.execution_id.as_deref())
    .bind(record.room_id.as_deref())
    .bind(&record.authorization_outcome)
    .bind(checked_i64(
        record.policy_version,
        "policy_version overflow",
    )?)
    .bind(&record.recalled_at)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn get_cached_room_bundle<'a>(
    conn: &mut SqliteConnection,
    cache: &'a mut BTreeMap<String, Option<LoadedRoomBundle>>,
    room_id: Option<&RoomId>,
    now_dt: DateTime<Utc>,
) -> Result<Option<&'a LoadedRoomBundle>, MemoryStoreError> {
    let Some(room_id) = room_id else {
        return Ok(None);
    };
    let key = room_id.as_str().to_owned();
    if !cache.contains_key(&key) {
        let loaded = load_room_context_and_policy(conn, room_id, now_dt, false).await?;
        let active_loaded = loaded.filter(|b| !b.expired);
        cache.insert(key.clone(), active_loaded);
    }
    Ok(cache.get(&key).and_then(Option::as_ref))
}

async fn load_room_context_and_policy(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    now_dt: DateTime<Utc>,
    allow_bot_inferred_opt_in: bool,
) -> Result<Option<LoadedRoomBundle>, MemoryStoreError> {
    let room_row = sqlx::query(
        "SELECT r.id, r.owner_principal_id, r.title,
                p.display_name AS owner_display_name,
                COALESCE(rs.room_kind, 'persistent') AS room_kind,
                COALESCE(rs.room_status, 'active') AS room_status,
                rs.expires_at
         FROM rooms AS r
         JOIN principals AS p ON p.id = r.owner_principal_id
         LEFT JOIN room_settings AS rs ON rs.room_id = r.id
         WHERE r.id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;
    let Some(room_row) = room_row else {
        return Ok(None);
    };

    let owner_id_str: String = room_row.try_get("owner_principal_id")?;
    let owner_display_name: String = room_row.try_get("owner_display_name")?;
    let room_kind_str: String = room_row.try_get("room_kind")?;
    let room_status_str: String = room_row.try_get("room_status")?;
    let expires_at: Option<String> = room_row.try_get("expires_at")?;

    let expired = if room_status_str == "expired" {
        true
    } else if room_kind_str == "temporary" {
        match expires_at.as_deref() {
            Some(exp) => validate_utc_timestamp(exp, "expires_at")
                .map(|dt| dt <= now_dt)
                .unwrap_or(true),
            None => false,
        }
    } else {
        false
    };

    let owner_id = PrincipalId::parse(&owner_id_str)
        .map_err(|_| MemoryStoreError::CorruptData("corrupt room owner_principal_id"))?;
    let owner_principal =
        Principal::new(owner_id.clone(), PrincipalKind::Human, owner_display_name)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt room owner principal"))?;

    let member_rows = sqlx::query(
        "SELECT rm.principal_id, rm.role, p.kind
         FROM room_members AS rm
         JOIN principals AS p ON p.id = rm.principal_id
         LEFT JOIN room_member_details AS rmd
           ON rmd.room_id = rm.room_id AND rmd.principal_id = rm.principal_id
         WHERE rm.room_id = ?
           AND (rmd.status IS NULL OR rmd.status = 'active')",
    )
    .bind(room_id.as_str())
    .fetch_all(&mut *conn)
    .await?;

    let mut member_ids = vec![owner_id.clone()];
    let mut member_roles: Vec<(PrincipalId, PrincipalRole)> =
        vec![(owner_id.clone(), PrincipalRole::Owner)];
    let mut allowed_bots: Vec<BotId> = Vec::new();
    for mrow in member_rows {
        let pid_str: String = mrow.try_get("principal_id")?;
        let role_str: String = mrow.try_get("role")?;
        let kind_str: String = mrow.try_get("kind")?;
        let pid = PrincipalId::parse(&pid_str)
            .map_err(|_| MemoryStoreError::CorruptData("corrupt room member principal_id"))?;
        if kind_str == "bot" {
            if let Ok(bot_id) = BotId::parse(&pid_str) {
                allowed_bots.push(bot_id);
            }
        }
        member_ids.push(pid.clone());
        let role = match role_str.as_str() {
            "owner" => PrincipalRole::Owner,
            "member" => PrincipalRole::Member,
            _ => PrincipalRole::Reader,
        };
        member_roles.push((pid, role));
    }

    let room = Room::new(room_id.clone(), &owner_principal, member_ids)
        .map_err(|_| MemoryStoreError::CorruptData("corrupt room metadata"))?;

    let policy_row = sqlx::query(
        "SELECT policy_version, memory_capture_mode, memory_recall_enabled
         FROM room_privacy_policies
         WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let room_kind = if room_kind_str == "temporary" {
        RoomKind::Temporary
    } else {
        RoomKind::Persistent
    };

    let (policy_version_u64, capture_mode, recall_enabled) = if let Some(prow) = policy_row {
        let pv_i64: i64 = prow.try_get("policy_version")?;
        let mode_str: String = prow.try_get("memory_capture_mode")?;
        let recall_i64: i64 = prow.try_get("memory_recall_enabled")?;
        let mode = match StoreCaptureMode::parse(&mode_str) {
            Ok(StoreCaptureMode::Disabled) => MemoryCaptureMode::Disabled,
            Ok(StoreCaptureMode::ExplicitOnly) => MemoryCaptureMode::ExplicitOnly,
            Ok(StoreCaptureMode::SuggestOnly) => MemoryCaptureMode::SuggestOnly,
            Err(_) => {
                return Err(MemoryStoreError::CorruptData(
                    "corrupt room memory_capture_mode",
                ));
            }
        };
        (
            non_neg_u64(pv_i64, "corrupt room policy_version")?,
            mode,
            recall_i64 != 0,
        )
    } else if room_kind == RoomKind::Temporary {
        (1, MemoryCaptureMode::Disabled, false)
    } else {
        (1, MemoryCaptureMode::ExplicitOnly, true)
    };

    let policy_rev = Revision::new(policy_version_u64)
        .map_err(|_| MemoryStoreError::CorruptData("invalid room policy_version"))?;
    let allow_inferred =
        allow_bot_inferred_opt_in && capture_mode == MemoryCaptureMode::SuggestOnly;
    let capture_policy = RoomMemoryCapturePolicy::new(
        room_id.clone(),
        room_kind,
        capture_mode,
        allow_inferred,
        recall_enabled,
        policy_rev,
    )
    .map_err(|_| MemoryStoreError::CorruptData("corrupt room memory capture policy"))?;

    let mut room_context = RoomPolicyContext::new(room, policy_rev);
    for (pid, role) in member_roles {
        room_context = room_context.with_member_role(pid, role);
    }
    for bot_id in allowed_bots {
        room_context = room_context.with_allowed_bot(bot_id);
    }

    Ok(Some(LoadedRoomBundle {
        room_context,
        capture_policy,
        expired,
    }))
}

async fn current_owner_policy_version(
    conn: &mut SqliteConnection,
    owner_id: &PrincipalId,
    now: &str,
) -> Result<u64, MemoryStoreError> {
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT policy_version FROM privacy_policy_epochs WHERE owner_principal_id = ?",
    )
    .bind(owner_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(pv) = existing {
        return non_neg_u64(pv, "invalid policy_version");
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

async fn bump_owner_policy_version(
    tx: &mut SqliteConnection,
    owner_id: &PrincipalId,
    now: &str,
) -> Result<u64, MemoryStoreError> {
    let current = current_owner_policy_version(tx, owner_id, now).await?;
    let next = current
        .checked_add(1)
        .ok_or(MemoryStoreError::CorruptData("policy_version overflow"))?;
    sqlx::query(
        "UPDATE privacy_policy_epochs
         SET policy_version = ?, updated_at = ?
         WHERE owner_principal_id = ?",
    )
    .bind(checked_i64(next, "policy_version overflow")?)
    .bind(now)
    .bind(owner_id.as_str())
    .execute(&mut *tx)
    .await?;
    Ok(next)
}

async fn bump_owner_policy_and_revocation_epoch(
    tx: &mut SqliteConnection,
    owner_id: &PrincipalId,
    now: &str,
) -> Result<(u64, u64), MemoryStoreError> {
    let _ = current_owner_policy_version(tx, owner_id, now).await?;
    let (pv_i64, rev_i64): (i64, i64) = sqlx::query_as(
        "SELECT policy_version, revocation_epoch
         FROM privacy_policy_epochs
         WHERE owner_principal_id = ?",
    )
    .bind(owner_id.as_str())
    .fetch_one(&mut *tx)
    .await?;
    let next_pv = non_neg_u64(pv_i64, "invalid policy_version")?
        .checked_add(1)
        .ok_or(MemoryStoreError::CorruptData("policy_version overflow"))?;
    let next_rev = non_neg_u64(rev_i64, "invalid revocation_epoch")?
        .checked_add(1)
        .ok_or(MemoryStoreError::CorruptData("revocation_epoch overflow"))?;
    sqlx::query(
        "UPDATE privacy_policy_epochs
         SET policy_version = ?, revocation_epoch = ?, updated_at = ?
         WHERE owner_principal_id = ?",
    )
    .bind(checked_i64(next_pv, "policy_version overflow")?)
    .bind(checked_i64(next_rev, "revocation_epoch overflow")?)
    .bind(now)
    .bind(owner_id.as_str())
    .execute(&mut *tx)
    .await?;
    Ok((next_pv, next_rev))
}

async fn ensure_room_resource_row(
    tx: &mut SqliteConnection,
    room_id: &RoomId,
    resource_id: &str,
    created_at: &str,
) -> Result<(), MemoryStoreError> {
    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at)
         VALUES (?, NULL, ?, ?)",
    )
    .bind(resource_id)
    .bind(room_id.as_str())
    .bind(created_at)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn advance_room_head_tx(
    tx: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<(i64, i64), MemoryStoreError> {
    let existing: Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    match existing {
        Some((rev, seq)) => {
            let next_rev = rev
                .checked_add(1)
                .ok_or(MemoryStoreError::CorruptData("room revision overflow"))?;
            let next_seq = seq
                .checked_add(1)
                .ok_or(MemoryStoreError::CorruptData("room sequence overflow"))?;
            sqlx::query(
                "UPDATE room_mutation_heads
                 SET revision = ?, last_event_sequence = ?
                 WHERE room_id = ?",
            )
            .bind(next_rev)
            .bind(next_seq)
            .bind(room_id.as_str())
            .execute(&mut *tx)
            .await?;
            Ok((next_rev, next_seq))
        }
        None => {
            sqlx::query(
                "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence)
                 VALUES (?, 1, 1)",
            )
            .bind(room_id.as_str())
            .execute(&mut *tx)
            .await?;
            Ok((1, 1))
        }
    }
}

async fn append_memory_updated_event(
    tx: &mut SqliteConnection,
    room_id: &RoomId,
    record: &MemoryItemRecord,
    actor_principal_id: Option<&PrincipalId>,
    occurred_at: &str,
) -> Result<i64, MemoryStoreError> {
    ensure_room_resource_row(tx, room_id, &record.memory_id, occurred_at).await?;
    let (_room_rev, seq) = advance_room_head_tx(tx, room_id).await?;
    let event_id_str = derive_event_id(
        room_id,
        seq,
        EVENT_MEMORY_UPDATED,
        &record.memory_id,
        occurred_at,
    );

    // Strictly metadata-only payload matching `contracts/events.yaml` (never memory content).
    let payload = serde_json::json!({
        "memory_id": record.memory_id,
        "owner_principal_id": record.owner_principal_id,
        "scope": record.scope,
        "visibility": record.visibility,
        "confirmation_status": record.confirmation_status,
        "status": record.status,
        "version": record.version,
        "revision": record.revision,
        "policy_version": record.policy_version,
        "excluded_from_recall": record.excluded_from_recall,
        "supersedes_memory_id": record.supersedes_memory_id,
        "superseded_by_memory_id": record.superseded_by_memory_id,
    });
    let payload_json = serde_json::to_string(&payload)
        .map_err(|_| MemoryStoreError::CorruptData("failed to serialize memory.updated payload"))?;

    let event_id = EventId::parse(event_id_str.clone())
        .map_err(|_| MemoryStoreError::CorruptData("derived event_id invalid"))?;
    let _validated = NewEvent::new(event_id, EVENT_MEMORY_UPDATED, &payload_json, occurred_at)
        .map_err(|_| MemoryStoreError::CorruptData("memory.updated failed contract validation"))?;

    sqlx::query(
        "INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (?, ?, ?, ?, ?, ?, 'mutation', ?, ?, ?)",
    )
    .bind(&event_id_str)
    .bind(room_id.as_str())
    .bind(seq)
    .bind(EVENT_MEMORY_UPDATED)
    .bind(&record.memory_id)
    .bind(checked_i64(record.revision.max(1), "revision overflow")?)
    .bind(actor_principal_id.map(PrincipalId::as_str))
    .bind(occurred_at)
    .bind(&payload_json)
    .execute(&mut *tx)
    .await?;

    Ok(seq)
}

async fn load_committed_event(
    pool: &SqlitePool,
    mode: PolicyMode,
    room_id: &RoomId,
    seq: i64,
) -> Result<PrivacyDurableEvent, MemoryStoreError> {
    let disclosure_store = DisclosureStore::new(pool.clone(), mode);
    let (_first, _latest, events, _truncated) = disclosure_store
        .replay_room_events(room_id, seq.saturating_sub(1), 1)
        .await
        .map_err(|_| {
            MemoryStoreError::CorruptData("failed to load committed memory.updated event")
        })?;
    events
        .into_iter()
        .find(|evt| evt.room_sequence() == seq)
        .ok_or(MemoryStoreError::CorruptData(
            "committed memory.updated event missing",
        ))
}

fn citation_projection_to_wire(
    projection: MemoryCitationProjection,
    recorded_at_iso: &str,
    recalled_at_iso: &str,
) -> MemoryCitationWire {
    match projection {
        MemoryCitationProjection::Authorized {
            citation_id,
            memory_id,
            visibility,
            version,
            scope,
            owner_principal_id,
            subject,
            excerpt,
            origin_evidence_ref,
            confirmation_status,
            display_label,
            recorded_at: _,
            recalled_at: _,
        } => {
            let label: String = display_label.chars().take(MAX_CITATION_LABEL_LEN).collect();
            let exc: String = excerpt.chars().take(MAX_CITATION_EXCERPT_LEN).collect();
            MemoryCitationWire {
                citation_id: citation_id.as_str().to_owned(),
                memory_id: memory_id.as_str().to_owned(),
                visibility: visibility.as_str().to_owned(),
                version: version.get(),
                scope: Some(scope.as_str().to_owned()),
                owner_principal_id: Some(owner_principal_id.as_str().to_owned()),
                subject: Some(subject),
                excerpt: Some(exc),
                origin_evidence_ref: origin_evidence_ref.map(|r| r.as_str().to_owned()),
                confirmation_status: Some(confirmation_status.as_str().to_owned()),
                display_label: label,
                redacted_reason: None,
                recorded_at: Some(recorded_at_iso.to_owned()),
                recalled_at: recalled_at_iso.to_owned(),
            }
        }
        MemoryCitationProjection::Restricted {
            citation_id,
            memory_id,
            visibility,
            version,
            display_label,
            redacted_reason,
            recalled_at: _,
        } => MemoryCitationWire {
            citation_id: citation_id.as_str().to_owned(),
            memory_id: memory_id.as_str().to_owned(),
            visibility: visibility.as_str().to_owned(),
            version: version.get(),
            scope: None,
            owner_principal_id: None,
            subject: None,
            excerpt: None,
            origin_evidence_ref: None,
            confirmation_status: None,
            display_label: if display_label.is_empty() {
                RESTRICTED_CITATION_LABEL.to_owned()
            } else {
                display_label.to_owned()
            },
            redacted_reason: Some(if redacted_reason.is_empty() {
                RESTRICTED_CITATION_REASON.to_owned()
            } else {
                redacted_reason.to_owned()
            }),
            recorded_at: None,
            recalled_at: recalled_at_iso.to_owned(),
        },
    }
}

fn deleted_citation_wire(
    citation_id: &str,
    memory_id: &str,
    version: u32,
    recalled_at_iso: &str,
) -> MemoryCitationWire {
    MemoryCitationWire {
        citation_id: citation_id.to_owned(),
        memory_id: memory_id.to_owned(),
        visibility: "deleted".to_owned(),
        version: version.max(1),
        scope: None,
        owner_principal_id: None,
        subject: None,
        excerpt: None,
        origin_evidence_ref: None,
        confirmation_status: None,
        display_label: DELETED_CITATION_LABEL.to_owned(),
        redacted_reason: Some(DELETED_CITATION_REASON.to_owned()),
        recorded_at: None,
        recalled_at: recalled_at_iso.to_owned(),
    }
}

/// Converts arbitrary search text into an injection-safe FTS5 `MATCH` query
/// by quoting every unicode61 token.
pub fn build_fts5_match_expression(raw: &str) -> Option<String> {
    let mut terms = Vec::new();
    for segment in raw.split_whitespace() {
        let mut current = String::new();
        for ch in segment.chars() {
            if ch.is_alphanumeric() || ch == '_' {
                current.push(ch);
            } else if !current.is_empty() {
                terms.push(format!("\"{}\"", current.replace('"', "\"\"")));
                current.clear();
            }
        }
        if !current.is_empty() {
            terms.push(format!("\"{}\"", current.replace('"', "\"\"")));
        }
    }
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" "))
    }
}

fn validate_utc_timestamp(
    raw: &str,
    field: &'static str,
) -> Result<DateTime<Utc>, MemoryStoreError> {
    if !raw.ends_with('Z') || raw.len() < 20 {
        return Err(MemoryStoreError::Validation(MemoryValidationError {
            field,
            code: "invalid_timestamp",
            detail: "timestamp must be an RFC 3339 UTC timestamp ending in Z",
        }));
    }
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| {
            MemoryStoreError::Validation(MemoryValidationError {
                field,
                code: "invalid_timestamp",
                detail: "timestamp must be a valid RFC 3339 UTC timestamp ending in Z",
            })
        })
}

fn format_utc(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn datetime_to_epoch_ms(dt: DateTime<Utc>) -> u64 {
    u64::try_from(dt.timestamp_millis().max(0)).unwrap_or(0)
}

fn validate_prefixed_identifier(value: &str, field: &'static str) -> Result<(), MemoryStoreError> {
    let bytes = value.as_bytes();
    let Some(underscore) = value.find('_') else {
        return Err(MemoryStoreError::Validation(MemoryValidationError {
            field,
            code: "invalid_identifier",
            detail: "identifier must match ^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
        }));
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
        return Err(MemoryStoreError::Validation(MemoryValidationError {
            field,
            code: "invalid_identifier",
            detail: "identifier must match ^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
        }));
    }
    Ok(())
}

fn parse_offset_cursor(raw: &str) -> Result<usize, MemoryStoreError> {
    let Some(rest) = raw.strip_prefix("off_") else {
        return Err(MemoryStoreError::Validation(MemoryValidationError {
            field: "cursor",
            code: "invalid_cursor",
            detail: "cursor format is invalid",
        }));
    };
    rest.parse::<usize>().map_err(|_| {
        MemoryStoreError::Validation(MemoryValidationError {
            field: "cursor",
            code: "invalid_cursor",
            detail: "cursor format is invalid",
        })
    })
}

fn compute_sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    encode_hex(&digest)
}

fn derive_prefixed_id(prefix: &str, parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prefix.as_bytes());
    hasher.update(b"\0");
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update(b"\x1f");
    }
    let digest = hasher.finalize();
    format!("{prefix}{}", encode_hex(&digest[..12]))
}

fn derive_memory_id(
    owner: &str,
    scope: MemoryScope,
    subject: &str,
    content: &str,
    salt: &str,
) -> String {
    derive_prefixed_id("mem_", &[owner, scope.as_str(), subject, content, salt])
}

fn derive_suggestion_id(
    owner: &str,
    bot_id: &str,
    run_id: &str,
    subject: &str,
    salt: &str,
) -> String {
    derive_prefixed_id("sug_", &[owner, bot_id, run_id, subject, salt])
}

fn derive_citation_id(memory_id: &str, recall_id: &str) -> String {
    derive_prefixed_id("cit_", &[memory_id, recall_id])
}

fn derive_event_id(
    room_id: &RoomId,
    seq: i64,
    event_type: &str,
    entity_id: &str,
    occurred_at: &str,
) -> String {
    let seq_str = seq.to_string();
    derive_prefixed_id(
        "evt_",
        &[
            room_id.as_str(),
            &seq_str,
            event_type,
            entity_id,
            occurred_at,
        ],
    )
}

async fn allocate_unique_memory_id(
    conn: &mut SqliteConnection,
    base: &str,
    salt: &str,
) -> Result<String, MemoryStoreError> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memories WHERE memory_id = ?)")
            .bind(base)
            .fetch_one(&mut *conn)
            .await?;
    if !exists {
        return Ok(base.to_owned());
    }
    for attempt in 1u32..1024 {
        let attempt_str = attempt.to_string();
        let candidate = derive_prefixed_id("mem_", &[base, salt, &attempt_str]);
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memories WHERE memory_id = ?)")
                .bind(&candidate)
                .fetch_one(&mut *conn)
                .await?;
        if !exists {
            return Ok(candidate);
        }
    }
    Err(MemoryStoreError::CorruptData(
        "exhausted unique memory_id allocation attempts",
    ))
}

async fn allocate_unique_suggestion_id(
    conn: &mut SqliteConnection,
    base: &str,
    salt: &str,
) -> Result<String, MemoryStoreError> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_suggestions WHERE suggestion_id = ?)",
    )
    .bind(base)
    .fetch_one(&mut *conn)
    .await?;
    if !exists {
        return Ok(base.to_owned());
    }
    for attempt in 1u32..1024 {
        let attempt_str = attempt.to_string();
        let candidate = derive_prefixed_id("sug_", &[base, salt, &attempt_str]);
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memory_suggestions WHERE suggestion_id = ?)",
        )
        .bind(&candidate)
        .fetch_one(&mut *conn)
        .await?;
        if !exists {
            return Ok(candidate);
        }
    }
    Err(MemoryStoreError::CorruptData(
        "exhausted unique suggestion_id allocation attempts",
    ))
}

async fn allocate_unique_recall_id(
    conn: &mut SqliteConnection,
    memory_id: &str,
    version: u32,
    bot_id: Option<&str>,
    execution_id: Option<&str>,
    outcome: &str,
    now: &str,
) -> Result<String, MemoryStoreError> {
    let ver_str = version.to_string();
    for attempt in 0u32..1024 {
        let attempt_str = attempt.to_string();
        let candidate = derive_prefixed_id(
            "rcl_",
            &[
                memory_id,
                &ver_str,
                bot_id.unwrap_or(""),
                execution_id.unwrap_or(""),
                outcome,
                now,
                &attempt_str,
            ],
        );
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memory_recall_audit WHERE recall_id = ?)",
        )
        .bind(&candidate)
        .fetch_one(&mut *conn)
        .await?;
        if !exists {
            return Ok(candidate);
        }
    }
    Err(MemoryStoreError::CorruptData(
        "exhausted unique recall_id allocation attempts",
    ))
}

async fn allocate_unique_deletion_id(
    conn: &mut SqliteConnection,
    owner: &str,
    digest: &str,
    now: &str,
) -> Result<String, MemoryStoreError> {
    for attempt in 0u32..1024 {
        let attempt_str = attempt.to_string();
        let candidate = derive_prefixed_id("del_", &[owner, digest, now, &attempt_str]);
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM deletion_jobs WHERE deletion_id = ?)")
                .bind(&candidate)
                .fetch_one(&mut *conn)
                .await?;
        if !exists {
            return Ok(candidate);
        }
    }
    Err(MemoryStoreError::CorruptData(
        "exhausted unique deletion_id allocation attempts",
    ))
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

fn map_memory_error(
    err: MemoryError,
    mode: PolicyMode,
    caller: &ResolvedCaller,
    memory_id: Option<&MemoryId>,
    policy_rev: Revision,
    timestamp_epoch_ms: u64,
) -> MemoryStoreError {
    match err {
        MemoryError::BotCannotCreateConfirmedMemory
        | MemoryError::BotCannotUpgradeConfirmationStatus
        | MemoryError::BotCannotPromoteScope { .. }
        | MemoryError::BotCannotDecideSuggestion
        | MemoryError::BotCannotCorrectMemory
        | MemoryError::BotCannotMutateMemoryLifecycle => deny_direct(
            mode,
            PolicyDenialReason::BotMutationDenied,
            ProtectedSurface::Memory,
            OperationKind::Write,
            Some(caller.initiating_user_id().clone()),
            caller.bot_attribution().map(|a| a.acting_bot_id().clone()),
            caller.bot_attribution().map(|a| a.room_id().clone()),
            caller
                .bot_attribution()
                .map(|a| a.originating_execution().clone()),
            memory_id.map(MemoryId::to_resource_id),
            policy_rev,
            timestamp_epoch_ms,
        ),
        MemoryError::OwnerAuthorizationRequired
        | MemoryError::HumanOwnerRequired
        | MemoryError::InitiatingUserOwnerMismatch { .. }
        | MemoryError::ProposingBotMismatch { .. } => deny_direct(
            mode,
            PolicyDenialReason::CrossPrincipalAccessDenied,
            ProtectedSurface::Memory,
            OperationKind::Write,
            Some(caller.initiating_user_id().clone()),
            caller.bot_attribution().map(|a| a.acting_bot_id().clone()),
            caller.bot_attribution().map(|a| a.room_id().clone()),
            caller
                .bot_attribution()
                .map(|a| a.originating_execution().clone()),
            memory_id.map(MemoryId::to_resource_id),
            policy_rev,
            timestamp_epoch_ms,
        ),
        MemoryError::OwnerNotRoomMember { .. } => deny_direct(
            mode,
            PolicyDenialReason::RoomMembershipDenied,
            ProtectedSurface::Memory,
            OperationKind::Write,
            Some(caller.initiating_user_id().clone()),
            caller.bot_attribution().map(|a| a.acting_bot_id().clone()),
            caller.bot_attribution().map(|a| a.room_id().clone()),
            caller
                .bot_attribution()
                .map(|a| a.originating_execution().clone()),
            memory_id.map(MemoryId::to_resource_id),
            policy_rev,
            timestamp_epoch_ms,
        ),
        MemoryError::BotCallerRequired => deny_direct(
            mode,
            PolicyDenialReason::BotGrantRequired,
            ProtectedSurface::Memory,
            OperationKind::Write,
            Some(caller.initiating_user_id().clone()),
            None,
            None,
            None,
            memory_id.map(MemoryId::to_resource_id),
            policy_rev,
            timestamp_epoch_ms,
        ),
        MemoryError::StaleRevision { .. } | MemoryError::SuggestionNotPending { .. } => {
            MemoryStoreError::Conflict {
                code: PrivacyConflictCode::StaleRevision,
                detail: "memory revision or state is stale",
            }
        }
        MemoryError::SuggestionExpired { .. } => MemoryStoreError::Conflict {
            code: PrivacyConflictCode::ApprovalInvalidated,
            detail: "memory suggestion has expired",
        },
        MemoryError::RoomCaptureDisabled { .. }
        | MemoryError::BotSuggestionsDisabled { .. }
        | MemoryError::BotInferredCaptureDisallowed { .. } => MemoryStoreError::Conflict {
            code: PrivacyConflictCode::PolicyChanged,
            detail: "room privacy policy does not permit this memory capture mode",
        },
        MemoryError::ScopeBindingMismatch { .. } => {
            MemoryStoreError::Validation(MemoryValidationError {
                field: "scope",
                code: "scope_binding_mismatch",
                detail: "room_id and bot_id must match the requested memory scope",
            })
        }
        MemoryError::VisibilityScopeMismatch { .. }
        | MemoryError::VisibilityLifecycleMismatch { .. } => {
            MemoryStoreError::Validation(MemoryValidationError {
                field: "visibility",
                code: "invalid_visibility",
                detail: "visibility is incompatible with the memory scope or status",
            })
        }
        MemoryError::BlankField { field } => MemoryStoreError::Validation(MemoryValidationError {
            field,
            code: "blank_value",
            detail: "field must not be blank",
        }),
        MemoryError::FieldTooLong { field, .. } => {
            MemoryStoreError::Validation(MemoryValidationError {
                field,
                code: "invalid_length",
                detail: "field exceeds maximum allowed length",
            })
        }
        MemoryError::ExpiresNotAfterCreated { .. } | MemoryError::InvalidTimestamp { .. } => {
            MemoryStoreError::Validation(MemoryValidationError {
                field: "expires_at",
                code: "invalid_timestamp",
                detail: "expires_at must be strictly after created_at",
            })
        }
        MemoryError::OriginEvidenceRequired => {
            MemoryStoreError::Validation(MemoryValidationError {
                field: "origin_evidence_ref",
                code: "missing_required",
                detail: "origin_evidence_ref is required",
            })
        }
        MemoryError::MemoryNotActive { .. } => MemoryStoreError::Conflict {
            code: PrivacyConflictCode::StaleRevision,
            detail: "memory is not active for this transition",
        },
        _ => MemoryStoreError::Validation(MemoryValidationError {
            field: "$body",
            code: "invalid_memory_operation",
            detail: "memory operation violated domain invariants",
        }),
    }
}

#[allow(clippy::too_many_arguments)]
fn deny_direct(
    mode: PolicyMode,
    reason: PolicyDenialReason,
    surface: ProtectedSurface,
    operation: OperationKind,
    principal_id: Option<PrincipalId>,
    acting_bot_id: Option<BotId>,
    room_id: Option<RoomId>,
    originating_execution: Option<BotRunId>,
    object_id: Option<ResourceId>,
    policy_revision: Revision,
    timestamp_epoch_ms: u64,
) -> MemoryStoreError {
    MemoryStoreError::Unauthorized(Box::new(PolicyDenial::new(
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
