//! Durable room membership roles, identity-bound expiring/revocable invitations,
//! bot capability disclosures, participant removal with atomic work cancellation,
//! and reusable server-side history-boundary enforcement (`terminalq-02-rooms:T205`).
//!
//! All state mutations execute inside short `BEGIN IMMEDIATE` SQLite transactions
//! so membership rows, roster revisions, cancelled work, idempotency records and
//! durable events commit atomically.

#![forbid(unsafe_code)]

use crate::idempotency::{NewIdempotencyRecord, RequestFingerprint, insert_record, load_record};
use crate::room_lifecycle::{
    BotCapabilityDisclosureRecord, RoomConflictCode, RoomMemberRecord, RoomValidationError,
    UnreadCountsRecord,
};
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::membership::{
    BotCapabilityDisclosure, HistoryBoundary, HistoryBoundaryMode, InvitationId,
    MAX_CONTEXT_SUMMARY_LEN, RoomAction, RoomInvitation, RoomInvitationStatus, RoomMember,
    RoomMemberStatus, RoomMembershipRole,
};
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{RoomKind, RoomStatus};

/// Default invitation lifetime in hours when not explicitly supplied.
pub const DEFAULT_INVITATION_EXPIRES_IN_HOURS: u32 = 24;

/// Minimum allowed invitation lifetime in hours (`contracts/openapi.yaml`).
pub const MIN_INVITATION_EXPIRES_IN_HOURS: u32 = 1;

/// Maximum allowed invitation lifetime in hours (`contracts/openapi.yaml`).
pub const MAX_INVITATION_EXPIRES_IN_HOURS: u32 = 168;

const DEFAULT_BOT_OPERATOR_NAME: &str = "TerminalQ Local Runtime";
const DEFAULT_BOT_PROCESSING_DESTINATION: &str = "local-loopback-synthetic";
const DEFAULT_BOT_MEMBER_CAPABILITIES: &[&str] = &["room.read", "room.dispatch"];
const DEFAULT_BOT_VIEWER_CAPABILITIES: &[&str] = &["room.read"];
const PARTICIPANT_REMOVED_REASON: &str = "participant_removed";
const MAX_REASON_CHARS: usize = 240;
const MAX_PARENT_EXCERPT_CHARS: usize = 240;

const OP_ROOM_MEMBER_UPDATE: &str = "roomMemberUpdate";
const OP_ROOM_INVITATION_CREATE: &str = "roomInvitationCreate";
const OP_ROOM_INVITATION_REVOKE: &str = "roomInvitationRevoke";
const OP_INVITATION_ACCEPT: &str = "invitationAccept";

/// Controlled failures returned by [`MembershipStore`].
#[derive(Debug)]
pub enum MembershipStoreError {
    Validation(Vec<RoomValidationError>),
    Conflict { code: RoomConflictCode },
    Forbidden,
    RoomNotFound,
    NotFound,
    RoomExpired,
    Storage(sqlx::Error),
    CorruptData(&'static str),
}

impl fmt::Display for MembershipStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errors) => {
                write!(
                    f,
                    "membership validation failed ({} error(s))",
                    errors.len()
                )
            }
            Self::Conflict { code } => write!(f, "membership conflict: {}", code.as_str()),
            Self::Forbidden => {
                f.write_str("principal is not permitted to perform this room membership operation")
            }
            Self::RoomNotFound => f.write_str("room does not exist"),
            Self::NotFound => f.write_str("requested membership resource does not exist"),
            Self::RoomExpired => f.write_str("temporary room has expired"),
            Self::Storage(error) => write!(f, "membership storage error: {error}"),
            Self::CorruptData(detail) => write!(f, "corrupt membership state: {detail}"),
        }
    }
}

impl std::error::Error for MembershipStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for MembershipStoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

/// Wire-compatible history boundary matching `components.schemas.HistoryBoundary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryBoundaryRecord {
    pub mode: String,
    pub visible_from_seq: u64,
    pub visible_through_seq: Option<u64>,
    pub summary: String,
}

impl HistoryBoundaryRecord {
    pub fn from_domain(boundary: &HistoryBoundary) -> Self {
        Self {
            mode: boundary.mode().as_str().to_owned(),
            visible_from_seq: boundary.visible_from_seq(),
            visible_through_seq: boundary.visible_through_seq(),
            summary: boundary.summary().to_owned(),
        }
    }
}

/// Wire-compatible member list matching `components.schemas.RoomMemberList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMemberListRecord {
    pub room_id: String,
    pub roster_revision: u64,
    pub members: Vec<RoomMemberRecord>,
}

/// Wire-compatible removal outcome matching `components.schemas.RoomMemberRemovalResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMemberRemovalResultRecord {
    pub room_id: String,
    pub principal_id: String,
    pub removed: bool,
    pub roster_revision: u64,
    pub room_revision: u64,
    pub cancelled_turn_ids: Vec<String>,
    pub cancelled_run_ids: Vec<String>,
    pub authorship_retained: bool,
    pub removed_at: String,
}

/// Wire-compatible invitation matching `components.schemas.RoomInvitation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomInvitationRecord {
    pub invitation_id: String,
    pub room_id: String,
    pub room_title: String,
    pub invitation_code: String,
    pub invitee_principal_id: String,
    pub invitee_kind: String,
    pub invitee_display_name: String,
    pub invited_by_principal_id: String,
    pub room_role: String,
    pub status: String,
    pub revision: u64,
    pub history_boundary: HistoryBoundaryRecord,
    pub included_context_summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_disclosure: Option<BotCapabilityDisclosureRecord>,
    pub owner_confirmed_disclosure: bool,
    pub created_at: String,
    pub expires_at: String,
    pub resolved_at: Option<String>,
}

/// Wire-compatible invitation list matching `components.schemas.RoomInvitationList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomInvitationListRecord {
    pub room_id: String,
    pub invitations: Vec<RoomInvitationRecord>,
}

/// Wire-compatible pre-join invitation preview matching `components.schemas.RoomInvitationPreview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomInvitationPreviewRecord {
    pub invitation: RoomInvitationRecord,
    pub personal_resource_access_granted: bool,
    pub private_publish_permission_granted: bool,
    pub can_accept: bool,
    pub unavailable_reason: Option<String>,
}

/// Wire-compatible acceptance outcome matching `components.schemas.RoomInvitationAcceptResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomInvitationAcceptResultRecord {
    pub invitation: RoomInvitationRecord,
    pub member: RoomMemberRecord,
    pub room_id: String,
    pub roster_revision: u64,
    pub room_revision: u64,
}

/// Authoritative server-side participant view returned by [`MembershipStore::authorize_action`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedParticipant {
    pub room_id: RoomId,
    pub principal_id: PrincipalId,
    pub kind: PrincipalKind,
    pub display_name: String,
    pub role: RoomMembershipRole,
    pub history_boundary: HistoryBoundary,
    pub room_status: RoomStatus,
    pub roster_revision: u64,
    pub policy_revision: u64,
    pub personal_resource_access_granted: bool,
    pub private_publish_permission_granted: bool,
}

/// Minimal principal summary for history-bounded message projections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundedPrincipalSummary {
    pub principal_id: String,
    pub kind: String,
    pub display_name: String,
}

/// History-bounded parent reference matching `components.schemas.ParentMessageSummary`.
///
/// Omits author metadata, excerpt text and citations whenever the parent message
/// precedes the caller's `history_visible_from_seq`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParentMessageSummaryRecord {
    pub contribution_id: String,
    pub root_contribution_id: String,
    pub restricted_by_history_boundary: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<BoundedPrincipalSummary>,
    pub excerpt: Option<String>,
}

/// History-bounded committed message projection preserving original authorship.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryBoundedMessageRecord {
    pub contribution_id: String,
    pub room_id: String,
    pub room_seq: u64,
    pub order: u64,
    pub author: BoundedPrincipalSummary,
    pub contribution_kind: String,
    pub title: String,
    pub body: String,
    pub summary: String,
    pub status: String,
    pub root_contribution_id: Option<String>,
    pub parent_contribution_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_summary: Option<ParentMessageSummaryRecord>,
    pub created_at: String,
}

/// History-bounded search/preview document projection (`message` or `artifact`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryBoundedSearchDocRecord {
    pub hit_id: String,
    pub room_id: String,
    pub kind: String,
    pub entity_id: String,
    pub room_seq: u64,
    pub author_principal_id: Option<String>,
    pub author_display_name: String,
    pub title: String,
    pub body: String,
    pub created_at: String,
}

/// History-bounded bot execution context packet (R005).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundedBotContextRecord {
    pub room_id: String,
    pub bot_principal_id: String,
    pub visible_from_seq: u64,
    pub input_cutoff_seq: u64,
    pub messages: Vec<HistoryBoundedMessageRecord>,
    pub artifacts: Vec<HistoryBoundedSearchDocRecord>,
    pub personal_resource_access_granted: bool,
    pub private_publish_permission_granted: bool,
}

/// History-bounded durable event projection for authorized replay filtering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryBoundedEventRecord {
    pub event_id: String,
    pub room_id: String,
    pub room_seq: u64,
    pub event_type: String,
    pub entity_id: String,
    pub entity_revision: u64,
    pub occurred_at: String,
    pub payload_json: String,
}

/// Command for `PATCH /api/v1/rooms/{room_id}/members/{principal_id}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateMemberCommand {
    /// Stop or resume new responses without changing the bot's grants.
    pub bot_paused: Option<bool>,
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub target_principal_id: PrincipalId,
    pub room_role: Option<RoomMembershipRole>,
    pub history_visible_from_seq: Option<u64>,
    pub expected_roster_revision: u64,
    pub idempotency_key: Option<IdempotencyKey>,
    pub now: String,
}

/// Command for `DELETE /api/v1/rooms/{room_id}/members/{principal_id}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveMemberCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub target_principal_id: PrincipalId,
    pub expected_roster_revision: Option<u64>,
    pub now: String,
}

/// Command for `POST /api/v1/rooms/{room_id}/invitations`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateInvitationCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub invitee_principal_id: PrincipalId,
    pub invitee_kind: PrincipalKind,
    pub room_role: RoomMembershipRole,
    pub history_mode: HistoryBoundaryMode,
    pub history_visible_from_seq: Option<u64>,
    pub history_visible_through_seq: Option<u64>,
    pub expires_in_hours: Option<u32>,
    pub confirm_bot_disclosure: Option<bool>,
    pub expected_roster_revision: Option<u64>,
    pub idempotency_key: IdempotencyKey,
    pub now: String,
}

/// Command for `POST /api/v1/rooms/{room_id}/invitations/{invitation_id}/revoke`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeInvitationCommand {
    pub room_id: RoomId,
    pub invitation_id: InvitationId,
    pub actor_principal_id: PrincipalId,
    pub reason: Option<String>,
    pub expected_roster_revision: Option<u64>,
    pub idempotency_key: IdempotencyKey,
    pub now: String,
}

/// Command for `POST /api/v1/invitations/{invitation_id}/accept`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptInvitationCommand {
    pub invitation_id: InvitationId,
    pub actor_principal_id: PrincipalId,
    pub confirm_role_and_boundary: bool,
    pub invitation_code: Option<String>,
    pub idempotency_key: IdempotencyKey,
    pub now: String,
}

/// Durable SQLite store for room membership, invitations and history boundaries.
#[derive(Debug, Clone)]
pub struct MembershipStore {
    pool: SqlitePool,
    shared_human_rooms_enabled: bool,
}

impl MembershipStore {
    /// Creates a store with D001 launch sharing disabled by default.
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            shared_human_rooms_enabled: false,
        }
    }

    /// Configures the D001 launch feature flag for multi-principal tests.
    pub const fn with_shared_human_rooms_enabled(mut self, enabled: bool) -> Self {
        self.shared_human_rooms_enabled = enabled;
        self
    }

    pub const fn shared_human_rooms_enabled(&self) -> bool {
        self.shared_human_rooms_enabled
    }

    pub const fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Lists room members, roles, history boundaries and bot disclosures for an
    /// active authorized participant (`GET /api/v1/rooms/{room_id}/members`).
    pub async fn list_members(
        &self,
        actor_principal_id: &PrincipalId,
        room_id: &RoomId,
        now: &str,
    ) -> Result<RoomMemberListRecord, MembershipStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;
        let state = load_room_state_tx(&mut conn, room_id).await?;
        ensure_active_member_for_read(&mut conn, room_id, actor_principal_id, &state, now_epoch)
            .await?;
        let members = load_room_members_tx(&mut conn, room_id).await?;
        Ok(RoomMemberListRecord {
            room_id: state.room_id,
            roster_revision: state.roster_revision,
            members,
        })
    }

    /// Owner-only update of a participant's room role, bot availability or history boundary
    /// (`PATCH /api/v1/rooms/{room_id}/members/{principal_id}`).
    pub async fn update_member(
        &self,
        command: UpdateMemberCommand,
    ) -> Result<RoomMemberRecord, MembershipStoreError> {
        let now_epoch = parse_utc_epoch_secs(&command.now)?;
        if command.bot_paused.is_some()
            && (command.room_role.is_some() || command.history_visible_from_seq.is_some())
        {
            return Err(validation_error(
                "bot_paused",
                "separate_change",
                "Change bot availability separately from room permissions.",
            ));
        }
        if command.room_role.is_none()
            && command.history_visible_from_seq.is_none()
            && command.bot_paused.is_none()
        {
            return Err(validation_error(
                "$body",
                "at_least_one_field_required",
                "Provide room_role, history_visible_from_seq or bot_paused.",
            ));
        }
        if let Some(seq) = command.history_visible_from_seq {
            if seq > i64::MAX as u64 {
                return Err(validation_error(
                    "history_visible_from_seq",
                    "out_of_range",
                    "History visibility sequence exceeds supported integer range.",
                ));
            }
        }

        let fingerprint = fingerprint_update_member(&command);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let (state, _owner_display_name) =
            load_room_for_owner_mutation(&mut tx, &command.room_id, &command.actor_principal_id)
                .await?;

        if let Some(key) = command.idempotency_key.as_ref() {
            if let Some(existing) = load_record(
                &mut tx,
                &command.actor_principal_id,
                OP_ROOM_MEMBER_UPDATE,
                key,
            )
            .await?
            {
                if existing.room_id != command.room_id.as_str()
                    || existing.request_fingerprint.as_slice() != fingerprint.as_bytes().as_slice()
                {
                    return Err(MembershipStoreError::Conflict {
                        code: RoomConflictCode::ConflictingIdempotencyKey,
                    });
                }
                if is_effectively_expired(
                    state.room_kind,
                    state.room_status,
                    state.expires_at.as_deref(),
                    now_epoch,
                )? {
                    return Err(MembershipStoreError::Conflict {
                        code: RoomConflictCode::RoomExpired,
                    });
                }
                let stored_json =
                    load_receipt_json(&mut tx, &command.room_id, &existing.resource_id)
                        .await?
                        .ok_or(MembershipStoreError::CorruptData(
                            "missing idempotency receipt",
                        ))?;
                let member: RoomMemberRecord = serde_json::from_str(&stored_json)
                    .map_err(|_| MembershipStoreError::CorruptData("corrupt member receipt"))?;
                tx.commit().await?;
                return Ok(member);
            }
        }

        ensure_room_mutable(&state, now_epoch)?;
        check_expected_roster_revision(command.expected_roster_revision, state.roster_revision)?;

        let target =
            load_single_member_row(&mut tx, &command.room_id, &command.target_principal_id)
                .await?
                .ok_or(MembershipStoreError::NotFound)?;
        if target.status != RoomMemberStatus::Active.as_str() {
            return Err(MembershipStoreError::NotFound);
        }

        let target_is_owner = target.principal_id == state.owner_principal_id;
        let target_is_bot = target.kind == "bot";

        if let Some(new_role) = command.room_role {
            if target_is_bot && new_role == RoomMembershipRole::Owner {
                return Err(validation_error(
                    "room_role",
                    "bot_cannot_be_owner",
                    "Registered bots may only hold member or viewer roles, never owner.",
                ));
            }
            if !target_is_owner && new_role == RoomMembershipRole::Owner {
                return Err(validation_error(
                    "room_role",
                    "owner_role_immutable",
                    "Only the room owner may hold the owner role.",
                ));
            }
            if target_is_owner && new_role != RoomMembershipRole::Owner {
                return Err(validation_error(
                    "room_role",
                    "owner_role_immutable",
                    "Room owner role cannot be downgraded.",
                ));
            }
            if target_is_bot
                && new_role == RoomMembershipRole::Viewer
                && state.coordinator_principal_id.as_deref()
                    == Some(command.target_principal_id.as_str())
            {
                return Err(validation_error(
                    "room_role",
                    "coordinator_cannot_be_viewer",
                    "Clear the room coordinator before changing this bot to viewer.",
                ));
            }
        }

        if target_is_owner && command.history_visible_from_seq.is_some_and(|seq| seq > 0) {
            return Err(validation_error(
                "history_visible_from_seq",
                "owner_history_immutable",
                "Room owner history visibility cannot be restricted above sequence 0.",
            ));
        }

        let next_role = command
            .room_role
            .map(|r| r.as_str().to_owned())
            .unwrap_or_else(|| target.room_role.clone());
        let next_visible_from = command
            .history_visible_from_seq
            .map(|seq| seq as i64)
            .unwrap_or(target.history_visible_from_seq);

        if let Some(pause) = command.bot_paused {
            if !target_is_bot || next_role != "member" {
                return Err(validation_error(
                    "bot_paused",
                    "bot_required",
                    "Only a bot with member access can be paused.",
                ));
            }
            let principal = command.target_principal_id.as_str();
            if pause {
                if principal == crate::room_lifecycle::DEFAULT_NIGHT_WIRE_COORDINATOR_PRINCIPAL_ID
                    || state.coordinator_principal_id.as_deref() == Some(principal)
                {
                    return Err(validation_error(
                        "bot_paused",
                        "lead_required",
                        "The desk chief and room coordinator stay available.",
                    ));
                }
                let another_responder: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM room_member_details m \
                     JOIN room_members rm USING (room_id, principal_id) \
                     JOIN principals p ON p.id = m.principal_id \
                     LEFT JOIN bots b ON b.principal_id = m.principal_id \
                     WHERE m.room_id = ? AND m.principal_id != ? AND p.kind = 'bot' \
                     AND m.status = 'active' AND m.room_role = 'member' \
                     AND COALESCE(b.status, 'active') = 'active' \
                     AND COALESCE(m.availability_status, 'available') NOT IN ('paused','unavailable'))"
                ).bind(command.room_id.as_str()).bind(principal).fetch_one(&mut *tx).await?;
                if !another_responder {
                    return Err(validation_error(
                        "bot_paused",
                        "last_responder",
                        "Keep one bot available in this room.",
                    ));
                }
            }
            let busy: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM room_bot_runs WHERE room_id = ? \
                 AND bot_principal_id = ? AND status IN ('queued','running','awaiting_approval'))",
            )
            .bind(command.room_id.as_str())
            .bind(principal)
            .fetch_one(&mut *tx)
            .await?;
            if busy
                || !matches!(
                    target.availability_status.as_deref(),
                    None | Some("available" | "paused")
                )
            {
                return Err(validation_error(
                    "bot_paused",
                    "bot_busy",
                    "Wait for this bot to finish before changing its availability.",
                ));
            }
            let availability = if pause {
                crate::user_room_state::BotAvailabilityStatus::Paused
            } else {
                crate::user_room_state::BotAvailabilityStatus::Available
            };
            sqlx::query(
                "UPDATE room_member_details SET availability_status = ?, availability_label = ? \
                         WHERE room_id = ? AND principal_id = ?",
            )
            .bind(availability.as_str())
            .bind(availability.default_status_text())
            .bind(command.room_id.as_str())
            .bind(principal)
            .execute(&mut *tx)
            .await?;
        } else if target_is_bot {
            let next_role_enum = parse_room_role(&next_role)?;
            // Fail closed: NULL or empty effective_permissions_json never expands to requested capabilities.
            let current_effective: Vec<String> = match target.effective_permissions_json.as_deref()
            {
                Some(raw) => serde_json::from_str(raw).map_err(|_| {
                    MembershipStoreError::CorruptData("invalid effective_permissions_json")
                })?,
                None => Vec::new(),
            };
            let adjusted_effective = if command.room_role.is_some() {
                narrow_bot_effective_permissions(next_role_enum, &current_effective)
            } else {
                current_effective
            };
            let effective_json = serde_json::to_string(&adjusted_effective).map_err(|_| {
                MembershipStoreError::CorruptData("failed to serialize bot permissions")
            })?;
            sqlx::query(
                "UPDATE room_member_details SET \
                     room_role = ?, \
                     history_visible_from_seq = ?, \
                     effective_permissions_json = ? \
                 WHERE room_id = ? AND principal_id = ?",
            )
            .bind(&next_role)
            .bind(next_visible_from)
            .bind(&effective_json)
            .bind(command.room_id.as_str())
            .bind(command.target_principal_id.as_str())
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE room_member_details SET \
                     room_role = ?, \
                     history_visible_from_seq = ? \
                 WHERE room_id = ? AND principal_id = ?",
            )
            .bind(&next_role)
            .bind(next_visible_from)
            .bind(command.room_id.as_str())
            .bind(command.target_principal_id.as_str())
            .execute(&mut *tx)
            .await?;
        }

        let next_roster_revision =
            state
                .roster_revision
                .checked_add(1)
                .ok_or(MembershipStoreError::CorruptData(
                    "roster_revision overflow",
                ))?;
        sqlx::query(
            "UPDATE room_settings SET roster_revision = ?, updated_at = ? WHERE room_id = ?",
        )
        .bind(next_roster_revision as i64)
        .bind(&command.now)
        .bind(command.room_id.as_str())
        .execute(&mut *tx)
        .await?;

        ensure_room_scoped_resource(
            &mut tx,
            &command.room_id,
            command.room_id.as_str(),
            &command.now,
        )
        .await?;
        let (room_revision, event_seq) = advance_room_head(&mut tx, &command.room_id, true).await?;
        let payload = serde_json::json!({
            "room_id": command.room_id.as_str(),
            "revision": room_revision,
            "room_kind": state.room_kind.as_str(),
            "room_status": state.room_status.as_str(),
            "policy_revision": state.policy_revision,
            "roster_revision": next_roster_revision,
            "title": state.title,
            "purpose": state.purpose,
            "expires_at": state.expires_at,
        });
        append_durable_event(
            &mut tx,
            &command.room_id,
            event_seq,
            "room.updated",
            command.room_id.as_str(),
            room_revision,
            "mutation",
            Some(&command.actor_principal_id),
            &command.now,
            &payload,
        )
        .await?;

        let updated_row =
            load_single_member_row(&mut tx, &command.room_id, &command.target_principal_id)
                .await?
                .ok_or(MembershipStoreError::CorruptData(
                    "updated member row missing",
                ))?;
        let updated_member = member_row_to_record(updated_row)?;

        if let Some(key) = command.idempotency_key.as_ref() {
            let receipt_id = derive_receipt_id(
                "rcpt_memupd",
                &command.room_id,
                command.target_principal_id.as_str(),
                room_revision,
                &command.now,
            );
            store_receipt_and_idempotency(
                &mut tx,
                &command.room_id,
                &command.actor_principal_id,
                OP_ROOM_MEMBER_UPDATE,
                key,
                &fingerprint,
                &receipt_id,
                &updated_member,
                room_revision,
                next_roster_revision as i64,
                event_seq,
                event_seq,
                &command.now,
            )
            .await?;
        }

        tx.commit().await?;
        Ok(updated_member)
    }

    /// Owner-only participant removal (`DELETE /api/v1/rooms/{room_id}/members/{principal_id}`).
    ///
    /// Atomically cancels active and queued work by or for the removed participant,
    /// revokes their pending room invitations, removes active membership so streams
    /// and subsequent reads are denied, commits an authoritative `member.removed`
    /// durable event, and preserves historical authorship on all prior messages.
    pub async fn remove_member(
        &self,
        command: RemoveMemberCommand,
    ) -> Result<RoomMemberRemovalResultRecord, MembershipStoreError> {
        let now_epoch = parse_utc_epoch_secs(&command.now)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let (state, _) =
            load_room_for_owner_mutation(&mut tx, &command.room_id, &command.actor_principal_id)
                .await?;
        ensure_room_mutable(&state, now_epoch)?;
        if let Some(expected) = command.expected_roster_revision {
            check_expected_roster_revision(expected, state.roster_revision)?;
        }

        if command.target_principal_id.as_str() == state.owner_principal_id {
            return Err(validation_error(
                "principal_id",
                "owner_cannot_be_removed",
                "The room owner cannot be removed from the room.",
            ));
        }

        let target =
            load_single_member_row(&mut tx, &command.room_id, &command.target_principal_id)
                .await?
                .ok_or(MembershipStoreError::NotFound)?;

        if target.status == RoomMemberStatus::Removed.as_str() {
            let removed_at = target.removed_at.unwrap_or_else(|| command.now.clone());
            tx.commit().await?;
            return Ok(RoomMemberRemovalResultRecord {
                room_id: state.room_id,
                principal_id: command.target_principal_id.as_str().to_owned(),
                removed: false,
                roster_revision: state.roster_revision,
                room_revision: state.room_revision,
                cancelled_turn_ids: Vec::new(),
                cancelled_run_ids: Vec::new(),
                authorship_retained: true,
                removed_at,
            });
        }

        let cancellation = cancel_participant_work_tx(
            &mut tx,
            &command.room_id,
            &command.target_principal_id,
            &command.now,
        )
        .await?;

        // Revoke any pending invitations in this room bound to the removed participant.
        let revoked_invitations: Vec<(String, String, String, i64, String)> = sqlx::query_as(
            "SELECT invitation_id, room_role, expires_at, revision, invitee_principal_id \
             FROM room_invitations \
             WHERE room_id = ? AND invitee_principal_id = ? AND status = 'pending' \
             ORDER BY invitation_id ASC",
        )
        .bind(command.room_id.as_str())
        .bind(command.target_principal_id.as_str())
        .fetch_all(&mut *tx)
        .await?;

        if !revoked_invitations.is_empty() {
            sqlx::query(
                "UPDATE room_invitations SET \
                     status = 'revoked', \
                     revision = revision + 1, \
                     revoke_reason = ?, \
                     resolved_at = ? \
                 WHERE room_id = ? AND invitee_principal_id = ? AND status = 'pending'",
            )
            .bind(PARTICIPANT_REMOVED_REASON)
            .bind(&command.now)
            .bind(command.room_id.as_str())
            .bind(command.target_principal_id.as_str())
            .execute(&mut *tx)
            .await?;
        }

        // Remove active membership (denies EventStore/SSE and reads) while keeping
        // `room_member_details` (status='removed') and all `room_messages` authorship intact.
        sqlx::query("DELETE FROM room_members WHERE room_id = ? AND principal_id = ?")
            .bind(command.room_id.as_str())
            .bind(command.target_principal_id.as_str())
            .execute(&mut *tx)
            .await?;

        sqlx::query(
            "UPDATE room_member_details SET status = 'removed', removed_at = ? \
             WHERE room_id = ? AND principal_id = ?",
        )
        .bind(&command.now)
        .bind(command.room_id.as_str())
        .bind(command.target_principal_id.as_str())
        .execute(&mut *tx)
        .await?;

        let next_roster_revision =
            state
                .roster_revision
                .checked_add(1)
                .ok_or(MembershipStoreError::CorruptData(
                    "roster_revision overflow",
                ))?;
        let cleared_coordinator_policy_rev =
            if state.coordinator_principal_id.as_deref()
                == Some(command.target_principal_id.as_str())
            {
                let next_policy_revision = state.policy_revision.checked_add(1).ok_or(
                    MembershipStoreError::CorruptData("policy_revision overflow"),
                )?;
                sqlx::query(
                    "UPDATE room_settings SET \
                     reply_policy_mode = 'explicit_only', \
                     coordinator_principal_id = NULL, \
                     policy_revision = ?, \
                     roster_revision = ?, \
                     updated_at = ? \
                 WHERE room_id = ?",
                )
                .bind(next_policy_revision as i64)
                .bind(next_roster_revision as i64)
                .bind(&command.now)
                .bind(command.room_id.as_str())
                .execute(&mut *tx)
                .await?;
                Some(next_policy_revision)
            } else {
                sqlx::query(
                "UPDATE room_settings SET roster_revision = ?, updated_at = ? WHERE room_id = ?",
            )
            .bind(next_roster_revision as i64)
            .bind(&command.now)
            .bind(command.room_id.as_str())
            .execute(&mut *tx)
            .await?;
                None
            };

        // Advance room revision once for the atomic removal, emitting ordered durable events.
        let mut incremented_room_rev = false;

        for run in &cancellation.cancelled_room_runs {
            let (_, seq) =
                advance_room_head(&mut tx, &command.room_id, !incremented_room_rev).await?;
            incremented_room_rev = true;
            let entity_id =
                ensure_event_entity_resource(&mut tx, &command.room_id, &run.run_id, &command.now)
                    .await?;
            let payload = serde_json::json!({
                "run_id": run.run_id,
                "turn_id": run.turn_id,
                "bot_principal_id": run.bot_principal_id,
                "status": "cancelled",
                "revision": run.new_revision,
                "execution_generation": run.new_execution_generation,
                "queue_position": serde_json::Value::Null,
                "contribution_id": serde_json::Value::Null,
                "failure_reason": PARTICIPANT_REMOVED_REASON,
            });
            append_durable_event(
                &mut tx,
                &command.room_id,
                seq,
                "bot.run.updated",
                &entity_id,
                run.new_revision,
                "mutation",
                Some(&command.actor_principal_id),
                &command.now,
                &payload,
            )
            .await?;
        }

        for turn in &cancellation.cancelled_turns {
            let (_, seq) =
                advance_room_head(&mut tx, &command.room_id, !incremented_room_rev).await?;
            incremented_room_rev = true;
            let entity_id = ensure_event_entity_resource(
                &mut tx,
                &command.room_id,
                &turn.turn_id,
                &command.now,
            )
            .await?;
            let payload = serde_json::json!({
                "turn_id": turn.turn_id,
                "trigger_contribution_id": turn.trigger_contribution_id,
                "status": turn.new_status,
                "revision": turn.new_revision,
                "input_cutoff_seq": turn.input_cutoff_seq,
                "missing_count": turn.missing_count,
                "coordinator_synthesis_contribution_id": serde_json::Value::Null,
            });
            append_durable_event(
                &mut tx,
                &command.room_id,
                seq,
                "turn.updated",
                &entity_id,
                turn.new_revision,
                "mutation",
                Some(&command.actor_principal_id),
                &command.now,
                &payload,
            )
            .await?;
        }

        for (inv_id, room_role, expires_at, old_rev, invitee_id) in &revoked_invitations {
            let new_inv_rev = old_rev
                .checked_add(1)
                .ok_or(MembershipStoreError::CorruptData(
                    "invitation revision overflow",
                ))?;
            let (_, seq) =
                advance_room_head(&mut tx, &command.room_id, !incremented_room_rev).await?;
            incremented_room_rev = true;
            let entity_id =
                ensure_event_entity_resource(&mut tx, &command.room_id, inv_id, &command.now)
                    .await?;
            let payload = serde_json::json!({
                "invitation_id": inv_id,
                "invitee_principal_id": invitee_id,
                "invitee_kind": target.kind,
                "room_role": room_role,
                "status": "revoked",
                "revision": new_inv_rev,
                "expires_at": expires_at,
            });
            append_durable_event(
                &mut tx,
                &command.room_id,
                seq,
                "invitation.updated",
                &entity_id,
                new_inv_rev,
                "mutation",
                Some(&command.actor_principal_id),
                &command.now,
                &payload,
            )
            .await?;
        }

        if let Some(new_policy_rev) = cleared_coordinator_policy_rev {
            let (rev, seq) =
                advance_room_head(&mut tx, &command.room_id, !incremented_room_rev).await?;
            incremented_room_rev = true;
            ensure_room_scoped_resource(
                &mut tx,
                &command.room_id,
                command.room_id.as_str(),
                &command.now,
            )
            .await?;
            let room_updated_payload = serde_json::json!({
                "room_id": command.room_id.as_str(),
                "revision": rev,
                "room_kind": state.room_kind.as_str(),
                "room_status": state.room_status.as_str(),
                "policy_revision": new_policy_rev,
                "roster_revision": next_roster_revision,
                "title": state.title,
                "purpose": state.purpose,
                "expires_at": state.expires_at,
            });
            append_durable_event(
                &mut tx,
                &command.room_id,
                seq,
                "room.updated",
                command.room_id.as_str(),
                rev,
                "mutation",
                Some(&command.actor_principal_id),
                &command.now,
                &room_updated_payload,
            )
            .await?;
        }

        let (room_revision, seq) =
            advance_room_head(&mut tx, &command.room_id, !incremented_room_rev).await?;
        let member_entity_id = ensure_event_entity_resource(
            &mut tx,
            &command.room_id,
            command.target_principal_id.as_str(),
            &command.now,
        )
        .await?;
        let removed_payload = serde_json::json!({
            "principal_id": command.target_principal_id.as_str(),
            "kind": target.kind,
            "roster_revision": next_roster_revision,
            "cancelled_run_count": cancellation.cancelled_run_ids.len(),
            "authorship_retained": true,
        });
        append_durable_event(
            &mut tx,
            &command.room_id,
            seq,
            "member.removed",
            &member_entity_id,
            next_roster_revision as i64,
            "mutation",
            Some(&command.actor_principal_id),
            &command.now,
            &removed_payload,
        )
        .await?;

        tx.commit().await?;
        Ok(RoomMemberRemovalResultRecord {
            room_id: state.room_id,
            principal_id: command.target_principal_id.as_str().to_owned(),
            removed: true,
            roster_revision: next_roster_revision,
            room_revision: non_neg_u64(room_revision, "negative room revision")?,
            cancelled_turn_ids: cancellation.cancelled_turn_ids,
            cancelled_run_ids: cancellation.cancelled_run_ids,
            authorship_retained: true,
            removed_at: command.now,
        })
    }

    /// Owner-only list of invitations issued for a room (`GET /api/v1/rooms/{room_id}/invitations`).
    pub async fn list_invitations(
        &self,
        actor_principal_id: &PrincipalId,
        room_id: &RoomId,
        status_filter: Option<RoomInvitationStatus>,
        now: &str,
    ) -> Result<RoomInvitationListRecord, MembershipStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;
        let state = load_room_state_tx(&mut conn, room_id).await?;
        let actor_kind: Option<String> =
            sqlx::query_scalar("SELECT kind FROM principals WHERE id = ?")
                .bind(actor_principal_id.as_str())
                .fetch_optional(&mut *conn)
                .await?;
        if actor_kind.as_deref() != Some("human")
            || state.owner_principal_id != actor_principal_id.as_str()
        {
            return Err(MembershipStoreError::Forbidden);
        }
        if is_effectively_expired(
            state.room_kind,
            state.room_status,
            state.expires_at.as_deref(),
            now_epoch,
        )? {
            return Err(MembershipStoreError::RoomExpired);
        }

        let rows = load_room_invitation_rows(&mut conn, room_id).await?;
        let mut invitations = Vec::new();
        for row in rows {
            let record = invitation_row_to_record(row, now_epoch)?;
            if let Some(filter) = status_filter {
                if record.status != filter.as_str() {
                    continue;
                }
            }
            invitations.push(record);
        }

        Ok(RoomInvitationListRecord {
            room_id: state.room_id,
            invitations,
        })
    }

    /// Owner-only creation of an identity-bound, expiring, revocable room invitation
    /// (`POST /api/v1/rooms/{room_id}/invitations`).
    pub async fn create_invitation(
        &self,
        command: CreateInvitationCommand,
    ) -> Result<RoomInvitationRecord, MembershipStoreError> {
        let now_epoch = parse_utc_epoch_secs(&command.now)?;
        let mut errors = Vec::new();

        if command.room_role == RoomMembershipRole::Owner {
            errors.push(RoomValidationError::new(
                "room_role",
                "owner_role_cannot_be_invited",
                "Invitations may only grant member or viewer roles, never owner.",
            ));
        }

        match command.history_mode {
            HistoryBoundaryMode::FutureOnly => {
                if command.history_visible_from_seq.is_some() {
                    errors.push(RoomValidationError::new(
                        "history_visible_from_seq",
                        "not_allowed",
                        "Future-only invitations must not specify history_visible_from_seq.",
                    ));
                }
                if command.history_visible_through_seq.is_some() {
                    errors.push(RoomValidationError::new(
                        "history_visible_through_seq",
                        "not_allowed",
                        "Future-only invitations must not specify history_visible_through_seq.",
                    ));
                }
            }
            HistoryBoundaryMode::ExplicitRange => {
                let Some(from_seq) = command.history_visible_from_seq else {
                    errors.push(RoomValidationError::new(
                        "history_visible_from_seq",
                        "required",
                        "Explicit-range invitations must specify history_visible_from_seq.",
                    ));
                    return Err(MembershipStoreError::Validation(errors));
                };
                if from_seq > i64::MAX as u64 {
                    errors.push(RoomValidationError::new(
                        "history_visible_from_seq",
                        "out_of_range",
                        "History visibility start sequence exceeds supported integer range.",
                    ));
                }
                if command.history_visible_through_seq.is_some() {
                    errors.push(RoomValidationError::new(
                        "history_visible_through_seq",
                        "unsupported",
                        "Upper history sequence bounds are not supported on room memberships.",
                    ));
                }
            }
        }

        let expires_in_hours = command
            .expires_in_hours
            .unwrap_or(DEFAULT_INVITATION_EXPIRES_IN_HOURS);
        if !(MIN_INVITATION_EXPIRES_IN_HOURS..=MAX_INVITATION_EXPIRES_IN_HOURS)
            .contains(&expires_in_hours)
        {
            errors.push(RoomValidationError::new(
                "expires_in_hours",
                "out_of_range",
                "Invitation expiry must be between 1 and 168 hours.",
            ));
        }

        if command.invitee_kind == PrincipalKind::Bot
            && command.confirm_bot_disclosure != Some(true)
        {
            errors.push(RoomValidationError::new(
                "confirm_bot_disclosure",
                "confirmation_required",
                "Owner must confirm bot operator, destination and permission disclosure.",
            ));
        }

        if !errors.is_empty() {
            return Err(MembershipStoreError::Validation(errors));
        }

        let fingerprint = fingerprint_create_invitation(&command, expires_in_hours);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let (state, owner_display_name) =
            load_room_for_owner_mutation(&mut tx, &command.room_id, &command.actor_principal_id)
                .await?;

        if let Some(existing) = load_record(
            &mut tx,
            &command.actor_principal_id,
            OP_ROOM_INVITATION_CREATE,
            &command.idempotency_key,
        )
        .await?
        {
            if existing.room_id != command.room_id.as_str()
                || existing.request_fingerprint.as_slice() != fingerprint.as_bytes().as_slice()
            {
                return Err(MembershipStoreError::Conflict {
                    code: RoomConflictCode::ConflictingIdempotencyKey,
                });
            }
            if is_effectively_expired(
                state.room_kind,
                state.room_status,
                state.expires_at.as_deref(),
                now_epoch,
            )? {
                return Err(MembershipStoreError::Conflict {
                    code: RoomConflictCode::RoomExpired,
                });
            }
            let row = load_single_invitation_row(&mut tx, &existing.resource_id)
                .await?
                .ok_or(MembershipStoreError::CorruptData(
                    "idempotent invitation missing",
                ))?;
            let record = invitation_row_to_record(row, now_epoch)?;
            tx.commit().await?;
            return Ok(record);
        }

        ensure_room_mutable(&state, now_epoch)?;
        if let Some(expected) = command.expected_roster_revision {
            check_expected_roster_revision(expected, state.roster_revision)?;
        }

        // D001 launch sharing flag: human invitations fail closed while disabled.
        let effective_sharing = self.shared_human_rooms_enabled || state.shared_human_rooms_enabled;
        if command.invitee_kind == PrincipalKind::Human && !effective_sharing {
            return Err(MembershipStoreError::Forbidden);
        }

        // Verify invitee principal exists and matches declared kind.
        let invitee_row: Option<(String, String)> =
            sqlx::query_as("SELECT kind, display_name FROM principals WHERE id = ?")
                .bind(command.invitee_principal_id.as_str())
                .fetch_optional(&mut *tx)
                .await?;
        let Some((db_kind, invitee_display_name)) = invitee_row else {
            return Err(validation_error(
                "invitee_principal_id",
                "unknown_principal",
                "Invitee principal does not exist.",
            ));
        };
        let parsed_db_kind = parse_principal_kind(&db_kind)?;
        if parsed_db_kind != command.invitee_kind {
            return Err(validation_error(
                "invitee_kind",
                "principal_kind_mismatch",
                "Invitee kind does not match the registered principal.",
            ));
        }

        // Reject inviting an already-active member of this room.
        let already_active: bool = sqlx::query_scalar(
            "SELECT EXISTS( \
                 SELECT 1 FROM room_member_details \
                 WHERE room_id = ? AND principal_id = ? AND status = 'active' \
             )",
        )
        .bind(command.room_id.as_str())
        .bind(command.invitee_principal_id.as_str())
        .fetch_one(&mut *tx)
        .await?;
        if already_active {
            return Err(MembershipStoreError::Conflict {
                code: RoomConflictCode::InvitationUnavailable,
            });
        }

        // Resolve bot disclosure from registered bot tables (or safe local synthetic defaults).
        let (domain_bot_disclosure, bot_disclosure_record, owner_confirmed_disclosure) =
            if command.invitee_kind == PrincipalKind::Bot {
                let record = resolve_bot_disclosure_tx(
                    &mut tx,
                    &command.room_id,
                    &command.invitee_principal_id,
                    command.room_role,
                )
                .await?;
                let domain = BotCapabilityDisclosure::new(
                    record.operator_name.clone(),
                    record.processing_destination.clone(),
                    record.requested_capabilities.clone(),
                    record.effective_permissions.clone(),
                    false,
                    false,
                )
                .map_err(|_| MembershipStoreError::CorruptData("invalid bot disclosure"))?;
                (Some(domain), Some(record), true)
            } else {
                (None, None, false)
            };

        // Determine current sequence ceiling across events, messages and search/artifact docs
        // so future-only starts strictly after all prior content.
        let max_content_seq: i64 = sqlx::query_scalar(
            "SELECT MAX(seq) FROM ( \
                 SELECT COALESCE(MAX(room_seq), 0) AS seq FROM room_messages WHERE room_id = ? \
                 UNION ALL \
                 SELECT COALESCE(MAX(room_seq), 0) AS seq FROM room_search_documents WHERE room_id = ? \
             )",
        )
        .bind(command.room_id.as_str())
        .bind(command.room_id.as_str())
        .fetch_one(&mut *tx)
        .await?;
        let current_seq = state
            .last_event_sequence
            .max(non_neg_u64(max_content_seq, "negative room_seq")?);

        // Allocate the room head first so future-only starts strictly after this event too.
        let (room_revision, event_seq) = advance_room_head(&mut tx, &command.room_id, true).await?;
        let seq_ceiling = current_seq.max(non_neg_u64(event_seq, "negative event_seq")?);

        let history_boundary = match command.history_mode {
            HistoryBoundaryMode::FutureOnly => HistoryBoundary::future_only(seq_ceiling)
                .map_err(|_| MembershipStoreError::CorruptData("future_only boundary overflow"))?,
            HistoryBoundaryMode::ExplicitRange => {
                let from_seq = command.history_visible_from_seq.unwrap_or(0);
                let summary = format!("Explicit room history starting from sequence {from_seq}");
                HistoryBoundary::explicit_range(from_seq, None, summary).map_err(|_| {
                    validation_error(
                        "history_visible_from_seq",
                        "invalid_range",
                        "Explicit history range is invalid.",
                    )
                })?
            }
        };

        let expires_at_dt = parse_utc_datetime(&command.now)?
            .checked_add_signed(ChronoDuration::hours(i64::from(expires_in_hours)))
            .ok_or(MembershipStoreError::CorruptData("expires_at overflow"))?;
        let expires_at = expires_at_dt.to_rfc3339_opts(SecondsFormat::Secs, true);
        let expires_at_epoch = u64::try_from(expires_at_dt.timestamp())
            .map_err(|_| MembershipStoreError::CorruptData("negative expires_at timestamp"))?;

        let included_context_summary = build_included_context_summary(
            &state.title,
            state.room_kind,
            command.room_role,
            &history_boundary,
            bot_disclosure_record.as_ref(),
        );

        let invitation_id = derive_invitation_id(
            &mut tx,
            &command.room_id,
            &command.actor_principal_id,
            &command.idempotency_key,
        )
        .await?;
        let invitation_code = derive_invitation_code(
            &mut tx,
            &invitation_id,
            &command.room_id,
            &command.invitee_principal_id,
            &command.now,
        )
        .await?;

        // Validate domain invariants before persisting using the already-loaded owner display name.
        let owner_principal = Principal::new(
            command.actor_principal_id.clone(),
            PrincipalKind::Human,
            owner_display_name,
        )
        .map_err(|_| MembershipStoreError::CorruptData("invalid owner principal"))?;
        let owner_member = RoomMember::new(
            &owner_principal,
            derive_member_handle(command.actor_principal_id.as_str()),
            RoomMembershipRole::Owner,
            RoomMemberStatus::Active,
            HistoryBoundary::explicit_range(0, None, "Owner full history")
                .map_err(|_| MembershipStoreError::CorruptData("owner boundary invalid"))?,
            None,
        )
        .map_err(|_| MembershipStoreError::CorruptData("invalid owner room member"))?;
        let _validated_invitation = RoomInvitation::issue(
            invitation_id.clone(),
            command.room_id.clone(),
            &owner_member,
            state.room_status,
            effective_sharing,
            command.invitee_principal_id.clone(),
            command.invitee_kind,
            derive_member_handle(command.invitee_principal_id.as_str()),
            command.room_role,
            history_boundary.clone(),
            included_context_summary.clone(),
            domain_bot_disclosure,
            owner_confirmed_disclosure,
            now_epoch,
            expires_at_epoch,
        )
        .map_err(|_| {
            validation_error(
                "$body",
                "invalid_invitation",
                "Invitation parameters violate room membership policy.",
            )
        })?;

        let bot_disclosure_json = bot_disclosure_record
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| MembershipStoreError::CorruptData("failed to serialize bot disclosure"))?;

        sqlx::query(
            "INSERT INTO room_invitations ( \
                 invitation_id, room_id, invitation_code, invitee_principal_id, \
                 invited_by_principal_id, room_role, status, revision, history_mode, \
                 history_visible_from_seq, history_visible_through_seq, \
                 history_boundary_summary, included_context_summary, bot_disclosure_json, \
                 owner_confirmed_disclosure, revoke_reason, created_at, expires_at, resolved_at \
             ) VALUES (?, ?, ?, ?, ?, ?, 'pending', 1, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?, NULL)",
        )
        .bind(invitation_id.as_str())
        .bind(command.room_id.as_str())
        .bind(&invitation_code)
        .bind(command.invitee_principal_id.as_str())
        .bind(command.actor_principal_id.as_str())
        .bind(command.room_role.as_str())
        .bind(history_boundary.mode().as_str())
        .bind(history_boundary.visible_from_seq() as i64)
        .bind(history_boundary.visible_through_seq().map(|s| s as i64))
        .bind(history_boundary.summary())
        .bind(&included_context_summary)
        .bind(bot_disclosure_json.as_deref())
        .bind(bool_to_int(owner_confirmed_disclosure))
        .bind(&command.now)
        .bind(&expires_at)
        .execute(&mut *tx)
        .await?;

        ensure_room_scoped_resource(
            &mut tx,
            &command.room_id,
            invitation_id.as_str(),
            &command.now,
        )
        .await?;
        let payload = serde_json::json!({
            "invitation_id": invitation_id.as_str(),
            "invitee_principal_id": command.invitee_principal_id.as_str(),
            "invitee_kind": principal_kind_str(command.invitee_kind),
            "room_role": command.room_role.as_str(),
            "status": "pending",
            "revision": 1,
            "expires_at": expires_at,
        });
        append_durable_event(
            &mut tx,
            &command.room_id,
            event_seq,
            "invitation.updated",
            invitation_id.as_str(),
            1,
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
                room_id: &command.room_id,
                operation: OP_ROOM_INVITATION_CREATE,
                key: &command.idempotency_key,
                request_fingerprint: &fingerprint,
                resource_id: invitation_id.as_str(),
                room_revision,
                entity_revision: 1,
                first_event_sequence: event_seq,
                last_event_sequence: event_seq,
                created_at: &command.now,
            },
        )
        .await?;

        tx.commit().await?;

        Ok(RoomInvitationRecord {
            invitation_id: invitation_id.as_str().to_owned(),
            room_id: state.room_id,
            room_title: state.title,
            invitation_code,
            invitee_principal_id: command.invitee_principal_id.as_str().to_owned(),
            invitee_kind: principal_kind_str(command.invitee_kind).to_owned(),
            invitee_display_name,
            invited_by_principal_id: command.actor_principal_id.as_str().to_owned(),
            room_role: command.room_role.as_str().to_owned(),
            status: RoomInvitationStatus::Pending.as_str().to_owned(),
            revision: 1,
            history_boundary: HistoryBoundaryRecord::from_domain(&history_boundary),
            included_context_summary,
            bot_disclosure: bot_disclosure_record,
            owner_confirmed_disclosure,
            created_at: command.now,
            expires_at,
            resolved_at: None,
        })
    }

    /// Owner-only revocation of a pending invitation
    /// (`POST /api/v1/rooms/{room_id}/invitations/{invitation_id}/revoke`).
    pub async fn revoke_invitation(
        &self,
        command: RevokeInvitationCommand,
    ) -> Result<RoomInvitationRecord, MembershipStoreError> {
        let now_epoch = parse_utc_epoch_secs(&command.now)?;
        let reason = validate_optional_reason(command.reason.as_deref())?;
        let fingerprint = fingerprint_revoke_invitation(&command, reason.as_deref());

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let (state, _) =
            load_room_for_owner_mutation(&mut tx, &command.room_id, &command.actor_principal_id)
                .await?;

        if let Some(existing) = load_record(
            &mut tx,
            &command.actor_principal_id,
            OP_ROOM_INVITATION_REVOKE,
            &command.idempotency_key,
        )
        .await?
        {
            if existing.room_id != command.room_id.as_str()
                || existing.request_fingerprint.as_slice() != fingerprint.as_bytes().as_slice()
            {
                return Err(MembershipStoreError::Conflict {
                    code: RoomConflictCode::ConflictingIdempotencyKey,
                });
            }
            if is_effectively_expired(
                state.room_kind,
                state.room_status,
                state.expires_at.as_deref(),
                now_epoch,
            )? {
                return Err(MembershipStoreError::Conflict {
                    code: RoomConflictCode::RoomExpired,
                });
            }
            let row = load_single_invitation_row(&mut tx, command.invitation_id.as_str())
                .await?
                .ok_or(MembershipStoreError::NotFound)?;
            let record = invitation_row_to_record(row, now_epoch)?;
            tx.commit().await?;
            return Ok(record);
        }

        ensure_room_mutable(&state, now_epoch)?;
        if let Some(expected) = command.expected_roster_revision {
            check_expected_roster_revision(expected, state.roster_revision)?;
        }

        let row = load_single_invitation_row(&mut tx, command.invitation_id.as_str())
            .await?
            .ok_or(MembershipStoreError::NotFound)?;
        if row.room_id != command.room_id.as_str() {
            return Err(MembershipStoreError::NotFound);
        }

        if row.status != RoomInvitationStatus::Pending.as_str() {
            return Err(MembershipStoreError::Conflict {
                code: RoomConflictCode::InvitationUnavailable,
            });
        }
        let expires_epoch = parse_utc_epoch_secs(&row.expires_at)?;
        if now_epoch >= expires_epoch {
            persist_expired_invitation_tx(&mut tx, &command.room_id, &row, &command.now).await?;
            tx.commit().await?;
            return Err(MembershipStoreError::Conflict {
                code: RoomConflictCode::InvitationUnavailable,
            });
        }

        let next_revision =
            row.revision
                .checked_add(1)
                .ok_or(MembershipStoreError::CorruptData(
                    "invitation revision overflow",
                ))?;
        let affected = sqlx::query(
            "UPDATE room_invitations SET \
                 status = 'revoked', \
                 revision = ?, \
                 revoke_reason = ?, \
                 resolved_at = ? \
             WHERE invitation_id = ? AND room_id = ? AND status = 'pending'",
        )
        .bind(next_revision)
        .bind(reason.as_deref())
        .bind(&command.now)
        .bind(command.invitation_id.as_str())
        .bind(command.room_id.as_str())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if affected != 1 {
            return Err(MembershipStoreError::Conflict {
                code: RoomConflictCode::InvitationUnavailable,
            });
        }

        ensure_room_scoped_resource(
            &mut tx,
            &command.room_id,
            command.invitation_id.as_str(),
            &command.now,
        )
        .await?;
        let (room_revision, event_seq) = advance_room_head(&mut tx, &command.room_id, true).await?;
        let payload = serde_json::json!({
            "invitation_id": command.invitation_id.as_str(),
            "invitee_principal_id": row.invitee_principal_id,
            "invitee_kind": row.invitee_kind,
            "room_role": row.room_role,
            "status": "revoked",
            "revision": next_revision,
            "expires_at": row.expires_at,
        });
        append_durable_event(
            &mut tx,
            &command.room_id,
            event_seq,
            "invitation.updated",
            command.invitation_id.as_str(),
            next_revision,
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
                room_id: &command.room_id,
                operation: OP_ROOM_INVITATION_REVOKE,
                key: &command.idempotency_key,
                request_fingerprint: &fingerprint,
                resource_id: command.invitation_id.as_str(),
                room_revision,
                entity_revision: next_revision,
                first_event_sequence: event_seq,
                last_event_sequence: event_seq,
                created_at: &command.now,
            },
        )
        .await?;

        let updated_row = load_single_invitation_row(&mut tx, command.invitation_id.as_str())
            .await?
            .ok_or(MembershipStoreError::CorruptData(
                "revoked invitation missing",
            ))?;
        let record = invitation_row_to_record(updated_row, now_epoch)?;
        tx.commit().await?;
        Ok(record)
    }

    /// Pre-join invitation inspection (`GET /api/v1/invitations/{invitation_id}`).
    ///
    /// Authorized exclusively for the bound invitee or issuing human owner.
    /// Surfaces role, history boundary, included context summary, bot capability
    /// disclosure (for bot invitations) and explicit non-grant guarantees.
    pub async fn get_invitation_preview(
        &self,
        actor_principal_id: &PrincipalId,
        invitation_id: &InvitationId,
        now: &str,
    ) -> Result<RoomInvitationPreviewRecord, MembershipStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;
        let row = load_single_invitation_row(&mut conn, invitation_id.as_str())
            .await?
            .ok_or(MembershipStoreError::NotFound)?;

        let room_id = RoomId::parse(row.room_id.clone())
            .map_err(|_| MembershipStoreError::CorruptData("corrupt invitation room_id"))?;
        let state = load_room_state_tx(&mut conn, &room_id).await?;

        let is_bound_invitee = actor_principal_id.as_str() == row.invitee_principal_id;
        let is_room_owner = actor_principal_id.as_str() == state.owner_principal_id;
        let is_bot_operator = if !is_bound_invitee && row.invitee_kind == "bot" {
            let operator_id: Option<String> = sqlx::query_scalar(
                "SELECT operator_principal_id FROM bots WHERE principal_id = ? AND status = 'active'",
            )
            .bind(&row.invitee_principal_id)
            .fetch_optional(&mut *conn)
            .await?;
            operator_id.as_deref() == Some(actor_principal_id.as_str())
        } else {
            false
        };
        if !is_bound_invitee && !is_room_owner && !is_bot_operator {
            return Err(MembershipStoreError::Forbidden);
        }

        let record = invitation_row_to_record(row, now_epoch)?;
        let room_expired = is_effectively_expired(
            state.room_kind,
            state.room_status,
            state.expires_at.as_deref(),
            now_epoch,
        )?;
        let effective_sharing = self.shared_human_rooms_enabled || state.shared_human_rooms_enabled;

        let (can_accept, unavailable_reason) = if room_expired {
            (false, Some("The room has expired.".to_owned()))
        } else if state.room_status == RoomStatus::Archived {
            (
                false,
                Some("The room is archived and read-only.".to_owned()),
            )
        } else if record.status == RoomInvitationStatus::Revoked.as_str() {
            (false, Some("This invitation has been revoked.".to_owned()))
        } else if record.status == RoomInvitationStatus::Expired.as_str() {
            (false, Some("This invitation has expired.".to_owned()))
        } else if record.status == RoomInvitationStatus::Accepted.as_str() {
            (
                false,
                Some("This invitation has already been accepted.".to_owned()),
            )
        } else if record.invitee_kind == "human" && !effective_sharing {
            (
                false,
                Some("Shared human rooms are disabled by launch policy.".to_owned()),
            )
        } else if !is_bound_invitee && !is_bot_operator {
            (
                false,
                Some("Only the bound invitee principal may accept this invitation.".to_owned()),
            )
        } else {
            (true, None)
        };

        Ok(RoomInvitationPreviewRecord {
            invitation: record,
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            can_accept,
            unavailable_reason,
        })
    }

    /// Accepts an identity-bound room invitation after confirming terms
    /// (`POST /api/v1/invitations/{invitation_id}/accept`).
    ///
    /// Expired, revoked or already-consumed invitations fail closed with
    /// `Conflict { InvitationUnavailable }` (HTTP 409) without granting membership
    /// or context access.
    pub async fn accept_invitation(
        &self,
        command: AcceptInvitationCommand,
    ) -> Result<RoomInvitationAcceptResultRecord, MembershipStoreError> {
        let now_epoch = parse_utc_epoch_secs(&command.now)?;
        if !command.confirm_role_and_boundary {
            return Err(validation_error(
                "confirm_role_and_boundary",
                "confirmation_required",
                "Joining requires confirming the invitation role and history boundary.",
            ));
        }

        let fingerprint = fingerprint_accept_invitation(&command);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = load_single_invitation_row(&mut tx, command.invitation_id.as_str())
            .await?
            .ok_or(MembershipStoreError::NotFound)?;

        // Enforce identity binding before revealing invitation availability or room details.
        // A human operator may also accept an invitation on behalf of an active bot they operate.
        let expected_kind = parse_principal_kind(&row.invitee_kind)?;
        let invitee_principal_id = PrincipalId::parse(row.invitee_principal_id.clone())
            .map_err(|_| MembershipStoreError::CorruptData("corrupt invitee_principal_id"))?;
        let is_bot_operator_acceptance = if command.actor_principal_id != invitee_principal_id {
            if expected_kind != PrincipalKind::Bot {
                return Err(MembershipStoreError::Forbidden);
            }
            let operator_id: Option<String> = sqlx::query_scalar(
                "SELECT operator_principal_id FROM bots WHERE principal_id = ? AND status = 'active'",
            )
            .bind(invitee_principal_id.as_str())
            .fetch_optional(&mut *tx)
            .await?;
            if operator_id.as_deref() != Some(command.actor_principal_id.as_str()) {
                return Err(MembershipStoreError::Forbidden);
            }
            true
        } else {
            false
        };
        let invitee_row: Option<(String, String)> =
            sqlx::query_as("SELECT kind, display_name FROM principals WHERE id = ?")
                .bind(invitee_principal_id.as_str())
                .fetch_optional(&mut *tx)
                .await?;
        let Some((invitee_kind_str, invitee_display_name)) = invitee_row else {
            return Err(MembershipStoreError::Forbidden);
        };
        let invitee_kind = parse_principal_kind(&invitee_kind_str)?;
        if invitee_kind != expected_kind {
            return Err(MembershipStoreError::Forbidden);
        }
        let _ = is_bot_operator_acceptance;

        let room_id = RoomId::parse(row.room_id.clone())
            .map_err(|_| MembershipStoreError::CorruptData("corrupt invitation room_id"))?;
        let state = load_room_state_tx(&mut tx, &room_id).await?;

        // Check idempotency record for safe replay.
        if let Some(existing) = load_record(
            &mut tx,
            &command.actor_principal_id,
            OP_INVITATION_ACCEPT,
            &command.idempotency_key,
        )
        .await?
        {
            if existing.room_id != room_id.as_str()
                || existing.request_fingerprint.as_slice() != fingerprint.as_bytes().as_slice()
            {
                return Err(MembershipStoreError::Conflict {
                    code: RoomConflictCode::ConflictingIdempotencyKey,
                });
            }
            if is_effectively_expired(
                state.room_kind,
                state.room_status,
                state.expires_at.as_deref(),
                now_epoch,
            )? {
                return Err(MembershipStoreError::Conflict {
                    code: RoomConflictCode::RoomExpired,
                });
            }
            let stored_json = load_receipt_json(&mut tx, &room_id, &existing.resource_id)
                .await?
                .ok_or(MembershipStoreError::CorruptData(
                    "missing idempotency receipt",
                ))?;
            let result: RoomInvitationAcceptResultRecord = serde_json::from_str(&stored_json)
                .map_err(|_| MembershipStoreError::CorruptData("corrupt accept receipt"))?;
            tx.commit().await?;
            return Ok(result);
        }

        // Enforce D001 launch sharing flag on human invitation acceptance too.
        let effective_sharing = self.shared_human_rooms_enabled || state.shared_human_rooms_enabled;
        if expected_kind == PrincipalKind::Human && !effective_sharing {
            return Err(MembershipStoreError::Forbidden);
        }

        ensure_room_mutable(&state, now_epoch)?;

        if row.status != RoomInvitationStatus::Pending.as_str() {
            return Err(MembershipStoreError::Conflict {
                code: RoomConflictCode::InvitationUnavailable,
            });
        }
        let expires_epoch = parse_utc_epoch_secs(&row.expires_at)?;
        if now_epoch >= expires_epoch {
            persist_expired_invitation_tx(&mut tx, &room_id, &row, &command.now).await?;
            tx.commit().await?;
            return Err(MembershipStoreError::Conflict {
                code: RoomConflictCode::InvitationUnavailable,
            });
        }

        if let Some(submitted_code) = command.invitation_code.as_deref() {
            if submitted_code != row.invitation_code {
                return Err(MembershipStoreError::Conflict {
                    code: RoomConflictCode::InvitationUnavailable,
                });
            }
        }

        // Reject if invitee is already an active member of this room.
        let already_active: bool = sqlx::query_scalar(
            "SELECT EXISTS( \
                 SELECT 1 FROM room_member_details \
                 WHERE room_id = ? AND principal_id = ? AND status = 'active' \
             )",
        )
        .bind(room_id.as_str())
        .bind(invitee_principal_id.as_str())
        .fetch_one(&mut *tx)
        .await?;
        if already_active {
            return Err(MembershipStoreError::Conflict {
                code: RoomConflictCode::InvitationUnavailable,
            });
        }

        let role = parse_room_role(&row.room_role)?;
        let history_mode = parse_history_mode(&row.history_mode)?;
        let recorded_from_seq = non_neg_u64(
            row.history_visible_from_seq,
            "negative history_visible_from_seq",
        )?;

        // For future-only invitations, ensure visibility excludes all messages,
        // artifacts, and non-content durable events committed between issuance and acceptance.
        let max_content_seq: i64 = sqlx::query_scalar(
            "SELECT MAX(seq) FROM ( \
                 SELECT COALESCE(MAX(room_seq), 0) AS seq FROM room_messages WHERE room_id = ? \
                 UNION ALL \
                 SELECT COALESCE(MAX(room_seq), 0) AS seq FROM room_search_documents WHERE room_id = ? \
             )",
        )
        .bind(room_id.as_str())
        .bind(room_id.as_str())
        .fetch_one(&mut *tx)
        .await?;
        let effective_from_seq = match history_mode {
            HistoryBoundaryMode::FutureOnly => {
                let prior_ceiling = state
                    .last_event_sequence
                    .max(non_neg_u64(max_content_seq, "negative room_seq")?);
                let next_after_prior = prior_ceiling
                    .checked_add(1)
                    .ok_or(MembershipStoreError::CorruptData("room_seq overflow"))?;
                recorded_from_seq.max(next_after_prior)
            }
            HistoryBoundaryMode::ExplicitRange => recorded_from_seq,
        };

        let effective_boundary = build_domain_boundary(
            history_mode,
            effective_from_seq,
            None,
            &row.history_boundary_summary,
        )?;
        let bot_disclosure_record: Option<BotCapabilityDisclosureRecord> = row
            .bot_disclosure_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| MembershipStoreError::CorruptData("invalid bot_disclosure_json"))?;
        let domain_disclosure = bot_disclosure_record
            .as_ref()
            .map(|d| {
                BotCapabilityDisclosure::new(
                    d.operator_name.clone(),
                    d.processing_destination.clone(),
                    d.requested_capabilities.clone(),
                    d.effective_permissions.clone(),
                    d.personal_resource_access_granted,
                    d.private_publish_permission_granted,
                )
            })
            .transpose()
            .map_err(|_| MembershipStoreError::CorruptData("invalid stored bot disclosure"))?;

        // Validate admitted member role/disclosure/boundary invariants via domain model.
        let admitted_principal = Principal::new(
            invitee_principal_id.clone(),
            invitee_kind,
            invitee_display_name.clone(),
        )
        .map_err(|_| MembershipStoreError::CorruptData("invalid admitted principal"))?;
        let chosen_handle_slug = select_unique_room_handle_tx(
            &mut tx,
            &room_id,
            &invitee_principal_id,
            &invitee_display_name,
        )
        .await?;
        let _validated_member = RoomMember::new(
            &admitted_principal,
            chosen_handle_slug.clone(),
            role,
            RoomMemberStatus::Active,
            effective_boundary,
            domain_disclosure,
        )
        .map_err(|_| MembershipStoreError::CorruptData("invalid admitted room member"))?;

        let next_inv_revision =
            row.revision
                .checked_add(1)
                .ok_or(MembershipStoreError::CorruptData(
                    "invitation revision overflow",
                ))?;
        let affected = sqlx::query(
            "UPDATE room_invitations SET \
                 status = 'accepted', \
                 revision = ?, \
                 resolved_at = ? \
             WHERE invitation_id = ? AND status = 'pending'",
        )
        .bind(next_inv_revision)
        .bind(&command.now)
        .bind(command.invitation_id.as_str())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if affected != 1 {
            return Err(MembershipStoreError::Conflict {
                code: RoomConflictCode::InvitationUnavailable,
            });
        }

        // Admit into `room_members` (with baseline role='member') and `room_member_details`
        // (with granular role='member'|'viewer', effective history boundary, and zero personal grants).
        sqlx::query(
            "INSERT OR IGNORE INTO room_members (room_id, principal_id, role) \
             VALUES (?, ?, 'member')",
        )
        .bind(room_id.as_str())
        .bind(invitee_principal_id.as_str())
        .execute(&mut *tx)
        .await?;

        let handle = format!("@{chosen_handle_slug}");
        if invitee_kind == PrincipalKind::Bot {
            let disc = bot_disclosure_record
                .as_ref()
                .ok_or(MembershipStoreError::CorruptData("missing bot disclosure"))?;
            let req_caps_json = serde_json::to_string(&disc.requested_capabilities)
                .map_err(|_| MembershipStoreError::CorruptData("failed to serialize caps"))?;
            let eff_perms_json = serde_json::to_string(&disc.effective_permissions)
                .map_err(|_| MembershipStoreError::CorruptData("failed to serialize perms"))?;
            sqlx::query(
                "INSERT INTO room_member_details ( \
                     room_id, principal_id, room_role, status, history_visible_from_seq, \
                     handle, availability_status, operator_name, processing_destination, \
                     requested_capabilities_json, effective_permissions_json, \
                     personal_resource_access_granted, private_publish_permission_granted, \
                     joined_at, removed_at \
                 ) VALUES (?, ?, ?, 'active', ?, ?, 'available', ?, ?, ?, ?, 0, 0, ?, NULL) \
                 ON CONFLICT(room_id, principal_id) DO UPDATE SET \
                     room_role = excluded.room_role, \
                     status = 'active', \
                     history_visible_from_seq = excluded.history_visible_from_seq, \
                     handle = COALESCE(room_member_details.handle, excluded.handle), \
                     availability_status = 'available', \
                     operator_name = excluded.operator_name, \
                     processing_destination = excluded.processing_destination, \
                     requested_capabilities_json = excluded.requested_capabilities_json, \
                     effective_permissions_json = excluded.effective_permissions_json, \
                     personal_resource_access_granted = 0, \
                     private_publish_permission_granted = 0, \
                     joined_at = excluded.joined_at, \
                     removed_at = NULL",
            )
            .bind(room_id.as_str())
            .bind(invitee_principal_id.as_str())
            .bind(role.as_str())
            .bind(effective_from_seq as i64)
            .bind(&handle)
            .bind(&disc.operator_name)
            .bind(&disc.processing_destination)
            .bind(&req_caps_json)
            .bind(&eff_perms_json)
            .bind(&command.now)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "INSERT INTO room_member_details ( \
                     room_id, principal_id, room_role, status, history_visible_from_seq, \
                     handle, availability_status, availability_label, operator_name, \
                     processing_destination, requested_capabilities_json, effective_permissions_json, \
                     personal_resource_access_granted, private_publish_permission_granted, \
                     joined_at, removed_at \
                 ) VALUES (?, ?, ?, 'active', ?, ?, NULL, NULL, NULL, NULL, NULL, NULL, 0, 0, ?, NULL) \
                 ON CONFLICT(room_id, principal_id) DO UPDATE SET \
                     room_role = excluded.room_role, \
                     status = 'active', \
                     history_visible_from_seq = excluded.history_visible_from_seq, \
                     handle = COALESCE(room_member_details.handle, excluded.handle), \
                     availability_status = NULL, \
                     availability_label = NULL, \
                     operator_name = NULL, \
                     processing_destination = NULL, \
                     requested_capabilities_json = NULL, \
                     effective_permissions_json = NULL, \
                     personal_resource_access_granted = 0, \
                     private_publish_permission_granted = 0, \
                     joined_at = excluded.joined_at, \
                     removed_at = NULL",
            )
            .bind(room_id.as_str())
            .bind(invitee_principal_id.as_str())
            .bind(role.as_str())
            .bind(effective_from_seq as i64)
            .bind(&handle)
            .bind(&command.now)
            .execute(&mut *tx)
            .await?;
        }

        let next_roster_revision =
            state
                .roster_revision
                .checked_add(1)
                .ok_or(MembershipStoreError::CorruptData(
                    "roster_revision overflow",
                ))?;
        sqlx::query(
            "UPDATE room_settings SET roster_revision = ?, updated_at = ? WHERE room_id = ?",
        )
        .bind(next_roster_revision as i64)
        .bind(&command.now)
        .bind(room_id.as_str())
        .execute(&mut *tx)
        .await?;

        // Emit `invitation.updated` and `member.joined` atomically under one room_revision bump.
        ensure_room_scoped_resource(
            &mut tx,
            &room_id,
            command.invitation_id.as_str(),
            &command.now,
        )
        .await?;
        let (room_revision, first_seq) = advance_room_head(&mut tx, &room_id, true).await?;
        let inv_payload = serde_json::json!({
            "invitation_id": command.invitation_id.as_str(),
            "invitee_principal_id": invitee_principal_id.as_str(),
            "invitee_kind": principal_kind_str(invitee_kind),
            "room_role": role.as_str(),
            "status": "accepted",
            "revision": next_inv_revision,
            "expires_at": row.expires_at,
        });
        append_durable_event(
            &mut tx,
            &room_id,
            first_seq,
            "invitation.updated",
            command.invitation_id.as_str(),
            next_inv_revision,
            "mutation",
            Some(&command.actor_principal_id),
            &command.now,
            &inv_payload,
        )
        .await?;

        let (_, second_seq) = advance_room_head(&mut tx, &room_id, false).await?;
        let member_entity_id = ensure_event_entity_resource(
            &mut tx,
            &room_id,
            invitee_principal_id.as_str(),
            &command.now,
        )
        .await?;
        let joined_payload = serde_json::json!({
            "principal_id": invitee_principal_id.as_str(),
            "kind": principal_kind_str(invitee_kind),
            "display_name": invitee_display_name,
            "room_role": role.as_str(),
            "history_visible_from_seq": effective_from_seq,
            "roster_revision": next_roster_revision,
            "invitation_id": command.invitation_id.as_str(),
        });
        append_durable_event(
            &mut tx,
            &room_id,
            second_seq,
            "member.joined",
            &member_entity_id,
            next_roster_revision as i64,
            "mutation",
            Some(&command.actor_principal_id),
            &command.now,
            &joined_payload,
        )
        .await?;

        let updated_inv_row = load_single_invitation_row(&mut tx, command.invitation_id.as_str())
            .await?
            .ok_or(MembershipStoreError::CorruptData(
                "accepted invitation missing",
            ))?;
        let updated_inv = invitation_row_to_record(updated_inv_row, now_epoch)?;
        let member_row = load_single_member_row(&mut tx, &room_id, &invitee_principal_id)
            .await?
            .ok_or(MembershipStoreError::CorruptData("accepted member missing"))?;
        let member = member_row_to_record(member_row)?;

        let result = RoomInvitationAcceptResultRecord {
            invitation: updated_inv,
            member,
            room_id: room_id.as_str().to_owned(),
            roster_revision: next_roster_revision,
            room_revision: non_neg_u64(room_revision, "negative room_revision")?,
        };

        let receipt_id = derive_receipt_id(
            "rcpt_invacc",
            &room_id,
            command.invitation_id.as_str(),
            room_revision,
            &command.now,
        );
        store_receipt_and_idempotency(
            &mut tx,
            &room_id,
            &command.actor_principal_id,
            OP_INVITATION_ACCEPT,
            &command.idempotency_key,
            &fingerprint,
            &receipt_id,
            &result,
            room_revision,
            next_inv_revision,
            first_seq,
            second_seq,
            &command.now,
        )
        .await?;

        tx.commit().await?;
        Ok(result)
    }

    // ========================================================================
    // Reusable server-side authorization & history-boundary enforcement (R003, R005, R006)
    // ========================================================================

    /// Authorizes a participant for `action` in `room_id`, enforcing active
    /// membership, role capabilities (R003), archived read-only limits and
    /// expired room denial (R006).
    pub async fn authorize_action(
        &self,
        actor_principal_id: &PrincipalId,
        room_id: &RoomId,
        action: RoomAction,
        now: &str,
    ) -> Result<AuthorizedParticipant, MembershipStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;
        authorize_action_tx(&mut conn, actor_principal_id, room_id, action, now_epoch).await
    }

    /// Lists committed messages visible to `actor_principal_id`, enforcing
    /// `history_visible_from_seq`, preserving historical authorship, and
    /// omitting restricted parent text, author metadata and citations (R005, R006).
    pub async fn list_visible_messages(
        &self,
        actor_principal_id: &PrincipalId,
        room_id: &RoomId,
        now: &str,
    ) -> Result<Vec<HistoryBoundedMessageRecord>, MembershipStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;
        let auth = authorize_action_tx(
            &mut conn,
            actor_principal_id,
            room_id,
            RoomAction::ReadPermittedContent,
            now_epoch,
        )
        .await?;
        let viewer_bot = if auth.kind == PrincipalKind::Bot {
            Some(actor_principal_id)
        } else {
            None
        };
        load_visible_messages_tx(&mut conn, room_id, &auth.history_boundary, None, viewer_bot).await
    }

    /// Lists history-bounded search/preview documents (`message` and `artifact`)
    /// visible to `actor_principal_id` (R005).
    pub async fn list_visible_search_documents(
        &self,
        actor_principal_id: &PrincipalId,
        room_id: &RoomId,
        kind_filter: Option<&str>,
        now: &str,
    ) -> Result<Vec<HistoryBoundedSearchDocRecord>, MembershipStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;
        let auth = authorize_action_tx(
            &mut conn,
            actor_principal_id,
            room_id,
            RoomAction::ReadPermittedContent,
            now_epoch,
        )
        .await?;
        load_visible_search_docs_tx(
            &mut conn,
            room_id,
            &auth.history_boundary,
            kind_filter,
            None,
        )
        .await
    }

    /// Computes server-authoritative unread counts strictly bounded by the
    /// participant's `history_visible_from_seq` and `last_read_seq` (R005).
    pub async fn compute_bounded_unread_counts(
        &self,
        actor_principal_id: &PrincipalId,
        room_id: &RoomId,
        now: &str,
    ) -> Result<UnreadCountsRecord, MembershipStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;
        let auth = authorize_action_tx(
            &mut conn,
            actor_principal_id,
            room_id,
            RoomAction::ReadPermittedContent,
            now_epoch,
        )
        .await?;

        let last_read_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE( \
                 (SELECT last_read_seq FROM room_read_states WHERE room_id = ? AND principal_id = ?), \
                 0 \
             )",
        )
        .bind(room_id.as_str())
        .bind(actor_principal_id.as_str())
        .fetch_one(&mut *conn)
        .await?;
        let last_read_u64 = non_neg_u64(last_read_seq, "negative last_read_seq")?;
        let visible_from = auth.history_boundary.visible_from_seq();
        let min_unread_i64 = last_read_u64
            .checked_add(1)
            .map(|next| next.max(visible_from))
            .and_then(|seq| i64::try_from(seq).ok());

        let mut unread_replies = 0_u64;
        let mut unread_mentions = 0_u64;
        if let Some(min_seq_i64) = min_unread_i64 {
            let rows: Vec<(i64, String, String)> = sqlx::query_as(
                "SELECT room_seq, author_principal_id, addressed_principal_ids_json \
                 FROM room_messages \
                 WHERE room_id = ? AND room_seq >= ? \
                 ORDER BY room_seq ASC",
            )
            .bind(room_id.as_str())
            .bind(min_seq_i64)
            .fetch_all(&mut *conn)
            .await?;

            for (seq_i64, author_id, addressed_json) in rows {
                let seq = non_neg_u64(seq_i64, "negative room_seq")?;
                if seq <= last_read_u64 || !auth.history_boundary.permits_seq(seq) {
                    continue;
                }
                if author_id == actor_principal_id.as_str() {
                    continue;
                }
                unread_replies = unread_replies.saturating_add(1);
                let addressed: Vec<String> =
                    serde_json::from_str(&addressed_json).map_err(|_| {
                        MembershipStoreError::CorruptData("invalid addressed_principal_ids_json")
                    })?;
                if addressed.iter().any(|id| id == actor_principal_id.as_str()) {
                    unread_mentions = unread_mentions.saturating_add(1);
                }
            }
        }

        // Viewers never hold approval authority; only owners/acting approvers see pending approvals.
        let unread_approvals: i64 = if auth.role == RoomMembershipRole::Viewer {
            0
        } else {
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM approvals \
                 WHERE room_id = ? \
                   AND status = 'pending' \
                   AND (owner_principal_id = ? OR acting_principal_id = ?)",
            )
            .bind(room_id.as_str())
            .bind(actor_principal_id.as_str())
            .bind(actor_principal_id.as_str())
            .fetch_one(&mut *conn)
            .await?
        };

        Ok(UnreadCountsRecord {
            unread_replies,
            unread_mentions,
            unread_approvals: non_neg_u64(unread_approvals, "negative unread_approvals")?,
        })
    }

    /// Assembles history-bounded bot inputs up to `input_cutoff_seq` while
    /// excluding messages, artifacts and parent text/citations outside the bot's
    /// history boundary, and guaranteeing zero personal resource access (R005).
    pub async fn assemble_bounded_bot_context(
        &self,
        bot_principal_id: &PrincipalId,
        room_id: &RoomId,
        input_cutoff_seq: u64,
        now: &str,
    ) -> Result<BoundedBotContextRecord, MembershipStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;
        let auth = authorize_action_tx(
            &mut conn,
            bot_principal_id,
            room_id,
            RoomAction::ReadPermittedContent,
            now_epoch,
        )
        .await?;
        if auth.kind != PrincipalKind::Bot {
            return Err(MembershipStoreError::Forbidden);
        }

        let messages = load_visible_messages_tx(
            &mut conn,
            room_id,
            &auth.history_boundary,
            Some(input_cutoff_seq),
            Some(bot_principal_id),
        )
        .await?;
        let artifacts = load_visible_search_docs_tx(
            &mut conn,
            room_id,
            &auth.history_boundary,
            Some("artifact"),
            Some(input_cutoff_seq),
        )
        .await?;

        Ok(BoundedBotContextRecord {
            room_id: room_id.as_str().to_owned(),
            bot_principal_id: bot_principal_id.as_str().to_owned(),
            visible_from_seq: auth.history_boundary.visible_from_seq(),
            input_cutoff_seq,
            messages,
            artifacts,
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
        })
    }

    /// Lists durable room events visible to `actor_principal_id` after `after_seq`,
    /// strictly respecting `history_visible_from_seq` so replay never leaks
    /// pre-boundary events (R005).
    pub async fn list_visible_replay_events(
        &self,
        actor_principal_id: &PrincipalId,
        room_id: &RoomId,
        after_seq: u64,
        now: &str,
    ) -> Result<Vec<HistoryBoundedEventRecord>, MembershipStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;
        let auth = authorize_action_tx(
            &mut conn,
            actor_principal_id,
            room_id,
            RoomAction::ReadPermittedContent,
            now_epoch,
        )
        .await?;

        let Some(floor_seq_i64) = after_seq
            .checked_add(1)
            .map(|next| next.max(auth.history_boundary.visible_from_seq()))
            .and_then(|seq| i64::try_from(seq).ok())
        else {
            return Ok(Vec::new());
        };
        let rows: Vec<DurableEventQueryRow> = sqlx::query_as(
            "SELECT event_id, room_id, room_sequence, event_type, entity_id, \
                    entity_revision, occurred_at, payload_json \
             FROM durable_events \
             WHERE room_id = ? AND room_sequence >= ? \
             ORDER BY room_sequence ASC",
        )
        .bind(room_id.as_str())
        .bind(floor_seq_i64)
        .fetch_all(&mut *conn)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let seq = non_neg_u64(row.room_sequence, "negative room_sequence")?;
            if seq <= after_seq || !auth.history_boundary.permits_seq(seq) {
                continue;
            }
            let contract_entity_id =
                project_contract_entity_id(&row.event_type, &row.entity_id, &row.payload_json)?;
            out.push(HistoryBoundedEventRecord {
                event_id: row.event_id,
                room_id: row.room_id,
                room_seq: seq,
                event_type: row.event_type,
                entity_id: contract_entity_id,
                entity_revision: non_neg_u64(row.entity_revision, "negative entity_revision")?,
                occurred_at: row.occurred_at,
                payload_json: row.payload_json,
            });
        }
        Ok(out)
    }

    /// Verifies that joining a room never grants access to another principal's
    /// personal (`owner_principal_id IS NOT NULL`) resources (R005).
    pub async fn can_access_personal_resource(
        &self,
        actor_principal_id: &PrincipalId,
        resource_id: &str,
    ) -> Result<bool, MembershipStoreError> {
        let owner: Option<Option<String>> =
            sqlx::query_scalar("SELECT owner_principal_id FROM resources WHERE id = ?")
                .bind(resource_id)
                .fetch_optional(&self.pool)
                .await?;
        match owner {
            Some(Some(owner_id)) => Ok(owner_id == actor_principal_id.as_str()),
            _ => Ok(false),
        }
    }
}

// ============================================================================
// Internal SQL helpers & cancellation engine
// ============================================================================

#[derive(sqlx::FromRow)]
struct RoomStateRow {
    room_id: String,
    owner_principal_id: String,
    title: String,
    purpose: Option<String>,
    room_kind: String,
    room_status: String,
    coordinator_principal_id: Option<String>,
    policy_revision: i64,
    roster_revision: i64,
    shared_human_rooms_enabled: i64,
    expires_at: Option<String>,
    room_revision: i64,
    last_event_sequence: i64,
}

struct LoadedRoomState {
    room_id: String,
    owner_principal_id: String,
    title: String,
    purpose: Option<String>,
    room_kind: RoomKind,
    room_status: RoomStatus,
    coordinator_principal_id: Option<String>,
    policy_revision: u64,
    roster_revision: u64,
    shared_human_rooms_enabled: bool,
    expires_at: Option<String>,
    room_revision: u64,
    last_event_sequence: u64,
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
    personal_resource_access_granted: i64,
    private_publish_permission_granted: i64,
}

#[derive(sqlx::FromRow)]
struct InvitationRow {
    invitation_id: String,
    room_id: String,
    room_title: String,
    invitation_code: String,
    invitee_principal_id: String,
    invitee_kind: String,
    invitee_display_name: String,
    invited_by_principal_id: String,
    room_role: String,
    status: String,
    revision: i64,
    history_mode: String,
    history_visible_from_seq: i64,
    history_visible_through_seq: Option<i64>,
    history_boundary_summary: String,
    included_context_summary: String,
    bot_disclosure_json: Option<String>,
    owner_confirmed_disclosure: i64,
    created_at: String,
    expires_at: String,
    resolved_at: Option<String>,
}

#[derive(sqlx::FromRow)]
struct MessageQueryRow {
    contribution_id: String,
    room_id: String,
    room_seq: i64,
    message_order: i64,
    author_principal_id: String,
    author_kind: String,
    author_display_name: String,
    contribution_kind: String,
    title: String,
    body: String,
    summary: String,
    status: String,
    root_contribution_id: Option<String>,
    parent_contribution_id: Option<String>,
    audience_json: String,
    created_at: String,
}

#[derive(sqlx::FromRow)]
struct ParentLookupRow {
    contribution_id: String,
    room_seq: i64,
    author_principal_id: String,
    author_kind: String,
    author_display_name: String,
    summary: String,
    body: String,
    audience_json: String,
}

#[derive(Deserialize)]
struct AudienceVisibilityEntry {
    principal_id: String,
    kind: String,
}

fn bot_can_view_audience_json(audience_json: &str, bot_principal_id: &PrincipalId) -> bool {
    let entries: Vec<AudienceVisibilityEntry> = match serde_json::from_str(audience_json) {
        Ok(list) => list,
        Err(_) => return true,
    };
    if entries.is_empty() {
        return true;
    }
    entries
        .iter()
        .any(|entry| entry.principal_id == bot_principal_id.as_str() || entry.kind == "bot")
}

#[derive(sqlx::FromRow)]
struct SearchDocQueryRow {
    hit_id: String,
    room_id: String,
    kind: String,
    entity_id: String,
    room_seq: i64,
    author_principal_id: Option<String>,
    author_display_name: String,
    title: String,
    body: String,
    created_at: String,
}

#[derive(sqlx::FromRow)]
struct DurableEventQueryRow {
    event_id: String,
    room_id: String,
    room_sequence: i64,
    event_type: String,
    entity_id: String,
    entity_revision: i64,
    occurred_at: String,
    payload_json: String,
}

#[derive(sqlx::FromRow)]
struct RegisteredBotInfoRow {
    bot_id: String,
    status: String,
    operator_display_name: String,
    default_destination_kind: String,
    model_provider_alias: String,
    declared_capabilities_json: String,
    processing_policy_json: String,
}

struct CancelledTurnInfo {
    turn_id: String,
    trigger_contribution_id: String,
    input_cutoff_seq: i64,
    new_revision: i64,
    new_status: &'static str,
    missing_count: usize,
}

#[derive(sqlx::FromRow)]
struct ActiveV5RunRow {
    run_id: String,
    turn_id: String,
    bot_principal_id: String,
    initiating_principal_id: String,
    parent_run_id: Option<String>,
    revision: i64,
    execution_generation: i64,
}

struct CancelledRoomRunInfo {
    run_id: String,
    turn_id: String,
    bot_principal_id: String,
    new_revision: i64,
    new_execution_generation: i64,
}

struct ParticipantCancellationSummary {
    cancelled_turn_ids: Vec<String>,
    cancelled_run_ids: Vec<String>,
    cancelled_turns: Vec<CancelledTurnInfo>,
    cancelled_room_runs: Vec<CancelledRoomRunInfo>,
}

async fn load_room_state_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<LoadedRoomState, MembershipStoreError> {
    let row: Option<RoomStateRow> = sqlx::query_as(
        "SELECT r.id AS room_id, \
                r.owner_principal_id AS owner_principal_id, \
                r.title AS title, \
                rs.purpose AS purpose, \
                rs.room_kind AS room_kind, \
                rs.room_status AS room_status, \
                rs.coordinator_principal_id AS coordinator_principal_id, \
                rs.policy_revision AS policy_revision, \
                rs.roster_revision AS roster_revision, \
                rs.shared_human_rooms_enabled AS shared_human_rooms_enabled, \
                rs.expires_at AS expires_at, \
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
        return Err(MembershipStoreError::RoomNotFound);
    };

    Ok(LoadedRoomState {
        room_id: row.room_id,
        owner_principal_id: row.owner_principal_id,
        title: row.title,
        purpose: row.purpose,
        room_kind: parse_room_kind(&row.room_kind)?,
        room_status: parse_room_status(&row.room_status)?,
        coordinator_principal_id: row.coordinator_principal_id,
        policy_revision: non_neg_u64(row.policy_revision, "negative policy_revision")?,
        roster_revision: non_neg_u64(row.roster_revision, "negative roster_revision")?,
        shared_human_rooms_enabled: row.shared_human_rooms_enabled != 0,
        expires_at: row.expires_at,
        room_revision: non_neg_u64(row.room_revision, "negative room_revision")?,
        last_event_sequence: non_neg_u64(row.last_event_sequence, "negative last_event_sequence")?,
    })
}

async fn load_room_for_owner_mutation(
    tx: &mut Transaction<'_, sqlx::Sqlite>,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
) -> Result<(LoadedRoomState, String), MembershipStoreError> {
    let state = load_room_state_tx(tx, room_id).await?;
    let actor_row: Option<(String, String)> =
        sqlx::query_as("SELECT kind, display_name FROM principals WHERE id = ?")
            .bind(actor_principal_id.as_str())
            .fetch_optional(&mut **tx)
            .await?;
    let Some((actor_kind, display_name)) = actor_row else {
        return Err(MembershipStoreError::Forbidden);
    };
    if actor_kind != "human" || state.owner_principal_id != actor_principal_id.as_str() {
        return Err(MembershipStoreError::Forbidden);
    }
    Ok((state, display_name))
}

async fn ensure_active_member_for_read(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    state: &LoadedRoomState,
    now_epoch: u64,
) -> Result<(), MembershipStoreError> {
    let status: Option<String> = sqlx::query_scalar(
        "SELECT rmd.status \
         FROM room_members rm \
         JOIN room_member_details rmd \
           ON rmd.room_id = rm.room_id AND rmd.principal_id = rm.principal_id \
         WHERE rm.room_id = ? AND rm.principal_id = ?",
    )
    .bind(room_id.as_str())
    .bind(actor_principal_id.as_str())
    .fetch_optional(conn)
    .await?;
    if status.as_deref() != Some(RoomMemberStatus::Active.as_str()) {
        return Err(MembershipStoreError::Forbidden);
    }
    if is_effectively_expired(
        state.room_kind,
        state.room_status,
        state.expires_at.as_deref(),
        now_epoch,
    )? {
        return Err(MembershipStoreError::RoomExpired);
    }
    Ok(())
}

async fn authorize_action_tx(
    conn: &mut SqliteConnection,
    actor_principal_id: &PrincipalId,
    room_id: &RoomId,
    action: RoomAction,
    now_epoch: u64,
) -> Result<AuthorizedParticipant, MembershipStoreError> {
    let state = load_room_state_tx(conn, room_id).await?;
    let row: Option<MemberDetailRow> = sqlx::query_as(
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
                rmd.effective_permissions_json AS effective_permissions_json, \
                rmd.personal_resource_access_granted AS personal_resource_access_granted, \
                rmd.private_publish_permission_granted AS private_publish_permission_granted \
         FROM room_members rm \
         JOIN room_member_details rmd \
           ON rmd.room_id = rm.room_id AND rmd.principal_id = rm.principal_id \
         JOIN principals p ON p.id = rmd.principal_id \
         WHERE rm.room_id = ? AND rm.principal_id = ?",
    )
    .bind(room_id.as_str())
    .bind(actor_principal_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let Some(member_row) = row else {
        return Err(MembershipStoreError::Forbidden);
    };
    if member_row.status != RoomMemberStatus::Active.as_str() {
        return Err(MembershipStoreError::Forbidden);
    }

    let effective_status = if is_effectively_expired(
        state.room_kind,
        state.room_status,
        state.expires_at.as_deref(),
        now_epoch,
    )? {
        RoomStatus::Expired
    } else {
        state.room_status
    };

    let kind = parse_principal_kind(&member_row.kind)?;
    let role = parse_room_role(&member_row.room_role)?;
    let visible_from_seq = non_neg_u64(
        member_row.history_visible_from_seq,
        "negative history_visible_from_seq",
    )?;
    let history_boundary = HistoryBoundary::explicit_range(
        visible_from_seq,
        None,
        format!("Visible from sequence {visible_from_seq}"),
    )
    .map_err(|_| MembershipStoreError::CorruptData("invalid stored history boundary"))?;

    let bot_disclosure = if kind == PrincipalKind::Bot {
        let rec = member_row_to_bot_disclosure(&member_row)?;
        Some(
            BotCapabilityDisclosure::new(
                rec.operator_name,
                rec.processing_destination,
                rec.requested_capabilities,
                rec.effective_permissions,
                false,
                false,
            )
            .map_err(|_| MembershipStoreError::CorruptData("invalid stored bot disclosure"))?,
        )
    } else {
        None
    };

    let principal = Principal::new(
        actor_principal_id.clone(),
        kind,
        member_row.display_name.clone(),
    )
    .map_err(|_| MembershipStoreError::CorruptData("invalid stored principal"))?;
    let handle = member_row
        .handle
        .as_deref()
        .unwrap_or_else(|| actor_principal_id.as_str());
    let domain_member = RoomMember::new(
        &principal,
        handle,
        role,
        RoomMemberStatus::Active,
        history_boundary.clone(),
        bot_disclosure,
    )
    .map_err(|_| MembershipStoreError::CorruptData("invalid stored room member"))?;

    domain_member
        .authorize(action, effective_status)
        .map_err(|err| match err {
            terminalq_domain::membership::MembershipError::RoomExpired => {
                MembershipStoreError::RoomExpired
            }
            terminalq_domain::membership::MembershipError::RoomReadOnly => {
                MembershipStoreError::Conflict {
                    code: RoomConflictCode::RoomReadOnly,
                }
            }
            _ => MembershipStoreError::Forbidden,
        })?;

    Ok(AuthorizedParticipant {
        room_id: room_id.clone(),
        principal_id: actor_principal_id.clone(),
        kind,
        display_name: member_row.display_name,
        role,
        history_boundary,
        room_status: effective_status,
        roster_revision: state.roster_revision,
        policy_revision: state.policy_revision,
        personal_resource_access_granted: member_row.personal_resource_access_granted != 0,
        private_publish_permission_granted: member_row.private_publish_permission_granted != 0,
    })
}

async fn load_room_members_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<Vec<RoomMemberRecord>, MembershipStoreError> {
    let rows: Vec<MemberDetailRow> = sqlx::query_as(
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
                rmd.effective_permissions_json AS effective_permissions_json, \
                rmd.personal_resource_access_granted AS personal_resource_access_granted, \
                rmd.private_publish_permission_granted AS private_publish_permission_granted \
         FROM room_member_details rmd \
         JOIN principals p ON p.id = rmd.principal_id \
         WHERE rmd.room_id = ? \
         ORDER BY CASE rmd.room_role WHEN 'owner' THEN 0 WHEN 'member' THEN 1 ELSE 2 END, p.id ASC",
    )
    .bind(room_id.as_str())
    .fetch_all(conn)
    .await?;

    let mut members = Vec::with_capacity(rows.len());
    for row in rows {
        members.push(member_row_to_record(row)?);
    }
    Ok(members)
}

async fn load_single_member_row(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    principal_id: &PrincipalId,
) -> Result<Option<MemberDetailRow>, MembershipStoreError> {
    let row: Option<MemberDetailRow> = sqlx::query_as(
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
                rmd.effective_permissions_json AS effective_permissions_json, \
                rmd.personal_resource_access_granted AS personal_resource_access_granted, \
                rmd.private_publish_permission_granted AS private_publish_permission_granted \
         FROM room_member_details rmd \
         JOIN principals p ON p.id = rmd.principal_id \
         WHERE rmd.room_id = ? AND rmd.principal_id = ?",
    )
    .bind(room_id.as_str())
    .bind(principal_id.as_str())
    .fetch_optional(conn)
    .await?;
    Ok(row)
}

fn member_row_to_bot_disclosure(
    m: &MemberDetailRow,
) -> Result<BotCapabilityDisclosureRecord, MembershipStoreError> {
    let requested: Vec<String> = match m.requested_capabilities_json.as_deref() {
        Some(raw) => serde_json::from_str(raw).map_err(|_| {
            MembershipStoreError::CorruptData("invalid requested_capabilities_json")
        })?,
        None => DEFAULT_BOT_MEMBER_CAPABILITIES
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
    };
    // Fail closed: NULL effective permissions never inherit requested capabilities.
    let effective: Vec<String> = match m.effective_permissions_json.as_deref() {
        Some(raw) => serde_json::from_str(raw)
            .map_err(|_| MembershipStoreError::CorruptData("invalid effective_permissions_json"))?,
        None => Vec::new(),
    };
    Ok(BotCapabilityDisclosureRecord {
        operator_name: m
            .operator_name
            .clone()
            .unwrap_or_else(|| DEFAULT_BOT_OPERATOR_NAME.to_owned()),
        processing_destination: m
            .processing_destination
            .clone()
            .unwrap_or_else(|| DEFAULT_BOT_PROCESSING_DESTINATION.to_owned()),
        requested_capabilities: requested,
        effective_permissions: effective,
        personal_resource_access_granted: false,
        private_publish_permission_granted: false,
    })
}

fn member_row_to_record(m: MemberDetailRow) -> Result<RoomMemberRecord, MembershipStoreError> {
    let is_bot = m.kind == "bot";
    let (availability_status, availability_label, bot_disclosure) = if is_bot {
        let disclosure = member_row_to_bot_disclosure(&m)?;
        (
            Some(
                m.availability_status
                    .unwrap_or_else(|| "available".to_owned()),
            ),
            m.availability_label,
            Some(disclosure),
        )
    } else {
        (None, None, None)
    };

    Ok(RoomMemberRecord {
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
    })
}

async fn load_room_invitation_rows(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<Vec<InvitationRow>, MembershipStoreError> {
    let rows: Vec<InvitationRow> = sqlx::query_as(
        "SELECT ri.invitation_id, ri.room_id, r.title AS room_title, ri.invitation_code, \
                ri.invitee_principal_id, p.kind AS invitee_kind, p.display_name AS invitee_display_name, \
                ri.invited_by_principal_id, ri.room_role, ri.status, ri.revision, \
                ri.history_mode, ri.history_visible_from_seq, ri.history_visible_through_seq, \
                ri.history_boundary_summary, ri.included_context_summary, ri.bot_disclosure_json, \
                ri.owner_confirmed_disclosure, ri.created_at, ri.expires_at, ri.resolved_at \
         FROM room_invitations ri \
         JOIN rooms r ON r.id = ri.room_id \
         JOIN principals p ON p.id = ri.invitee_principal_id \
         WHERE ri.room_id = ? \
         ORDER BY ri.created_at DESC, ri.invitation_id ASC",
    )
    .bind(room_id.as_str())
    .fetch_all(conn)
    .await?;
    Ok(rows)
}

async fn load_single_invitation_row(
    conn: &mut SqliteConnection,
    invitation_id: &str,
) -> Result<Option<InvitationRow>, MembershipStoreError> {
    let row: Option<InvitationRow> = sqlx::query_as(
        "SELECT ri.invitation_id, ri.room_id, r.title AS room_title, ri.invitation_code, \
                ri.invitee_principal_id, p.kind AS invitee_kind, p.display_name AS invitee_display_name, \
                ri.invited_by_principal_id, ri.room_role, ri.status, ri.revision, \
                ri.history_mode, ri.history_visible_from_seq, ri.history_visible_through_seq, \
                ri.history_boundary_summary, ri.included_context_summary, ri.bot_disclosure_json, \
                ri.owner_confirmed_disclosure, ri.created_at, ri.expires_at, ri.resolved_at \
         FROM room_invitations ri \
         JOIN rooms r ON r.id = ri.room_id \
         JOIN principals p ON p.id = ri.invitee_principal_id \
         WHERE ri.invitation_id = ?",
    )
    .bind(invitation_id)
    .fetch_optional(conn)
    .await?;
    Ok(row)
}

fn invitation_row_to_record(
    row: InvitationRow,
    now_epoch: u64,
) -> Result<RoomInvitationRecord, MembershipStoreError> {
    let expires_epoch = parse_utc_epoch_secs(&row.expires_at)?;
    let (effective_status, effective_resolved_at) =
        if row.status == RoomInvitationStatus::Pending.as_str() && now_epoch >= expires_epoch {
            (
                RoomInvitationStatus::Expired.as_str().to_owned(),
                Some(row.expires_at.clone()),
            )
        } else {
            (row.status, row.resolved_at)
        };

    let bot_disclosure = if row.invitee_kind == "bot" {
        let raw = row
            .bot_disclosure_json
            .as_deref()
            .ok_or(MembershipStoreError::CorruptData(
                "bot invitation missing bot_disclosure_json",
            ))?;
        let mut parsed: BotCapabilityDisclosureRecord = serde_json::from_str(raw)
            .map_err(|_| MembershipStoreError::CorruptData("invalid bot_disclosure_json"))?;
        parsed.personal_resource_access_granted = false;
        parsed.private_publish_permission_granted = false;
        Some(parsed)
    } else {
        None
    };

    Ok(RoomInvitationRecord {
        invitation_id: row.invitation_id,
        room_id: row.room_id,
        room_title: row.room_title,
        invitation_code: row.invitation_code,
        invitee_principal_id: row.invitee_principal_id,
        invitee_kind: row.invitee_kind,
        invitee_display_name: row.invitee_display_name,
        invited_by_principal_id: row.invited_by_principal_id,
        room_role: row.room_role,
        status: effective_status,
        revision: non_neg_u64(row.revision, "negative invitation revision")?,
        history_boundary: HistoryBoundaryRecord {
            mode: row.history_mode,
            visible_from_seq: non_neg_u64(
                row.history_visible_from_seq,
                "negative history_visible_from_seq",
            )?,
            visible_through_seq: row
                .history_visible_through_seq
                .map(|s| non_neg_u64(s, "negative history_visible_through_seq"))
                .transpose()?,
            summary: row.history_boundary_summary,
        },
        included_context_summary: row.included_context_summary,
        bot_disclosure,
        owner_confirmed_disclosure: row.owner_confirmed_disclosure != 0,
        created_at: row.created_at,
        expires_at: row.expires_at,
        resolved_at: effective_resolved_at,
    })
}

async fn resolve_bot_disclosure_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_principal_id: &PrincipalId,
    room_role: RoomMembershipRole,
) -> Result<BotCapabilityDisclosureRecord, MembershipStoreError> {
    let registered: Option<RegisteredBotInfoRow> = sqlx::query_as(
        "SELECT b.bot_id, b.status, op.display_name AS operator_display_name, \
                bv.default_destination_kind, bv.model_provider_alias, \
                bv.declared_capabilities_json, bv.processing_policy_json \
         FROM bots b \
         JOIN bot_versions bv ON bv.bot_id = b.bot_id AND bv.version = b.current_version \
         JOIN principals op ON op.id = b.operator_principal_id \
         WHERE b.principal_id = ?",
    )
    .bind(bot_principal_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    if let Some(bot) = registered {
        if bot.status != "active" {
            return Err(validation_error(
                "invitee_principal_id",
                "bot_disabled",
                "Disabled bots cannot be invited to a room.",
            ));
        }

        let declared: Vec<String> = serde_json::from_str(&bot.declared_capabilities_json)
            .map_err(|_| MembershipStoreError::CorruptData("invalid declared_capabilities_json"))?;
        let requested_capabilities = if declared.is_empty() {
            DEFAULT_BOT_MEMBER_CAPABILITIES
                .iter()
                .map(|s| (*s).to_owned())
                .collect()
        } else {
            augment_room_capability_aliases(declared)
        };

        let grant_row: Option<(String, String)> = sqlx::query_as(
            "SELECT granted_capabilities_json, denied_capabilities_json \
             FROM bot_room_grants WHERE room_id = ? AND bot_id = ?",
        )
        .bind(room_id.as_str())
        .bind(&bot.bot_id)
        .fetch_optional(&mut *conn)
        .await?;

        // Fail closed: an explicit bot_room_grants row with `[]` stays empty, and
        // `denied_capabilities_json` is always subtracted from granted capabilities.
        let base_effective: Vec<String> = match grant_row {
            Some((granted_raw, denied_raw)) => {
                let granted: Vec<String> = serde_json::from_str(&granted_raw).map_err(|_| {
                    MembershipStoreError::CorruptData("invalid granted_capabilities_json")
                })?;
                let denied: BTreeSet<String> = serde_json::from_str::<Vec<String>>(&denied_raw)
                    .map_err(|_| {
                        MembershipStoreError::CorruptData("invalid denied_capabilities_json")
                    })?
                    .into_iter()
                    .collect();
                let filtered: Vec<String> = granted
                    .into_iter()
                    .filter(|cap| !denied.contains(cap))
                    .collect();
                augment_room_capability_aliases(filtered)
            }
            None => requested_capabilities.clone(),
        };
        let effective_permissions = narrow_bot_effective_permissions(room_role, &base_effective);

        let destination_label = extract_processing_destination(
            &bot.processing_policy_json,
            &bot.default_destination_kind,
            &bot.model_provider_alias,
        );

        return Ok(BotCapabilityDisclosureRecord {
            operator_name: bot.operator_display_name,
            processing_destination: destination_label,
            requested_capabilities,
            effective_permissions,
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
        });
    }

    let requested: Vec<String> = DEFAULT_BOT_MEMBER_CAPABILITIES
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let effective = match room_role {
        RoomMembershipRole::Viewer => DEFAULT_BOT_VIEWER_CAPABILITIES
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        RoomMembershipRole::Member | RoomMembershipRole::Owner => requested.clone(),
    };
    Ok(BotCapabilityDisclosureRecord {
        operator_name: DEFAULT_BOT_OPERATOR_NAME.to_owned(),
        processing_destination: DEFAULT_BOT_PROCESSING_DESTINATION.to_owned(),
        requested_capabilities: requested,
        effective_permissions: effective,
        personal_resource_access_granted: false,
        private_publish_permission_granted: false,
    })
}

fn extract_processing_destination(
    policy_json: &str,
    default_destination_kind: &str,
    model_provider_alias: &str,
) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(policy_json) {
        if let Some(dest) = value
            .get("destination_label")
            .or_else(|| value.get("processing_destination"))
            .and_then(serde_json::Value::as_str)
        {
            let trimmed = dest.trim();
            if !trimmed.is_empty() && trimmed.chars().count() <= 160 {
                return trimmed.to_owned();
            }
        }
    }
    let fallback = format!("{default_destination_kind}:{model_provider_alias}");
    fallback.chars().take(160).collect()
}

/// Bridges runtime `BotCapability` tokens (`read_room_context`, `publish_contribution`)
/// to room-level permission tokens (`room.read`, `room.dispatch`) without ever expanding
/// an empty or denied grant set.
fn augment_room_capability_aliases(mut caps: Vec<String>) -> Vec<String> {
    let has_read = caps.iter().any(|c| c == "read_room_context");
    let has_publish = caps.iter().any(|c| c == "publish_contribution");
    if has_read && !caps.iter().any(|c| c == "room.read") {
        caps.push("room.read".to_owned());
    }
    if has_publish && !caps.iter().any(|c| c == "room.dispatch") {
        caps.push("room.dispatch".to_owned());
    }
    caps
}

/// Narrows a bot's effective permissions for `role` without ever expanding empty
/// grants back to `requested_capabilities` or default viewer capabilities.
fn narrow_bot_effective_permissions(
    role: RoomMembershipRole,
    base_effective: &[String],
) -> Vec<String> {
    match role {
        RoomMembershipRole::Viewer => base_effective
            .iter()
            .filter(|cap| {
                let lower = cap.to_ascii_lowercase();
                !lower.contains("dispatch")
                    && !lower.contains("post")
                    && !lower.contains("write")
                    && !lower.contains("handoff")
                    && !lower.contains("publish")
            })
            .cloned()
            .collect(),
        RoomMembershipRole::Member | RoomMembershipRole::Owner => base_effective.to_vec(),
    }
}

async fn cancel_participant_work_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    target_principal_id: &PrincipalId,
    now: &str,
) -> Result<ParticipantCancellationSummary, MembershipStoreError> {
    let room_id_str = room_id.as_str();
    let target_str = target_principal_id.as_str();

    // 1. Identify active/queued turns initiated BY the removed participant, or turns
    //    where the removed bot is the sole planned bot.
    let active_turns: Vec<(String, String, String, i64, i64, String)> = sqlx::query_as(
        "SELECT turn_id, initiator_principal_id, trigger_contribution_id, \
                input_cutoff_seq, revision, planned_bot_principal_ids_json \
         FROM room_turns \
         WHERE room_id = ? AND status IN ('queued', 'running', 'awaiting_approval') \
         ORDER BY turn_id ASC",
    )
    .bind(room_id_str)
    .fetch_all(&mut *conn)
    .await?;

    let mut turn_info_by_id: BTreeMap<String, (String, i64, i64)> = BTreeMap::new();
    let mut cancelled_turn_set: BTreeSet<String> = BTreeSet::new();

    for (turn_id, initiator_id, trigger_id, cutoff_seq, revision, planned_json) in active_turns {
        turn_info_by_id.insert(turn_id.clone(), (trigger_id, cutoff_seq, revision));
        if initiator_id == target_str {
            cancelled_turn_set.insert(turn_id);
            continue;
        }
        if let Ok(planned) = serde_json::from_str::<Vec<String>>(&planned_json) {
            if !planned.is_empty() && planned.iter().all(|id| id == target_str) {
                cancelled_turn_set.insert(turn_id);
            }
        }
    }

    // 2. Identify active/queued room_bot_runs by/for the removed participant or inside
    //    any cancelled turn, plus descendant handoff child runs.
    let active_room_runs: Vec<(String, String, String, Option<String>, i64, i64)> = sqlx::query_as(
        "SELECT run_id, turn_id, bot_principal_id, parent_run_id, revision, execution_generation \
         FROM room_bot_runs \
         WHERE room_id = ? AND status IN ('queued', 'running', 'awaiting_approval') \
         ORDER BY run_id ASC",
    )
    .bind(room_id_str)
    .fetch_all(&mut *conn)
    .await?;

    let mut cancelled_room_run_set: BTreeSet<String> = BTreeSet::new();
    let mut affected_turns: BTreeSet<String> = BTreeSet::new();

    for (run_id, turn_id, bot_id, _, _, _) in &active_room_runs {
        if bot_id == target_str || cancelled_turn_set.contains(turn_id) {
            cancelled_room_run_set.insert(run_id.clone());
            affected_turns.insert(turn_id.clone());
        }
    }

    // Cascade to child handoff runs whose parent run is being cancelled.
    loop {
        let mut added = false;
        for (run_id, turn_id, _, parent_run_id, _, _) in &active_room_runs {
            if !cancelled_room_run_set.contains(run_id)
                && parent_run_id
                    .as_deref()
                    .is_some_and(|parent| cancelled_room_run_set.contains(parent))
            {
                cancelled_room_run_set.insert(run_id.clone());
                affected_turns.insert(turn_id.clone());
                added = true;
            }
        }
        if !added {
            break;
        }
    }

    // Also check if any affected turn has zero remaining active runs:
    // - zero completed runs -> settle as 'cancelled' (included in cancelled_turn_ids)
    // - >=1 completed runs  -> settle as 'partial' so the turn does not hang in 'running'
    let mut partial_turn_set: BTreeSet<String> = BTreeSet::new();
    for turn_id in &affected_turns {
        if cancelled_turn_set.contains(turn_id) || !turn_info_by_id.contains_key(turn_id) {
            continue;
        }
        let has_other_active_run = active_room_runs.iter().any(|(run_id, t_id, _, _, _, _)| {
            t_id == turn_id && !cancelled_room_run_set.contains(run_id)
        });
        if !has_other_active_run {
            let completed_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM room_bot_runs \
                 WHERE room_id = ? AND turn_id = ? AND status = 'completed'",
            )
            .bind(room_id_str)
            .bind(turn_id)
            .fetch_one(&mut *conn)
            .await?;
            if completed_count == 0 {
                cancelled_turn_set.insert(turn_id.clone());
            } else {
                partial_turn_set.insert(turn_id.clone());
            }
        }
    }

    // 3. Apply cancellation to room_bot_runs (incrementing revision and execution_generation).
    let mut cancelled_room_runs = Vec::new();
    let mut all_cancelled_run_ids: BTreeSet<String> = BTreeSet::new();

    for (run_id, turn_id, bot_id, _, old_rev, old_gen) in &active_room_runs {
        if !cancelled_room_run_set.contains(run_id) {
            continue;
        }
        let new_rev = old_rev
            .checked_add(1)
            .ok_or(MembershipStoreError::CorruptData("run revision overflow"))?;
        let new_gen = old_gen
            .checked_add(1)
            .ok_or(MembershipStoreError::CorruptData(
                "run execution_generation overflow",
            ))?;
        sqlx::query(
            "UPDATE room_bot_runs SET \
                 status = 'cancelled', \
                 revision = ?, \
                 execution_generation = ?, \
                 queue_position = NULL, \
                 failure_reason = ?, \
                 completed_at = ? \
             WHERE run_id = ? AND room_id = ?",
        )
        .bind(new_rev)
        .bind(new_gen)
        .bind(PARTICIPANT_REMOVED_REASON)
        .bind(now)
        .bind(run_id)
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?;

        all_cancelled_run_ids.insert(run_id.clone());
        cancelled_room_runs.push(CancelledRoomRunInfo {
            run_id: run_id.clone(),
            turn_id: turn_id.clone(),
            bot_principal_id: bot_id.clone(),
            new_revision: new_rev,
            new_execution_generation: new_gen,
        });
    }

    // 4. Apply cancellation/partial settlement to room_turns.
    let mut cancelled_turns = Vec::new();
    for turn_id in &cancelled_turn_set {
        let Some((trigger_id, cutoff_seq, old_rev)) = turn_info_by_id.get(turn_id) else {
            continue;
        };
        let new_rev = old_rev
            .checked_add(1)
            .ok_or(MembershipStoreError::CorruptData("turn revision overflow"))?;
        sqlx::query(
            "UPDATE room_turns SET \
                 status = 'cancelled', \
                 revision = ?, \
                 updated_at = ?, \
                 settled_at = ? \
             WHERE turn_id = ? AND room_id = ?",
        )
        .bind(new_rev)
        .bind(now)
        .bind(now)
        .bind(turn_id)
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?;

        cancelled_turns.push(CancelledTurnInfo {
            turn_id: turn_id.clone(),
            trigger_contribution_id: trigger_id.clone(),
            input_cutoff_seq: *cutoff_seq,
            new_revision: new_rev,
            new_status: "cancelled",
            missing_count: 0,
        });
    }
    for turn_id in &partial_turn_set {
        let Some((trigger_id, cutoff_seq, old_rev)) = turn_info_by_id.get(turn_id) else {
            continue;
        };
        let new_rev = old_rev
            .checked_add(1)
            .ok_or(MembershipStoreError::CorruptData("turn revision overflow"))?;
        let cancelled_for_turn = cancelled_room_runs
            .iter()
            .filter(|run| run.turn_id == *turn_id)
            .count();
        sqlx::query(
            "UPDATE room_turns SET \
                 status = 'partial', \
                 revision = ?, \
                 updated_at = ?, \
                 settled_at = ? \
             WHERE turn_id = ? AND room_id = ?",
        )
        .bind(new_rev)
        .bind(now)
        .bind(now)
        .bind(turn_id)
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?;

        cancelled_turns.push(CancelledTurnInfo {
            turn_id: turn_id.clone(),
            trigger_contribution_id: trigger_id.clone(),
            input_cutoff_seq: *cutoff_seq,
            new_revision: new_rev,
            new_status: "partial",
            missing_count: cancelled_for_turn,
        });
    }

    // 5. Cancel active v5 runtime bot_runs by or for the removed participant, inside
    //    cancelled/partial turns, or descending via parent_run_id handoff chains, and
    //    record bot.run.updated event info for any v5 runs not already emitted via room_bot_runs.
    let active_v5_runs: Vec<ActiveV5RunRow> = sqlx::query_as(
        "SELECT run_id, turn_id, bot_principal_id, initiating_principal_id, \
                parent_run_id, revision, execution_generation \
         FROM bot_runs \
         WHERE room_id = ? AND status IN ('queued', 'running', 'awaiting_approval') \
         ORDER BY run_id ASC",
    )
    .bind(room_id_str)
    .fetch_all(&mut *conn)
    .await?;

    let mut cancelled_v5_run_set: BTreeSet<String> = BTreeSet::new();
    for row in &active_v5_runs {
        if row.bot_principal_id == target_str
            || row.initiating_principal_id == target_str
            || cancelled_turn_set.contains(&row.turn_id)
            || partial_turn_set.contains(&row.turn_id)
            || cancelled_room_run_set.contains(&row.run_id)
        {
            cancelled_v5_run_set.insert(row.run_id.clone());
        }
    }

    // Cascade to child v5 runs whose parent_run_id is cancelled in either run table.
    loop {
        let mut added = false;
        for row in &active_v5_runs {
            if !cancelled_v5_run_set.contains(&row.run_id)
                && row.parent_run_id.as_deref().is_some_and(|parent| {
                    cancelled_v5_run_set.contains(parent) || cancelled_room_run_set.contains(parent)
                })
            {
                cancelled_v5_run_set.insert(row.run_id.clone());
                added = true;
            }
        }
        if !added {
            break;
        }
    }

    for row in &active_v5_runs {
        if !cancelled_v5_run_set.contains(&row.run_id) {
            continue;
        }
        let new_rev = row
            .revision
            .checked_add(1)
            .ok_or(MembershipStoreError::CorruptData(
                "v5 run revision overflow",
            ))?;
        let new_gen =
            row.execution_generation
                .checked_add(1)
                .ok_or(MembershipStoreError::CorruptData(
                    "v5 run execution_generation overflow",
                ))?;
        sqlx::query(
            "UPDATE bot_runs SET \
                 status = 'cancelled', \
                 revision = ?, \
                 execution_generation = ?, \
                 completion_outcome = 'cancelled', \
                 completed_at = ?, \
                 updated_at = ? \
             WHERE run_id = ? AND room_id = ? \
               AND status IN ('queued', 'running', 'awaiting_approval')",
        )
        .bind(new_rev)
        .bind(new_gen)
        .bind(now)
        .bind(now)
        .bind(&row.run_id)
        .bind(room_id_str)
        .execute(&mut *conn)
        .await?;

        let newly_inserted = all_cancelled_run_ids.insert(row.run_id.clone());
        if newly_inserted {
            cancelled_room_runs.push(CancelledRoomRunInfo {
                run_id: row.run_id.clone(),
                turn_id: row.turn_id.clone(),
                bot_principal_id: row.bot_principal_id.clone(),
                new_revision: new_rev,
                new_execution_generation: new_gen,
            });
        }
    }

    // 6. Cancel approvals, tool calls and leases associated with the participant or cancelled runs.
    sqlx::query(
        "UPDATE approvals SET \
             status = 'cancelled', \
             revision = revision + 1, \
             updated_at = ? \
         WHERE room_id = ? \
           AND status IN ('pending', 'approved') \
           AND (owner_principal_id = ? OR acting_principal_id = ?)",
    )
    .bind(now)
    .bind(room_id_str)
    .bind(target_str)
    .bind(target_str)
    .execute(&mut *conn)
    .await?;

    for run_id in &all_cancelled_run_ids {
        sqlx::query(
            "UPDATE approvals SET \
                 status = 'cancelled', \
                 revision = revision + 1, \
                 updated_at = ? \
             WHERE room_id = ? AND run_id = ? AND status IN ('pending', 'approved')",
        )
        .bind(now)
        .bind(room_id_str)
        .bind(run_id)
        .execute(&mut *conn)
        .await?;

        sqlx::query(
            "UPDATE tool_calls SET \
                 status = 'cancelled', \
                 revision = revision + 1, \
                 completed_at = ? \
             WHERE room_id = ? AND run_id = ? \
               AND status IN ('requested', 'awaiting_approval', 'authorized', 'running')",
        )
        .bind(now)
        .bind(room_id_str)
        .bind(run_id)
        .execute(&mut *conn)
        .await?;

        sqlx::query("DELETE FROM bot_run_leases WHERE room_id = ? AND run_id = ?")
            .bind(room_id_str)
            .bind(run_id)
            .execute(&mut *conn)
            .await?;
    }

    sqlx::query(
        "DELETE FROM bot_run_leases \
         WHERE room_id = ? \
           AND run_id IN ( \
               SELECT run_id FROM bot_runs \
               WHERE room_id = ? AND (bot_principal_id = ? OR initiating_principal_id = ?) \
           )",
    )
    .bind(room_id_str)
    .bind(room_id_str)
    .bind(target_str)
    .bind(target_str)
    .execute(&mut *conn)
    .await?;

    // 7. Cancel accepted handoffs involving the removed participant or cancelled turns/runs.
    sqlx::query(
        "UPDATE room_handoffs SET status = 'cancelled' \
         WHERE room_id = ? AND status = 'accepted' \
           AND (requester_principal_id = ? OR target_principal_id = ?)",
    )
    .bind(room_id_str)
    .bind(target_str)
    .bind(target_str)
    .execute(&mut *conn)
    .await?;

    for turn_id in &cancelled_turn_set {
        sqlx::query(
            "UPDATE room_handoffs SET status = 'cancelled' \
             WHERE room_id = ? AND status = 'accepted' AND turn_id = ?",
        )
        .bind(room_id_str)
        .bind(turn_id)
        .execute(&mut *conn)
        .await?;
    }

    for run_id in &all_cancelled_run_ids {
        sqlx::query(
            "UPDATE room_handoffs SET status = 'cancelled' \
             WHERE room_id = ? AND status = 'accepted' \
               AND (parent_run_id = ? OR child_run_id = ?)",
        )
        .bind(room_id_str)
        .bind(run_id)
        .bind(run_id)
        .execute(&mut *conn)
        .await?;
    }

    Ok(ParticipantCancellationSummary {
        cancelled_turn_ids: cancelled_turn_set.into_iter().collect(),
        cancelled_run_ids: all_cancelled_run_ids.into_iter().collect(),
        cancelled_turns,
        cancelled_room_runs,
    })
}

async fn load_visible_messages_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    boundary: &HistoryBoundary,
    max_seq_inclusive: Option<u64>,
    viewer_bot_principal_id: Option<&PrincipalId>,
) -> Result<Vec<HistoryBoundedMessageRecord>, MembershipStoreError> {
    let rows: Vec<MessageQueryRow> = sqlx::query_as(
        "SELECT m.contribution_id, m.room_id, m.room_seq, m.message_order, \
                m.author_principal_id, p.kind AS author_kind, p.display_name AS author_display_name, \
                m.contribution_kind, m.title, m.body, m.summary, m.status, \
                m.root_contribution_id, m.parent_contribution_id, m.audience_json, m.created_at \
         FROM room_messages m \
         JOIN principals p ON p.id = m.author_principal_id \
         WHERE m.room_id = ? AND m.room_seq >= ? \
         ORDER BY m.room_seq ASC, m.message_order ASC",
    )
    .bind(room_id.as_str())
    .bind(boundary.visible_from_seq() as i64)
    .fetch_all(&mut *conn)
    .await?;

    let mut parent_ids: BTreeSet<String> = BTreeSet::new();
    let mut filtered_rows = Vec::with_capacity(rows.len());
    for row in rows {
        let seq = non_neg_u64(row.room_seq, "negative room_seq")?;
        if !boundary.permits_seq(seq) {
            continue;
        }
        if let Some(cutoff) = max_seq_inclusive {
            if seq > cutoff {
                continue;
            }
        }
        if let Some(bot_id) = viewer_bot_principal_id {
            if !bot_can_view_audience_json(&row.audience_json, bot_id) {
                continue;
            }
        }
        if let Some(parent_id) = row.parent_contribution_id.as_ref() {
            parent_ids.insert(parent_id.clone());
        }
        filtered_rows.push(row);
    }

    let mut parent_map: BTreeMap<String, ParentLookupRow> = BTreeMap::new();
    for parent_id in parent_ids {
        let parent: Option<ParentLookupRow> = sqlx::query_as(
            "SELECT m.contribution_id, m.room_seq, m.author_principal_id, \
                    p.kind AS author_kind, p.display_name AS author_display_name, \
                    m.summary, m.body, m.audience_json \
             FROM room_messages m \
             JOIN principals p ON p.id = m.author_principal_id \
             WHERE m.room_id = ? AND m.contribution_id = ?",
        )
        .bind(room_id.as_str())
        .bind(&parent_id)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(p) = parent {
            parent_map.insert(parent_id, p);
        }
    }

    let mut result = Vec::with_capacity(filtered_rows.len());
    for row in filtered_rows {
        let parent_summary = match (
            row.parent_contribution_id.as_ref(),
            row.root_contribution_id.as_ref(),
        ) {
            (Some(parent_id), Some(root_id)) => {
                if let Some(parent) = parent_map.get(parent_id) {
                    let parent_seq = non_neg_u64(parent.room_seq, "negative parent room_seq")?;
                    let visible_to_viewer = boundary.permits_seq(parent_seq)
                        && viewer_bot_principal_id.is_none_or(|bot_id| {
                            bot_can_view_audience_json(&parent.audience_json, bot_id)
                        });
                    if visible_to_viewer {
                        let raw_excerpt = if !parent.summary.trim().is_empty() {
                            parent.summary.trim()
                        } else {
                            parent.body.trim()
                        };
                        let excerpt: String =
                            raw_excerpt.chars().take(MAX_PARENT_EXCERPT_CHARS).collect();
                        Some(ParentMessageSummaryRecord {
                            contribution_id: parent.contribution_id.clone(),
                            root_contribution_id: root_id.clone(),
                            restricted_by_history_boundary: false,
                            author: Some(BoundedPrincipalSummary {
                                principal_id: parent.author_principal_id.clone(),
                                kind: parent.author_kind.clone(),
                                display_name: parent.author_display_name.clone(),
                            }),
                            excerpt: Some(excerpt),
                        })
                    } else {
                        // Restricted parent: omit author, text and citations completely.
                        Some(ParentMessageSummaryRecord {
                            contribution_id: parent.contribution_id.clone(),
                            root_contribution_id: root_id.clone(),
                            restricted_by_history_boundary: true,
                            author: None,
                            excerpt: None,
                        })
                    }
                } else {
                    Some(ParentMessageSummaryRecord {
                        contribution_id: parent_id.clone(),
                        root_contribution_id: root_id.clone(),
                        restricted_by_history_boundary: true,
                        author: None,
                        excerpt: None,
                    })
                }
            }
            _ => None,
        };

        result.push(HistoryBoundedMessageRecord {
            contribution_id: row.contribution_id,
            room_id: row.room_id,
            room_seq: non_neg_u64(row.room_seq, "negative room_seq")?,
            order: non_neg_u64(row.message_order, "negative message_order")?,
            author: BoundedPrincipalSummary {
                principal_id: row.author_principal_id,
                kind: row.author_kind,
                display_name: row.author_display_name,
            },
            contribution_kind: row.contribution_kind,
            title: row.title,
            body: row.body,
            summary: row.summary,
            status: row.status,
            root_contribution_id: row.root_contribution_id,
            parent_contribution_id: row.parent_contribution_id,
            parent_summary,
            created_at: row.created_at,
        });
    }

    Ok(result)
}

async fn load_visible_search_docs_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    boundary: &HistoryBoundary,
    kind_filter: Option<&str>,
    max_seq_inclusive: Option<u64>,
) -> Result<Vec<HistoryBoundedSearchDocRecord>, MembershipStoreError> {
    let rows: Vec<SearchDocQueryRow> = sqlx::query_as(
        "SELECT hit_id, room_id, kind, entity_id, room_seq, author_principal_id, \
                author_display_name, title, body, created_at \
         FROM room_search_documents \
         WHERE room_id = ? AND room_seq >= ? \
         ORDER BY room_seq ASC, hit_id ASC",
    )
    .bind(room_id.as_str())
    .bind(boundary.visible_from_seq() as i64)
    .fetch_all(&mut *conn)
    .await?;

    let mut docs = Vec::with_capacity(rows.len());
    for row in rows {
        let seq = non_neg_u64(row.room_seq, "negative search doc room_seq")?;
        if !boundary.permits_seq(seq) {
            continue;
        }
        if let Some(cutoff) = max_seq_inclusive {
            if seq > cutoff {
                continue;
            }
        }
        if let Some(expected_kind) = kind_filter {
            if row.kind != expected_kind {
                continue;
            }
        }
        docs.push(HistoryBoundedSearchDocRecord {
            hit_id: row.hit_id,
            room_id: row.room_id,
            kind: row.kind,
            entity_id: row.entity_id,
            room_seq: seq,
            author_principal_id: row.author_principal_id,
            author_display_name: row.author_display_name,
            title: row.title,
            body: row.body,
            created_at: row.created_at,
        });
    }
    Ok(docs)
}

async fn persist_expired_invitation_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    row: &InvitationRow,
    now: &str,
) -> Result<(), MembershipStoreError> {
    let next_revision = row
        .revision
        .checked_add(1)
        .ok_or(MembershipStoreError::CorruptData(
            "invitation revision overflow",
        ))?;
    let affected = sqlx::query(
        "UPDATE room_invitations SET \
             status = 'expired', \
             revision = ?, \
             resolved_at = ? \
         WHERE invitation_id = ? AND status = 'pending'",
    )
    .bind(next_revision)
    .bind(now)
    .bind(&row.invitation_id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if affected == 1 {
        ensure_room_scoped_resource(conn, room_id, &row.invitation_id, now).await?;
        let (_, seq) = advance_room_head(conn, room_id, false).await?;
        let payload = serde_json::json!({
            "invitation_id": row.invitation_id,
            "invitee_principal_id": row.invitee_principal_id,
            "invitee_kind": row.invitee_kind,
            "room_role": row.room_role,
            "status": "expired",
            "revision": next_revision,
            "expires_at": row.expires_at,
        });
        append_durable_event(
            conn,
            room_id,
            seq,
            "invitation.updated",
            &row.invitation_id,
            next_revision,
            "system",
            None,
            now,
            &payload,
        )
        .await?;
    }
    Ok(())
}

async fn ensure_room_scoped_resource(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    resource_id: &str,
    created_at: &str,
) -> Result<(), MembershipStoreError> {
    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at) \
         VALUES (?, NULL, ?, ?)",
    )
    .bind(resource_id)
    .bind(room_id.as_str())
    .bind(created_at)
    .execute(conn)
    .await?;
    Ok(())
}

/// Ensures an entity identifier satisfies the immutable v1
/// `durable_events(entity_id, room_id) REFERENCES resources(id, room_id)` FK
/// under `PRAGMA foreign_keys = ON`.
///
/// Uses `preferred_entity_id` directly whenever it is unoccupied or already
/// scoped to `room_id`. Because `0001_initial.sql` declares `resources(id)` as a
/// globally-unique primary key (and `T205` is strictly scoped without schema
/// migrations), a principal who joins a second room cannot hold a second
/// `resources(principal_id, room_b)` row; in that case the storage FK uses the
/// room's resource row while [`project_contract_entity_id`] projects the exact
/// `contracts/events.yaml` `entity_id == payload.principal_id` on replay reads.
async fn ensure_event_entity_resource(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    preferred_entity_id: &str,
    created_at: &str,
) -> Result<String, MembershipStoreError> {
    let existing: Option<Option<String>> =
        sqlx::query_scalar("SELECT room_id FROM resources WHERE id = ?")
            .bind(preferred_entity_id)
            .fetch_optional(&mut *conn)
            .await?;

    match existing {
        None => {
            ensure_room_scoped_resource(conn, room_id, preferred_entity_id, created_at).await?;
            Ok(preferred_entity_id.to_owned())
        }
        Some(Some(existing_room)) if existing_room == room_id.as_str() => {
            Ok(preferred_entity_id.to_owned())
        }
        Some(_) => {
            ensure_room_scoped_resource(conn, room_id, room_id.as_str(), created_at).await?;
            Ok(room_id.as_str().to_owned())
        }
    }
}

/// Projects the authoritative `contracts/events.yaml` `entity_id` for replay
/// reads, ensuring `member.joined` and `member.removed` always surface
/// `payload.principal_id` even for multi-room principals stored under the
/// immutable v1 `resources(id PRIMARY KEY)` FK constraint.
fn project_contract_entity_id(
    event_type: &str,
    stored_entity_id: &str,
    payload_json: &str,
) -> Result<String, MembershipStoreError> {
    if matches!(event_type, "member.joined" | "member.removed") {
        let payload: serde_json::Value = serde_json::from_str(payload_json)
            .map_err(|_| MembershipStoreError::CorruptData("invalid durable event payload"))?;
        let principal_id = payload
            .get("principal_id")
            .and_then(serde_json::Value::as_str)
            .ok_or(MembershipStoreError::CorruptData(
                "membership event missing principal_id",
            ))?;
        return Ok(principal_id.to_owned());
    }
    Ok(stored_entity_id.to_owned())
}

async fn advance_room_head(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bump_revision: bool,
) -> Result<(i64, i64), MembershipStoreError> {
    let current: Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let (next_revision, next_seq) = match current {
        Some((rev, seq)) => (
            if bump_revision {
                rev.checked_add(1)
                    .ok_or(MembershipStoreError::CorruptData("room revision overflow"))?
            } else {
                rev.max(1)
            },
            seq.checked_add(1).ok_or(MembershipStoreError::CorruptData(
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
async fn append_durable_event(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    room_sequence: i64,
    event_type: &str,
    entity_id: &str,
    entity_revision: i64,
    cause_kind: &str,
    actor_principal_id: Option<&PrincipalId>,
    occurred_at: &str,
    payload: &serde_json::Value,
) -> Result<(), MembershipStoreError> {
    let event_id = derive_event_id(room_id, room_sequence, event_type, occurred_at);
    let payload_json = serde_json::to_string(payload)
        .map_err(|_| MembershipStoreError::CorruptData("failed to serialize event payload"))?;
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
    .bind(entity_id)
    .bind(entity_revision)
    .bind(cause_kind)
    .bind(actor_principal_id.map(PrincipalId::as_str))
    .bind(occurred_at)
    .bind(payload_json)
    .execute(conn)
    .await?;
    Ok(())
}

async fn load_receipt_json(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    resource_id: &str,
) -> Result<Option<String>, MembershipStoreError> {
    let json: Option<String> = sqlx::query_scalar(
        "SELECT state_json FROM resource_states WHERE resource_id = ? AND room_id = ?",
    )
    .bind(resource_id)
    .bind(room_id.as_str())
    .fetch_optional(conn)
    .await?;
    Ok(json)
}

#[allow(clippy::too_many_arguments)]
async fn store_receipt_and_idempotency<T: Serialize>(
    tx: &mut Transaction<'_, sqlx::Sqlite>,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    operation: &str,
    key: &IdempotencyKey,
    fingerprint: &RequestFingerprint,
    receipt_id: &str,
    receipt: &T,
    room_revision: i64,
    entity_revision: i64,
    first_event_sequence: i64,
    last_event_sequence: i64,
    now: &str,
) -> Result<(), MembershipStoreError> {
    ensure_room_scoped_resource(tx, room_id, receipt_id, now).await?;
    let state_json = serde_json::to_string(receipt)
        .map_err(|_| MembershipStoreError::CorruptData("failed to serialize receipt"))?;
    sqlx::query(
        "INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at) \
         VALUES (?, ?, 1, ?, ?)",
    )
    .bind(receipt_id)
    .bind(room_id.as_str())
    .bind(&state_json)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    insert_record(
        tx,
        NewIdempotencyRecord {
            principal_id: actor_principal_id,
            room_id,
            operation,
            key,
            request_fingerprint: fingerprint,
            resource_id: receipt_id,
            room_revision,
            entity_revision: entity_revision.max(1),
            first_event_sequence,
            last_event_sequence,
            created_at: now,
        },
    )
    .await?;
    Ok(())
}

async fn derive_invitation_id(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    actor: &PrincipalId,
    key: &IdempotencyKey,
) -> Result<InvitationId, MembershipStoreError> {
    for attempt in 0_u32..16 {
        let mut hasher = Sha256::new();
        hasher.update(b"terminalq:room_invitation_id:v1\0");
        hasher.update(room_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(actor.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(key.as_str().as_bytes());
        if attempt > 0 {
            hasher.update(b"\0");
            hasher.update(attempt.to_be_bytes());
        }
        let digest = hasher.finalize();
        let candidate = format!("inv_{}", encode_hex(&digest[..12]));
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM room_invitations WHERE invitation_id = ?)",
        )
        .bind(&candidate)
        .fetch_one(&mut *conn)
        .await?;
        if !exists {
            return InvitationId::parse(candidate)
                .map_err(|_| MembershipStoreError::CorruptData("derived invitation_id invalid"));
        }
    }
    Err(MembershipStoreError::CorruptData(
        "unable to allocate unique invitation_id",
    ))
}

async fn derive_invitation_code(
    conn: &mut SqliteConnection,
    invitation_id: &InvitationId,
    room_id: &RoomId,
    invitee_id: &PrincipalId,
    now: &str,
) -> Result<String, MembershipStoreError> {
    for attempt in 0_u32..16 {
        let mut hasher = Sha256::new();
        hasher.update(b"terminalq:room_invitation_code:v1\0");
        hasher.update(invitation_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(room_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(invitee_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(now.as_bytes());
        if attempt > 0 {
            hasher.update(b"\0");
            hasher.update(attempt.to_be_bytes());
        }
        let digest = hasher.finalize();
        let candidate = format!("INV_{}", encode_hex(&digest[..12]));
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM room_invitations WHERE invitation_code = ?)",
        )
        .bind(&candidate)
        .fetch_one(&mut *conn)
        .await?;
        if !exists {
            return Ok(candidate);
        }
    }
    Err(MembershipStoreError::CorruptData(
        "unable to allocate unique invitation_code",
    ))
}

fn derive_event_id(room_id: &RoomId, room_seq: i64, event_type: &str, occurred_at: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:membership_event:v1\0");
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

fn derive_receipt_id(
    prefix: &str,
    room_id: &RoomId,
    subject_id: &str,
    room_revision: i64,
    now: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prefix.as_bytes());
    hasher.update(b"\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(subject_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(room_revision.to_be_bytes());
    hasher.update(b"\0");
    hasher.update(now.as_bytes());
    let digest = hasher.finalize();
    format!("{prefix}_{}", encode_hex(&digest[..12]))
}

fn is_reserved_handle_slug(slug: &str) -> bool {
    slug.eq_ignore_ascii_case("desk")
}

fn clean_raw_principal_handle(principal_id: &str) -> String {
    let cleaned: String = principal_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        .take(56)
        .collect();
    let trimmed = cleaned.trim_end_matches(['.', '-']);
    if trimmed.is_empty()
        || !trimmed.as_bytes()[0].is_ascii_alphanumeric()
        || is_reserved_handle_slug(trimmed)
    {
        "member".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn derive_friendly_handle(display_name: &str, principal_id: &str) -> String {
    let mut slug = String::new();
    let mut prev_sep = false;
    for ch in display_name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if matches!(ch, ' ' | '_' | '-' | '.') && !slug.is_empty() && !prev_sep {
            slug.push('_');
            prev_sep = true;
        }
        if slug.len() >= 32 {
            break;
        }
    }
    let trimmed = slug.trim_end_matches(['_', '.', '-']);
    if trimmed.len() >= 2
        && trimmed.as_bytes()[0].is_ascii_alphanumeric()
        && !is_reserved_handle_slug(trimmed)
    {
        trimmed.to_owned()
    } else {
        derive_member_handle(principal_id)
    }
}

pub(crate) fn derive_member_handle(principal_id: &str) -> String {
    let base = principal_id.strip_prefix("prn_").unwrap_or(principal_id);
    let base = base
        .strip_suffix("_bot")
        .or_else(|| base.strip_suffix("_human"))
        .unwrap_or(base);
    let cleaned: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        .take(56)
        .collect();
    let trimmed = cleaned.trim_end_matches(['.', '-']);
    if trimmed.is_empty()
        || !trimmed.as_bytes()[0].is_ascii_alphanumeric()
        || is_reserved_handle_slug(trimmed)
    {
        clean_raw_principal_handle(principal_id)
    } else {
        trimmed.to_owned()
    }
}

async fn select_unique_room_handle_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    principal_id: &PrincipalId,
    display_name: &str,
) -> Result<String, MembershipStoreError> {
    let raw_fallback = clean_raw_principal_handle(principal_id.as_str());
    let mut candidates = Vec::with_capacity(4);
    for candidate in [
        derive_friendly_handle(display_name, principal_id.as_str()),
        derive_member_handle(principal_id.as_str()),
        raw_fallback.clone(),
    ] {
        if !is_reserved_handle_slug(&candidate)
            && !candidates
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(&candidate))
        {
            candidates.push(candidate);
        }
    }

    for candidate in candidates {
        let taken: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM room_member_details \
             WHERE room_id = ? AND principal_id != ? AND LOWER(handle) = LOWER(?)",
        )
        .bind(room_id.as_str())
        .bind(principal_id.as_str())
        .bind(format!("@{candidate}"))
        .fetch_optional(&mut *conn)
        .await?;
        if taken.is_none() {
            return Ok(candidate);
        }
    }

    for suffix in 2..=9999u32 {
        let candidate = format!("{raw_fallback}_{suffix}");
        let taken: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM room_member_details \
             WHERE room_id = ? AND principal_id != ? AND LOWER(handle) = LOWER(?)",
        )
        .bind(room_id.as_str())
        .bind(principal_id.as_str())
        .bind(format!("@{candidate}"))
        .fetch_optional(&mut *conn)
        .await?;
        if taken.is_none() {
            return Ok(candidate);
        }
    }

    Ok(raw_fallback)
}

fn build_included_context_summary(
    room_title: &str,
    room_kind: RoomKind,
    role: RoomMembershipRole,
    boundary: &HistoryBoundary,
    bot_disclosure: Option<&BotCapabilityDisclosureRecord>,
) -> String {
    let scope = match boundary.mode() {
        HistoryBoundaryMode::FutureOnly => format!(
            "future messages only starting at sequence {}",
            boundary.visible_from_seq()
        ),
        HistoryBoundaryMode::ExplicitRange => match boundary.visible_through_seq() {
            Some(through) => format!(
                "explicit history from sequence {} through {}",
                boundary.visible_from_seq(),
                through
            ),
            None => format!(
                "explicit history from sequence {}",
                boundary.visible_from_seq()
            ),
        },
    };
    let mut text = format!(
        "Room '{}' ({}) as {}: {}. Joining grants neither personal resource access nor permission to publish private results.",
        room_title.trim(),
        room_kind.as_str(),
        role.as_str(),
        scope
    );
    if let Some(disc) = bot_disclosure {
        let suffix = format!(
            " Operator: {}; destination: {}.",
            disc.operator_name, disc.processing_destination
        );
        if text.chars().count() + suffix.chars().count() <= MAX_CONTEXT_SUMMARY_LEN {
            text.push_str(&suffix);
        }
    }
    text.chars().take(MAX_CONTEXT_SUMMARY_LEN).collect()
}

fn ensure_room_mutable(
    state: &LoadedRoomState,
    now_epoch: u64,
) -> Result<(), MembershipStoreError> {
    if is_effectively_expired(
        state.room_kind,
        state.room_status,
        state.expires_at.as_deref(),
        now_epoch,
    )? {
        return Err(MembershipStoreError::Conflict {
            code: RoomConflictCode::RoomExpired,
        });
    }
    if state.room_status == RoomStatus::Archived {
        return Err(MembershipStoreError::Conflict {
            code: RoomConflictCode::RoomReadOnly,
        });
    }
    Ok(())
}

fn check_expected_roster_revision(expected: u64, actual: u64) -> Result<(), MembershipStoreError> {
    if expected != actual {
        return Err(MembershipStoreError::Conflict {
            code: RoomConflictCode::StaleRosterRevision,
        });
    }
    Ok(())
}

fn is_effectively_expired(
    room_kind: RoomKind,
    room_status: RoomStatus,
    expires_at: Option<&str>,
    now_epoch: u64,
) -> Result<bool, MembershipStoreError> {
    if room_status == RoomStatus::Expired {
        return Ok(true);
    }
    if room_kind == RoomKind::Temporary {
        let Some(expires_str) = expires_at else {
            return Err(MembershipStoreError::CorruptData(
                "temporary room missing expires_at",
            ));
        };
        let expires_epoch = parse_utc_epoch_secs(expires_str)?;
        return Ok(now_epoch >= expires_epoch);
    }
    Ok(false)
}

fn fingerprint_update_member(command: &UpdateMemberCommand) -> RequestFingerprint {
    let mut payload = serde_json::json!({
        "op": OP_ROOM_MEMBER_UPDATE,
        "room_id": command.room_id.as_str(),
        "target_principal_id": command.target_principal_id.as_str(),
        "room_role": command.room_role.map(RoomMembershipRole::as_str),
        "history_visible_from_seq": command.history_visible_from_seq,
        "expected_roster_revision": command.expected_roster_revision,
    });
    // Preserve fingerprints for requests made before room pause was added.
    if let Some(paused) = command.bot_paused {
        payload["bot_paused"] = serde_json::Value::Bool(paused);
    }
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    RequestFingerprint::from_bytes(&bytes)
}

fn fingerprint_create_invitation(
    command: &CreateInvitationCommand,
    expires_in_hours: u32,
) -> RequestFingerprint {
    let payload = serde_json::json!({
        "op": OP_ROOM_INVITATION_CREATE,
        "room_id": command.room_id.as_str(),
        "invitee_principal_id": command.invitee_principal_id.as_str(),
        "invitee_kind": principal_kind_str(command.invitee_kind),
        "room_role": command.room_role.as_str(),
        "history_mode": command.history_mode.as_str(),
        "history_visible_from_seq": command.history_visible_from_seq,
        "history_visible_through_seq": command.history_visible_through_seq,
        "expires_in_hours": expires_in_hours,
        "confirm_bot_disclosure": command.confirm_bot_disclosure,
        "expected_roster_revision": command.expected_roster_revision,
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    RequestFingerprint::from_bytes(&bytes)
}

fn fingerprint_revoke_invitation(
    command: &RevokeInvitationCommand,
    reason: Option<&str>,
) -> RequestFingerprint {
    let payload = serde_json::json!({
        "op": OP_ROOM_INVITATION_REVOKE,
        "room_id": command.room_id.as_str(),
        "invitation_id": command.invitation_id.as_str(),
        "reason": reason,
        "expected_roster_revision": command.expected_roster_revision,
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    RequestFingerprint::from_bytes(&bytes)
}

fn fingerprint_accept_invitation(command: &AcceptInvitationCommand) -> RequestFingerprint {
    let payload = serde_json::json!({
        "op": OP_INVITATION_ACCEPT,
        "invitation_id": command.invitation_id.as_str(),
        "confirm_role_and_boundary": command.confirm_role_and_boundary,
        "invitation_code": command.invitation_code,
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    RequestFingerprint::from_bytes(&bytes)
}

fn build_domain_boundary(
    mode: HistoryBoundaryMode,
    visible_from_seq: u64,
    visible_through_seq: Option<u64>,
    summary: &str,
) -> Result<HistoryBoundary, MembershipStoreError> {
    match mode {
        HistoryBoundaryMode::FutureOnly => {
            if visible_from_seq == 0 {
                return Err(MembershipStoreError::CorruptData(
                    "future_only boundary visible_from_seq must be >= 1",
                ));
            }
            HistoryBoundary::future_only(visible_from_seq - 1)
                .map_err(|_| MembershipStoreError::CorruptData("invalid future_only boundary"))
        }
        HistoryBoundaryMode::ExplicitRange => {
            HistoryBoundary::explicit_range(visible_from_seq, visible_through_seq, summary)
                .map_err(|_| MembershipStoreError::CorruptData("invalid explicit_range boundary"))
        }
    }
}

fn validate_optional_reason(raw: Option<&str>) -> Result<Option<String>, MembershipStoreError> {
    match raw {
        None => Ok(None),
        Some(value) => {
            if value.chars().count() > MAX_REASON_CHARS {
                return Err(validation_error(
                    "reason",
                    "invalid_length",
                    "Reason must be at most 240 characters.",
                ));
            }
            let trimmed = value.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
    }
}

fn validation_error(
    field: &'static str,
    code: &'static str,
    message: &'static str,
) -> MembershipStoreError {
    MembershipStoreError::Validation(vec![RoomValidationError::new(field, code, message)])
}

fn parse_room_kind(value: &str) -> Result<RoomKind, MembershipStoreError> {
    match value {
        "persistent" => Ok(RoomKind::Persistent),
        "temporary" => Ok(RoomKind::Temporary),
        _ => Err(MembershipStoreError::CorruptData("invalid room_kind")),
    }
}

fn parse_room_status(value: &str) -> Result<RoomStatus, MembershipStoreError> {
    match value {
        "active" => Ok(RoomStatus::Active),
        "archived" => Ok(RoomStatus::Archived),
        "expired" => Ok(RoomStatus::Expired),
        _ => Err(MembershipStoreError::CorruptData("invalid room_status")),
    }
}

fn parse_principal_kind(value: &str) -> Result<PrincipalKind, MembershipStoreError> {
    match value {
        "human" => Ok(PrincipalKind::Human),
        "bot" => Ok(PrincipalKind::Bot),
        _ => Err(MembershipStoreError::CorruptData("invalid principal kind")),
    }
}

const fn principal_kind_str(kind: PrincipalKind) -> &'static str {
    match kind {
        PrincipalKind::Human => "human",
        PrincipalKind::Bot => "bot",
    }
}

fn parse_room_role(value: &str) -> Result<RoomMembershipRole, MembershipStoreError> {
    match value {
        "owner" => Ok(RoomMembershipRole::Owner),
        "member" => Ok(RoomMembershipRole::Member),
        "viewer" => Ok(RoomMembershipRole::Viewer),
        _ => Err(MembershipStoreError::CorruptData("invalid room_role")),
    }
}

fn parse_history_mode(value: &str) -> Result<HistoryBoundaryMode, MembershipStoreError> {
    match value {
        "future_only" => Ok(HistoryBoundaryMode::FutureOnly),
        "explicit_range" => Ok(HistoryBoundaryMode::ExplicitRange),
        _ => Err(MembershipStoreError::CorruptData("invalid history_mode")),
    }
}

fn parse_utc_datetime(value: &str) -> Result<DateTime<Utc>, MembershipStoreError> {
    if !value.ends_with('Z') {
        return Err(validation_error(
            "now",
            "invalid_timestamp",
            "Timestamp must be RFC3339 UTC ending with Z.",
        ));
    }
    let parsed = DateTime::parse_from_rfc3339(value).map_err(|_| {
        validation_error(
            "now",
            "invalid_timestamp",
            "Timestamp must be valid RFC3339 UTC.",
        )
    })?;
    Ok(parsed.with_timezone(&Utc))
}

fn parse_utc_epoch_secs(value: &str) -> Result<u64, MembershipStoreError> {
    let dt = parse_utc_datetime(value)?;
    u64::try_from(dt.timestamp())
        .map_err(|_| MembershipStoreError::CorruptData("timestamp precedes Unix epoch"))
}

fn non_neg_u64(value: i64, message: &'static str) -> Result<u64, MembershipStoreError> {
    u64::try_from(value).map_err(|_| MembershipStoreError::CorruptData(message))
}

const fn bool_to_int(value: bool) -> i64 {
    if value { 1 } else { 0 }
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

/// Validates an opaque non-credential invitation code against the OpenAPI pattern
/// `^[A-Za-z0-9][A-Za-z0-9_-]{7,63}$`.
pub fn is_valid_invitation_code(value: &str) -> bool {
    let bytes = value.as_bytes();
    if !(8..=64).contains(&bytes.len()) {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
