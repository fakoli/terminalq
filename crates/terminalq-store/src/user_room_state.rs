//! Per-user per-room read state, separated unread counters, private drafts and
//! ephemeral human presence alongside server-authored bot availability
//! (`terminalq-02-rooms:T210`, R018, R019).
//!
//! - Read cursors (`last_read_seq`) and reading positions persist per user and
//!   room in `room_read_states`, advance monotonically only through viewed
//!   messages or explicit mark-read, and commit durable `read.state.updated`
//!   events atomically inside `BEGIN IMMEDIATE` transactions.
//! - Server-computed `unread_replies`, `unread_mentions`, and
//!   `unread_approvals` stay strictly separated and bounded by the caller's
//!   `history_visible_from_seq`.
//! - Drafts persist in `room_drafts` keyed by `(room_id, principal_id)` so
//!   unsent body, reply link and addressing selection survive room switches and
//!   restarts without leaking across principals.
//! - Human presence (`online`/`away`, `typing`) is strictly ephemeral and
//!   in-memory only: it never writes to SQLite and never advances `room_seq`.
//!   Bot operational availability is server-authored in words from room roster
//!   and active/queued bot runs; a contribution marked `DISSENT` (`challenges`)
//!   never alters bot availability.

#![forbid(unsafe_code)]

use crate::room_lifecycle::{RoomConflictCode, RoomValidationError, is_contract_identifier};
pub use crate::room_lifecycle::{RoomReadStateRecord, UnreadCountsRecord};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool, Transaction};
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, RwLock};
use terminalq_domain::addressing::{AddressingMode, AddressingSelection};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{RoomKind, RoomStatus};

/// Maximum Unicode scalar values accepted in a room draft body (`room_drafts` CHECK & OpenAPI).
pub const MAX_DRAFT_BODY_CHARS: usize = 8000;

/// Maximum Unicode scalar values accepted in a server-authored bot `status_text`.
pub const MAX_STATUS_TEXT_CHARS: usize = 80;

/// Default TTL (seconds) for ephemeral human presence heartbeats.
pub const DEFAULT_HUMAN_PRESENCE_TTL_SECS: u64 = 120;

const EVENT_READ_STATE_UPDATED: &str = "read.state.updated";

/// Ephemeral human presence status matching `components.schemas.HumanPresenceStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HumanPresenceStatus {
    Online,
    Away,
}

impl HumanPresenceStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Away => "away",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "online" => Some(Self::Online),
            "away" => Some(Self::Away),
            _ => None,
        }
    }
}

/// Server-authored bot operational availability status matching
/// `components.schemas.BotAvailabilityStatus`.
///
/// Dissent (`challenges`) belongs to contributions and is never an availability status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotAvailabilityStatus {
    Available,
    Queued,
    Working,
    AwaitingApproval,
    Paused,
    Unavailable,
}

impl BotAvailabilityStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Queued => "queued",
            Self::Working => "working",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Paused => "paused",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "available" => Some(Self::Available),
            "queued" => Some(Self::Queued),
            "working" => Some(Self::Working),
            "awaiting_approval" => Some(Self::AwaitingApproval),
            "paused" => Some(Self::Paused),
            "unavailable" => Some(Self::Unavailable),
            _ => None,
        }
    }

    /// Server-authored operational status expressed in words.
    pub const fn default_status_text(self) -> &'static str {
        match self {
            Self::Available => "Available",
            Self::Queued => "Queued",
            Self::Working => "Working",
            Self::AwaitingApproval => "Awaiting approval",
            Self::Paused => "Paused",
            Self::Unavailable => "Unavailable",
        }
    }
}

fn is_false_flag(value: &bool) -> bool {
    !*value
}

/// Wire-compatible addressing selection matching `components.schemas.AddressingSelection`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressingSelectionRecord {
    pub mode: String,
    #[serde(default)]
    pub selected_principal_ids: Vec<String>,
    #[serde(default)]
    pub mention_handles: Vec<String>,
    #[serde(default)]
    pub broadcast_confirmed: bool,
    #[serde(default)]
    pub desk_convened: bool,
    #[serde(default, skip_serializing_if = "is_false_flag")]
    pub humans_only: bool,
}

impl AddressingSelectionRecord {
    pub fn from_domain(selection: &AddressingSelection) -> Self {
        Self {
            mode: selection.mode.as_str().to_owned(),
            selected_principal_ids: selection
                .selected_principal_ids
                .iter()
                .map(|id| id.as_str().to_owned())
                .collect(),
            mention_handles: selection.mention_handles.clone(),
            broadcast_confirmed: selection.broadcast_confirmed,
            desk_convened: selection.desk_convened,
            humans_only: selection.humans_only,
        }
    }

    pub fn to_domain(&self) -> Result<AddressingSelection, UserRoomStateError> {
        let mode = match self.mode.as_str() {
            "default_policy" => AddressingMode::DefaultPolicy,
            "explicit_selection" => AddressingMode::ExplicitSelection,
            "broadcast" => AddressingMode::Broadcast,
            _ => {
                return Err(validation_error(
                    "addressing.mode",
                    "invalid_enum",
                    "Addressing mode must be default_policy, explicit_selection or broadcast.",
                ));
            }
        };

        let mut selected_principal_ids = Vec::with_capacity(self.selected_principal_ids.len());
        let mut seen_ids = BTreeSet::new();
        for raw_id in &self.selected_principal_ids {
            if !is_contract_identifier(raw_id) {
                return Err(validation_error(
                    "addressing.selected_principal_ids",
                    "invalid_identifier",
                    "Selected principal identifier must match the contract identifier pattern.",
                ));
            }
            if !seen_ids.insert(raw_id.as_str()) {
                return Err(validation_error(
                    "addressing.selected_principal_ids",
                    "duplicate_item",
                    "Selected principal identifiers must not contain duplicates.",
                ));
            }
            let pid = PrincipalId::parse(raw_id.clone()).map_err(|_| {
                validation_error(
                    "addressing.selected_principal_ids",
                    "invalid_identifier",
                    "Selected principal identifier is invalid.",
                )
            })?;
            selected_principal_ids.push(pid);
        }

        let mut seen_handles = BTreeSet::new();
        for handle in &self.mention_handles {
            if !is_valid_mention_handle(handle) {
                return Err(validation_error(
                    "addressing.mention_handles",
                    "invalid_handle",
                    "Mention handles must start with @ followed by valid handle characters.",
                ));
            }
            if !seen_handles.insert(handle.as_str()) {
                return Err(validation_error(
                    "addressing.mention_handles",
                    "duplicate_item",
                    "Mention handles list must not contain duplicates.",
                ));
            }
        }

        Ok(AddressingSelection {
            mode,
            selected_principal_ids,
            mention_handles: self.mention_handles.clone(),
            broadcast_confirmed: self.broadcast_confirmed,
            desk_convened: self.desk_convened,
            humans_only: self.humans_only,
        })
    }
}

/// Wire-compatible room draft matching `components.schemas.RoomDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomDraftRecord {
    pub room_id: String,
    pub principal_id: String,
    pub body: String,
    pub parent_contribution_id: Option<String>,
    pub addressing: AddressingSelectionRecord,
    pub starter_id: Option<String>,
    pub updated_at: String,
}

/// Wire-compatible draft envelope matching `components.schemas.RoomDraftResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomDraftResponseRecord {
    pub room_id: String,
    pub principal_id: String,
    pub draft: Option<RoomDraftRecord>,
}

/// Wire-compatible draft deletion receipt matching `components.schemas.RoomDraftDeleteResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomDraftDeleteResultRecord {
    pub room_id: String,
    pub principal_id: String,
    pub cleared: bool,
}

/// Wire-compatible human presence entry matching `components.schemas.HumanPresenceEntry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanPresenceEntryRecord {
    pub principal_id: String,
    pub display_name: String,
    pub status: HumanPresenceStatus,
    pub typing: bool,
    pub last_seen_at: String,
}

/// Wire-compatible bot availability entry matching `components.schemas.BotAvailabilityEntry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotAvailabilityEntryRecord {
    pub principal_id: String,
    pub display_name: String,
    pub availability_status: BotAvailabilityStatus,
    pub status_text: String,
    pub active_turn_id: Option<String>,
    pub active_run_id: Option<String>,
    pub queued_turns: u64,
}

/// Wire-compatible ephemeral presence snapshot matching
/// `components.schemas.RoomPresenceSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomPresenceSnapshotRecord {
    pub room_id: String,
    pub durable: bool,
    pub human_presence: Vec<HumanPresenceEntryRecord>,
    pub bot_availability: Vec<BotAvailabilityEntryRecord>,
    pub captured_at: String,
}

/// Tri-state patch for `reading_position_contribution_id` on read-state updates.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ReadingPositionPatch {
    /// Leave the stored reading position unchanged.
    #[default]
    Unchanged,
    /// Explicitly clear the stored reading position to `null`.
    Clear,
    /// Set the reading position to a specific visible contribution ID.
    Set(String),
}

/// Query to read a caller's per-room read state and separated unread counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetReadStateQuery {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub now: String,
}

/// Command to advance a caller's monotonic read cursor or save reading position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateReadStateCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub last_read_seq: u64,
    pub reading_position: ReadingPositionPatch,
    pub mark_all_read: bool,
    pub expected_revision: Option<u64>,
    pub now: String,
}

/// Query to read a caller's private persisted draft for a room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetDraftQuery {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub now: String,
}

/// Command to save or update a caller's private persisted draft for a room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpsertDraftCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub body: String,
    pub parent_contribution_id: Option<String>,
    pub addressing: AddressingSelectionRecord,
    pub starter_id: Option<String>,
    pub now: String,
}

/// Command to clear a caller's private persisted draft for a room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteDraftCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub now: String,
}

/// Query to read ephemeral human presence and server-authored bot availability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetPresenceQuery {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub now: String,
}

/// Command to heartbeat a human caller's ephemeral presence and typing indicator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdatePresenceCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub status: HumanPresenceStatus,
    pub typing: bool,
    pub now: String,
}

/// Controlled failures returned by [`UserRoomStateStore`].
#[derive(Debug)]
pub enum UserRoomStateError {
    Validation(Vec<RoomValidationError>),
    Conflict { code: RoomConflictCode },
    Forbidden,
    RoomNotFound,
    NotFound,
    RoomExpired,
    Storage(sqlx::Error),
    CorruptData(&'static str),
}

impl fmt::Display for UserRoomStateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errors) => {
                write!(
                    f,
                    "user room state validation failed ({} error(s))",
                    errors.len()
                )
            }
            Self::Conflict { code } => write!(f, "user room state conflict: {}", code.as_str()),
            Self::Forbidden => f.write_str("principal is not permitted to perform this operation"),
            Self::RoomNotFound => f.write_str("room does not exist"),
            Self::NotFound => f.write_str("requested resource does not exist"),
            Self::RoomExpired => f.write_str("temporary room has expired"),
            Self::Storage(error) => write!(f, "user room state storage error: {error}"),
            Self::CorruptData(detail) => write!(f, "corrupt user room state: {detail}"),
        }
    }
}

impl std::error::Error for UserRoomStateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for UserRoomStateError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

#[derive(Debug, Clone)]
struct EphemeralHumanPresence {
    status: HumanPresenceStatus,
    typing: bool,
    last_seen_at: String,
    last_seen_epoch: u64,
}

/// SQLite-backed store for per-user read state and drafts, paired with an
/// in-memory non-durable human presence map.
#[derive(Debug, Clone)]
pub struct UserRoomStateStore {
    pool: SqlitePool,
    human_presence: Arc<RwLock<HashMap<(String, String), EphemeralHumanPresence>>>,
    presence_ttl_secs: u64,
}

impl UserRoomStateStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            human_presence: Arc::new(RwLock::new(HashMap::new())),
            presence_ttl_secs: DEFAULT_HUMAN_PRESENCE_TTL_SECS,
        }
    }

    /// Overrides the ephemeral human presence TTL (in seconds) for tests.
    pub fn with_presence_ttl_secs(mut self, ttl_secs: u64) -> Self {
        self.presence_ttl_secs = ttl_secs.max(1);
        self
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    // ========================================================================
    // Read state & separated unread counters (R018)
    // ========================================================================

    /// Reads the caller's persisted monotonic read cursor, saved reading
    /// position, and freshly server-computed separated unread counters bounded
    /// by the caller's `history_visible_from_seq`.
    pub async fn get_read_state(
        &self,
        query: GetReadStateQuery,
    ) -> Result<RoomReadStateRecord, UserRoomStateError> {
        let now_str = normalize_utc_timestamp(&query.now, "now")?;
        let now_epoch = parse_utc_epoch_secs(&now_str, "now")?;

        let mut conn = self.pool.acquire().await?;
        let (room, member) = authorize_active_member_for_read(
            &mut conn,
            &query.room_id,
            &query.actor_principal_id,
            now_epoch,
        )
        .await?;

        let row: Option<(i64, Option<String>, i64, String)> = sqlx::query_as(
            "SELECT last_read_seq, reading_position_contribution_id, revision, updated_at \
             FROM room_read_states \
             WHERE room_id = ? AND principal_id = ?",
        )
        .bind(query.room_id.as_str())
        .bind(query.actor_principal_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;

        let (last_read_seq, reading_position_contribution_id, revision, updated_at) = match row {
            Some((seq, pos, rev, ts)) => (
                non_neg_u64(seq, "negative last_read_seq")?,
                pos,
                non_neg_u64(rev, "negative read state revision")?,
                ts,
            ),
            None => (0, None, 0, room.updated_at),
        };

        let unread_counts = compute_unread_counts_tx(
            &mut conn,
            &query.room_id,
            &query.actor_principal_id,
            &member,
            last_read_seq,
        )
        .await?;

        Ok(RoomReadStateRecord {
            room_id: query.room_id.as_str().to_owned(),
            principal_id: query.actor_principal_id.as_str().to_owned(),
            last_read_seq,
            reading_position_contribution_id,
            unread_counts,
            revision,
            updated_at,
        })
    }

    /// Advances the caller's monotonic read cursor and/or updates the saved
    /// reading position for a room, recomputing separated unread counters and
    /// committing a durable `read.state.updated` event atomically.
    pub async fn update_read_state(
        &self,
        command: UpdateReadStateCommand,
    ) -> Result<RoomReadStateRecord, UserRoomStateError> {
        let now_str = normalize_utc_timestamp(&command.now, "now")?;
        let now_epoch = parse_utc_epoch_secs(&now_str, "now")?;

        if let ReadingPositionPatch::Set(ref contrib_id) = command.reading_position {
            if !is_contract_identifier(contrib_id) {
                return Err(validation_error(
                    "reading_position_contribution_id",
                    "invalid_identifier",
                    "Reading position contribution identifier must match the contract identifier pattern.",
                ));
            }
        }

        let mut tx = begin_immediate(&self.pool).await?;
        let member = authorize_active_member_for_mutation(
            &mut tx,
            &command.room_id,
            &command.actor_principal_id,
            now_epoch,
        )
        .await?;

        let existing: Option<(i64, Option<String>, i64)> = sqlx::query_as(
            "SELECT last_read_seq, reading_position_contribution_id, revision \
             FROM room_read_states \
             WHERE room_id = ? AND principal_id = ?",
        )
        .bind(command.room_id.as_str())
        .bind(command.actor_principal_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;

        let (current_last_read_seq, current_reading_pos, current_revision) = match existing {
            Some((seq, pos, rev)) => (
                non_neg_u64(seq, "negative last_read_seq")?,
                pos,
                non_neg_u64(rev, "negative read state revision")?,
            ),
            None => (0, None, 0),
        };

        if let Some(expected_rev) = command.expected_revision {
            if expected_rev != current_revision {
                return Err(UserRoomStateError::Conflict {
                    code: RoomConflictCode::StaleRevision,
                });
            }
        }

        let max_room_seq = current_max_room_seq_tx(&mut tx, &command.room_id).await?;
        let next_last_read_seq = if command.mark_all_read {
            if command.last_read_seq > max_room_seq {
                return Err(validation_error(
                    "last_read_seq",
                    "out_of_range",
                    "Read cursor cannot advance past the latest room sequence.",
                ));
            }
            current_last_read_seq.max(max_room_seq)
        } else {
            if command.last_read_seq > max_room_seq {
                return Err(validation_error(
                    "last_read_seq",
                    "out_of_range",
                    "Read cursor cannot advance past the latest room sequence.",
                ));
            }
            current_last_read_seq.max(command.last_read_seq)
        };

        let next_reading_pos = match command.reading_position {
            ReadingPositionPatch::Unchanged => current_reading_pos,
            ReadingPositionPatch::Clear => None,
            ReadingPositionPatch::Set(contrib_id) => {
                verify_visible_contribution_tx(
                    &mut tx,
                    &command.room_id,
                    &contrib_id,
                    member.history_visible_from_seq,
                )
                .await?;
                Some(contrib_id)
            }
        };

        let unread_counts = compute_unread_counts_tx(
            &mut tx,
            &command.room_id,
            &command.actor_principal_id,
            &member,
            next_last_read_seq,
        )
        .await?;

        let next_revision =
            current_revision
                .checked_add(1)
                .ok_or(UserRoomStateError::CorruptData(
                    "read state revision overflow",
                ))?;
        let next_last_read_i64 = i64::try_from(next_last_read_seq)
            .map_err(|_| UserRoomStateError::CorruptData("last_read_seq overflow"))?;
        let next_revision_i64 = i64::try_from(next_revision)
            .map_err(|_| UserRoomStateError::CorruptData("read state revision overflow"))?;
        let unread_replies_i64 = i64::try_from(unread_counts.unread_replies)
            .map_err(|_| UserRoomStateError::CorruptData("unread_replies overflow"))?;
        let unread_mentions_i64 = i64::try_from(unread_counts.unread_mentions)
            .map_err(|_| UserRoomStateError::CorruptData("unread_mentions overflow"))?;
        let unread_approvals_i64 = i64::try_from(unread_counts.unread_approvals)
            .map_err(|_| UserRoomStateError::CorruptData("unread_approvals overflow"))?;

        sqlx::query(
            "INSERT INTO room_read_states ( \
                 room_id, principal_id, last_read_seq, reading_position_contribution_id, \
                 unread_replies, unread_mentions, unread_approvals, revision, updated_at \
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(room_id, principal_id) DO UPDATE SET \
                 last_read_seq = excluded.last_read_seq, \
                 reading_position_contribution_id = excluded.reading_position_contribution_id, \
                 unread_replies = excluded.unread_replies, \
                 unread_mentions = excluded.unread_mentions, \
                 unread_approvals = excluded.unread_approvals, \
                 revision = excluded.revision, \
                 updated_at = excluded.updated_at",
        )
        .bind(command.room_id.as_str())
        .bind(command.actor_principal_id.as_str())
        .bind(next_last_read_i64)
        .bind(next_reading_pos.as_deref())
        .bind(unread_replies_i64)
        .bind(unread_mentions_i64)
        .bind(unread_approvals_i64)
        .bind(next_revision_i64)
        .bind(&now_str)
        .execute(&mut *tx)
        .await?;

        emit_read_state_updated_event_tx(
            &mut tx,
            &command.room_id,
            &command.actor_principal_id,
            next_last_read_seq,
            next_reading_pos.as_deref(),
            unread_counts,
            next_revision_i64,
            &now_str,
        )
        .await?;

        tx.commit().await?;
        Ok(RoomReadStateRecord {
            room_id: command.room_id.as_str().to_owned(),
            principal_id: command.actor_principal_id.as_str().to_owned(),
            last_read_seq: next_last_read_seq,
            reading_position_contribution_id: next_reading_pos,
            unread_counts,
            revision: next_revision,
            updated_at: now_str,
        })
    }

    // ========================================================================
    // Private per-user per-room drafts (R018)
    // ========================================================================

    /// Reads the authenticated caller's private persisted draft for a room.
    pub async fn get_draft(
        &self,
        query: GetDraftQuery,
    ) -> Result<RoomDraftResponseRecord, UserRoomStateError> {
        let now_str = normalize_utc_timestamp(&query.now, "now")?;
        let now_epoch = parse_utc_epoch_secs(&now_str, "now")?;

        let mut conn = self.pool.acquire().await?;
        let _ = authorize_active_member_for_read(
            &mut conn,
            &query.room_id,
            &query.actor_principal_id,
            now_epoch,
        )
        .await?;

        type DraftRow = (String, Option<String>, String, Option<String>, String);
        let row: Option<DraftRow> = sqlx::query_as(
            "SELECT body, parent_contribution_id, addressing_json, starter_id, updated_at \
             FROM room_drafts \
             WHERE room_id = ? AND principal_id = ?",
        )
        .bind(query.room_id.as_str())
        .bind(query.actor_principal_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;

        let draft = match row {
            Some((body, parent_contribution_id, addressing_json, starter_id, updated_at)) => {
                let addressing: AddressingSelectionRecord = serde_json::from_str(&addressing_json)
                    .map_err(|_| {
                        UserRoomStateError::CorruptData("invalid draft addressing_json")
                    })?;
                Some(RoomDraftRecord {
                    room_id: query.room_id.as_str().to_owned(),
                    principal_id: query.actor_principal_id.as_str().to_owned(),
                    body,
                    parent_contribution_id,
                    addressing,
                    starter_id,
                    updated_at,
                })
            }
            None => None,
        };

        Ok(RoomDraftResponseRecord {
            room_id: query.room_id.as_str().to_owned(),
            principal_id: query.actor_principal_id.as_str().to_owned(),
            draft,
        })
    }

    /// Saves or updates the authenticated caller's private draft for a room.
    pub async fn upsert_draft(
        &self,
        command: UpsertDraftCommand,
    ) -> Result<RoomDraftRecord, UserRoomStateError> {
        let now_str = normalize_utc_timestamp(&command.now, "now")?;
        let now_epoch = parse_utc_epoch_secs(&now_str, "now")?;

        if command.body.chars().count() > MAX_DRAFT_BODY_CHARS || command.body.contains('\0') {
            return Err(validation_error(
                "body",
                "invalid_length",
                "Draft body must be at most 8000 characters without NUL bytes.",
            ));
        }

        // Validate addressing selection against domain rules.
        let validated_addressing = command.addressing.to_domain()?;
        let normalized_addressing = AddressingSelectionRecord::from_domain(&validated_addressing);
        let addressing_json = serde_json::to_string(&normalized_addressing).map_err(|_| {
            UserRoomStateError::CorruptData("failed to serialize draft addressing_json")
        })?;

        if let Some(ref parent_id) = command.parent_contribution_id {
            if !is_contract_identifier(parent_id) {
                return Err(validation_error(
                    "parent_contribution_id",
                    "invalid_identifier",
                    "Parent contribution identifier must match the contract identifier pattern.",
                ));
            }
        }
        if let Some(ref starter_id) = command.starter_id {
            if !is_contract_identifier(starter_id) {
                return Err(validation_error(
                    "starter_id",
                    "invalid_identifier",
                    "Starter identifier must match the contract identifier pattern.",
                ));
            }
        }

        let mut tx = begin_immediate(&self.pool).await?;
        let member = authorize_active_member_for_mutation(
            &mut tx,
            &command.room_id,
            &command.actor_principal_id,
            now_epoch,
        )
        .await?;

        if let Some(ref parent_id) = command.parent_contribution_id {
            verify_visible_contribution_tx(
                &mut tx,
                &command.room_id,
                parent_id,
                member.history_visible_from_seq,
            )
            .await?;
        }

        sqlx::query(
            "INSERT INTO room_drafts ( \
                 room_id, principal_id, body, parent_contribution_id, addressing_json, \
                 starter_id, updated_at \
             ) VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(room_id, principal_id) DO UPDATE SET \
                 body = excluded.body, \
                 parent_contribution_id = excluded.parent_contribution_id, \
                 addressing_json = excluded.addressing_json, \
                 starter_id = excluded.starter_id, \
                 updated_at = excluded.updated_at",
        )
        .bind(command.room_id.as_str())
        .bind(command.actor_principal_id.as_str())
        .bind(&command.body)
        .bind(command.parent_contribution_id.as_deref())
        .bind(&addressing_json)
        .bind(command.starter_id.as_deref())
        .bind(&now_str)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(RoomDraftRecord {
            room_id: command.room_id.as_str().to_owned(),
            principal_id: command.actor_principal_id.as_str().to_owned(),
            body: command.body,
            parent_contribution_id: command.parent_contribution_id,
            addressing: normalized_addressing,
            starter_id: command.starter_id,
            updated_at: now_str,
        })
    }

    /// Clears the authenticated caller's private draft for a room.
    pub async fn delete_draft(
        &self,
        command: DeleteDraftCommand,
    ) -> Result<RoomDraftDeleteResultRecord, UserRoomStateError> {
        let now_str = normalize_utc_timestamp(&command.now, "now")?;
        let now_epoch = parse_utc_epoch_secs(&now_str, "now")?;

        let mut tx = begin_immediate(&self.pool).await?;
        let _ = authorize_active_member_for_mutation(
            &mut tx,
            &command.room_id,
            &command.actor_principal_id,
            now_epoch,
        )
        .await?;

        let deleted = sqlx::query("DELETE FROM room_drafts WHERE room_id = ? AND principal_id = ?")
            .bind(command.room_id.as_str())
            .bind(command.actor_principal_id.as_str())
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(RoomDraftDeleteResultRecord {
            room_id: command.room_id.as_str().to_owned(),
            principal_id: command.actor_principal_id.as_str().to_owned(),
            cleared: deleted.rows_affected() > 0,
        })
    }

    // ========================================================================
    // Ephemeral human presence & server-authored bot availability (R019)
    // ========================================================================

    /// Reads non-durable human presence separated from server-authored bot
    /// operational availability in words. Never writes to SQLite or advances `room_seq`.
    pub async fn get_presence(
        &self,
        query: GetPresenceQuery,
    ) -> Result<RoomPresenceSnapshotRecord, UserRoomStateError> {
        let now_str = normalize_utc_timestamp(&query.now, "now")?;
        let now_epoch = parse_utc_epoch_secs(&now_str, "now")?;

        let mut conn = self.pool.acquire().await?;
        let _ = authorize_active_member_for_read(
            &mut conn,
            &query.room_id,
            &query.actor_principal_id,
            now_epoch,
        )
        .await?;

        self.build_presence_snapshot_tx(&mut conn, &query.room_id, &now_str, now_epoch)
            .await
    }

    /// Heartbeats a human caller's non-durable presence (`online`/`away` and
    /// `typing`) in memory only. Never writes to SQLite, never emits durable
    /// events, and never advances `room_seq`.
    pub async fn update_presence(
        &self,
        command: UpdatePresenceCommand,
    ) -> Result<RoomPresenceSnapshotRecord, UserRoomStateError> {
        let now_str = normalize_utc_timestamp(&command.now, "now")?;
        let now_epoch = parse_utc_epoch_secs(&now_str, "now")?;

        let mut conn = self.pool.acquire().await?;
        let member = authorize_active_member_for_mutation(
            &mut conn,
            &command.room_id,
            &command.actor_principal_id,
            now_epoch,
        )
        .await?;

        if member.principal_kind != "human" {
            return Err(UserRoomStateError::Forbidden);
        }

        {
            let mut guard = self
                .human_presence
                .write()
                .map_err(|_| UserRoomStateError::CorruptData("presence lock poisoned"))?;
            prune_expired_presence_locked(&mut guard, now_epoch, self.presence_ttl_secs);
            guard.insert(
                (
                    command.room_id.as_str().to_owned(),
                    command.actor_principal_id.as_str().to_owned(),
                ),
                EphemeralHumanPresence {
                    status: command.status,
                    typing: command.typing,
                    last_seen_at: now_str.clone(),
                    last_seen_epoch: now_epoch,
                },
            );
        }

        self.build_presence_snapshot_tx(&mut conn, &command.room_id, &now_str, now_epoch)
            .await
    }

    async fn build_presence_snapshot_tx(
        &self,
        conn: &mut SqliteConnection,
        room_id: &RoomId,
        now_str: &str,
        now_epoch: u64,
    ) -> Result<RoomPresenceSnapshotRecord, UserRoomStateError> {
        // Load active human members for display names and membership filtering.
        let active_humans: Vec<(String, String)> = sqlx::query_as(
            "SELECT rmd.principal_id, p.display_name \
             FROM room_member_details AS rmd \
             JOIN principals AS p ON p.id = rmd.principal_id \
             WHERE rmd.room_id = ? AND rmd.status = 'active' AND p.kind = 'human' \
             ORDER BY rmd.principal_id ASC",
        )
        .bind(room_id.as_str())
        .fetch_all(&mut *conn)
        .await?;

        let human_presence = {
            let mut guard = self
                .human_presence
                .write()
                .map_err(|_| UserRoomStateError::CorruptData("presence lock poisoned"))?;
            prune_expired_presence_locked(&mut guard, now_epoch, self.presence_ttl_secs);

            let mut entries = Vec::new();
            for (principal_id, display_name) in active_humans {
                if let Some(entry) = guard.get(&(room_id.as_str().to_owned(), principal_id.clone()))
                {
                    entries.push(HumanPresenceEntryRecord {
                        principal_id,
                        display_name,
                        status: entry.status,
                        typing: entry.typing,
                        last_seen_at: entry.last_seen_at.clone(),
                    });
                }
            }
            entries
        };

        // Load active bot members and derive server-authored availability in words.
        // Contributions with `stance = 'challenges'` (DISSENT) are never consulted here.
        let active_bots: Vec<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT rmd.principal_id, p.display_name, rmd.availability_status, rmd.availability_label \
             FROM room_member_details AS rmd \
             JOIN principals AS p ON p.id = rmd.principal_id \
             WHERE rmd.room_id = ? AND rmd.status = 'active' AND p.kind = 'bot' \
             ORDER BY rmd.principal_id ASC",
        )
        .bind(room_id.as_str())
        .fetch_all(&mut *conn)
        .await?;

        let mut bot_availability = Vec::with_capacity(active_bots.len());
        for (principal_id, display_name, stored_status_opt, stored_label_opt) in active_bots {
            let stored_status = stored_status_opt
                .as_deref()
                .and_then(BotAvailabilityStatus::parse);

            // Check active/queued runs in `room_bot_runs` first, then `bot_runs` (runtime).
            let active_room_run: Option<(String, String, String)> = sqlx::query_as(
                "SELECT turn_id, run_id, status \
                 FROM room_bot_runs \
                 WHERE room_id = ? AND bot_principal_id = ? \
                   AND status IN ('running', 'awaiting_approval') \
                 ORDER BY CASE WHEN status = 'awaiting_approval' THEN 0 ELSE 1 END, created_at ASC \
                 LIMIT 1",
            )
            .bind(room_id.as_str())
            .bind(&principal_id)
            .fetch_optional(&mut *conn)
            .await?;

            let active_run = match active_room_run {
                Some(run) => Some(run),
                None => {
                    sqlx::query_as(
                        "SELECT turn_id, run_id, status \
                         FROM bot_runs \
                         WHERE room_id = ? AND bot_principal_id = ? \
                           AND status IN ('running', 'awaiting_approval') \
                         ORDER BY CASE WHEN status = 'awaiting_approval' THEN 0 ELSE 1 END, created_at ASC \
                         LIMIT 1",
                    )
                    .bind(room_id.as_str())
                    .bind(&principal_id)
                    .fetch_optional(&mut *conn)
                    .await?
                }
            };

            let queued_room_runs: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM room_bot_runs \
                 WHERE room_id = ? AND bot_principal_id = ? AND status = 'queued'",
            )
            .bind(room_id.as_str())
            .bind(&principal_id)
            .fetch_one(&mut *conn)
            .await?;

            let queued_runtime_runs: i64 = if queued_room_runs > 0 {
                0
            } else {
                sqlx::query_scalar(
                    "SELECT COUNT(*) FROM bot_runs \
                     WHERE room_id = ? AND bot_principal_id = ? AND status = 'queued'",
                )
                .bind(room_id.as_str())
                .bind(&principal_id)
                .fetch_one(&mut *conn)
                .await?
            };
            let queued_turns = non_neg_u64(
                queued_room_runs.max(queued_runtime_runs),
                "negative queued_turns",
            )?;

            let (availability_status, active_turn_id, active_run_id) = match stored_status {
                Some(BotAvailabilityStatus::Paused) => (BotAvailabilityStatus::Paused, None, None),
                Some(BotAvailabilityStatus::Unavailable) => {
                    (BotAvailabilityStatus::Unavailable, None, None)
                }
                _ => match active_run {
                    Some((turn_id, run_id, status_str)) if status_str == "awaiting_approval" => (
                        BotAvailabilityStatus::AwaitingApproval,
                        Some(turn_id),
                        Some(run_id),
                    ),
                    Some((turn_id, run_id, _)) => {
                        (BotAvailabilityStatus::Working, Some(turn_id), Some(run_id))
                    }
                    None if queued_turns > 0 => (BotAvailabilityStatus::Queued, None, None),
                    None => (
                        stored_status.unwrap_or(BotAvailabilityStatus::Available),
                        None,
                        None,
                    ),
                },
            };

            let status_text = stored_label_opt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.chars().count() <= MAX_STATUS_TEXT_CHARS)
                .filter(|_| {
                    // Only reuse stored label when stored status matches derived status;
                    // otherwise emit the authoritative server-authored wording for the derived state.
                    stored_status.is_none_or(|st| st == availability_status)
                })
                .map(str::to_owned)
                .unwrap_or_else(|| availability_status.default_status_text().to_owned());

            bot_availability.push(BotAvailabilityEntryRecord {
                principal_id,
                display_name,
                availability_status,
                status_text,
                active_turn_id,
                active_run_id,
                queued_turns,
            });
        }

        Ok(RoomPresenceSnapshotRecord {
            room_id: room_id.as_str().to_owned(),
            durable: false,
            human_presence,
            bot_availability,
            captured_at: now_str.to_owned(),
        })
    }
}

// ============================================================================
// Internal SQL, authorization & event helpers
// ============================================================================

struct RoomContext {
    room_kind: RoomKind,
    room_status: RoomStatus,
    expires_at: Option<String>,
    updated_at: String,
}

struct ActiveMemberAuth {
    room_role: String,
    principal_kind: String,
    history_visible_from_seq: u64,
    handle: Option<String>,
}

async fn begin_immediate(
    pool: &SqlitePool,
) -> Result<Transaction<'_, sqlx::Sqlite>, UserRoomStateError> {
    Ok(pool.begin_with("BEGIN IMMEDIATE").await?)
}

async fn load_room_context_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<RoomContext, UserRoomStateError> {
    let row: Option<(String, String, Option<String>, String)> = sqlx::query_as(
        "SELECT rs.room_kind, rs.room_status, rs.expires_at, rs.updated_at \
         FROM rooms AS r \
         JOIN room_settings AS rs ON rs.room_id = r.id \
         WHERE r.id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(conn)
    .await?;

    let Some((kind_str, status_str, expires_at, updated_at)) = row else {
        return Err(UserRoomStateError::RoomNotFound);
    };

    let room_kind = match kind_str.as_str() {
        "persistent" => RoomKind::Persistent,
        "temporary" => RoomKind::Temporary,
        _ => return Err(UserRoomStateError::CorruptData("invalid room_kind")),
    };
    let room_status = match status_str.as_str() {
        "active" => RoomStatus::Active,
        "archived" => RoomStatus::Archived,
        "expired" => RoomStatus::Expired,
        _ => return Err(UserRoomStateError::CorruptData("invalid room_status")),
    };

    Ok(RoomContext {
        room_kind,
        room_status,
        expires_at,
        updated_at,
    })
}

fn effective_room_status(
    room: &RoomContext,
    now_epoch: u64,
) -> Result<RoomStatus, UserRoomStateError> {
    if room.room_status == RoomStatus::Expired {
        return Ok(RoomStatus::Expired);
    }
    if room.room_kind == RoomKind::Temporary {
        if let Some(ref expires_at) = room.expires_at {
            let exp_epoch = parse_utc_epoch_secs(expires_at, "expires_at")
                .map_err(|_| UserRoomStateError::CorruptData("invalid room expires_at"))?;
            if now_epoch >= exp_epoch {
                return Ok(RoomStatus::Expired);
            }
        }
    }
    Ok(room.room_status)
}

async fn load_active_member_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    principal_id: &PrincipalId,
) -> Result<ActiveMemberAuth, UserRoomStateError> {
    let row: Option<(String, String, i64, String, Option<String>)> = sqlx::query_as(
        "SELECT rmd.room_role, rmd.status, rmd.history_visible_from_seq, p.kind, rmd.handle \
         FROM room_member_details AS rmd \
         JOIN principals AS p ON p.id = rmd.principal_id \
         WHERE rmd.room_id = ? AND rmd.principal_id = ?",
    )
    .bind(room_id.as_str())
    .bind(principal_id.as_str())
    .fetch_optional(conn)
    .await?;

    let Some((room_role, status, history_visible_from_seq, principal_kind, handle)) = row else {
        return Err(UserRoomStateError::Forbidden);
    };
    if status != "active" {
        return Err(UserRoomStateError::Forbidden);
    }

    Ok(ActiveMemberAuth {
        room_role,
        principal_kind,
        history_visible_from_seq: non_neg_u64(
            history_visible_from_seq,
            "negative history_visible_from_seq",
        )?,
        handle,
    })
}

async fn authorize_active_member_for_read(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    now_epoch: u64,
) -> Result<(RoomContext, ActiveMemberAuth), UserRoomStateError> {
    let room = load_room_context_tx(conn, room_id).await?;
    let member = load_active_member_tx(conn, room_id, actor_principal_id).await?;
    if effective_room_status(&room, now_epoch)? == RoomStatus::Expired {
        return Err(UserRoomStateError::RoomExpired);
    }
    Ok((room, member))
}

async fn authorize_active_member_for_mutation(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    now_epoch: u64,
) -> Result<ActiveMemberAuth, UserRoomStateError> {
    let room = load_room_context_tx(conn, room_id).await?;
    let member = load_active_member_tx(conn, room_id, actor_principal_id).await?;
    match effective_room_status(&room, now_epoch)? {
        RoomStatus::Expired => {
            return Err(UserRoomStateError::Conflict {
                code: RoomConflictCode::RoomExpired,
            });
        }
        RoomStatus::Archived => {
            return Err(UserRoomStateError::Conflict {
                code: RoomConflictCode::RoomReadOnly,
            });
        }
        RoomStatus::Active => {}
    }
    Ok(member)
}

async fn current_max_room_seq_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<u64, UserRoomStateError> {
    let max_msg_seq: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(room_seq), 0) FROM room_messages WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_one(&mut *conn)
    .await?;
    let max_event_seq: i64 = sqlx::query_scalar(
        "SELECT COALESCE( \
             (SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?), \
             0 \
         )",
    )
    .bind(room_id.as_str())
    .fetch_one(&mut *conn)
    .await?;

    let msg_u64 = non_neg_u64(max_msg_seq, "negative max room_messages.room_seq")?;
    let evt_u64 = non_neg_u64(
        max_event_seq,
        "negative room_mutation_heads.last_event_sequence",
    )?;
    Ok(msg_u64.max(evt_u64))
}

async fn verify_visible_contribution_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    contribution_id: &str,
    history_visible_from_seq: u64,
) -> Result<u64, UserRoomStateError> {
    let row: Option<i64> = sqlx::query_scalar(
        "SELECT room_seq FROM room_messages WHERE room_id = ? AND contribution_id = ?",
    )
    .bind(room_id.as_str())
    .bind(contribution_id)
    .fetch_optional(conn)
    .await?;

    let Some(seq_i64) = row else {
        return Err(UserRoomStateError::NotFound);
    };
    let seq = non_neg_u64(seq_i64, "negative room_messages.room_seq")?;
    if seq < history_visible_from_seq {
        // Never disclose contributions outside the caller's history boundary.
        return Err(UserRoomStateError::NotFound);
    }
    Ok(seq)
}

async fn compute_unread_counts_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    member: &ActiveMemberAuth,
    last_read_seq: u64,
) -> Result<UnreadCountsRecord, UserRoomStateError> {
    let visible_from = member.history_visible_from_seq;
    let min_unread_i64 = last_read_seq
        .checked_add(1)
        .map(|next| next.max(visible_from))
        .and_then(|seq| i64::try_from(seq).ok());

    let mut unread_replies = 0_u64;
    let mut unread_mentions = 0_u64;
    if let Some(min_seq_i64) = min_unread_i64 {
        let rows: Vec<(i64, String, String, String)> = sqlx::query_as(
            "SELECT room_seq, author_principal_id, addressed_principal_ids_json, body \
             FROM room_messages \
             WHERE room_id = ? AND room_seq >= ? \
             ORDER BY room_seq ASC",
        )
        .bind(room_id.as_str())
        .bind(min_seq_i64)
        .fetch_all(&mut *conn)
        .await?;

        for (seq_i64, author_id, addressed_json, body) in rows {
            let seq = non_neg_u64(seq_i64, "negative room_seq")?;
            if seq <= last_read_seq || seq < visible_from {
                continue;
            }
            if author_id == actor_principal_id.as_str() {
                continue;
            }
            unread_replies = unread_replies.saturating_add(1);
            let addressed: Vec<String> = serde_json::from_str(&addressed_json).map_err(|_| {
                UserRoomStateError::CorruptData("invalid addressed_principal_ids_json")
            })?;
            let mentioned_by_id = addressed.iter().any(|id| id == actor_principal_id.as_str());
            let mentioned_by_handle = member
                .handle
                .as_deref()
                .is_some_and(|handle| body_mentions_handle(&body, handle));
            if mentioned_by_id || mentioned_by_handle {
                unread_mentions = unread_mentions.saturating_add(1);
            }
        }
    }

    // Viewers never hold approval authority; only owners/acting approvers see pending approvals.
    let unread_approvals: i64 = if member.room_role == "viewer" {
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

async fn ensure_room_scoped_resource(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    resource_id: &str,
    created_at: &str,
) -> Result<(), UserRoomStateError> {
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

async fn ensure_event_entity_resource(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    preferred_entity_id: &str,
    created_at: &str,
) -> Result<String, UserRoomStateError> {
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

async fn advance_room_head_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<(i64, i64), UserRoomStateError> {
    let current: Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let (next_revision, next_seq) = match current {
        Some((rev, seq)) => (
            rev.checked_add(1)
                .ok_or(UserRoomStateError::CorruptData("room revision overflow"))?,
            seq.checked_add(1)
                .ok_or(UserRoomStateError::CorruptData("room sequence overflow"))?,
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
async fn emit_read_state_updated_event_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    last_read_seq: u64,
    reading_position_contribution_id: Option<&str>,
    unread_counts: UnreadCountsRecord,
    revision: i64,
    occurred_at: &str,
) -> Result<(i64, i64), UserRoomStateError> {
    let entity_id =
        ensure_event_entity_resource(conn, room_id, actor_principal_id.as_str(), occurred_at)
            .await?;
    let (room_revision, room_sequence) = advance_room_head_tx(conn, room_id).await?;
    let event_id = derive_event_id(
        room_id,
        room_sequence,
        EVENT_READ_STATE_UPDATED,
        occurred_at,
    );
    let payload = serde_json::json!({
        "principal_id": actor_principal_id.as_str(),
        "last_read_seq": last_read_seq,
        "unread_replies": unread_counts.unread_replies,
        "unread_mentions": unread_counts.unread_mentions,
        "unread_approvals": unread_counts.unread_approvals,
        "revision": revision,
        "reading_position_contribution_id": reading_position_contribution_id,
    });
    let payload_json = serde_json::to_string(&payload).map_err(|_| {
        UserRoomStateError::CorruptData("failed to serialize read.state.updated payload")
    })?;

    sqlx::query(
        "INSERT INTO durable_events ( \
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision, \
             cause_kind, actor_principal_id, occurred_at, payload_json \
         ) VALUES (?, ?, ?, ?, ?, ?, 'mutation', ?, ?, ?)",
    )
    .bind(event_id)
    .bind(room_id.as_str())
    .bind(room_sequence)
    .bind(EVENT_READ_STATE_UPDATED)
    .bind(entity_id)
    .bind(revision)
    .bind(actor_principal_id.as_str())
    .bind(occurred_at)
    .bind(payload_json)
    .execute(conn)
    .await?;

    Ok((room_revision, room_sequence))
}

fn derive_event_id(
    room_id: &RoomId,
    room_sequence: i64,
    event_type: &str,
    occurred_at: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b":");
    hasher.update(room_sequence.to_string().as_bytes());
    hasher.update(b":");
    hasher.update(event_type.as_bytes());
    hasher.update(b":");
    hasher.update(occurred_at.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(28);
    hex.push_str("evt_");
    for byte in &digest[..12] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn prune_expired_presence_locked(
    map: &mut HashMap<(String, String), EphemeralHumanPresence>,
    now_epoch: u64,
    ttl_secs: u64,
) {
    map.retain(|_, entry| now_epoch.saturating_sub(entry.last_seen_epoch) <= ttl_secs);
}

fn body_mentions_handle(body: &str, handle: &str) -> bool {
    let normalized = handle.trim();
    if !normalized.starts_with('@') || normalized.len() < 2 {
        return false;
    }
    let body_lower = body.to_ascii_lowercase();
    let needle = normalized.to_ascii_lowercase();
    let bytes = body_lower.as_bytes();
    let mut start = 0;
    while let Some(pos) = body_lower[start..].find(&needle) {
        let abs = start + pos;
        let before_ok = abs == 0 || !is_handle_body_byte(bytes[abs - 1]);
        let after_idx = abs + needle.len();
        let after_ok = after_idx == bytes.len() || !is_handle_body_byte(bytes[after_idx]);
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

const fn is_handle_body_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'@')
}

pub fn is_valid_mention_handle(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('@') else {
        return false;
    };
    if rest.is_empty() || rest.len() > 63 {
        return false;
    }
    let mut chars = rest.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn validation_error(
    field: &'static str,
    code: &'static str,
    message: &'static str,
) -> UserRoomStateError {
    UserRoomStateError::Validation(vec![RoomValidationError {
        field,
        code,
        message,
    }])
}

fn normalize_utc_timestamp(value: &str, field: &'static str) -> Result<String, UserRoomStateError> {
    if !value.ends_with('Z') {
        return Err(validation_error(
            field,
            "invalid_timestamp",
            "Timestamp must be an RFC 3339 UTC string ending in Z.",
        ));
    }
    let parsed = DateTime::parse_from_rfc3339(value).map_err(|_| {
        validation_error(
            field,
            "invalid_timestamp",
            "Timestamp must be a valid RFC 3339 UTC string.",
        )
    })?;
    let utc = parsed.with_timezone(&Utc);
    if utc.timestamp() < 0 {
        return Err(validation_error(
            field,
            "invalid_timestamp",
            "Timestamp must not precede the Unix epoch.",
        ));
    }
    Ok(utc.to_rfc3339_opts(SecondsFormat::Secs, true))
}

fn parse_utc_epoch_secs(value: &str, field: &'static str) -> Result<u64, UserRoomStateError> {
    let parsed = DateTime::parse_from_rfc3339(value).map_err(|_| {
        validation_error(
            field,
            "invalid_timestamp",
            "Timestamp must be a valid RFC 3339 UTC string.",
        )
    })?;
    u64::try_from(parsed.timestamp()).map_err(|_| {
        validation_error(
            field,
            "invalid_timestamp",
            "Timestamp must not precede the Unix epoch.",
        )
    })
}

fn non_neg_u64(value: i64, detail: &'static str) -> Result<u64, UserRoomStateError> {
    u64::try_from(value).map_err(|_| UserRoomStateError::CorruptData(detail))
}
