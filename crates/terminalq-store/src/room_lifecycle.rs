//! Durable private room lifecycle, temporary-room expiry purge, renewal,
//! promotion and archive operations (`terminalq-02-rooms:T204`).
//!
//! All mutations run inside short `BEGIN IMMEDIATE` SQLite transactions so room
//! state, policy revisions, active work/invitation cancellation, idempotency
//! records, tombstones and durable events commit atomically.

#![forbid(unsafe_code)]

use crate::idempotency::{NewIdempotencyRecord, RequestFingerprint, insert_record, load_record};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool, Transaction};
use std::collections::BTreeSet;
use std::fmt;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{IdempotencyKey, Revision};
use terminalq_domain::membership::RoomMemberStatus;
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{
    DEFAULT_TEMPORARY_RETENTION_NOTICE, DEFAULT_TEMPORARY_TTL_HOURS,
    MAX_TEMPORARY_PURGE_WITHIN_MINUTES, RoomExecutionLimits, RoomKind, RoomPolicy, RoomPolicyError,
    RoomReplyPolicy, RoomReplyPolicyMode, RoomStatus, TemporaryRoomRetention,
    TemporaryRoomTombstone,
};

/// Default policy reason recorded on temporary room expiry tombstones and events.
pub const DEFAULT_EXPIRY_POLICY_REASON: &str = "temporary_room_ttl_expired";

/// Canonical desk-chief coordinator bot principal identifier for `Personal Desk`
/// (`night_wire`) rooms (`PRD-09 D003`).
pub const DEFAULT_NIGHT_WIRE_COORDINATOR_PRINCIPAL_ID: &str = "prn_atlas_bot";

/// Resolves the default [`RoomReplyPolicy`] for a newly created room when no
/// explicit override is supplied (`PRD-09 D003`).
///
/// - `Personal Desk` (`RoomProfile::NightWire`) rooms default to
///   `coordinator_opt_in` bound to [`DEFAULT_NIGHT_WIRE_COORDINATOR_PRINCIPAL_ID`]
///   (`ATLAS`) whenever that coordinator bot is part of the room's initial roster,
///   falling back to `explicit_only` when the coordinator is absent so storage
///   never fabricates an invalid coordinator reference.
/// - `Shared` / `General` (`RoomProfile::General`) rooms always default to
///   `explicit_only` regardless of which bots are in the initial roster.
pub fn default_reply_policy_for_profile(
    profile: RoomProfile,
    initial_bot_principal_ids: &[PrincipalId],
) -> RoomReplyPolicy {
    match profile {
        RoomProfile::NightWire => {
            if let Some(atlas) = initial_bot_principal_ids
                .iter()
                .find(|id| id.as_str() == DEFAULT_NIGHT_WIRE_COORDINATOR_PRINCIPAL_ID)
            {
                RoomReplyPolicy::new(
                    RoomReplyPolicyMode::CoordinatorOptIn,
                    Some(atlas.clone()),
                    true,
                    true,
                )
                .expect("coordinator_opt_in with Some(atlas) is always valid")
            } else {
                RoomReplyPolicy::explicit_only(true, true)
            }
        }
        RoomProfile::General => RoomReplyPolicy::explicit_only(true, true),
    }
}

const DEFAULT_ARCHIVE_REVOKE_REASON: &str = "room_archived";
const DEFAULT_EXPIRY_REVOKE_REASON: &str = "temporary_room_expired";
const EXPIRED_ROOM_TITLE_PLACEHOLDER: &str = "[expired]";
const DEFAULT_BOT_OPERATOR_NAME: &str = "TerminalQ Local Runtime";
const DEFAULT_BOT_PROCESSING_DESTINATION: &str = "local-loopback-synthetic";
const DEFAULT_BOT_CAPABILITIES: &[&str] = &["room.read", "room.dispatch"];
const MAX_ROOM_TITLE_CHARS: usize = 120;
const MAX_ROOM_PURPOSE_CHARS: usize = 500;
const MAX_REASON_CHARS: usize = 240;
const MAX_EVENT_POLICY_REASON_CHARS: usize = 160;
const MAX_CONTRACT_IDENTIFIER_BYTES: usize = 128;

const VALID_MEMORY_SCOPES: [&str; 4] = ["user_private", "user_bot", "room_shared", "room_bot"];
const VALID_AUDIENCE_SCOPES: [&str; 3] = ["owner_only", "room_members", "room_all_participants"];
const VALID_RETENTION_POLICIES: [&str; 4] = [
    "room_lifetime",
    "memory_until_forgotten",
    "days_90",
    "custom_expiry",
];

const OP_ROOMS_CREATE: &str = "roomsCreate";
const OP_ROOM_UPDATE: &str = "roomUpdate";
const OP_ROOM_ARCHIVE: &str = "roomArchive";
const OP_ROOM_RENEW: &str = "roomRenew";
const OP_ROOM_PROMOTE: &str = "roomPromote";

/// Room profile selector matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomProfile {
    NightWire,
    General,
}

impl RoomProfile {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NightWire => "night_wire",
            Self::General => "general",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "night_wire" => Some(Self::NightWire),
            "general" => Some(Self::General),
            _ => None,
        }
    }
}

impl fmt::Display for RoomProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Closed conflict codes matching `RoomConflictProblem.code` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoomConflictCode {
    ConflictingIdempotencyKey,
    StaleRevision,
    StaleRosterRevision,
    StalePolicyRevision,
    InvitationUnavailable,
    CycleRejected,
    BudgetExceeded,
    RoomReadOnly,
    RoomExpired,
}

impl RoomConflictCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConflictingIdempotencyKey => "conflicting_idempotency_key",
            Self::StaleRevision => "stale_revision",
            Self::StaleRosterRevision => "stale_roster_revision",
            Self::StalePolicyRevision => "stale_policy_revision",
            Self::InvitationUnavailable => "invitation_unavailable",
            Self::CycleRejected => "cycle_rejected",
            Self::BudgetExceeded => "budget_exceeded",
            Self::RoomReadOnly => "room_read_only",
            Self::RoomExpired => "room_expired",
        }
    }
}

/// Non-echoing field-level validation failure raised by room lifecycle commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomValidationError {
    pub field: &'static str,
    pub code: &'static str,
    pub message: &'static str,
}

impl RoomValidationError {
    pub const fn new(field: &'static str, code: &'static str, message: &'static str) -> Self {
        Self {
            field,
            code,
            message,
        }
    }
}

/// Controlled failures returned by [`RoomLifecycleStore`].
#[derive(Debug)]
pub enum RoomLifecycleError {
    Validation(Vec<RoomValidationError>),
    Conflict { code: RoomConflictCode },
    Forbidden,
    NotFound,
    TombstoneNotFound,
    RoomExpired,
    Storage(sqlx::Error),
    CorruptData(&'static str),
}

impl fmt::Display for RoomLifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errors) => {
                write!(
                    f,
                    "room lifecycle validation failed ({} error(s))",
                    errors.len()
                )
            }
            Self::Conflict { code } => write!(f, "room conflict: {}", code.as_str()),
            Self::Forbidden => {
                f.write_str("principal is not permitted to access or mutate this room")
            }
            Self::NotFound => f.write_str("room does not exist"),
            Self::TombstoneNotFound => f.write_str("room tombstone does not exist"),
            Self::RoomExpired => f.write_str("temporary room has expired"),
            Self::Storage(error) => write!(f, "room lifecycle storage error: {error}"),
            Self::CorruptData(detail) => write!(f, "corrupt room lifecycle state: {detail}"),
        }
    }
}

impl std::error::Error for RoomLifecycleError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for RoomLifecycleError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

/// Explicit temporary-room expiry and retention exception terms surfaced before
/// creation and attached to temporary room policies (D006).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemporaryRoomRetentionRecord {
    pub ttl_hours: u32,
    pub purge_within_minutes: u32,
    pub durable_memory_enabled: bool,
    pub backup_excluded: bool,
    pub tombstone_retained: bool,
    pub retention_notice: String,
}

impl From<&TemporaryRoomRetention> for TemporaryRoomRetentionRecord {
    fn from(value: &TemporaryRoomRetention) -> Self {
        Self {
            ttl_hours: value.ttl_hours(),
            purge_within_minutes: value.purge_within_minutes(),
            durable_memory_enabled: value.durable_memory_enabled(),
            backup_excluded: value.backup_excluded(),
            tombstone_retained: value.tombstone_retained(),
            retention_notice: value.retention_notice().to_owned(),
        }
    }
}

/// Returns the server-authored temporary-room expiry and retention exceptions
/// to surface prior to owner confirmation (D006).
pub fn preview_temporary_room_retention(
    ttl_hours: Option<u32>,
) -> Result<TemporaryRoomRetentionRecord, RoomLifecycleError> {
    let ttl_hours = ttl_hours.unwrap_or(DEFAULT_TEMPORARY_TTL_HOURS);
    let notice = temporary_retention_notice(ttl_hours);
    let retention = TemporaryRoomRetention::new(
        ttl_hours,
        MAX_TEMPORARY_PURGE_WITHIN_MINUTES,
        false,
        true,
        true,
        notice,
    )
    .map_err(map_policy_validation_error)?;
    Ok(TemporaryRoomRetentionRecord::from(&retention))
}

fn temporary_retention_notice(ttl_hours: u32) -> String {
    if ttl_hours == DEFAULT_TEMPORARY_TTL_HOURS {
        DEFAULT_TEMPORARY_RETENTION_NOTICE.to_owned()
    } else {
        format!(
            "Temporary room expires after {ttl_hours} hours (renewable before expiry), disables durable memory by default, excludes content from backups, purges content within {MAX_TEMPORARY_PURGE_WITHIN_MINUTES} minutes of expiry, and retains only a minimal non-content tombstone."
        )
    }
}

/// Wire-compatible reply policy record matching `components.schemas.RoomReplyPolicy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomReplyPolicyRecord {
    pub mode: String,
    pub coordinator_principal_id: Option<String>,
    pub allow_broadcast: bool,
    pub allow_handoffs: bool,
}

impl RoomReplyPolicyRecord {
    pub fn from_domain(policy: &RoomReplyPolicy) -> Self {
        Self {
            mode: policy.mode().as_str().to_owned(),
            coordinator_principal_id: policy
                .coordinator_principal_id()
                .map(|id| id.as_str().to_owned()),
            allow_broadcast: policy.allow_broadcast(),
            allow_handoffs: policy.allow_handoffs(),
        }
    }

    /// Validates a wire-level reply policy record fail-closed into a domain [`RoomReplyPolicy`].
    ///
    /// Rejects missing, blank, or syntactically invalid `coordinator_principal_id`
    /// whenever `mode == "coordinator_opt_in"`, and rejects any non-null coordinator
    /// when `mode == "explicit_only"`.
    pub fn try_to_domain(&self) -> Result<RoomReplyPolicy, RoomLifecycleError> {
        let mode = match self.mode.as_str() {
            "explicit_only" => RoomReplyPolicyMode::ExplicitOnly,
            "coordinator_opt_in" => RoomReplyPolicyMode::CoordinatorOptIn,
            _ => {
                return Err(validation_error(
                    "reply_policy.mode",
                    "invalid_enum",
                    "Reply policy mode must be explicit_only or coordinator_opt_in.",
                ));
            }
        };
        let coordinator = match self.coordinator_principal_id.as_deref() {
            Some(raw) => {
                if !is_contract_identifier(raw) {
                    return Err(validation_error(
                        "reply_policy.coordinator_principal_id",
                        "invalid_identifier",
                        "Coordinator principal identifier must match the contract identifier format.",
                    ));
                }
                let parsed = PrincipalId::parse(raw).map_err(|_| {
                    validation_error(
                        "reply_policy.coordinator_principal_id",
                        "invalid_identifier",
                        "Coordinator principal identifier must match the contract identifier format.",
                    )
                })?;
                Some(parsed)
            }
            None => None,
        };
        RoomReplyPolicy::new(mode, coordinator, self.allow_broadcast, self.allow_handoffs)
            .map_err(map_policy_validation_error)
    }
}

/// Wire-compatible execution limits matching `components.schemas.RoomExecutionLimits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomExecutionLimitsRecord {
    pub max_active_turns_per_bot: u32,
    pub max_bot_replies_per_message: u32,
    pub max_handoff_hops: u32,
    pub max_runs_per_turn: u32,
    pub max_tool_calls_per_turn: u32,
    pub token_budget: u64,
    pub run_timeout_seconds: u64,
}

impl From<RoomExecutionLimits> for RoomExecutionLimitsRecord {
    fn from(limits: RoomExecutionLimits) -> Self {
        Self {
            max_active_turns_per_bot: limits.max_active_turns_per_bot(),
            max_bot_replies_per_message: limits.max_bot_replies_per_message(),
            max_handoff_hops: limits.max_handoff_hops(),
            max_runs_per_turn: limits.max_runs_per_turn(),
            max_tool_calls_per_turn: limits.max_tool_calls_per_turn(),
            token_budget: limits.token_budget(),
            run_timeout_seconds: limits.run_timeout_seconds(),
        }
    }
}

/// Wire-compatible room policy matching `components.schemas.RoomPolicy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomPolicyRecord {
    pub room_kind: String,
    pub room_status: String,
    pub reply_policy: RoomReplyPolicyRecord,
    pub execution_limits: RoomExecutionLimitsRecord,
    pub policy_revision: u64,
    pub roster_revision: u64,
    pub durable_memory_enabled: bool,
    pub backup_excluded: bool,
    pub shared_human_rooms_enabled: bool,
    pub expires_at: Option<String>,
    pub archived_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temporary_retention: Option<TemporaryRoomRetentionRecord>,
}

/// Wire-compatible core room descriptor matching `components.schemas.RoomCoreDescriptor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomCoreDescriptorRecord {
    pub room_id: String,
    pub title: String,
    pub profile: RoomProfile,
    pub owner_principal_id: String,
    pub revision: u64,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_role: Option<String>,
    pub purpose: Option<String>,
}

/// Wire-compatible bot capability disclosure matching `components.schemas.BotCapabilityDisclosure`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotCapabilityDisclosureRecord {
    pub operator_name: String,
    pub processing_destination: String,
    pub requested_capabilities: Vec<String>,
    pub effective_permissions: Vec<String>,
    pub personal_resource_access_granted: bool,
    pub private_publish_permission_granted: bool,
}

/// Wire-compatible room member matching `components.schemas.RoomMember`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMemberRecord {
    pub principal_id: String,
    pub kind: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub room_role: String,
    pub status: String,
    pub history_visible_from_seq: u64,
    pub joined_at: String,
    pub removed_at: Option<String>,
    pub specialty: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub availability_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub availability_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_disclosure: Option<BotCapabilityDisclosureRecord>,
}

/// Wire-compatible watermark matching `components.schemas.Watermark`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatermarkRecord {
    pub event_seq: u64,
    pub captured_at: String,
}

/// Wire-compatible unread counts matching `components.schemas.UnreadCounts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UnreadCountsRecord {
    pub unread_replies: u64,
    pub unread_mentions: u64,
    pub unread_approvals: u64,
}

/// Wire-compatible read state matching `components.schemas.RoomReadState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomReadStateRecord {
    pub room_id: String,
    pub principal_id: String,
    pub last_read_seq: u64,
    pub reading_position_contribution_id: Option<String>,
    pub unread_counts: UnreadCountsRecord,
    pub revision: u64,
    pub updated_at: String,
}

/// Wire-compatible room detail matching `components.schemas.RoomDetail`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomDetailRecord {
    pub room: RoomCoreDescriptorRecord,
    pub policy: RoomPolicyRecord,
    pub members: Vec<RoomMemberRecord>,
    pub watermark: WatermarkRecord,
    pub unread: RoomReadStateRecord,
    pub updated_at: String,
}

/// Wire-compatible room summary matching `components.schemas.RoomSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomSummaryRecord {
    pub room_id: String,
    pub title: String,
    pub profile: RoomProfile,
    pub revision: u64,
    pub role: String,
    pub participant_count: u64,
    pub contribution_count: u64,
    pub last_selected: bool,
    pub updated_at: String,
    pub room_kind: String,
    pub room_status: String,
    pub room_role: String,
    pub purpose: Option<String>,
    pub reply_policy: RoomReplyPolicyRecord,
    pub expires_at: Option<String>,
    pub archived_at: Option<String>,
    pub unread_counts: UnreadCountsRecord,
    pub execution_limits: RoomExecutionLimitsRecord,
}

/// Wire-compatible archive lifecycle result matching `components.schemas.RoomLifecycleResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomLifecycleResultRecord {
    pub room: RoomCoreDescriptorRecord,
    pub policy: RoomPolicyRecord,
    pub cancelled_turn_ids: Vec<String>,
    pub cancelled_run_ids: Vec<String>,
    pub revoked_invitation_ids: Vec<String>,
    pub occurred_at: String,
}

/// Minimal non-content tombstone matching `components.schemas.RoomTombstone`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomTombstoneRecord {
    pub room_id: String,
    pub expired_at: String,
    pub purged_at: Option<String>,
    pub policy_reason: String,
}

/// Outcome of expiring and purging one temporary room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomExpiryPurgeReport {
    pub tombstone: RoomTombstoneRecord,
    pub cancelled_turn_ids: Vec<String>,
    pub cancelled_run_ids: Vec<String>,
    pub revoked_invitation_ids: Vec<String>,
    pub purged_message_count: u64,
    pub purged_search_doc_count: u64,
    pub purged_artifact_count: u64,
    pub unreferenced_blob_shas: Vec<String>,
}

/// Command to create a private persistent or temporary room.
#[derive(Debug, Clone)]
pub struct CreateRoomCommand {
    pub actor_principal_id: PrincipalId,
    pub title: String,
    pub purpose: Option<String>,
    pub profile: RoomProfile,
    pub room_kind: RoomKind,
    pub preset_id: Option<String>,
    pub initial_bot_principal_ids: Vec<PrincipalId>,
    pub reply_policy: Option<RoomReplyPolicy>,
    pub execution_limits: Option<RoomExecutionLimits>,
    pub ttl_hours: Option<u32>,
    pub acknowledge_temporary_exceptions: bool,
    pub idempotency_key: IdempotencyKey,
    pub now: String,
}

/// Command to update room metadata, reply policy or execution limits.
#[derive(Debug, Clone)]
pub struct UpdateRoomCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub title: Option<String>,
    /// `None` means omitted; `Some(None)` clears purpose; `Some(Some(val))` sets purpose.
    pub purpose: Option<Option<String>>,
    pub reply_policy: Option<RoomReplyPolicy>,
    pub execution_limits: Option<RoomExecutionLimits>,
    pub expected_revision: u64,
    pub expected_policy_revision: Option<u64>,
    pub idempotency_key: Option<IdempotencyKey>,
    pub now: String,
}

/// Command to archive an active room to authorized read-only history.
#[derive(Debug, Clone)]
pub struct ArchiveRoomCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub reason: Option<String>,
    pub expected_revision: u64,
    pub idempotency_key: Option<IdempotencyKey>,
    pub now: String,
}

/// Command to renew an active temporary room's expiry deadline.
#[derive(Debug, Clone)]
pub struct RenewRoomCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub extend_hours: u32,
    pub expected_revision: u64,
    pub idempotency_key: Option<IdempotencyKey>,
    pub now: String,
}

/// Command to promote an active temporary room to persistent storage.
#[derive(Debug, Clone)]
pub struct PromoteRoomCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub confirm_promotion: bool,
    pub enable_durable_memory: Option<bool>,
    pub retained_content_ids: Option<Vec<String>>,
    pub retained_memory_scope: Option<String>,
    pub audience_scope: Option<String>,
    pub retention_policy: Option<String>,
    pub expected_revision: u64,
    pub idempotency_key: Option<IdempotencyKey>,
    pub now: String,
}

/// Cloneable handle over the SQLite WAL store for room lifecycle operations.
#[derive(Debug, Clone)]
pub struct RoomLifecycleStore {
    pool: SqlitePool,
}

impl RoomLifecycleStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub const fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Creates a private persistent or temporary room atomically with
    /// principal-scoped idempotency.
    pub async fn create_room(
        &self,
        command: CreateRoomCommand,
    ) -> Result<RoomDetailRecord, RoomLifecycleError> {
        let now_epoch = parse_utc_epoch_secs(&command.now)?;
        let title = validate_title(&command.title)?;
        let purpose = validate_optional_purpose(command.purpose.as_deref())?;
        if let Some(preset_id) = command.preset_id.as_deref() {
            if !is_contract_identifier(preset_id) {
                return Err(validation_error(
                    "preset_id",
                    "invalid_identifier",
                    "Preset identifier must match the contract identifier format.",
                ));
            }
        }

        let mut seen_bots = BTreeSet::new();
        for bot_id in &command.initial_bot_principal_ids {
            if !is_contract_identifier(bot_id.as_str()) {
                return Err(validation_error(
                    "initial_bot_principal_ids",
                    "invalid_identifier",
                    "Bot principal identifier must match the contract identifier format.",
                ));
            }
            if !seen_bots.insert(bot_id.as_str()) {
                return Err(validation_error(
                    "initial_bot_principal_ids",
                    "duplicate_items",
                    "Initial bot principal identifiers must not contain duplicates.",
                ));
            }
        }

        let reply_policy = command.reply_policy.clone().unwrap_or_else(|| {
            default_reply_policy_for_profile(command.profile, &command.initial_bot_principal_ids)
        });
        if let Some(coordinator_id) = reply_policy.coordinator_principal_id() {
            if !seen_bots.contains(coordinator_id.as_str()) {
                return Err(validation_error(
                    "reply_policy.coordinator_principal_id",
                    "unknown_coordinator",
                    "Coordinator bot must be included in the initial room roster.",
                ));
            }
        }

        let execution_limits = command.execution_limits.unwrap_or_default();

        let (room_policy, temporary_ttl_hours, purge_within_minutes, expires_at) = match command
            .room_kind
        {
            RoomKind::Persistent => {
                if command.ttl_hours.is_some() {
                    return Err(validation_error(
                        "ttl_hours",
                        "not_allowed",
                        "Persistent rooms must not specify ttl_hours.",
                    ));
                }
                (RoomPolicy::new_persistent(), None, None, None)
            }
            RoomKind::Temporary => {
                if !command.acknowledge_temporary_exceptions {
                    return Err(validation_error(
                        "acknowledge_temporary_exceptions",
                        "confirmation_required",
                        "Temporary room expiry and retention exceptions must be acknowledged before creation.",
                    ));
                }
                let ttl_hours = command.ttl_hours.unwrap_or(DEFAULT_TEMPORARY_TTL_HOURS);
                let notice = temporary_retention_notice(ttl_hours);
                let retention = TemporaryRoomRetention::new(
                    ttl_hours,
                    MAX_TEMPORARY_PURGE_WITHIN_MINUTES,
                    false,
                    true,
                    true,
                    notice,
                )
                .map_err(map_policy_validation_error)?;
                let policy = RoomPolicy::new_temporary(now_epoch, retention)
                    .map_err(map_policy_validation_error)?;
                let expires_epoch = policy
                    .expires_at_epoch_secs()
                    .ok_or(RoomLifecycleError::CorruptData("missing temporary expiry"))?;
                let expires_str = format_epoch_secs_utc(expires_epoch)?;
                (
                    policy,
                    Some(i64::from(ttl_hours)),
                    Some(i64::from(MAX_TEMPORARY_PURGE_WITHIN_MINUTES)),
                    Some(expires_str),
                )
            }
        };

        let fingerprint = fingerprint_create_room(
            &command,
            &title,
            purpose.as_deref(),
            &reply_policy,
            execution_limits,
        );

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        ensure_human_principal(&mut tx, &command.actor_principal_id).await?;

        if let Some(existing) = load_record(
            &mut tx,
            &command.actor_principal_id,
            OP_ROOMS_CREATE,
            &command.idempotency_key,
        )
        .await?
        {
            if existing.request_fingerprint.as_slice() != fingerprint.as_bytes().as_slice() {
                return Err(RoomLifecycleError::Conflict {
                    code: RoomConflictCode::ConflictingIdempotencyKey,
                });
            }
            let existing_room_id = RoomId::parse(&existing.room_id)
                .map_err(|_| RoomLifecycleError::CorruptData("corrupt idempotency room_id"))?;
            let detail = load_room_detail_tx(
                &mut tx,
                &command.actor_principal_id,
                &existing_room_id,
                &command.now,
                now_epoch,
            )
            .await?;
            tx.commit().await?;
            return Ok(detail);
        }

        for bot_id in &command.initial_bot_principal_ids {
            let kind: Option<String> =
                sqlx::query_scalar("SELECT kind FROM principals WHERE id = ?")
                    .bind(bot_id.as_str())
                    .fetch_optional(&mut *tx)
                    .await?;
            if kind.as_deref() != Some("bot") {
                return Err(validation_error(
                    "initial_bot_principal_ids",
                    "invalid_bot_principal",
                    "Initial roster entries must reference registered bot principals.",
                ));
            }
        }

        if let Some(coord_id) = reply_policy.coordinator_principal_id() {
            ensure_coordinator_owned_by_room_owner(&mut tx, &command.actor_principal_id, coord_id)
                .await?;
        }

        let room_id = derive_room_id(
            &mut tx,
            &command.actor_principal_id,
            &command.idempotency_key,
        )
        .await?;

        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES (?, ?, ?, ?)",
        )
        .bind(room_id.as_str())
        .bind(command.actor_principal_id.as_str())
        .bind(&title)
        .bind(&command.now)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE room_settings SET \
                 profile = ?, \
                 purpose = ?, \
                 preset_id = ?, \
                 room_kind = ?, \
                 room_status = 'active', \
                 reply_policy_mode = ?, \
                 coordinator_principal_id = ?, \
                 allow_broadcast = ?, \
                 allow_handoffs = ?, \
                 max_active_turns_per_bot = ?, \
                 max_bot_replies_per_message = ?, \
                 max_handoff_hops = ?, \
                 max_runs_per_turn = ?, \
                 max_tool_calls_per_turn = ?, \
                 token_budget = ?, \
                 run_timeout_seconds = ?, \
                 policy_revision = 0, \
                 roster_revision = 0, \
                 durable_memory_enabled = ?, \
                 backup_excluded = ?, \
                 shared_human_rooms_enabled = 0, \
                 temporary_ttl_hours = ?, \
                 purge_within_minutes = ?, \
                 expires_at = ?, \
                 archived_at = NULL, \
                 updated_at = ? \
             WHERE room_id = ?",
        )
        .bind(command.profile.as_str())
        .bind(purpose.as_deref())
        .bind(command.preset_id.as_deref())
        .bind(room_policy.room_kind().as_str())
        .bind(reply_policy.mode().as_str())
        .bind(
            reply_policy
                .coordinator_principal_id()
                .map(PrincipalId::as_str),
        )
        .bind(bool_to_int(reply_policy.allow_broadcast()))
        .bind(bool_to_int(reply_policy.allow_handoffs()))
        .bind(i64::from(execution_limits.max_active_turns_per_bot()))
        .bind(i64::from(execution_limits.max_bot_replies_per_message()))
        .bind(i64::from(execution_limits.max_handoff_hops()))
        .bind(i64::from(execution_limits.max_runs_per_turn()))
        .bind(i64::from(execution_limits.max_tool_calls_per_turn()))
        .bind(execution_limits.token_budget() as i64)
        .bind(execution_limits.run_timeout_seconds() as i64)
        .bind(bool_to_int(room_policy.durable_memory_enabled()))
        .bind(bool_to_int(room_policy.backup_excluded()))
        .bind(temporary_ttl_hours)
        .bind(purge_within_minutes)
        .bind(expires_at.as_deref())
        .bind(&command.now)
        .bind(room_id.as_str())
        .execute(&mut *tx)
        .await?;

        for bot_id in &command.initial_bot_principal_ids {
            add_initial_bot_member(&mut tx, &room_id, bot_id, &command.now).await?;
        }

        ensure_room_resource(&mut tx, &room_id, &command.now).await?;

        let (room_revision, event_seq) = advance_room_head(&mut tx, &room_id).await?;
        let payload = serde_json::json!({
            "room_id": room_id.as_str(),
            "revision": room_revision,
            "room_kind": room_policy.room_kind().as_str(),
            "room_status": RoomStatus::Active.as_str(),
            "policy_revision": 0,
            "roster_revision": 0,
            "title": title,
            "purpose": purpose,
            "expires_at": expires_at,
        });
        append_room_event(
            &mut tx,
            &room_id,
            event_seq,
            "room.updated",
            room_revision,
            "mutation",
            Some(&command.actor_principal_id),
            &command.now,
            &payload,
        )
        .await?;

        insert_record(
            &mut tx,
            NewIdempotencyRecord {
                principal_id: &command.actor_principal_id,
                room_id: &room_id,
                operation: OP_ROOMS_CREATE,
                key: &command.idempotency_key,
                request_fingerprint: &fingerprint,
                resource_id: room_id.as_str(),
                room_revision,
                entity_revision: room_revision,
                first_event_sequence: event_seq,
                last_event_sequence: event_seq,
                created_at: &command.now,
            },
        )
        .await?;

        let detail = load_room_detail_tx(
            &mut tx,
            &command.actor_principal_id,
            &room_id,
            &command.now,
            now_epoch,
        )
        .await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Lists all non-expired rooms visible to the authenticated principal.
    pub async fn list_rooms(
        &self,
        actor_principal_id: &PrincipalId,
        now: &str,
    ) -> Result<Vec<RoomSummaryRecord>, RoomLifecycleError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;

        let last_selected_room_id: Option<String> = sqlx::query_scalar(
            "SELECT last_selected_room_id FROM user_preferences WHERE principal_id = ?",
        )
        .bind(actor_principal_id.as_str())
        .fetch_optional(&mut *conn)
        .await?
        .flatten();

        let rows: Vec<RoomListRow> = sqlx::query_as(
            "SELECT r.id AS room_id, \
                    r.title AS title, \
                    rs.profile AS profile, \
                    COALESCE(h.revision, 0) AS revision, \
                    rm.role AS role, \
                    rmd.room_role AS room_role, \
                    rs.room_kind AS room_kind, \
                    rs.room_status AS room_status, \
                    rs.purpose AS purpose, \
                    rs.reply_policy_mode AS reply_policy_mode, \
                    rs.coordinator_principal_id AS coordinator_principal_id, \
                    rs.allow_broadcast AS allow_broadcast, \
                    rs.allow_handoffs AS allow_handoffs, \
                    rs.max_active_turns_per_bot AS max_active_turns_per_bot, \
                    rs.max_bot_replies_per_message AS max_bot_replies_per_message, \
                    rs.max_handoff_hops AS max_handoff_hops, \
                    rs.max_runs_per_turn AS max_runs_per_turn, \
                    rs.max_tool_calls_per_turn AS max_tool_calls_per_turn, \
                    rs.token_budget AS token_budget, \
                    rs.run_timeout_seconds AS run_timeout_seconds, \
                    rs.expires_at AS expires_at, \
                    rs.archived_at AS archived_at, \
                    rs.updated_at AS updated_at, \
                    (SELECT COUNT(*) FROM room_member_details m2 WHERE m2.room_id = r.id AND m2.status = 'active') AS participant_count, \
                    (SELECT COUNT(*) FROM room_messages msg WHERE msg.room_id = r.id AND msg.room_seq >= rmd.history_visible_from_seq) AS contribution_count, \
                    COALESCE(rrs.unread_replies, 0) AS unread_replies, \
                    COALESCE(rrs.unread_mentions, 0) AS unread_mentions, \
                    COALESCE(rrs.unread_approvals, 0) AS unread_approvals \
             FROM rooms r \
             JOIN room_members rm ON rm.room_id = r.id AND rm.principal_id = ? \
             JOIN room_member_details rmd ON rmd.room_id = r.id AND rmd.principal_id = ? AND rmd.status = 'active' \
             JOIN room_settings rs ON rs.room_id = r.id \
             LEFT JOIN room_mutation_heads h ON h.room_id = r.id \
             LEFT JOIN room_read_states rrs ON rrs.room_id = r.id AND rrs.principal_id = ? \
             ORDER BY rs.updated_at DESC, r.id ASC",
        )
        .bind(actor_principal_id.as_str())
        .bind(actor_principal_id.as_str())
        .bind(actor_principal_id.as_str())
        .fetch_all(&mut *conn)
        .await?;

        let mut summaries = Vec::with_capacity(rows.len());
        for row in rows {
            let status = parse_room_status(&row.room_status)?;
            let kind = parse_room_kind(&row.room_kind)?;
            if is_effectively_expired(kind, status, row.expires_at.as_deref(), now_epoch)? {
                continue;
            }
            let profile = RoomProfile::parse(&row.profile)
                .ok_or(RoomLifecycleError::CorruptData("invalid room profile"))?;
            let last_selected = last_selected_room_id.as_deref() == Some(row.room_id.as_str());
            summaries.push(RoomSummaryRecord {
                room_id: row.room_id,
                title: row.title,
                profile,
                revision: non_neg_u64(row.revision, "negative room revision")?,
                role: row.role,
                participant_count: non_neg_u64(
                    row.participant_count,
                    "negative participant_count",
                )?,
                contribution_count: non_neg_u64(
                    row.contribution_count,
                    "negative contribution_count",
                )?,
                last_selected,
                updated_at: row.updated_at,
                room_kind: row.room_kind,
                room_status: row.room_status,
                room_role: row.room_role,
                purpose: row.purpose,
                reply_policy: RoomReplyPolicyRecord {
                    mode: row.reply_policy_mode,
                    coordinator_principal_id: row.coordinator_principal_id,
                    allow_broadcast: row.allow_broadcast != 0,
                    allow_handoffs: row.allow_handoffs != 0,
                },
                expires_at: row.expires_at,
                archived_at: row.archived_at,
                unread_counts: UnreadCountsRecord {
                    unread_replies: non_neg_u64(row.unread_replies, "negative unread_replies")?,
                    unread_mentions: non_neg_u64(row.unread_mentions, "negative unread_mentions")?,
                    unread_approvals: non_neg_u64(
                        row.unread_approvals,
                        "negative unread_approvals",
                    )?,
                },
                execution_limits: RoomExecutionLimitsRecord {
                    max_active_turns_per_bot: non_neg_u32(
                        row.max_active_turns_per_bot,
                        "invalid max_active_turns_per_bot",
                    )?,
                    max_bot_replies_per_message: non_neg_u32(
                        row.max_bot_replies_per_message,
                        "invalid max_bot_replies_per_message",
                    )?,
                    max_handoff_hops: non_neg_u32(
                        row.max_handoff_hops,
                        "invalid max_handoff_hops",
                    )?,
                    max_runs_per_turn: non_neg_u32(
                        row.max_runs_per_turn,
                        "invalid max_runs_per_turn",
                    )?,
                    max_tool_calls_per_turn: non_neg_u32(
                        row.max_tool_calls_per_turn,
                        "invalid max_tool_calls_per_turn",
                    )?,
                    token_budget: non_neg_u64(row.token_budget, "invalid token_budget")?,
                    run_timeout_seconds: non_neg_u64(
                        row.run_timeout_seconds,
                        "invalid run_timeout_seconds",
                    )?,
                },
            });
        }
        Ok(summaries)
    }

    /// Reads authoritative detail for one authorized room.
    ///
    /// Archived rooms remain readable by authorized members; expired temporary
    /// rooms fail closed immediately with [`RoomLifecycleError::RoomExpired`].
    pub async fn get_room_detail(
        &self,
        actor_principal_id: &PrincipalId,
        room_id: &RoomId,
        now: &str,
    ) -> Result<RoomDetailRecord, RoomLifecycleError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;
        load_room_detail_tx(&mut conn, actor_principal_id, room_id, now, now_epoch).await
    }

    /// Owner-only partial update of room title, purpose, reply policy or
    /// monotonically tightened execution limits, guarded by optimistic
    /// concurrency (`expected_revision` and optional `expected_policy_revision`).
    pub async fn update_room(
        &self,
        command: UpdateRoomCommand,
    ) -> Result<RoomDetailRecord, RoomLifecycleError> {
        let now_epoch = parse_utc_epoch_secs(&command.now)?;
        if command.title.is_none()
            && command.purpose.is_none()
            && command.reply_policy.is_none()
            && command.execution_limits.is_none()
        {
            return Err(validation_error(
                "$body",
                "at_least_one_field_required",
                "At least one of title, purpose, reply_policy or execution_limits must be provided.",
            ));
        }

        let validated_title = match command.title.as_deref() {
            Some(raw) => Some(validate_title(raw)?),
            None => None,
        };
        let validated_purpose = match &command.purpose {
            Some(Some(raw)) => Some(validate_optional_purpose(Some(raw.as_str()))?),
            Some(None) => Some(None),
            None => None,
        };

        let fingerprint = fingerprint_update_room(
            &command,
            validated_title.as_deref(),
            validated_purpose.as_ref().map(|opt| opt.as_deref()),
        );

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let state =
            load_room_for_owner_mutation(&mut tx, &command.room_id, &command.actor_principal_id)
                .await?;

        if let Some(key) = command.idempotency_key.as_ref() {
            if let Some(existing) =
                load_record(&mut tx, &command.actor_principal_id, OP_ROOM_UPDATE, key).await?
            {
                if existing.request_fingerprint.as_slice() != fingerprint.as_bytes().as_slice() {
                    return Err(RoomLifecycleError::Conflict {
                        code: RoomConflictCode::ConflictingIdempotencyKey,
                    });
                }
                if is_effectively_expired(
                    state.room_kind,
                    state.room_status,
                    state.expires_at.as_deref(),
                    now_epoch,
                )? {
                    return Err(RoomLifecycleError::Conflict {
                        code: RoomConflictCode::RoomExpired,
                    });
                }
                let detail = load_room_detail_tx(
                    &mut tx,
                    &command.actor_principal_id,
                    &command.room_id,
                    &command.now,
                    now_epoch,
                )
                .await?;
                tx.commit().await?;
                return Ok(detail);
            }
        }

        ensure_room_mutable(&state, now_epoch)?;
        check_expected_revision(command.expected_revision, state.room_revision)?;
        if let Some(expected_policy_revision) = command.expected_policy_revision {
            if expected_policy_revision != state.policy_revision {
                return Err(RoomLifecycleError::Conflict {
                    code: RoomConflictCode::StalePolicyRevision,
                });
            }
        }

        let next_title = validated_title.unwrap_or_else(|| state.title.clone());
        let next_purpose = match validated_purpose {
            Some(new_val) => new_val,
            None => state.purpose.clone(),
        };

        let mut policy = state.to_domain_policy()?;
        let mut policy_changed = false;

        if let Some(next_reply_policy) = command.reply_policy.clone() {
            if let Some(coord_id) = next_reply_policy.coordinator_principal_id() {
                ensure_active_bot_member(&mut tx, &command.room_id, coord_id).await?;
                ensure_coordinator_owned_by_room_owner(
                    &mut tx,
                    &command.actor_principal_id,
                    coord_id,
                )
                .await?;
            }
            let current_rev = policy.policy_revision();
            policy = policy
                .update_reply_policy(current_rev, next_reply_policy, now_epoch)
                .map_err(map_policy_transition_error)?;
            policy_changed = true;
        }

        if let Some(requested_limits) = command.execution_limits {
            let tightened = policy
                .execution_limits()
                .tighten(requested_limits)
                .map_err(map_policy_validation_error)?;
            let current_rev = policy.policy_revision();
            policy = policy
                .update_execution_limits(current_rev, tightened, now_epoch)
                .map_err(map_policy_transition_error)?;
            policy_changed = true;
        }

        let next_policy_revision = if policy_changed {
            // Bump policy_revision by at most 1 per PATCH even if both reply_policy and limits changed.
            state
                .policy_revision
                .checked_add(1)
                .ok_or(RoomLifecycleError::CorruptData("policy_revision overflow"))?
        } else {
            state.policy_revision
        };

        if next_title != state.title {
            sqlx::query("UPDATE rooms SET title = ? WHERE id = ?")
                .bind(&next_title)
                .bind(command.room_id.as_str())
                .execute(&mut *tx)
                .await?;
        }

        let next_limits = policy.execution_limits();
        let next_reply = policy.reply_policy();
        sqlx::query(
            "UPDATE room_settings SET \
                 purpose = ?, \
                 reply_policy_mode = ?, \
                 coordinator_principal_id = ?, \
                 allow_broadcast = ?, \
                 allow_handoffs = ?, \
                 max_active_turns_per_bot = ?, \
                 max_bot_replies_per_message = ?, \
                 max_handoff_hops = ?, \
                 max_runs_per_turn = ?, \
                 max_tool_calls_per_turn = ?, \
                 token_budget = ?, \
                 run_timeout_seconds = ?, \
                 policy_revision = ?, \
                 updated_at = ? \
             WHERE room_id = ?",
        )
        .bind(next_purpose.as_deref())
        .bind(next_reply.mode().as_str())
        .bind(
            next_reply
                .coordinator_principal_id()
                .map(PrincipalId::as_str),
        )
        .bind(bool_to_int(next_reply.allow_broadcast()))
        .bind(bool_to_int(next_reply.allow_handoffs()))
        .bind(i64::from(next_limits.max_active_turns_per_bot()))
        .bind(i64::from(next_limits.max_bot_replies_per_message()))
        .bind(i64::from(next_limits.max_handoff_hops()))
        .bind(i64::from(next_limits.max_runs_per_turn()))
        .bind(i64::from(next_limits.max_tool_calls_per_turn()))
        .bind(next_limits.token_budget() as i64)
        .bind(next_limits.run_timeout_seconds() as i64)
        .bind(next_policy_revision as i64)
        .bind(&command.now)
        .bind(command.room_id.as_str())
        .execute(&mut *tx)
        .await?;

        ensure_room_resource(&mut tx, &command.room_id, &command.now).await?;
        let (room_revision, event_seq) = advance_room_head(&mut tx, &command.room_id).await?;
        let payload = serde_json::json!({
            "room_id": command.room_id.as_str(),
            "revision": room_revision,
            "room_kind": state.room_kind.as_str(),
            "room_status": state.room_status.as_str(),
            "policy_revision": next_policy_revision,
            "roster_revision": state.roster_revision,
            "title": next_title,
            "purpose": next_purpose,
            "expires_at": state.expires_at,
        });
        append_room_event(
            &mut tx,
            &command.room_id,
            event_seq,
            "room.updated",
            room_revision,
            "mutation",
            Some(&command.actor_principal_id),
            &command.now,
            &payload,
        )
        .await?;

        if let Some(key) = command.idempotency_key.as_ref() {
            insert_record(
                &mut tx,
                NewIdempotencyRecord {
                    principal_id: &command.actor_principal_id,
                    room_id: &command.room_id,
                    operation: OP_ROOM_UPDATE,
                    key,
                    request_fingerprint: &fingerprint,
                    resource_id: command.room_id.as_str(),
                    room_revision,
                    entity_revision: room_revision,
                    first_event_sequence: event_seq,
                    last_event_sequence: event_seq,
                    created_at: &command.now,
                },
            )
            .await?;
        }

        let detail = load_room_detail_tx(
            &mut tx,
            &command.actor_principal_id,
            &command.room_id,
            &command.now,
            now_epoch,
        )
        .await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Validates a wire-level [`RoomReplyPolicyRecord`] fail-closed and applies
    /// it via [`Self::update_room`] without altering existing room state,
    /// revision, or durable events on any validation failure.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_reply_policy_record(
        &self,
        room_id: RoomId,
        actor_principal_id: PrincipalId,
        reply_policy: RoomReplyPolicyRecord,
        expected_revision: u64,
        expected_policy_revision: Option<u64>,
        idempotency_key: Option<IdempotencyKey>,
        now: String,
    ) -> Result<RoomDetailRecord, RoomLifecycleError> {
        let validated = reply_policy.try_to_domain()?;
        self.update_room(UpdateRoomCommand {
            room_id,
            actor_principal_id,
            title: None,
            purpose: None,
            reply_policy: Some(validated),
            execution_limits: None,
            expected_revision,
            expected_policy_revision,
            idempotency_key,
            now,
        })
        .await
    }

    /// Owner-only extension of an active temporary room's expiry deadline (D006).
    pub async fn renew_room(
        &self,
        command: RenewRoomCommand,
    ) -> Result<RoomDetailRecord, RoomLifecycleError> {
        let now_epoch = parse_utc_epoch_secs(&command.now)?;
        let fingerprint = fingerprint_renew_room(&command);

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let state =
            load_room_for_owner_mutation(&mut tx, &command.room_id, &command.actor_principal_id)
                .await?;

        if let Some(key) = command.idempotency_key.as_ref() {
            if let Some(existing) =
                load_record(&mut tx, &command.actor_principal_id, OP_ROOM_RENEW, key).await?
            {
                if existing.request_fingerprint.as_slice() != fingerprint.as_bytes().as_slice() {
                    return Err(RoomLifecycleError::Conflict {
                        code: RoomConflictCode::ConflictingIdempotencyKey,
                    });
                }
                if is_effectively_expired(
                    state.room_kind,
                    state.room_status,
                    state.expires_at.as_deref(),
                    now_epoch,
                )? {
                    return Err(RoomLifecycleError::Conflict {
                        code: RoomConflictCode::RoomExpired,
                    });
                }
                let detail = load_room_detail_tx(
                    &mut tx,
                    &command.actor_principal_id,
                    &command.room_id,
                    &command.now,
                    now_epoch,
                )
                .await?;
                tx.commit().await?;
                return Ok(detail);
            }
        }

        ensure_room_mutable(&state, now_epoch)?;
        check_expected_revision(command.expected_revision, state.room_revision)?;

        let domain_policy = state.to_domain_policy()?;
        let next_policy = domain_policy
            .renew(now_epoch, command.extend_hours)
            .map_err(map_policy_transition_error)?;
        let new_expires_epoch =
            next_policy
                .expires_at_epoch_secs()
                .ok_or(RoomLifecycleError::CorruptData(
                    "renewed room missing expiry",
                ))?;
        let new_expires_at = format_epoch_secs_utc(new_expires_epoch)?;
        let next_policy_revision = state
            .policy_revision
            .checked_add(1)
            .ok_or(RoomLifecycleError::CorruptData("policy_revision overflow"))?;

        sqlx::query(
            "UPDATE room_settings SET \
                 expires_at = ?, \
                 policy_revision = ?, \
                 updated_at = ? \
             WHERE room_id = ?",
        )
        .bind(&new_expires_at)
        .bind(next_policy_revision as i64)
        .bind(&command.now)
        .bind(command.room_id.as_str())
        .execute(&mut *tx)
        .await?;

        ensure_room_resource(&mut tx, &command.room_id, &command.now).await?;
        let (room_revision, event_seq) = advance_room_head(&mut tx, &command.room_id).await?;
        let payload = serde_json::json!({
            "room_id": command.room_id.as_str(),
            "revision": room_revision,
            "room_kind": RoomKind::Temporary.as_str(),
            "room_status": RoomStatus::Active.as_str(),
            "policy_revision": next_policy_revision,
            "roster_revision": state.roster_revision,
            "title": state.title,
            "purpose": state.purpose,
            "expires_at": new_expires_at,
        });
        append_room_event(
            &mut tx,
            &command.room_id,
            event_seq,
            "room.updated",
            room_revision,
            "mutation",
            Some(&command.actor_principal_id),
            &command.now,
            &payload,
        )
        .await?;

        if let Some(key) = command.idempotency_key.as_ref() {
            insert_record(
                &mut tx,
                NewIdempotencyRecord {
                    principal_id: &command.actor_principal_id,
                    room_id: &command.room_id,
                    operation: OP_ROOM_RENEW,
                    key,
                    request_fingerprint: &fingerprint,
                    resource_id: command.room_id.as_str(),
                    room_revision,
                    entity_revision: room_revision,
                    first_event_sequence: event_seq,
                    last_event_sequence: event_seq,
                    created_at: &command.now,
                },
            )
            .await?;
        }

        let detail = load_room_detail_tx(
            &mut tx,
            &command.actor_principal_id,
            &command.room_id,
            &command.now,
            now_epoch,
        )
        .await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Owner-only confirmed promotion of an active temporary room to persistent
    /// storage before expiry (R002, D006).
    pub async fn promote_room(
        &self,
        command: PromoteRoomCommand,
    ) -> Result<RoomDetailRecord, RoomLifecycleError> {
        let now_epoch = parse_utc_epoch_secs(&command.now)?;
        if !command.confirm_promotion {
            return Err(validation_error(
                "confirm_promotion",
                "confirmation_required",
                "Explicit owner confirmation is required to promote a temporary room to persistent.",
            ));
        }
        if let Some(ids) = command.retained_content_ids.as_ref() {
            let mut seen = BTreeSet::new();
            for id in ids {
                if !is_contract_identifier(id) {
                    return Err(validation_error(
                        "retained_content_ids",
                        "invalid_identifier",
                        "Retained content identifier must match the contract identifier format.",
                    ));
                }
                if !seen.insert(id.as_str()) {
                    return Err(validation_error(
                        "retained_content_ids",
                        "duplicate_items",
                        "Retained content identifiers must not contain duplicates.",
                    ));
                }
            }
        }
        if let Some(scope) = command.retained_memory_scope.as_deref() {
            if !VALID_MEMORY_SCOPES.contains(&scope) {
                return Err(validation_error(
                    "retained_memory_scope",
                    "invalid_enum",
                    "Retained memory scope is invalid.",
                ));
            }
        }
        if let Some(scope) = command.audience_scope.as_deref() {
            if !VALID_AUDIENCE_SCOPES.contains(&scope) {
                return Err(validation_error(
                    "audience_scope",
                    "invalid_enum",
                    "Audience scope is invalid.",
                ));
            }
        }
        if let Some(policy) = command.retention_policy.as_deref() {
            if !VALID_RETENTION_POLICIES.contains(&policy) {
                return Err(validation_error(
                    "retention_policy",
                    "invalid_enum",
                    "Retention policy is invalid.",
                ));
            }
        }
        let fingerprint = fingerprint_promote_room(&command);

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let state =
            load_room_for_owner_mutation(&mut tx, &command.room_id, &command.actor_principal_id)
                .await?;

        if let Some(key) = command.idempotency_key.as_ref() {
            if let Some(existing) =
                load_record(&mut tx, &command.actor_principal_id, OP_ROOM_PROMOTE, key).await?
            {
                if existing.request_fingerprint.as_slice() != fingerprint.as_bytes().as_slice() {
                    return Err(RoomLifecycleError::Conflict {
                        code: RoomConflictCode::ConflictingIdempotencyKey,
                    });
                }
                if is_effectively_expired(
                    state.room_kind,
                    state.room_status,
                    state.expires_at.as_deref(),
                    now_epoch,
                )? {
                    return Err(RoomLifecycleError::Conflict {
                        code: RoomConflictCode::RoomExpired,
                    });
                }
                let detail = load_room_detail_tx(
                    &mut tx,
                    &command.actor_principal_id,
                    &command.room_id,
                    &command.now,
                    now_epoch,
                )
                .await?;
                tx.commit().await?;
                return Ok(detail);
            }
        }

        ensure_room_mutable(&state, now_epoch)?;
        check_expected_revision(command.expected_revision, state.room_revision)?;

        if let Some(ids) = command.retained_content_ids.as_ref() {
            for content_id in ids {
                let exists_in_room: bool = sqlx::query_scalar(
                    "SELECT EXISTS( \
                         SELECT 1 FROM room_messages WHERE room_id = ? AND contribution_id = ? \
                     ) OR EXISTS( \
                         SELECT 1 FROM room_mandate_versions WHERE room_id = ? AND artifact_id = ? \
                     ) OR EXISTS( \
                         SELECT 1 FROM resources WHERE room_id = ? AND id = ? \
                     )",
                )
                .bind(command.room_id.as_str())
                .bind(content_id)
                .bind(command.room_id.as_str())
                .bind(content_id)
                .bind(command.room_id.as_str())
                .bind(content_id)
                .fetch_one(&mut *tx)
                .await?;
                if !exists_in_room {
                    return Err(validation_error(
                        "retained_content_ids",
                        "unknown_retained_content_id",
                        "Retained content identifiers must reference existing items in this room.",
                    ));
                }
            }
        }

        let enable_durable_memory = command.enable_durable_memory.unwrap_or(false);
        let domain_policy = state.to_domain_policy()?;
        let next_policy = domain_policy
            .promote_to_persistent(now_epoch, enable_durable_memory)
            .map_err(map_policy_transition_error)?;
        let next_policy_revision = state
            .policy_revision
            .checked_add(1)
            .ok_or(RoomLifecycleError::CorruptData("policy_revision overflow"))?;

        sqlx::query(
            "UPDATE room_settings SET \
                 room_kind = 'persistent', \
                 expires_at = NULL, \
                 temporary_ttl_hours = NULL, \
                 purge_within_minutes = NULL, \
                 backup_excluded = 0, \
                 durable_memory_enabled = ?, \
                 policy_revision = ?, \
                 updated_at = ? \
             WHERE room_id = ?",
        )
        .bind(bool_to_int(next_policy.durable_memory_enabled()))
        .bind(next_policy_revision as i64)
        .bind(&command.now)
        .bind(command.room_id.as_str())
        .execute(&mut *tx)
        .await?;

        ensure_room_resource(&mut tx, &command.room_id, &command.now).await?;
        let (room_revision, event_seq) = advance_room_head(&mut tx, &command.room_id).await?;

        // Durably persist confirmed promotion scope/retention decisions when provided.
        if command.retained_content_ids.is_some()
            || command.retained_memory_scope.is_some()
            || command.audience_scope.is_some()
            || command.retention_policy.is_some()
        {
            let promo_resource_id =
                derive_promotion_record_id(&command.room_id, room_revision, &command.now);
            sqlx::query(
                "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at) \
                 VALUES (?, NULL, ?, ?)",
            )
            .bind(&promo_resource_id)
            .bind(command.room_id.as_str())
            .bind(&command.now)
            .execute(&mut *tx)
            .await?;
            let promo_state_json = serde_json::json!({
                "kind": "temporary_room_promotion",
                "room_id": command.room_id.as_str(),
                "promoted_by_principal_id": command.actor_principal_id.as_str(),
                "enable_durable_memory": next_policy.durable_memory_enabled(),
                "retained_content_ids": command.retained_content_ids,
                "retained_memory_scope": command.retained_memory_scope,
                "audience_scope": command.audience_scope,
                "retention_policy": command.retention_policy,
                "promoted_at": command.now,
            })
            .to_string();
            sqlx::query(
                "INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at) \
                 VALUES (?, ?, 1, ?, ?)",
            )
            .bind(&promo_resource_id)
            .bind(command.room_id.as_str())
            .bind(&promo_state_json)
            .bind(&command.now)
            .execute(&mut *tx)
            .await?;
        }
        let payload = serde_json::json!({
            "room_id": command.room_id.as_str(),
            "revision": room_revision,
            "room_kind": RoomKind::Persistent.as_str(),
            "room_status": RoomStatus::Active.as_str(),
            "policy_revision": next_policy_revision,
            "roster_revision": state.roster_revision,
            "title": state.title,
            "purpose": state.purpose,
            "expires_at": serde_json::Value::Null,
        });
        append_room_event(
            &mut tx,
            &command.room_id,
            event_seq,
            "room.updated",
            room_revision,
            "mutation",
            Some(&command.actor_principal_id),
            &command.now,
            &payload,
        )
        .await?;

        if let Some(key) = command.idempotency_key.as_ref() {
            insert_record(
                &mut tx,
                NewIdempotencyRecord {
                    principal_id: &command.actor_principal_id,
                    room_id: &command.room_id,
                    operation: OP_ROOM_PROMOTE,
                    key,
                    request_fingerprint: &fingerprint,
                    resource_id: command.room_id.as_str(),
                    room_revision,
                    entity_revision: room_revision,
                    first_event_sequence: event_seq,
                    last_event_sequence: event_seq,
                    created_at: &command.now,
                },
            )
            .await?;
        }

        let detail = load_room_detail_tx(
            &mut tx,
            &command.actor_principal_id,
            &command.room_id,
            &command.now,
            now_epoch,
        )
        .await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Owner-only atomic archive transition: cancels active runs, turns,
    /// handoffs and pending invitations while preserving authorized read-only
    /// history and prior authorship (R006).
    pub async fn archive_room(
        &self,
        command: ArchiveRoomCommand,
    ) -> Result<RoomLifecycleResultRecord, RoomLifecycleError> {
        let now_epoch = parse_utc_epoch_secs(&command.now)?;
        let reason = validate_optional_reason(command.reason.as_deref())?;
        let fingerprint = fingerprint_archive_room(&command, reason.as_deref());

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let state =
            load_room_for_owner_mutation(&mut tx, &command.room_id, &command.actor_principal_id)
                .await?;

        if let Some(key) = command.idempotency_key.as_ref() {
            if let Some(existing) =
                load_record(&mut tx, &command.actor_principal_id, OP_ROOM_ARCHIVE, key).await?
            {
                if existing.request_fingerprint.as_slice() != fingerprint.as_bytes().as_slice() {
                    return Err(RoomLifecycleError::Conflict {
                        code: RoomConflictCode::ConflictingIdempotencyKey,
                    });
                }
                if is_effectively_expired(
                    state.room_kind,
                    state.room_status,
                    state.expires_at.as_deref(),
                    now_epoch,
                )? {
                    return Err(RoomLifecycleError::Conflict {
                        code: RoomConflictCode::RoomExpired,
                    });
                }
                let stored_json: Option<String> = sqlx::query_scalar(
                    "SELECT state_json FROM resource_states WHERE resource_id = ? AND room_id = ?",
                )
                .bind(&existing.resource_id)
                .bind(command.room_id.as_str())
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(json) = stored_json {
                    let result: RoomLifecycleResultRecord = serde_json::from_str(&json)
                        .map_err(|_| RoomLifecycleError::CorruptData("corrupt archive receipt"))?;
                    tx.commit().await?;
                    return Ok(result);
                }
            }
        }

        ensure_room_mutable(&state, now_epoch)?;
        check_expected_revision(command.expected_revision, state.room_revision)?;

        let domain_policy = state.to_domain_policy()?;
        let _next_policy = domain_policy
            .archive(now_epoch)
            .map_err(map_policy_transition_error)?;
        let next_policy_revision = state
            .policy_revision
            .checked_add(1)
            .ok_or(RoomLifecycleError::CorruptData("policy_revision overflow"))?;

        let revoke_reason = reason.as_deref().unwrap_or(DEFAULT_ARCHIVE_REVOKE_REASON);
        let cancellation = cancel_active_room_work(
            &mut tx,
            &command.room_id,
            &command.now,
            DEFAULT_ARCHIVE_REVOKE_REASON,
            revoke_reason,
        )
        .await?;

        sqlx::query(
            "UPDATE room_settings SET \
                 room_status = 'archived', \
                 archived_at = ?, \
                 policy_revision = ?, \
                 updated_at = ? \
             WHERE room_id = ?",
        )
        .bind(&command.now)
        .bind(next_policy_revision as i64)
        .bind(&command.now)
        .bind(command.room_id.as_str())
        .execute(&mut *tx)
        .await?;

        ensure_room_resource(&mut tx, &command.room_id, &command.now).await?;
        let (room_revision, event_seq) = advance_room_head(&mut tx, &command.room_id).await?;
        let payload = serde_json::json!({
            "room_id": command.room_id.as_str(),
            "revision": room_revision,
            "archived_at": command.now,
            "cancelled_run_count": cancellation.cancelled_run_ids.len(),
            "revoked_invitation_count": cancellation.revoked_invitation_ids.len(),
        });
        append_room_event(
            &mut tx,
            &command.room_id,
            event_seq,
            "room.archived",
            room_revision,
            "mutation",
            Some(&command.actor_principal_id),
            &command.now,
            &payload,
        )
        .await?;

        let updated_detail = load_room_detail_tx(
            &mut tx,
            &command.actor_principal_id,
            &command.room_id,
            &command.now,
            now_epoch,
        )
        .await?;

        let result = RoomLifecycleResultRecord {
            room: updated_detail.room,
            policy: updated_detail.policy,
            cancelled_turn_ids: cancellation.cancelled_turn_ids,
            cancelled_run_ids: cancellation.cancelled_run_ids,
            revoked_invitation_ids: cancellation.revoked_invitation_ids,
            occurred_at: command.now.clone(),
        };

        if let Some(key) = command.idempotency_key.as_ref() {
            let receipt_resource_id =
                derive_archive_receipt_id(&command.room_id, room_revision, &command.now);
            sqlx::query(
                "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at) \
                 VALUES (?, NULL, ?, ?)",
            )
            .bind(&receipt_resource_id)
            .bind(command.room_id.as_str())
            .bind(&command.now)
            .execute(&mut *tx)
            .await?;
            let state_json = serde_json::to_string(&result).map_err(|_| {
                RoomLifecycleError::CorruptData("failed to serialize archive receipt")
            })?;
            sqlx::query(
                "INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at) \
                 VALUES (?, ?, 1, ?, ?)",
            )
            .bind(&receipt_resource_id)
            .bind(command.room_id.as_str())
            .bind(&state_json)
            .bind(&command.now)
            .execute(&mut *tx)
            .await?;

            insert_record(
                &mut tx,
                NewIdempotencyRecord {
                    principal_id: &command.actor_principal_id,
                    room_id: &command.room_id,
                    operation: OP_ROOM_ARCHIVE,
                    key,
                    request_fingerprint: &fingerprint,
                    resource_id: &receipt_resource_id,
                    room_revision,
                    entity_revision: room_revision,
                    first_event_sequence: event_seq,
                    last_event_sequence: event_seq,
                    created_at: &command.now,
                },
            )
            .await?;
        }

        tx.commit().await?;
        Ok(result)
    }

    /// Reads the minimal non-content tombstone for an expired temporary room.
    ///
    /// Authorized strictly for the room owner. Returns `TombstoneNotFound` when
    /// no tombstone exists yet and `Forbidden` for non-owners.
    pub async fn get_room_tombstone(
        &self,
        actor_principal_id: &PrincipalId,
        room_id: &RoomId,
    ) -> Result<RoomTombstoneRecord, RoomLifecycleError> {
        let mut conn = self.pool.acquire().await?;
        let owner: Option<String> =
            sqlx::query_scalar("SELECT owner_principal_id FROM rooms WHERE id = ?")
                .bind(room_id.as_str())
                .fetch_optional(&mut *conn)
                .await?;
        let Some(owner_id) = owner else {
            return Err(RoomLifecycleError::NotFound);
        };
        if owner_id != actor_principal_id.as_str() {
            return Err(RoomLifecycleError::Forbidden);
        }

        let row: Option<(String, String, Option<String>, String)> = sqlx::query_as(
            "SELECT room_id, expired_at, purged_at, policy_reason \
             FROM room_tombstones WHERE room_id = ?",
        )
        .bind(room_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;
        let Some((room_id, expired_at, purged_at, policy_reason)) = row else {
            return Err(RoomLifecycleError::TombstoneNotFound);
        };
        Ok(RoomTombstoneRecord {
            room_id,
            expired_at,
            purged_at,
            policy_reason,
        })
    }

    /// Expires and purges one temporary room whose deadline has passed at `now`.
    ///
    /// Atomically cancels active work and pending invitations, purges all room
    /// content (messages, search index/FTS5, pins, drafts, read states,
    /// snapshots, mandate versions, turns, runs, handoffs, rebrief links,
    /// invitations, resource states, prior durable event payloads, and user
    /// title/purpose), retains only the minimal non-content tombstone in
    /// `room_tombstones`, and appends a non-content `room.expired` event.
    pub async fn expire_temporary_room(
        &self,
        room_id: &RoomId,
        now: &str,
        policy_reason: Option<&str>,
    ) -> Result<RoomExpiryPurgeReport, RoomLifecycleError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let reason = policy_reason.unwrap_or(DEFAULT_EXPIRY_POLICY_REASON).trim();
        if reason.is_empty() || reason.chars().count() > MAX_EVENT_POLICY_REASON_CHARS {
            return Err(validation_error(
                "policy_reason",
                "invalid_length",
                "Policy reason must be non-blank and at most 160 characters.",
            ));
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let state = load_room_state_tx(&mut tx, room_id).await?;
        if state.room_kind != RoomKind::Temporary {
            return Err(RoomLifecycleError::Conflict {
                code: RoomConflictCode::RoomReadOnly,
            });
        }
        let expires_at = state
            .expires_at
            .clone()
            .ok_or(RoomLifecycleError::CorruptData(
                "temporary room missing expires_at",
            ))?;
        let expires_epoch = parse_utc_epoch_secs(&expires_at)?;
        if state.room_status == RoomStatus::Archived {
            return Err(RoomLifecycleError::Conflict {
                code: RoomConflictCode::RoomReadOnly,
            });
        }
        if state.room_status == RoomStatus::Active && now_epoch < expires_epoch {
            return Err(RoomLifecycleError::Conflict {
                code: RoomConflictCode::RoomReadOnly,
            });
        }

        // If already expired and purged, return existing tombstone idempotently.
        let existing_tombstone: Option<(String, Option<String>, String)> = sqlx::query_as(
            "SELECT expired_at, purged_at, policy_reason FROM room_tombstones WHERE room_id = ?",
        )
        .bind(room_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((existing_expired_at, Some(existing_purged_at), existing_reason)) =
            existing_tombstone
        {
            tx.commit().await?;
            return Ok(RoomExpiryPurgeReport {
                tombstone: RoomTombstoneRecord {
                    room_id: room_id.as_str().to_owned(),
                    expired_at: existing_expired_at,
                    purged_at: Some(existing_purged_at),
                    policy_reason: existing_reason,
                },
                cancelled_turn_ids: Vec::new(),
                cancelled_run_ids: Vec::new(),
                revoked_invitation_ids: Vec::new(),
                purged_message_count: 0,
                purged_search_doc_count: 0,
                purged_artifact_count: 0,
                unreferenced_blob_shas: Vec::new(),
            });
        }

        let expired_at_str = existing_tombstone
            .as_ref()
            .map(|(expired_at, _, _)| expired_at.clone())
            .unwrap_or_else(|| expires_at.clone());
        let effective_reason = existing_tombstone
            .as_ref()
            .map(|(_, _, persisted_reason)| persisted_reason.as_str())
            .unwrap_or(reason);
        if effective_reason.trim().is_empty()
            || effective_reason.chars().count() > MAX_EVENT_POLICY_REASON_CHARS
        {
            return Err(RoomLifecycleError::CorruptData(
                "persisted tombstone policy_reason violates event bounds",
            ));
        }
        let expired_at_epoch = parse_utc_epoch_secs(&expired_at_str)?;
        // Validate tombstone invariants via domain type (purged_at >= expired_at).
        let _domain_tombstone = TemporaryRoomTombstone::new(
            room_id.clone(),
            expired_at_epoch,
            Some(now_epoch),
            effective_reason,
        )
        .map_err(map_policy_validation_error)?;

        let cancellation = cancel_active_room_work(
            &mut tx,
            room_id,
            now,
            DEFAULT_EXPIRY_REVOKE_REASON,
            DEFAULT_EXPIRY_REVOKE_REASON,
        )
        .await?;

        let purge_counts = purge_room_content(&mut tx, room_id).await?;

        let next_policy_revision = if state.room_status == RoomStatus::Active {
            state
                .policy_revision
                .checked_add(1)
                .ok_or(RoomLifecycleError::CorruptData("policy_revision overflow"))?
        } else {
            state.policy_revision
        };

        // Scrub user-authored title and purpose so zero room content survives.
        sqlx::query("UPDATE rooms SET title = ? WHERE id = ?")
            .bind(EXPIRED_ROOM_TITLE_PLACEHOLDER)
            .bind(room_id.as_str())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE room_settings SET \
                 purpose = NULL, \
                 room_status = 'expired', \
                 policy_revision = ?, \
                 updated_at = ? \
             WHERE room_id = ?",
        )
        .bind(next_policy_revision as i64)
        .bind(now)
        .bind(room_id.as_str())
        .execute(&mut *tx)
        .await?;

        if existing_tombstone.is_some() {
            sqlx::query("UPDATE room_tombstones SET purged_at = ? WHERE room_id = ?")
                .bind(now)
                .bind(room_id.as_str())
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query(
                "INSERT INTO room_tombstones (room_id, expired_at, purged_at, policy_reason) \
                 VALUES (?, ?, ?, ?)",
            )
            .bind(room_id.as_str())
            .bind(&expired_at_str)
            .bind(now)
            .bind(effective_reason)
            .execute(&mut *tx)
            .await?;
        }

        ensure_room_resource(&mut tx, room_id, now).await?;
        let (room_revision, event_seq) = advance_room_head(&mut tx, room_id).await?;

        // Purge all prior content-bearing durable events before emitting the
        // non-content `room.expired` tombstone event, advancing retention floor.
        sqlx::query("DELETE FROM durable_events WHERE room_id = ?")
            .bind(room_id.as_str())
            .execute(&mut *tx)
            .await?;

        let payload = serde_json::json!({
            "room_id": room_id.as_str(),
            "revision": room_revision,
            "expired_at": expired_at_str,
            "purged_at": now,
            "policy_reason": effective_reason,
        });
        append_room_event(
            &mut tx,
            room_id,
            event_seq,
            "room.expired",
            room_revision,
            "system",
            None,
            now,
            &payload,
        )
        .await?;
        sqlx::query(
            "INSERT INTO durable_event_retention_floors (room_id, first_retained_sequence) \
             VALUES (?, ?) \
             ON CONFLICT(room_id) DO UPDATE SET first_retained_sequence = excluded.first_retained_sequence",
        )
        .bind(room_id.as_str())
        .bind(event_seq)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(RoomExpiryPurgeReport {
            tombstone: RoomTombstoneRecord {
                room_id: room_id.as_str().to_owned(),
                expired_at: expired_at_str,
                purged_at: Some(now.to_owned()),
                policy_reason: effective_reason.to_owned(),
            },
            cancelled_turn_ids: cancellation.cancelled_turn_ids,
            cancelled_run_ids: cancellation.cancelled_run_ids,
            revoked_invitation_ids: cancellation.revoked_invitation_ids,
            purged_message_count: purge_counts.messages,
            purged_search_doc_count: purge_counts.search_docs,
            purged_artifact_count: purge_counts.artifacts,
            unreferenced_blob_shas: purge_counts.unreferenced_blob_shas,
        })
    }

    /// Sweeps all temporary rooms that have reached or passed their `expires_at`
    /// deadline (or have an unpurged tombstone ready for purge) at `now`.
    ///
    /// Per-room data corruption or validation failures are isolated so one
    /// malformed room cannot stall expiry purges for healthy temporary rooms.
    pub async fn sweep_expired_temporary_rooms(
        &self,
        now: &str,
    ) -> Result<Vec<RoomExpiryPurgeReport>, RoomLifecycleError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let candidate_rows: Vec<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT rs.room_id, rs.room_status, rs.expires_at, rt.expired_at \
             FROM room_settings rs \
             LEFT JOIN room_tombstones rt ON rt.room_id = rs.room_id \
             WHERE rs.room_kind = 'temporary' \
               AND ( \
                   rs.room_status = 'active' \
                   OR (rs.room_status = 'expired' AND (rt.room_id IS NULL OR rt.purged_at IS NULL)) \
               ) \
             ORDER BY rs.expires_at ASC, rs.room_id ASC",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut reports = Vec::new();
        let mut first_room_error: Option<RoomLifecycleError> = None;
        for (raw_room_id, status_str, expires_at, tombstone_expired_at) in candidate_rows {
            let status = match parse_room_status(&status_str) {
                Ok(status) => status,
                Err(err) => {
                    if first_room_error.is_none() {
                        first_room_error = Some(err);
                    }
                    continue;
                }
            };
            let effective_deadline = match status {
                RoomStatus::Active => expires_at.as_deref(),
                RoomStatus::Expired => tombstone_expired_at.as_deref().or(expires_at.as_deref()),
                RoomStatus::Archived => continue,
            };
            let Some(deadline_str) = effective_deadline else {
                continue;
            };
            let deadline_epoch = match parse_utc_epoch_secs(deadline_str) {
                Ok(epoch) => epoch,
                Err(err) => {
                    if first_room_error.is_none() {
                        first_room_error = Some(err);
                    }
                    continue;
                }
            };
            if deadline_epoch > now_epoch {
                continue;
            }
            let room_id = match RoomId::parse(&raw_room_id) {
                Ok(room_id) => room_id,
                Err(_) => {
                    if first_room_error.is_none() {
                        first_room_error =
                            Some(RoomLifecycleError::CorruptData("invalid room_id in sweep"));
                    }
                    continue;
                }
            };
            match self
                .expire_temporary_room(&room_id, now, Some(DEFAULT_EXPIRY_POLICY_REASON))
                .await
            {
                Ok(report) => reports.push(report),
                // Room may have been promoted/archived/renewed concurrently.
                Err(RoomLifecycleError::Conflict { .. } | RoomLifecycleError::NotFound) => continue,
                Err(
                    err @ (RoomLifecycleError::Validation(_) | RoomLifecycleError::CorruptData(_)),
                ) => {
                    if first_room_error.is_none() {
                        first_room_error = Some(err);
                    }
                    continue;
                }
                Err(other) => return Err(other),
            }
        }
        if let Some(err) = first_room_error {
            return Err(err);
        }
        Ok(reports)
    }
}

// ============================================================================
// Internal SQL / state helpers
// ============================================================================

#[derive(sqlx::FromRow)]
struct RoomListRow {
    room_id: String,
    title: String,
    profile: String,
    revision: i64,
    role: String,
    room_role: String,
    room_kind: String,
    room_status: String,
    purpose: Option<String>,
    reply_policy_mode: String,
    coordinator_principal_id: Option<String>,
    allow_broadcast: i64,
    allow_handoffs: i64,
    max_active_turns_per_bot: i64,
    max_bot_replies_per_message: i64,
    max_handoff_hops: i64,
    max_runs_per_turn: i64,
    max_tool_calls_per_turn: i64,
    token_budget: i64,
    run_timeout_seconds: i64,
    expires_at: Option<String>,
    archived_at: Option<String>,
    updated_at: String,
    participant_count: i64,
    contribution_count: i64,
    unread_replies: i64,
    unread_mentions: i64,
    unread_approvals: i64,
}

#[derive(sqlx::FromRow)]
struct RoomStateRow {
    room_id: String,
    owner_principal_id: String,
    title: String,
    created_at: String,
    profile: String,
    purpose: Option<String>,
    room_kind: String,
    room_status: String,
    reply_policy_mode: String,
    coordinator_principal_id: Option<String>,
    allow_broadcast: i64,
    allow_handoffs: i64,
    max_active_turns_per_bot: i64,
    max_bot_replies_per_message: i64,
    max_handoff_hops: i64,
    max_runs_per_turn: i64,
    max_tool_calls_per_turn: i64,
    token_budget: i64,
    run_timeout_seconds: i64,
    policy_revision: i64,
    roster_revision: i64,
    durable_memory_enabled: i64,
    backup_excluded: i64,
    shared_human_rooms_enabled: i64,
    temporary_ttl_hours: Option<i64>,
    purge_within_minutes: Option<i64>,
    expires_at: Option<String>,
    archived_at: Option<String>,
    updated_at: String,
    room_revision: i64,
    last_event_sequence: i64,
}

struct LoadedRoomState {
    room_id: String,
    owner_principal_id: String,
    title: String,
    created_at: String,
    profile: RoomProfile,
    purpose: Option<String>,
    room_kind: RoomKind,
    room_status: RoomStatus,
    reply_policy: RoomReplyPolicy,
    execution_limits: RoomExecutionLimits,
    policy_revision: u64,
    roster_revision: u64,
    durable_memory_enabled: bool,
    backup_excluded: bool,
    shared_human_rooms_enabled: bool,
    temporary_ttl_hours: Option<u32>,
    purge_within_minutes: Option<u32>,
    expires_at: Option<String>,
    archived_at: Option<String>,
    updated_at: String,
    room_revision: u64,
    last_event_sequence: u64,
}

impl LoadedRoomState {
    fn to_domain_policy(&self) -> Result<RoomPolicy, RoomLifecycleError> {
        let mut base = match self.room_kind {
            RoomKind::Persistent => RoomPolicy::new_persistent(),
            RoomKind::Temporary => {
                let ttl = self
                    .temporary_ttl_hours
                    .unwrap_or(DEFAULT_TEMPORARY_TTL_HOURS);
                let purge = self
                    .purge_within_minutes
                    .unwrap_or(MAX_TEMPORARY_PURGE_WITHIN_MINUTES);
                let exp_epoch = match self.expires_at.as_deref() {
                    Some(ts) => parse_utc_epoch_secs(ts)?,
                    None => {
                        return Err(RoomLifecycleError::CorruptData(
                            "temporary room missing expires_at",
                        ));
                    }
                };
                let exact_retention = TemporaryRoomRetention::new(
                    1,
                    purge,
                    self.durable_memory_enabled,
                    self.backup_excluded,
                    true,
                    temporary_retention_notice(ttl),
                )
                .map_err(|_| {
                    RoomLifecycleError::CorruptData("invalid stored temporary retention")
                })?;
                let base_epoch = exp_epoch
                    .checked_sub(3600)
                    .ok_or(RoomLifecycleError::CorruptData("invalid stored expires_at"))?;
                RoomPolicy::new_temporary(base_epoch, exact_retention).map_err(|_| {
                    RoomLifecycleError::CorruptData("invalid stored temporary policy")
                })?
            }
        };

        let zero_rev = Revision::zero();
        base = base
            .update_reply_policy(zero_rev, self.reply_policy.clone(), 0)
            .map_err(|_| RoomLifecycleError::CorruptData("invalid stored reply policy"))?;
        let rev_one = base.policy_revision();
        base = base
            .update_execution_limits(rev_one, self.execution_limits, 0)
            .map_err(|_| RoomLifecycleError::CorruptData("invalid stored execution limits"))?;
        base = base.with_shared_human_rooms_enabled(self.shared_human_rooms_enabled);

        match self.room_status {
            RoomStatus::Active => Ok(base),
            RoomStatus::Archived | RoomStatus::Expired => Err(RoomLifecycleError::CorruptData(
                "to_domain_policy requires an active room",
            )),
        }
    }

    fn to_policy_record(&self) -> Result<RoomPolicyRecord, RoomLifecycleError> {
        let temporary_retention = match self.room_kind {
            RoomKind::Persistent => None,
            RoomKind::Temporary => {
                let ttl = self
                    .temporary_ttl_hours
                    .unwrap_or(DEFAULT_TEMPORARY_TTL_HOURS);
                let purge = self
                    .purge_within_minutes
                    .unwrap_or(MAX_TEMPORARY_PURGE_WITHIN_MINUTES);
                Some(TemporaryRoomRetentionRecord {
                    ttl_hours: ttl,
                    purge_within_minutes: purge,
                    durable_memory_enabled: self.durable_memory_enabled,
                    backup_excluded: self.backup_excluded,
                    tombstone_retained: true,
                    retention_notice: temporary_retention_notice(ttl),
                })
            }
        };

        Ok(RoomPolicyRecord {
            room_kind: self.room_kind.as_str().to_owned(),
            room_status: self.room_status.as_str().to_owned(),
            reply_policy: RoomReplyPolicyRecord::from_domain(&self.reply_policy),
            execution_limits: RoomExecutionLimitsRecord::from(self.execution_limits),
            policy_revision: self.policy_revision,
            roster_revision: self.roster_revision,
            durable_memory_enabled: self.durable_memory_enabled,
            backup_excluded: self.backup_excluded,
            shared_human_rooms_enabled: self.shared_human_rooms_enabled,
            expires_at: self.expires_at.clone(),
            archived_at: self.archived_at.clone(),
            temporary_retention,
        })
    }
}

async fn load_room_state_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<LoadedRoomState, RoomLifecycleError> {
    let row: Option<RoomStateRow> = sqlx::query_as(
        "SELECT r.id AS room_id, \
                r.owner_principal_id AS owner_principal_id, \
                r.title AS title, \
                r.created_at AS created_at, \
                rs.profile AS profile, \
                rs.purpose AS purpose, \
                rs.room_kind AS room_kind, \
                rs.room_status AS room_status, \
                rs.reply_policy_mode AS reply_policy_mode, \
                rs.coordinator_principal_id AS coordinator_principal_id, \
                rs.allow_broadcast AS allow_broadcast, \
                rs.allow_handoffs AS allow_handoffs, \
                rs.max_active_turns_per_bot AS max_active_turns_per_bot, \
                rs.max_bot_replies_per_message AS max_bot_replies_per_message, \
                rs.max_handoff_hops AS max_handoff_hops, \
                rs.max_runs_per_turn AS max_runs_per_turn, \
                rs.max_tool_calls_per_turn AS max_tool_calls_per_turn, \
                rs.token_budget AS token_budget, \
                rs.run_timeout_seconds AS run_timeout_seconds, \
                rs.policy_revision AS policy_revision, \
                rs.roster_revision AS roster_revision, \
                rs.durable_memory_enabled AS durable_memory_enabled, \
                rs.backup_excluded AS backup_excluded, \
                rs.shared_human_rooms_enabled AS shared_human_rooms_enabled, \
                rs.temporary_ttl_hours AS temporary_ttl_hours, \
                rs.purge_within_minutes AS purge_within_minutes, \
                rs.expires_at AS expires_at, \
                rs.archived_at AS archived_at, \
                rs.updated_at AS updated_at, \
                COALESCE(h.revision, 0) AS room_revision, \
                COALESCE(h.last_event_sequence, 0) AS last_event_sequence \
         FROM rooms r \
         JOIN room_settings rs ON rs.room_id = r.id \
         LEFT JOIN room_mutation_heads h ON h.room_id = r.id \
         WHERE r.id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(conn)
    .await?;

    let Some(row) = row else {
        return Err(RoomLifecycleError::NotFound);
    };

    let profile = RoomProfile::parse(&row.profile)
        .ok_or(RoomLifecycleError::CorruptData("invalid room profile"))?;
    let room_kind = parse_room_kind(&row.room_kind)?;
    let room_status = parse_room_status(&row.room_status)?;
    let reply_mode = parse_reply_policy_mode(&row.reply_policy_mode)?;
    let coordinator = row
        .coordinator_principal_id
        .map(PrincipalId::parse)
        .transpose()
        .map_err(|_| RoomLifecycleError::CorruptData("invalid coordinator_principal_id"))?;
    let reply_policy = RoomReplyPolicy::new(
        reply_mode,
        coordinator,
        row.allow_broadcast != 0,
        row.allow_handoffs != 0,
    )
    .map_err(|_| RoomLifecycleError::CorruptData("invalid stored reply policy"))?;
    let execution_limits = RoomExecutionLimits::new(
        non_neg_u32(
            row.max_active_turns_per_bot,
            "invalid max_active_turns_per_bot",
        )?,
        non_neg_u32(
            row.max_bot_replies_per_message,
            "invalid max_bot_replies_per_message",
        )?,
        non_neg_u32(row.max_handoff_hops, "invalid max_handoff_hops")?,
        non_neg_u32(row.max_runs_per_turn, "invalid max_runs_per_turn")?,
        non_neg_u32(
            row.max_tool_calls_per_turn,
            "invalid max_tool_calls_per_turn",
        )?,
        non_neg_u64(row.token_budget, "invalid token_budget")?,
        non_neg_u64(row.run_timeout_seconds, "invalid run_timeout_seconds")?,
    )
    .map_err(|_| RoomLifecycleError::CorruptData("invalid stored execution limits"))?;

    Ok(LoadedRoomState {
        room_id: row.room_id,
        owner_principal_id: row.owner_principal_id,
        title: row.title,
        created_at: row.created_at,
        profile,
        purpose: row.purpose,
        room_kind,
        room_status,
        reply_policy,
        execution_limits,
        policy_revision: non_neg_u64(row.policy_revision, "negative policy_revision")?,
        roster_revision: non_neg_u64(row.roster_revision, "negative roster_revision")?,
        durable_memory_enabled: row.durable_memory_enabled != 0,
        backup_excluded: row.backup_excluded != 0,
        shared_human_rooms_enabled: row.shared_human_rooms_enabled != 0,
        temporary_ttl_hours: row
            .temporary_ttl_hours
            .map(|val| non_neg_u32(val, "invalid temporary_ttl_hours"))
            .transpose()?,
        purge_within_minutes: row
            .purge_within_minutes
            .map(|val| non_neg_u32(val, "invalid purge_within_minutes"))
            .transpose()?,
        expires_at: row.expires_at,
        archived_at: row.archived_at,
        updated_at: row.updated_at,
        room_revision: non_neg_u64(row.room_revision, "negative room_revision")?,
        last_event_sequence: non_neg_u64(row.last_event_sequence, "negative last_event_sequence")?,
    })
}

async fn load_room_for_owner_mutation(
    tx: &mut Transaction<'_, sqlx::Sqlite>,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
) -> Result<LoadedRoomState, RoomLifecycleError> {
    let state = load_room_state_tx(tx, room_id).await?;
    let actor_kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = ?")
        .bind(actor_principal_id.as_str())
        .fetch_optional(&mut **tx)
        .await?;
    if actor_kind.as_deref() != Some("human")
        || state.owner_principal_id != actor_principal_id.as_str()
    {
        return Err(RoomLifecycleError::Forbidden);
    }
    Ok(state)
}

async fn load_room_detail_tx(
    conn: &mut SqliteConnection,
    actor_principal_id: &PrincipalId,
    room_id: &RoomId,
    now: &str,
    now_epoch: u64,
) -> Result<RoomDetailRecord, RoomLifecycleError> {
    let state = load_room_state_tx(conn, room_id).await?;

    let membership: Option<(String, String)> = sqlx::query_as(
        "SELECT rmd.room_role, rmd.status \
         FROM room_members rm \
         JOIN room_member_details rmd \
           ON rmd.room_id = rm.room_id AND rmd.principal_id = rm.principal_id \
         WHERE rm.room_id = ? AND rm.principal_id = ?",
    )
    .bind(room_id.as_str())
    .bind(actor_principal_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let Some((caller_role, caller_status)) = membership else {
        return Err(RoomLifecycleError::Forbidden);
    };
    if caller_status != RoomMemberStatus::Active.as_str() {
        return Err(RoomLifecycleError::Forbidden);
    }

    if is_effectively_expired(
        state.room_kind,
        state.room_status,
        state.expires_at.as_deref(),
        now_epoch,
    )? {
        return Err(RoomLifecycleError::RoomExpired);
    }

    let member_rows: Vec<MemberDetailRow> = sqlx::query_as(
        "SELECT p.id AS principal_id, \
                p.kind AS kind, \
                p.display_name AS display_name, \
                rmd.handle AS handle, \
                rmd.room_role AS room_role, \
                rmd.status AS status, \
                rmd.history_visible_from_seq AS history_visible_from_seq, \
                rmd.joined_at AS joined_at, \
                rmd.removed_at AS removed_at, \
                rmd.specialty AS specialty, \
                rmd.availability_status AS availability_status, \
                rmd.availability_label AS availability_label, \
                rmd.operator_name AS operator_name, \
                rmd.processing_destination AS processing_destination, \
                rmd.requested_capabilities_json AS requested_capabilities_json, \
                rmd.effective_permissions_json AS effective_permissions_json \
         FROM room_member_details rmd \
         JOIN principals p ON p.id = rmd.principal_id \
         WHERE rmd.room_id = ? \
         ORDER BY CASE rmd.room_role WHEN 'owner' THEN 0 WHEN 'member' THEN 1 ELSE 2 END, p.id ASC",
    )
    .bind(room_id.as_str())
    .fetch_all(&mut *conn)
    .await?;

    let mut members = Vec::with_capacity(member_rows.len());
    for m in member_rows {
        let is_bot = m.kind == "bot";
        let (availability_status, availability_label, bot_disclosure) = if is_bot {
            let requested: Vec<String> = match m.requested_capabilities_json.as_deref() {
                Some(raw) => serde_json::from_str(raw).map_err(|_| {
                    RoomLifecycleError::CorruptData("invalid requested_capabilities_json")
                })?,
                None => DEFAULT_BOT_CAPABILITIES
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect(),
            };
            let effective: Vec<String> = match m.effective_permissions_json.as_deref() {
                Some(raw) => serde_json::from_str(raw).map_err(|_| {
                    RoomLifecycleError::CorruptData("invalid effective_permissions_json")
                })?,
                // Fail closed: NULL effective permissions never inherit requested capabilities.
                None => Vec::new(),
            };
            (
                Some(
                    m.availability_status
                        .unwrap_or_else(|| "available".to_owned()),
                ),
                m.availability_label,
                Some(BotCapabilityDisclosureRecord {
                    operator_name: m
                        .operator_name
                        .unwrap_or_else(|| DEFAULT_BOT_OPERATOR_NAME.to_owned()),
                    processing_destination: m
                        .processing_destination
                        .unwrap_or_else(|| DEFAULT_BOT_PROCESSING_DESTINATION.to_owned()),
                    requested_capabilities: requested,
                    effective_permissions: effective,
                    personal_resource_access_granted: false,
                    private_publish_permission_granted: false,
                }),
            )
        } else {
            (None, None, None)
        };

        members.push(RoomMemberRecord {
            principal_id: m.principal_id,
            kind: m.kind,
            display_name: m.display_name,
            handle: m.handle,
            room_role: m.room_role,
            status: m.status,
            history_visible_from_seq: non_neg_u64(
                m.history_visible_from_seq,
                "negative history_visible_from_seq",
            )?,
            joined_at: m.joined_at,
            removed_at: m.removed_at,
            specialty: m.specialty,
            availability_status,
            availability_label,
            bot_disclosure,
        });
    }

    let read_state_row: Option<ReadStateRow> = sqlx::query_as(
        "SELECT last_read_seq, reading_position_contribution_id, \
                unread_replies, unread_mentions, unread_approvals, revision, updated_at \
         FROM room_read_states \
         WHERE room_id = ? AND principal_id = ?",
    )
    .bind(room_id.as_str())
    .bind(actor_principal_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let unread = match read_state_row {
        Some(row) => RoomReadStateRecord {
            room_id: state.room_id.clone(),
            principal_id: actor_principal_id.as_str().to_owned(),
            last_read_seq: non_neg_u64(row.last_read_seq, "negative last_read_seq")?,
            reading_position_contribution_id: row.reading_position_contribution_id,
            unread_counts: UnreadCountsRecord {
                unread_replies: non_neg_u64(row.unread_replies, "negative unread_replies")?,
                unread_mentions: non_neg_u64(row.unread_mentions, "negative unread_mentions")?,
                unread_approvals: non_neg_u64(row.unread_approvals, "negative unread_approvals")?,
            },
            revision: non_neg_u64(row.revision, "negative read state revision")?,
            updated_at: row.updated_at,
        },
        None => RoomReadStateRecord {
            room_id: state.room_id.clone(),
            principal_id: actor_principal_id.as_str().to_owned(),
            last_read_seq: 0,
            reading_position_contribution_id: None,
            unread_counts: UnreadCountsRecord::default(),
            revision: 0,
            updated_at: state.updated_at.clone(),
        },
    };

    let policy = state.to_policy_record()?;
    let room = RoomCoreDescriptorRecord {
        room_id: state.room_id.clone(),
        title: state.title.clone(),
        profile: state.profile,
        owner_principal_id: state.owner_principal_id.clone(),
        revision: state.room_revision,
        created_at: state.created_at.clone(),
        room_role: Some(caller_role),
        purpose: state.purpose.clone(),
    };
    let watermark = WatermarkRecord {
        event_seq: state.last_event_sequence,
        captured_at: now.to_owned(),
    };

    Ok(RoomDetailRecord {
        room,
        policy,
        members,
        watermark,
        unread,
        updated_at: state.updated_at,
    })
}

#[derive(sqlx::FromRow)]
struct ReadStateRow {
    last_read_seq: i64,
    reading_position_contribution_id: Option<String>,
    unread_replies: i64,
    unread_mentions: i64,
    unread_approvals: i64,
    revision: i64,
    updated_at: String,
}

#[derive(sqlx::FromRow)]
struct MemberDetailRow {
    principal_id: String,
    kind: String,
    display_name: String,
    handle: Option<String>,
    room_role: String,
    status: String,
    history_visible_from_seq: i64,
    joined_at: String,
    removed_at: Option<String>,
    specialty: Option<String>,
    availability_status: Option<String>,
    availability_label: Option<String>,
    operator_name: Option<String>,
    processing_destination: Option<String>,
    requested_capabilities_json: Option<String>,
    effective_permissions_json: Option<String>,
}

struct CancellationSummary {
    cancelled_turn_ids: Vec<String>,
    cancelled_run_ids: Vec<String>,
    revoked_invitation_ids: Vec<String>,
}

async fn cancel_active_room_work(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    now: &str,
    run_failure_reason: &str,
    invite_revoke_reason: &str,
) -> Result<CancellationSummary, RoomLifecycleError> {
    let cancelled_turn_ids: Vec<String> = sqlx::query_scalar(
        "SELECT turn_id FROM room_turns \
         WHERE room_id = ? AND status IN ('queued', 'running', 'awaiting_approval') \
         ORDER BY turn_id ASC",
    )
    .bind(room_id.as_str())
    .fetch_all(&mut *conn)
    .await?;

    if !cancelled_turn_ids.is_empty() {
        sqlx::query(
            "UPDATE room_turns SET \
                 status = 'cancelled', \
                 revision = revision + 1, \
                 updated_at = ?, \
                 settled_at = ? \
             WHERE room_id = ? AND status IN ('queued', 'running', 'awaiting_approval')",
        )
        .bind(now)
        .bind(now)
        .bind(room_id.as_str())
        .execute(&mut *conn)
        .await?;
    }

    let mut cancelled_run_ids: BTreeSet<String> = sqlx::query_scalar::<_, String>(
        "SELECT run_id FROM room_bot_runs \
         WHERE room_id = ? AND status IN ('queued', 'running', 'awaiting_approval')",
    )
    .bind(room_id.as_str())
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();

    if !cancelled_run_ids.is_empty() {
        sqlx::query(
            "UPDATE room_bot_runs SET \
                 status = 'cancelled', \
                 revision = revision + 1, \
                 execution_generation = execution_generation + 1, \
                 queue_position = NULL, \
                 failure_reason = ?, \
                 completed_at = ? \
             WHERE room_id = ? AND status IN ('queued', 'running', 'awaiting_approval')",
        )
        .bind(run_failure_reason)
        .bind(now)
        .bind(room_id.as_str())
        .execute(&mut *conn)
        .await?;
    }

    // Always cancel any residual active v5 runtime approvals, tool calls and leases
    // for this room even if the owning bot_run already reached a terminal state.
    sqlx::query(
        "UPDATE approvals SET \
             status = 'cancelled', \
             revision = revision + 1, \
             updated_at = ? \
         WHERE room_id = ? AND status IN ('pending', 'approved')",
    )
    .bind(now)
    .bind(room_id.as_str())
    .execute(&mut *conn)
    .await?;

    sqlx::query(
        "UPDATE tool_calls SET \
             status = 'cancelled', \
             revision = revision + 1, \
             completed_at = ? \
         WHERE room_id = ? AND status IN ('requested', 'awaiting_approval', 'authorized', 'running')",
    )
    .bind(now)
    .bind(room_id.as_str())
    .execute(&mut *conn)
    .await?;

    sqlx::query("DELETE FROM bot_run_leases WHERE room_id = ?")
        .bind(room_id.as_str())
        .execute(&mut *conn)
        .await?;

    let runtime_run_ids: Vec<String> = sqlx::query_scalar(
        "SELECT run_id FROM bot_runs \
         WHERE room_id = ? AND status IN ('queued', 'running', 'awaiting_approval')",
    )
    .bind(room_id.as_str())
    .fetch_all(&mut *conn)
    .await?;

    if !runtime_run_ids.is_empty() {
        sqlx::query(
            "UPDATE bot_runs SET \
                 status = 'cancelled', \
                 revision = revision + 1, \
                 execution_generation = execution_generation + 1, \
                 completion_outcome = 'cancelled', \
                 completed_at = ?, \
                 updated_at = ? \
             WHERE room_id = ? AND status IN ('queued', 'running', 'awaiting_approval')",
        )
        .bind(now)
        .bind(now)
        .bind(room_id.as_str())
        .execute(&mut *conn)
        .await?;

        for run_id in runtime_run_ids {
            cancelled_run_ids.insert(run_id);
        }
    }

    sqlx::query(
        "UPDATE room_handoffs SET status = 'cancelled' \
         WHERE room_id = ? AND status = 'accepted'",
    )
    .bind(room_id.as_str())
    .execute(&mut *conn)
    .await?;

    let revoked_invitation_ids: Vec<String> = sqlx::query_scalar(
        "SELECT invitation_id FROM room_invitations \
         WHERE room_id = ? AND status = 'pending' \
         ORDER BY invitation_id ASC",
    )
    .bind(room_id.as_str())
    .fetch_all(&mut *conn)
    .await?;

    if !revoked_invitation_ids.is_empty() {
        sqlx::query(
            "UPDATE room_invitations SET \
                 status = 'revoked', \
                 revision = revision + 1, \
                 revoke_reason = ?, \
                 resolved_at = ? \
             WHERE room_id = ? AND status = 'pending'",
        )
        .bind(invite_revoke_reason)
        .bind(now)
        .bind(room_id.as_str())
        .execute(&mut *conn)
        .await?;
    }

    Ok(CancellationSummary {
        cancelled_turn_ids,
        cancelled_run_ids: cancelled_run_ids.into_iter().collect(),
        revoked_invitation_ids,
    })
}

pub(crate) struct PurgeCounts {
    messages: u64,
    search_docs: u64,
    artifacts: u64,
    unreferenced_blob_shas: Vec<String>,
}

pub(crate) async fn purge_room_content(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<PurgeCounts, RoomLifecycleError> {
    let room_id_str = room_id.as_str();

    sqlx::query("DELETE FROM room_drafts WHERE room_id = ?")
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM room_read_states WHERE room_id = ?")
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM room_pins WHERE room_id = ?")
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?;

    // Deleting room_search_documents fires FTS5 external-content delete triggers.
    let search_deleted = sqlx::query("DELETE FROM room_search_documents WHERE room_id = ?")
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?
        .rows_affected();

    sqlx::query("DELETE FROM room_rebrief_links WHERE room_id = ?")
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM room_handoffs WHERE room_id = ?")
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?;

    // Delete child bot runs from deepest hop to root to satisfy self-FK ON DELETE RESTRICT.
    loop {
        let affected = sqlx::query(
            "DELETE FROM room_bot_runs \
             WHERE room_id = ? \
               AND run_id NOT IN ( \
                   SELECT parent_run_id FROM room_bot_runs \
                   WHERE room_id = ? AND parent_run_id IS NOT NULL \
               )",
        )
        .bind(room_id_str)
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if affected == 0 {
            break;
        }
    }

    sqlx::query("DELETE FROM room_turns WHERE room_id = ?")
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?;

    // Delete mandate versions from newest to oldest to satisfy self-FK supersedes_artifact_id.
    let mut mandates_deleted = 0_u64;
    loop {
        let affected = sqlx::query(
            "DELETE FROM room_mandate_versions \
             WHERE room_id = ? \
               AND artifact_id NOT IN ( \
                   SELECT supersedes_artifact_id FROM room_mandate_versions \
                   WHERE room_id = ? AND supersedes_artifact_id IS NOT NULL \
               )",
        )
        .bind(room_id_str)
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        mandates_deleted = mandates_deleted.saturating_add(affected);
        if affected == 0 {
            break;
        }
    }

    // Delete room messages leaf-first to satisfy self-FK root/parent ON DELETE RESTRICT.
    let mut messages_deleted = 0_u64;
    loop {
        let affected = sqlx::query(
            "DELETE FROM room_messages \
             WHERE room_id = ? \
               AND contribution_id NOT IN ( \
                   SELECT parent_contribution_id FROM room_messages \
                   WHERE room_id = ? AND parent_contribution_id IS NOT NULL \
               ) \
               AND contribution_id NOT IN ( \
                   SELECT root_contribution_id FROM room_messages \
                   WHERE room_id = ? AND root_contribution_id IS NOT NULL \
               )",
        )
        .bind(room_id_str)
        .bind(room_id_str)
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        messages_deleted = messages_deleted.saturating_add(affected);
        if affected == 0 {
            break;
        }
    }

    sqlx::query("DELETE FROM room_invitations WHERE room_id = ?")
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM room_snapshots WHERE room_id = ?")
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?;
    for table in ["room_chart_snapshots", "room_chart_snapshot_idempotency"] {
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = ?",
        )
        .bind(table)
        .fetch_one(&mut *conn)
        .await?;
        if exists > 0 {
            let sql = format!("DELETE FROM {table} WHERE room_id = ?");
            sqlx::query(&sql)
                .bind(room_id_str)
                .execute(&mut *conn)
                .await?;
        }
    }
    let has_documents_table: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'documents'",
    )
    .fetch_one(&mut *conn)
    .await?;
    let unreferenced_blob_shas = if has_documents_table > 0 {
        crate::documents::purge_room_document_rows_tx(&mut *conn, room_id_str).await?
    } else {
        Vec::new()
    };
    let has_thesis_table: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'thesis_entries'",
    )
    .fetch_one(&mut *conn)
    .await?;
    if has_thesis_table > 0 {
        let _ = crate::thesis_journal::purge_room_theses_tx(&mut *conn, room_id_str).await?;
    }
    let has_compiled_briefs_table: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'compiled_briefs'",
    )
    .fetch_one(&mut *conn)
    .await?;
    if has_compiled_briefs_table > 0 {
        sqlx::query("DELETE FROM compiled_brief_idempotency WHERE room_id = ?1")
            .bind(room_id_str)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM compiled_briefs WHERE room_id = ?1")
            .bind(room_id_str)
            .execute(&mut *conn)
            .await?;
    }
    let has_catalyst_heartbeats_table: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'room_catalyst_heartbeats'",
    )
    .fetch_one(&mut *conn)
    .await?;
    if has_catalyst_heartbeats_table > 0 {
        sqlx::query("DELETE FROM room_catalyst_heartbeat_idempotency WHERE room_id = ?1")
            .bind(room_id_str)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM catalyst_heartbeat_runs WHERE room_id = ?1")
            .bind(room_id_str)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM room_catalyst_heartbeats WHERE room_id = ?1")
            .bind(room_id_str)
            .execute(&mut *conn)
            .await?;
    }
    let resource_states_deleted = sqlx::query("DELETE FROM resource_states WHERE room_id = ?")
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?
        .rows_affected();

    Ok(PurgeCounts {
        messages: messages_deleted,
        search_docs: search_deleted,
        artifacts: mandates_deleted.saturating_add(resource_states_deleted),
        unreferenced_blob_shas,
    })
}

async fn add_initial_bot_member(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_id: &PrincipalId,
    now: &str,
) -> Result<(), RoomLifecycleError> {
    sqlx::query("INSERT INTO room_members (room_id, principal_id, role) VALUES (?, ?, 'member')")
        .bind(room_id.as_str())
        .bind(bot_id.as_str())
        .execute(&mut *conn)
        .await?;

    let default_caps_json = serde_json::to_string(DEFAULT_BOT_CAPABILITIES)
        .map_err(|_| RoomLifecycleError::CorruptData("failed to serialize bot capabilities"))?;
    sqlx::query(
        "UPDATE room_member_details SET \
             room_role = 'member', \
             status = 'active', \
             history_visible_from_seq = 0, \
             availability_status = 'available', \
             operator_name = COALESCE(operator_name, ?), \
             processing_destination = COALESCE(processing_destination, ?), \
             requested_capabilities_json = COALESCE(requested_capabilities_json, ?), \
             effective_permissions_json = COALESCE(effective_permissions_json, ?), \
             joined_at = ? \
         WHERE room_id = ? AND principal_id = ?",
    )
    .bind(DEFAULT_BOT_OPERATOR_NAME)
    .bind(DEFAULT_BOT_PROCESSING_DESTINATION)
    .bind(&default_caps_json)
    .bind(&default_caps_json)
    .bind(now)
    .bind(room_id.as_str())
    .bind(bot_id.as_str())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn ensure_human_principal(
    conn: &mut SqliteConnection,
    principal_id: &PrincipalId,
) -> Result<(), RoomLifecycleError> {
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = ?")
        .bind(principal_id.as_str())
        .fetch_optional(conn)
        .await?;
    match kind.as_deref() {
        Some("human") => Ok(()),
        _ => Err(RoomLifecycleError::Forbidden),
    }
}

async fn ensure_coordinator_owned_by_room_owner(
    conn: &mut SqliteConnection,
    room_owner_principal_id: &PrincipalId,
    bot_principal_id: &PrincipalId,
) -> Result<(), RoomLifecycleError> {
    let operator_id: Option<String> =
        sqlx::query_scalar("SELECT operator_principal_id FROM bots WHERE principal_id = ?")
            .bind(bot_principal_id.as_str())
            .fetch_optional(conn)
            .await?;
    if let Some(operator) = operator_id {
        if operator != room_owner_principal_id.as_str() {
            return Err(validation_error(
                "reply_policy.coordinator_principal_id",
                "coordinator_not_owned_by_room_owner",
                "Desk chief must belong to the room owner.",
            ));
        }
    }
    Ok(())
}

async fn ensure_active_bot_member(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_id: &PrincipalId,
) -> Result<(), RoomLifecycleError> {
    let row: Option<(String, String, String)> = sqlx::query_as(
        "SELECT p.kind, rmd.status, rmd.room_role \
         FROM room_member_details rmd \
         JOIN principals p ON p.id = rmd.principal_id \
         WHERE rmd.room_id = ? AND rmd.principal_id = ? AND rmd.availability_status IS NOT 'paused'",
    )
    .bind(room_id.as_str())
    .bind(bot_id.as_str())
    .fetch_optional(conn)
    .await?;
    match row {
        Some((kind, status, role)) if kind == "bot" && status == "active" && role != "viewer" => {
            Ok(())
        }
        _ => Err(validation_error(
            "reply_policy.coordinator_principal_id",
            "unknown_coordinator",
            "Coordinator principal must be an active non-viewer bot member of the room.",
        )),
    }
}

async fn ensure_room_resource(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    created_at: &str,
) -> Result<(), RoomLifecycleError> {
    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at) \
         VALUES (?, NULL, ?, ?)",
    )
    .bind(room_id.as_str())
    .bind(room_id.as_str())
    .bind(created_at)
    .execute(conn)
    .await?;
    Ok(())
}

async fn advance_room_head(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<(i64, i64), RoomLifecycleError> {
    let current: Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let (next_revision, next_seq) = match current {
        Some((rev, seq)) => (
            rev.checked_add(1)
                .ok_or(RoomLifecycleError::CorruptData("room revision overflow"))?,
            seq.checked_add(1).ok_or(RoomLifecycleError::CorruptData(
                "room event sequence overflow",
            ))?,
        ),
        None => (1, 1),
    };

    if current.is_some() {
        sqlx::query(
            "UPDATE room_mutation_heads SET revision = ?, last_event_sequence = ? WHERE room_id = ?",
        )
        .bind(next_revision)
        .bind(next_seq)
        .bind(room_id.as_str())
        .execute(&mut *conn)
        .await?;
    } else {
        sqlx::query(
            "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence) VALUES (?, ?, ?)",
        )
        .bind(room_id.as_str())
        .bind(next_revision)
        .bind(next_seq)
        .execute(&mut *conn)
        .await?;
    }
    Ok((next_revision, next_seq))
}

#[allow(clippy::too_many_arguments)]
async fn append_room_event(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    room_sequence: i64,
    event_type: &str,
    entity_revision: i64,
    cause_kind: &str,
    actor_principal_id: Option<&PrincipalId>,
    occurred_at: &str,
    payload: &serde_json::Value,
) -> Result<(), RoomLifecycleError> {
    let event_id = derive_event_id(room_id, room_sequence, event_type, occurred_at);
    let payload_json = serde_json::to_string(payload)
        .map_err(|_| RoomLifecycleError::CorruptData("failed to serialize event payload"))?;
    sqlx::query(
        "INSERT INTO durable_events ( \
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision, \
             cause_kind, actor_principal_id, occurred_at, payload_json \
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(event_id)
    .bind(room_id.as_str())
    .bind(room_sequence)
    .bind(event_type)
    .bind(room_id.as_str())
    .bind(entity_revision)
    .bind(cause_kind)
    .bind(actor_principal_id.map(PrincipalId::as_str))
    .bind(occurred_at)
    .bind(payload_json)
    .execute(conn)
    .await?;
    Ok(())
}

async fn derive_room_id(
    conn: &mut SqliteConnection,
    actor: &PrincipalId,
    key: &IdempotencyKey,
) -> Result<RoomId, RoomLifecycleError> {
    for attempt in 0_u32..16 {
        let mut hasher = Sha256::new();
        hasher.update(b"terminalq:room_create:v1\0");
        hasher.update(actor.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(key.as_str().as_bytes());
        if attempt > 0 {
            hasher.update(b"\0");
            hasher.update(attempt.to_be_bytes());
        }
        let digest = hasher.finalize();
        let candidate = format!("room_{}", encode_hex(&digest[..12]));
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rooms WHERE id = ?)")
            .bind(&candidate)
            .fetch_one(&mut *conn)
            .await?;
        if !exists {
            return RoomId::parse(candidate)
                .map_err(|_| RoomLifecycleError::CorruptData("derived room_id invalid"));
        }
    }
    Err(RoomLifecycleError::CorruptData(
        "unable to allocate unique room identifier",
    ))
}

fn derive_event_id(room_id: &RoomId, room_seq: i64, event_type: &str, occurred_at: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:room_event:v1\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(room_seq.to_be_bytes());
    hasher.update(b"\0");
    hasher.update(event_type.as_bytes());
    hasher.update(b"\0");
    hasher.update(occurred_at.as_bytes());
    let digest = hasher.finalize();
    format!("evt_{}", encode_hex(&digest[..12]))
}

fn derive_archive_receipt_id(room_id: &RoomId, room_revision: i64, occurred_at: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:room_archive_receipt:v1\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(room_revision.to_be_bytes());
    hasher.update(b"\0");
    hasher.update(occurred_at.as_bytes());
    let digest = hasher.finalize();
    format!("arc_{}", encode_hex(&digest[..12]))
}

fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

fn ensure_room_mutable(state: &LoadedRoomState, now_epoch: u64) -> Result<(), RoomLifecycleError> {
    if is_effectively_expired(
        state.room_kind,
        state.room_status,
        state.expires_at.as_deref(),
        now_epoch,
    )? {
        return Err(RoomLifecycleError::Conflict {
            code: RoomConflictCode::RoomExpired,
        });
    }
    if state.room_status == RoomStatus::Archived {
        return Err(RoomLifecycleError::Conflict {
            code: RoomConflictCode::RoomReadOnly,
        });
    }
    Ok(())
}

fn check_expected_revision(expected: u64, actual: u64) -> Result<(), RoomLifecycleError> {
    if expected != actual {
        return Err(RoomLifecycleError::Conflict {
            code: RoomConflictCode::StaleRevision,
        });
    }
    Ok(())
}

fn is_effectively_expired(
    kind: RoomKind,
    status: RoomStatus,
    expires_at: Option<&str>,
    now_epoch: u64,
) -> Result<bool, RoomLifecycleError> {
    if status == RoomStatus::Expired {
        return Ok(true);
    }
    if kind == RoomKind::Temporary {
        if let Some(exp) = expires_at {
            return Ok(now_epoch >= parse_utc_epoch_secs(exp)?);
        }
    }
    Ok(false)
}

// ============================================================================
// Fingerprints & validation helpers
// ============================================================================

fn fingerprint_create_room(
    command: &CreateRoomCommand,
    title: &str,
    purpose: Option<&str>,
    reply_policy: &RoomReplyPolicy,
    limits: RoomExecutionLimits,
) -> RequestFingerprint {
    let payload = serde_json::json!({
        "op": OP_ROOMS_CREATE,
        "title": title,
        "purpose": purpose,
        "profile": command.profile.as_str(),
        "room_kind": command.room_kind.as_str(),
        "preset_id": command.preset_id,
        "initial_bot_principal_ids": command.initial_bot_principal_ids.iter().map(PrincipalId::as_str).collect::<Vec<_>>(),
        "reply_policy": RoomReplyPolicyRecord::from_domain(reply_policy),
        "execution_limits": RoomExecutionLimitsRecord::from(limits),
        "ttl_hours": command.ttl_hours,
        "acknowledge_temporary_exceptions": command.acknowledge_temporary_exceptions,
    });
    RequestFingerprint::from_bytes(payload.to_string().as_bytes())
}

fn fingerprint_update_room(
    command: &UpdateRoomCommand,
    title: Option<&str>,
    purpose: Option<Option<&str>>,
) -> RequestFingerprint {
    let payload = serde_json::json!({
        "op": OP_ROOM_UPDATE,
        "room_id": command.room_id.as_str(),
        "title": title,
        "purpose_present": purpose.is_some(),
        "purpose": purpose.flatten(),
        "reply_policy": command.reply_policy.as_ref().map(RoomReplyPolicyRecord::from_domain),
        "execution_limits": command.execution_limits.map(RoomExecutionLimitsRecord::from),
        "expected_revision": command.expected_revision,
        "expected_policy_revision": command.expected_policy_revision,
    });
    RequestFingerprint::from_bytes(payload.to_string().as_bytes())
}

fn fingerprint_archive_room(
    command: &ArchiveRoomCommand,
    reason: Option<&str>,
) -> RequestFingerprint {
    let payload = serde_json::json!({
        "op": OP_ROOM_ARCHIVE,
        "room_id": command.room_id.as_str(),
        "reason": reason,
        "expected_revision": command.expected_revision,
    });
    RequestFingerprint::from_bytes(payload.to_string().as_bytes())
}

fn fingerprint_renew_room(command: &RenewRoomCommand) -> RequestFingerprint {
    let payload = serde_json::json!({
        "op": OP_ROOM_RENEW,
        "room_id": command.room_id.as_str(),
        "extend_hours": command.extend_hours,
        "expected_revision": command.expected_revision,
    });
    RequestFingerprint::from_bytes(payload.to_string().as_bytes())
}

fn fingerprint_promote_room(command: &PromoteRoomCommand) -> RequestFingerprint {
    let payload = serde_json::json!({
        "op": OP_ROOM_PROMOTE,
        "room_id": command.room_id.as_str(),
        "confirm_promotion": command.confirm_promotion,
        "enable_durable_memory": command.enable_durable_memory,
        "retained_content_ids": command.retained_content_ids,
        "retained_memory_scope": command.retained_memory_scope,
        "audience_scope": command.audience_scope,
        "retention_policy": command.retention_policy,
        "expected_revision": command.expected_revision,
    });
    RequestFingerprint::from_bytes(payload.to_string().as_bytes())
}

fn validate_title(raw: &str) -> Result<String, RoomLifecycleError> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len == 0 || len > MAX_ROOM_TITLE_CHARS {
        return Err(validation_error(
            "title",
            "invalid_length",
            "Room title must be non-blank and between 1 and 120 characters.",
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_optional_purpose(raw: Option<&str>) -> Result<Option<String>, RoomLifecycleError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.chars().count() > MAX_ROOM_PURPOSE_CHARS {
        return Err(validation_error(
            "purpose",
            "invalid_length",
            "Room purpose must be at most 500 characters.",
        ));
    }
    Ok(Some(raw.to_owned()))
}

fn validate_optional_reason(raw: Option<&str>) -> Result<Option<String>, RoomLifecycleError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.chars().count() > MAX_REASON_CHARS {
        return Err(validation_error(
            "reason",
            "invalid_length",
            "Reason must be at most 240 characters.",
        ));
    }
    Ok(Some(raw.to_owned()))
}

fn validation_error(
    field: &'static str,
    code: &'static str,
    message: &'static str,
) -> RoomLifecycleError {
    RoomLifecycleError::Validation(vec![RoomValidationError::new(field, code, message)])
}

fn map_policy_validation_error(error: RoomPolicyError) -> RoomLifecycleError {
    match error {
        RoomPolicyError::CoordinatorRequiredForOptIn => validation_error(
            "reply_policy.coordinator_principal_id",
            "required",
            "Coordinator principal is required when reply policy mode is coordinator_opt_in.",
        ),
        RoomPolicyError::CoordinatorForbiddenInExplicitOnly => validation_error(
            "reply_policy.coordinator_principal_id",
            "not_allowed",
            "Coordinator principal must be null when reply policy mode is explicit_only.",
        ),
        RoomPolicyError::CoordinatorMustBeBot { .. } => validation_error(
            "reply_policy.coordinator_principal_id",
            "invalid_bot_principal",
            "Coordinator principal must be a bot.",
        ),
        RoomPolicyError::ExecutionLimitOutOfBounds { .. } => validation_error(
            "execution_limits",
            "out_of_range",
            "Execution limit value is outside allowed workspace ceilings.",
        ),
        RoomPolicyError::ExecutionLimitCannotBeRaised { .. } => validation_error(
            "execution_limits",
            "limit_cannot_be_raised",
            "Room execution limits may only be lowered, never raised.",
        ),
        RoomPolicyError::InvalidTemporaryTtlHours { .. } => validation_error(
            "ttl_hours",
            "out_of_range",
            "Temporary room lifetime must be between 1 and 168 hours.",
        ),
        RoomPolicyError::InvalidPurgeWindowMinutes { .. } => validation_error(
            "purge_within_minutes",
            "out_of_range",
            "Purge window must be between 1 and 60 minutes.",
        ),
        RoomPolicyError::BlankPolicyReason | RoomPolicyError::PolicyReasonTooLong { .. } => {
            validation_error(
                "policy_reason",
                "invalid_length",
                "Policy reason must be non-blank and within allowed length.",
            )
        }
        _ => validation_error(
            "$body",
            "invalid_policy",
            "Room policy configuration violates domain invariants.",
        ),
    }
}

fn map_policy_transition_error(error: RoomPolicyError) -> RoomLifecycleError {
    match error {
        RoomPolicyError::StalePolicyRevision { .. } => RoomLifecycleError::Conflict {
            code: RoomConflictCode::StalePolicyRevision,
        },
        RoomPolicyError::TemporaryRoomAlreadyExpired { .. }
        | RoomPolicyError::RoomNotActive {
            status: RoomStatus::Expired,
        } => RoomLifecycleError::Conflict {
            code: RoomConflictCode::RoomExpired,
        },
        RoomPolicyError::RoomNotActive {
            status: RoomStatus::Archived,
        }
        | RoomPolicyError::OperationRequiresTemporaryRoom => RoomLifecycleError::Conflict {
            code: RoomConflictCode::RoomReadOnly,
        },
        RoomPolicyError::InvalidTemporaryTtlHours { .. } => validation_error(
            "extend_hours",
            "out_of_range",
            "Renewal extension must be between 1 and 168 hours.",
        ),
        other => map_policy_validation_error(other),
    }
}

fn parse_room_kind(value: &str) -> Result<RoomKind, RoomLifecycleError> {
    match value {
        "persistent" => Ok(RoomKind::Persistent),
        "temporary" => Ok(RoomKind::Temporary),
        _ => Err(RoomLifecycleError::CorruptData("invalid room_kind")),
    }
}

fn parse_room_status(value: &str) -> Result<RoomStatus, RoomLifecycleError> {
    match value {
        "active" => Ok(RoomStatus::Active),
        "archived" => Ok(RoomStatus::Archived),
        "expired" => Ok(RoomStatus::Expired),
        _ => Err(RoomLifecycleError::CorruptData("invalid room_status")),
    }
}

fn parse_reply_policy_mode(value: &str) -> Result<RoomReplyPolicyMode, RoomLifecycleError> {
    match value {
        "explicit_only" => Ok(RoomReplyPolicyMode::ExplicitOnly),
        "coordinator_opt_in" => Ok(RoomReplyPolicyMode::CoordinatorOptIn),
        _ => Err(RoomLifecycleError::CorruptData("invalid reply_policy_mode")),
    }
}

/// Validates `^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$` contract identifiers
/// bounded to at most 128 ASCII bytes.
pub fn is_contract_identifier(value: &str) -> bool {
    if value.len() > MAX_CONTRACT_IDENTIFIER_BYTES {
        return false;
    }
    let Some((prefix, suffix)) = value.split_once('_') else {
        return false;
    };
    let valid_prefix = prefix
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase())
        && prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let valid_suffix = suffix
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && suffix.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        });
    valid_prefix && valid_suffix
}

fn derive_promotion_record_id(room_id: &RoomId, room_revision: i64, occurred_at: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:room_promotion_record:v1\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(room_revision.to_be_bytes());
    hasher.update(b"\0");
    hasher.update(occurred_at.as_bytes());
    let digest = hasher.finalize();
    format!("prm_{}", encode_hex(&digest[..12]))
}

fn parse_utc_epoch_secs(value: &str) -> Result<u64, RoomLifecycleError> {
    let bytes = value.as_bytes();
    if bytes.len() < 20
        || bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || bytes.get(10) != Some(&b'T')
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
        || bytes.last() != Some(&b'Z')
    {
        return Err(RoomLifecycleError::CorruptData(
            "timestamp must be canonical UTC ending in Z",
        ));
    }
    let parsed = DateTime::parse_from_rfc3339(value)
        .map_err(|_| RoomLifecycleError::CorruptData("invalid RFC 3339 timestamp"))?;
    u64::try_from(parsed.timestamp())
        .map_err(|_| RoomLifecycleError::CorruptData("timestamp precedes Unix epoch"))
}

fn format_epoch_secs_utc(epoch_secs: u64) -> Result<String, RoomLifecycleError> {
    let secs = i64::try_from(epoch_secs)
        .map_err(|_| RoomLifecycleError::CorruptData("timestamp out of range"))?;
    let dt = DateTime::<Utc>::from_timestamp(secs, 0)
        .ok_or(RoomLifecycleError::CorruptData("invalid UTC timestamp"))?;
    Ok(dt.to_rfc3339_opts(SecondsFormat::Secs, true))
}

fn non_neg_u64(value: i64, message: &'static str) -> Result<u64, RoomLifecycleError> {
    u64::try_from(value).map_err(|_| RoomLifecycleError::CorruptData(message))
}

fn non_neg_u32(value: i64, message: &'static str) -> Result<u32, RoomLifecycleError> {
    u32::try_from(value).map_err(|_| RoomLifecycleError::CorruptData(message))
}

const fn bool_to_int(value: bool) -> i64 {
    if value { 1 } else { 0 }
}
