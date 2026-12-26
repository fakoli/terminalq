//! Authorized, room-scoped reads from the committed durable event log.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{SqliteConnection, SqlitePool};
use std::fmt;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, Revision};
use terminalq_domain::room::{ResourceId, RoomId};

/// Additive durable runtime SSE event types registered for `terminalq-sse-v1`.
pub const RUNTIME_DURABLE_EVENT_TYPES: &[&str] = &[
    "botrun.status",
    "toolcall.status",
    "approval.requested",
    "approval.resolved",
];

/// Additive durable multi-bot room SSE event types registered for `terminalq-sse-v1`.
pub const ROOM_DURABLE_EVENT_TYPES: &[&str] = &[
    "room.updated",
    "room.archived",
    "room.expired",
    "member.joined",
    "member.removed",
    "invitation.updated",
    "message.created",
    "turn.updated",
    "bot.run.updated",
    "handoff.created",
    "pin.updated",
    "read.state.updated",
];

/// Authorized caller history boundary and optional temporary-room expiry deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoomAccessBoundary {
    pub history_visible_from_seq: i64,
    pub expires_at: Option<DateTime<Utc>>,
}

/// Why incremental replay cannot safely continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayReset {
    ReplayExpired,
    SequenceGap,
}

/// Parsed SSE cursor. Values beyond SQLite's signed sequence range remain
/// syntactically valid and are represented as ahead of every stored sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayCursor {
    Sequence(i64),
    AheadOfStore,
}

/// Per-page bounds applied before replay event rows are materialized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayLimits {
    pub event_cap: usize,
    pub byte_cap: usize,
}

/// A transactionally consistent replay watermark. Events are fetched in
/// bounded pages so one subscriber never materializes the retained history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayWindow {
    latest_sequence: i64,
    history_visible_from_seq: i64,
    replay_start_after: i64,
    expires_at: Option<DateTime<Utc>>,
}

impl ReplayWindow {
    pub const fn latest_sequence(self) -> i64 {
        self.latest_sequence
    }

    pub const fn history_visible_from_seq(self) -> i64 {
        self.history_visible_from_seq
    }

    pub const fn replay_start_after(self) -> i64 {
        self.replay_start_after
    }

    pub const fn expires_at(self) -> Option<DateTime<Utc>> {
        self.expires_at
    }
}

/// One bounded, ordered page inside an already-open replay window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayPage {
    events: Vec<DurableEvent>,
}

impl ReplayPage {
    pub fn into_events(self) -> Vec<DurableEvent> {
        self.events
    }
}

/// Result of fetching the next bounded replay page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayPageDecision {
    Events(ReplayPage),
    Reset { reason: ReplayReset },
}

/// Result of opening the durable replay window for a room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayDecision {
    Events(ReplayWindow),
    Reset {
        reason: ReplayReset,
        latest_sequence: i64,
    },
}

/// A committed event reconstructed from the durable event envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurableEvent {
    event_id: EventId,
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

impl DurableEvent {
    pub fn event_id(&self) -> &str {
        self.event_id.as_str()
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

    /// Builds the exact single-object data envelope declared by the SSE contract.
    pub fn envelope(&self) -> Result<Value, EventStoreError> {
        let payload: Value = serde_json::from_str(&self.payload_json)
            .map_err(|_| EventStoreError::CorruptData("invalid durable event payload"))?;
        if !payload.is_object() {
            return Err(EventStoreError::CorruptData(
                "durable event payload is not an object",
            ));
        }
        Ok(json!({
            "event_id": self.event_id(),
            "room_id": self.room_id.as_str(),
            "room_seq": self.room_sequence,
            "event_type": self.event_type,
            "entity_id": self.entity_id.as_str(),
            "entity_revision": self.entity_revision.get(),
            "cause": {
                "kind": self.cause_kind,
                "actor_principal_id": self.actor_principal_id.as_ref().map(PrincipalId::as_str),
                "request_id": null,
            },
            "occurred_at": self.occurred_at,
            "payload": payload,
        }))
    }
}

type DurableEventRow = (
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

/// Controlled event-log read failures. Refusals never carry event content.
#[derive(Debug)]
pub enum EventStoreError {
    Storage(sqlx::Error),
    InvalidCursor,
    RoomNotFound,
    Unauthorized,
    ReplayEventTooLarge,
    CorruptData(&'static str),
}

impl fmt::Display for EventStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(error) => write!(formatter, "event store error: {error}"),
            Self::InvalidCursor => formatter.write_str("event replay cursor must not be negative"),
            Self::RoomNotFound => formatter.write_str("room does not exist"),
            Self::Unauthorized => {
                formatter.write_str("principal is not authorized for room events")
            }
            Self::ReplayEventTooLarge => {
                formatter.write_str("durable event exceeds the configured replay page byte bound")
            }
            Self::CorruptData(message) => {
                write!(formatter, "corrupt durable event data: {message}")
            }
        }
    }
}

impl std::error::Error for EventStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for EventStoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

/// Cloneable read handle over the committed SQLite event log.
#[derive(Debug, Clone)]
pub struct EventStore {
    pool: SqlitePool,
}

impl EventStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Confirms room existence and membership before allocating subscriber state.
    pub async fn authorize_room(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
    ) -> Result<(), EventStoreError> {
        self.authorize_room_with_boundary(principal_id, room_id)
            .await
            .map(|_| ())
    }

    /// Confirms active membership, room non-expiry, and returns the caller's
    /// `history_visible_from_seq` boundary and optional temporary-room expiry.
    pub async fn authorize_room_with_boundary(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
    ) -> Result<RoomAccessBoundary, EventStoreError> {
        self.authorize_room_with_boundary_at(
            principal_id,
            room_id,
            DateTime::<Utc>::from(std::time::SystemTime::now()),
        )
        .await
    }

    /// Deterministic clock variant of [`Self::authorize_room_with_boundary`].
    pub async fn authorize_room_with_boundary_at(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        now: DateTime<Utc>,
    ) -> Result<RoomAccessBoundary, EventStoreError> {
        let mut conn = self.pool.acquire().await?;
        authorize_room_conn(&mut conn, principal_id, room_id, now).await
    }

    /// Opens an authorized, transactionally consistent replay window.
    pub async fn replay(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        after_sequence: Option<ReplayCursor>,
        limits: ReplayLimits,
    ) -> Result<ReplayDecision, EventStoreError> {
        self.replay_at(
            principal_id,
            room_id,
            after_sequence,
            limits,
            DateTime::<Utc>::from(std::time::SystemTime::now()),
        )
        .await
    }

    /// Deterministic clock variant of [`Self::replay`].
    pub async fn replay_at(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        after_sequence: Option<ReplayCursor>,
        limits: ReplayLimits,
        now: DateTime<Utc>,
    ) -> Result<ReplayDecision, EventStoreError> {
        let event_cap =
            i64::try_from(limits.event_cap).map_err(|_| EventStoreError::InvalidCursor)?;
        let byte_cap =
            i64::try_from(limits.byte_cap).map_err(|_| EventStoreError::InvalidCursor)?;
        if event_cap < 1 || byte_cap < 1 {
            return Err(EventStoreError::InvalidCursor);
        }
        if matches!(after_sequence, Some(ReplayCursor::Sequence(sequence)) if sequence < 0) {
            return Err(EventStoreError::InvalidCursor);
        }
        let mut transaction = self.pool.begin().await?;
        let boundary = authorize_room_conn(&mut transaction, principal_id, room_id, now).await?;

        let latest_sequence: i64 = sqlx::query_scalar(
            "SELECT COALESCE( \
                 (SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?), 0 \
             )",
        )
        .bind(room_id.as_str())
        .fetch_one(&mut *transaction)
        .await?;
        if latest_sequence < 0 {
            return Err(EventStoreError::CorruptData(
                "negative room event watermark",
            ));
        }
        let cursor = match after_sequence.unwrap_or(ReplayCursor::Sequence(0)) {
            ReplayCursor::Sequence(sequence) => sequence,
            ReplayCursor::AheadOfStore => {
                return Ok(ReplayDecision::Reset {
                    reason: ReplayReset::SequenceGap,
                    latest_sequence,
                });
            }
        };
        if cursor > latest_sequence {
            return Ok(ReplayDecision::Reset {
                reason: ReplayReset::SequenceGap,
                latest_sequence,
            });
        }

        // Enforce caller's history boundary: never replay events below
        // `history_visible_from_seq`.
        let floor_after = boundary
            .history_visible_from_seq
            .saturating_sub(1)
            .min(latest_sequence);
        let effective_after = cursor.max(floor_after);

        let earliest_sequence: Option<i64> =
            sqlx::query_scalar("SELECT MIN(room_sequence) FROM durable_events WHERE room_id = ?")
                .bind(room_id.as_str())
                .fetch_one(&mut *transaction)
                .await?;

        if effective_after < latest_sequence {
            let Some(earliest_sequence) = earliest_sequence else {
                return Ok(ReplayDecision::Reset {
                    reason: ReplayReset::ReplayExpired,
                    latest_sequence,
                });
            };
            let expected_first = effective_after
                .checked_add(1)
                .ok_or(EventStoreError::InvalidCursor)?;
            if earliest_sequence > expected_first {
                return Ok(ReplayDecision::Reset {
                    reason: ReplayReset::ReplayExpired,
                    latest_sequence,
                });
            }
        }

        transaction.commit().await?;
        Ok(ReplayDecision::Events(ReplayWindow {
            latest_sequence,
            history_visible_from_seq: boundary.history_visible_from_seq,
            replay_start_after: effective_after,
            expires_at: boundary.expires_at,
        }))
    }

    /// Fetches the next bounded page for a previously opened replay window.
    /// Metadata is selected before payload rows, so both event count and encoded
    /// bytes are bounded before durable payloads enter process memory.
    pub async fn replay_page(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        after_sequence: i64,
        through_sequence: i64,
        limits: ReplayLimits,
    ) -> Result<ReplayPageDecision, EventStoreError> {
        self.replay_page_at(
            principal_id,
            room_id,
            after_sequence,
            through_sequence,
            limits,
            DateTime::<Utc>::from(std::time::SystemTime::now()),
        )
        .await
    }

    /// Deterministic clock variant of [`Self::replay_page`].
    pub async fn replay_page_at(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        after_sequence: i64,
        through_sequence: i64,
        limits: ReplayLimits,
        now: DateTime<Utc>,
    ) -> Result<ReplayPageDecision, EventStoreError> {
        let event_cap =
            i64::try_from(limits.event_cap).map_err(|_| EventStoreError::InvalidCursor)?;
        let byte_cap =
            i64::try_from(limits.byte_cap).map_err(|_| EventStoreError::InvalidCursor)?;
        if event_cap < 1 || byte_cap < 1 || after_sequence < 0 || through_sequence < after_sequence
        {
            return Err(EventStoreError::InvalidCursor);
        }

        let mut transaction = self.pool.begin().await?;
        let boundary = authorize_room_conn(&mut transaction, principal_id, room_id, now).await?;
        let floor_after = boundary
            .history_visible_from_seq
            .saturating_sub(1)
            .min(through_sequence);
        let effective_after = after_sequence.max(floor_after);
        if effective_after >= through_sequence {
            transaction.commit().await?;
            return Ok(ReplayPageDecision::Events(ReplayPage {
                events: Vec::new(),
            }));
        }

        let expected_first = effective_after
            .checked_add(1)
            .ok_or(EventStoreError::InvalidCursor)?;
        let earliest_sequence: Option<i64> =
            sqlx::query_scalar("SELECT MIN(room_sequence) FROM durable_events WHERE room_id = ?")
                .bind(room_id.as_str())
                .fetch_one(&mut *transaction)
                .await?;
        let Some(earliest_sequence) = earliest_sequence else {
            return Ok(ReplayPageDecision::Reset {
                reason: ReplayReset::ReplayExpired,
            });
        };
        if earliest_sequence > expected_first {
            return Ok(ReplayPageDecision::Reset {
                reason: ReplayReset::ReplayExpired,
            });
        }

        let metadata: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT room_sequence, \
                    length(CAST(event_id AS BLOB)) + length(CAST(room_id AS BLOB)) + \
                    length(CAST(event_type AS BLOB)) + length(CAST(entity_id AS BLOB)) + \
                    length(CAST(cause_kind AS BLOB)) + \
                    length(CAST(COALESCE(actor_principal_id, '') AS BLOB)) + \
                    length(CAST(occurred_at AS BLOB)) + length(CAST(payload_json AS BLOB)) + 128 \
             FROM durable_events \
             WHERE room_id = ? AND room_sequence > ? AND room_sequence <= ? \
             ORDER BY room_sequence ASC \
             LIMIT ?",
        )
        .bind(room_id.as_str())
        .bind(effective_after)
        .bind(through_sequence)
        .bind(event_cap)
        .fetch_all(&mut *transaction)
        .await?;
        if metadata.is_empty() {
            return Ok(ReplayPageDecision::Reset {
                reason: ReplayReset::SequenceGap,
            });
        }

        let mut expected_sequence = expected_first;
        let mut selected_bytes = 0_i64;
        let mut page_end = None;
        for (sequence, encoded_bytes) in metadata {
            if sequence != expected_sequence || encoded_bytes < 0 {
                return Ok(ReplayPageDecision::Reset {
                    reason: ReplayReset::SequenceGap,
                });
            }
            if page_end.is_none() && encoded_bytes > byte_cap {
                return Err(EventStoreError::ReplayEventTooLarge);
            }
            let Some(next_bytes) = selected_bytes.checked_add(encoded_bytes) else {
                return Err(EventStoreError::CorruptData("event byte count overflow"));
            };
            if next_bytes > byte_cap {
                break;
            }
            selected_bytes = next_bytes;
            page_end = Some(sequence);
            expected_sequence = expected_sequence
                .checked_add(1)
                .ok_or(EventStoreError::CorruptData("event sequence overflow"))?;
        }
        let page_end = page_end.ok_or(EventStoreError::ReplayEventTooLarge)?;

        let rows: Vec<DurableEventRow> = sqlx::query_as(
            "SELECT event_id, room_id, room_sequence, event_type, entity_id, \
                    entity_revision, cause_kind, actor_principal_id, occurred_at, payload_json \
             FROM durable_events \
             WHERE room_id = ? AND room_sequence > ? AND room_sequence <= ? \
             ORDER BY room_sequence ASC",
        )
        .bind(room_id.as_str())
        .bind(effective_after)
        .bind(page_end)
        .fetch_all(&mut *transaction)
        .await?;
        transaction.commit().await?;

        let expected_count = usize::try_from(page_end - effective_after)
            .map_err(|_| EventStoreError::CorruptData("invalid replay page size"))?;
        if rows.len() != expected_count {
            return Ok(ReplayPageDecision::Reset {
                reason: ReplayReset::SequenceGap,
            });
        }
        let mut events = Vec::with_capacity(rows.len());
        let mut expected_sequence = expected_first;
        for row in rows {
            let event = decode_event(row)?;
            if event.room_id != *room_id || event.room_sequence != expected_sequence {
                return Ok(ReplayPageDecision::Reset {
                    reason: ReplayReset::SequenceGap,
                });
            }
            expected_sequence = expected_sequence
                .checked_add(1)
                .ok_or(EventStoreError::CorruptData("event sequence overflow"))?;
            events.push(event);
        }
        Ok(ReplayPageDecision::Events(ReplayPage { events }))
    }

    /// Reads one exact committed sequence range for post-commit publication.
    pub async fn committed_range(
        &self,
        room_id: &RoomId,
        first_sequence: i64,
        last_sequence: i64,
    ) -> Result<Vec<DurableEvent>, EventStoreError> {
        if first_sequence < 1 || last_sequence < first_sequence {
            return Err(EventStoreError::InvalidCursor);
        }
        let rows: Vec<DurableEventRow> = sqlx::query_as(
            "SELECT event_id, room_id, room_sequence, event_type, entity_id, \
                    entity_revision, cause_kind, actor_principal_id, occurred_at, payload_json \
             FROM durable_events \
             WHERE room_id = ? AND room_sequence >= ? AND room_sequence <= ? \
             ORDER BY room_sequence ASC",
        )
        .bind(room_id.as_str())
        .bind(first_sequence)
        .bind(last_sequence)
        .fetch_all(&self.pool)
        .await?;
        let expected_count = usize::try_from(last_sequence - first_sequence + 1)
            .map_err(|_| EventStoreError::InvalidCursor)?;
        if rows.len() != expected_count {
            return Err(EventStoreError::CorruptData(
                "committed mutation event range is incomplete",
            ));
        }
        rows.into_iter().map(decode_event).collect()
    }

    /// Reads committed room events without an authorization decision.
    ///
    /// This is reserved for server-side mutation publication after the caller
    /// has already authorized and committed the mutation.
    pub async fn committed_after(
        &self,
        room_id: &RoomId,
        after_sequence: i64,
    ) -> Result<Vec<DurableEvent>, EventStoreError> {
        if after_sequence < 0 {
            return Err(EventStoreError::InvalidCursor);
        }
        let rows: Vec<DurableEventRow> = sqlx::query_as(
            "SELECT event_id, room_id, room_sequence, event_type, entity_id, \
                    entity_revision, cause_kind, actor_principal_id, occurred_at, payload_json \
             FROM durable_events \
             WHERE room_id = ? AND room_sequence > ? \
             ORDER BY room_sequence ASC",
        )
        .bind(room_id.as_str())
        .bind(after_sequence)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(decode_event).collect()
    }
}

async fn authorize_room_conn(
    conn: &mut SqliteConnection,
    principal_id: &PrincipalId,
    room_id: &RoomId,
    now: DateTime<Utc>,
) -> Result<RoomAccessBoundary, EventStoreError> {
    let room_exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rooms WHERE id = ?)")
        .bind(room_id.as_str())
        .fetch_one(&mut *conn)
        .await?;
    if !room_exists {
        return Err(EventStoreError::RoomNotFound);
    }

    let mut expires_at = None;
    let has_room_settings: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'room_settings')",
    )
    .fetch_one(&mut *conn)
    .await?;
    if has_room_settings {
        let settings: Option<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT room_kind, room_status, expires_at FROM room_settings WHERE room_id = ?",
        )
        .bind(room_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;
        if let Some((room_kind, room_status, raw_expires_at)) = settings {
            if room_status == "expired" {
                return Err(EventStoreError::Unauthorized);
            }
            if room_kind == "temporary" {
                if let Some(raw_exp) = raw_expires_at {
                    let parsed = DateTime::parse_from_rfc3339(&raw_exp)
                        .map(|dt| dt.with_timezone(&Utc))
                        .map_err(|_| {
                            EventStoreError::CorruptData("invalid temporary room expires_at")
                        })?;
                    if parsed <= now {
                        return Err(EventStoreError::Unauthorized);
                    }
                    expires_at = Some(parsed);
                }
            }
        }
    }

    let authorized: bool = sqlx::query_scalar(
        "SELECT EXISTS( \
             SELECT 1 FROM room_members WHERE room_id = ? AND principal_id = ? \
         )",
    )
    .bind(room_id.as_str())
    .bind(principal_id.as_str())
    .fetch_one(&mut *conn)
    .await?;
    if !authorized {
        return Err(EventStoreError::Unauthorized);
    }

    let mut history_visible_from_seq = 0_i64;
    let has_member_details: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'room_member_details')",
    )
    .fetch_one(&mut *conn)
    .await?;
    if has_member_details {
        let detail: Option<(String, i64)> = sqlx::query_as(
            "SELECT status, history_visible_from_seq \
             FROM room_member_details \
             WHERE room_id = ? AND principal_id = ?",
        )
        .bind(room_id.as_str())
        .bind(principal_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;
        if let Some((status, visible_from)) = detail {
            if status != "active" {
                return Err(EventStoreError::Unauthorized);
            }
            if visible_from < 0 {
                return Err(EventStoreError::CorruptData(
                    "negative history_visible_from_seq",
                ));
            }
            history_visible_from_seq = visible_from;
        }
    }

    Ok(RoomAccessBoundary {
        history_visible_from_seq,
        expires_at,
    })
}

fn decode_event(row: DurableEventRow) -> Result<DurableEvent, EventStoreError> {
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
    if room_sequence < 1 {
        return Err(EventStoreError::CorruptData("invalid room sequence"));
    }
    if !valid_contract_identifier(&room_id) {
        return Err(EventStoreError::CorruptData("invalid room id"));
    }
    if !valid_contract_identifier(&entity_id) {
        return Err(EventStoreError::CorruptData("invalid entity id"));
    }
    if actor_principal_id
        .as_deref()
        .is_some_and(|actor| !valid_contract_identifier(actor))
    {
        return Err(EventStoreError::CorruptData("invalid actor principal id"));
    }
    if entity_revision < 1 {
        return Err(EventStoreError::CorruptData("invalid entity revision"));
    }
    let parsed_room_id =
        RoomId::parse(room_id).map_err(|_| EventStoreError::CorruptData("invalid room id"))?;
    let mut parsed_entity_id = ResourceId::parse(entity_id)
        .map_err(|_| EventStoreError::CorruptData("invalid entity id"))?;
    let entity_revision = Revision::from_i64(entity_revision)
        .map_err(|_| EventStoreError::CorruptData("invalid entity revision"))?;
    let is_room_event = ROOM_DURABLE_EVENT_TYPES.contains(&event_type.as_str());
    let is_declared_event_type = is_room_event
        || matches!(
            event_type.as_str(),
            "submission.filing" | "contribution.created" | "artifact.published" | "mandate.updated"
        )
        || RUNTIME_DURABLE_EVENT_TYPES.contains(&event_type.as_str());
    if !is_declared_event_type {
        return Err(EventStoreError::CorruptData("undeclared event type"));
    }
    if !matches!(cause_kind.as_str(), "submission" | "mutation" | "system") {
        return Err(EventStoreError::CorruptData("invalid event cause kind"));
    }
    validate_utc_timestamp(&occurred_at)?;
    if is_room_event {
        if let Some(projected) = validate_room_event_payload(
            &event_type,
            &payload_json,
            &parsed_room_id,
            &parsed_entity_id,
            entity_revision,
        )
        .map_err(EventStoreError::CorruptData)?
        {
            parsed_entity_id = projected;
        }
    } else {
        crate::tx::validate_persisted_event_payload(
            &event_type,
            &payload_json,
            &parsed_entity_id,
            entity_revision,
        )
        .map_err(EventStoreError::CorruptData)?;
    }
    Ok(DurableEvent {
        event_id: EventId::parse(event_id)
            .map_err(|_| EventStoreError::CorruptData("invalid event id"))?,
        room_id: parsed_room_id,
        room_sequence,
        event_type,
        entity_id: parsed_entity_id,
        entity_revision,
        cause_kind,
        actor_principal_id: actor_principal_id
            .map(PrincipalId::parse)
            .transpose()
            .map_err(|_| EventStoreError::CorruptData("invalid actor principal id"))?,
        occurred_at,
        payload_json,
    })
}

fn validate_room_event_payload(
    event_type: &str,
    payload_json: &str,
    room_id: &RoomId,
    entity_id: &ResourceId,
    entity_revision: Revision,
) -> Result<Option<ResourceId>, &'static str> {
    let value: Value = serde_json::from_str(payload_json)
        .map_err(|_| "durable event payload does not match its declared contract")?;
    let object = value
        .as_object()
        .ok_or("durable event payload is not an object")?;
    let rev = entity_revision.get();

    let req_id = |field: &str| -> Result<&str, &'static str> {
        let s = object
            .get(field)
            .and_then(Value::as_str)
            .ok_or("durable event payload missing required identifier field")?;
        if !valid_contract_identifier(s) {
            return Err("durable event payload contains invalid identifier");
        }
        Ok(s)
    };
    let req_u64 = |field: &str| -> Result<u64, &'static str> {
        object
            .get(field)
            .and_then(Value::as_u64)
            .ok_or("durable event payload missing required integer field")
    };
    let req_str = |field: &str| -> Result<&str, &'static str> {
        object
            .get(field)
            .and_then(Value::as_str)
            .ok_or("durable event payload missing required string field")
    };

    match event_type {
        "room.updated" => {
            if req_id("room_id")? != entity_id.as_str() || req_u64("revision")? != rev {
                return Err("room.updated payload does not match entity binding");
            }
            let _ = (
                req_str("room_kind")?,
                req_str("room_status")?,
                req_u64("policy_revision")?,
                req_u64("roster_revision")?,
            );
            Ok(None)
        }
        "room.archived" => {
            if req_id("room_id")? != entity_id.as_str() || req_u64("revision")? != rev {
                return Err("room.archived payload does not match entity binding");
            }
            let _ = (
                req_str("archived_at")?,
                req_u64("cancelled_run_count")?,
                req_u64("revoked_invitation_count")?,
            );
            Ok(None)
        }
        "room.expired" => {
            if req_id("room_id")? != entity_id.as_str() || req_u64("revision")? != rev {
                return Err("room.expired payload does not match entity binding");
            }
            let _ = (req_str("expired_at")?, req_str("policy_reason")?);
            Ok(None)
        }
        "member.joined" => {
            let pid = req_id("principal_id")?;
            if (entity_id.as_str() != pid && entity_id.as_str() != room_id.as_str())
                || req_u64("roster_revision")? != rev
            {
                return Err("member.joined payload does not match entity binding");
            }
            let _ = (
                req_str("kind")?,
                req_str("display_name")?,
                req_str("room_role")?,
                req_u64("history_visible_from_seq")?,
            );
            if entity_id.as_str() != pid {
                return Ok(Some(
                    ResourceId::parse(pid).map_err(|_| "invalid member.joined principal_id")?,
                ));
            }
            Ok(None)
        }
        "member.removed" => {
            let pid = req_id("principal_id")?;
            if (entity_id.as_str() != pid && entity_id.as_str() != room_id.as_str())
                || req_u64("roster_revision")? != rev
            {
                return Err("member.removed payload does not match entity binding");
            }
            let _ = (req_str("kind")?, req_u64("cancelled_run_count")?);
            if object.get("authorship_retained").and_then(Value::as_bool) != Some(true) {
                return Err("member.removed authorship_retained must be true");
            }
            if entity_id.as_str() != pid {
                return Ok(Some(
                    ResourceId::parse(pid).map_err(|_| "invalid member.removed principal_id")?,
                ));
            }
            Ok(None)
        }
        "invitation.updated" => {
            if req_id("invitation_id")? != entity_id.as_str() || req_u64("revision")? != rev {
                return Err("invitation.updated payload does not match entity binding");
            }
            let _ = (
                req_id("invitee_principal_id")?,
                req_str("invitee_kind")?,
                req_str("room_role")?,
                req_str("status")?,
            );
            Ok(None)
        }
        "message.created" => {
            if req_id("contribution_id")? != entity_id.as_str() || req_u64("revision")? != rev {
                return Err("message.created payload does not match entity binding");
            }
            if req_u64("order")? < 1 {
                return Err("message.created order must be >= 1");
            }
            let _ = (
                req_id("author_principal_id")?,
                req_str("author_kind")?,
                req_str("contribution_kind")?,
            );
            Ok(None)
        }
        "turn.updated" => {
            if req_id("turn_id")? != entity_id.as_str() || req_u64("revision")? != rev {
                return Err("turn.updated payload does not match entity binding");
            }
            let _ = (
                req_id("trigger_contribution_id")?,
                req_str("status")?,
                req_u64("input_cutoff_seq")?,
            );
            Ok(None)
        }
        "bot.run.updated" => {
            if req_id("run_id")? != entity_id.as_str() || req_u64("revision")? != rev {
                return Err("bot.run.updated payload does not match entity binding");
            }
            let _ = (
                req_id("turn_id")?,
                req_id("bot_principal_id")?,
                req_str("status")?,
            );
            if req_u64("execution_generation")? < 1 {
                return Err("bot.run.updated execution_generation must be >= 1");
            }
            Ok(None)
        }
        "handoff.created" => {
            if req_id("handoff_id")? != entity_id.as_str() {
                return Err("handoff.created payload does not match entity binding");
            }
            let _ = (
                req_id("turn_id")?,
                req_id("requester_principal_id")?,
                req_id("target_principal_id")?,
                req_id("parent_run_id")?,
                req_id("originating_message_id")?,
                req_str("status")?,
            );
            if req_u64("hop_depth")? < 1 {
                return Err("handoff.created hop_depth must be >= 1");
            }
            Ok(None)
        }
        "pin.updated" => {
            if req_id("pin_id")? != entity_id.as_str() || req_u64("revision")? != rev {
                return Err("pin.updated payload does not match entity binding");
            }
            let _ = (
                req_str("scope")?,
                req_str("target_kind")?,
                req_id("target_id")?,
                req_str("action")?,
            );
            Ok(None)
        }
        "read.state.updated" => {
            let pid = req_id("principal_id")?;
            if (entity_id.as_str() != pid && entity_id.as_str() != room_id.as_str())
                || req_u64("revision")? != rev
            {
                return Err("read.state.updated payload does not match entity binding");
            }
            let _ = (
                req_u64("last_read_seq")?,
                req_u64("unread_replies")?,
                req_u64("unread_mentions")?,
                req_u64("unread_approvals")?,
            );
            if entity_id.as_str() != pid {
                return Ok(Some(
                    ResourceId::parse(pid)
                        .map_err(|_| "invalid read.state.updated principal_id")?,
                ));
            }
            Ok(None)
        }
        _ => Err("undeclared room event type"),
    }
}

fn valid_contract_identifier(value: &str) -> bool {
    let Some((prefix, suffix)) = value.split_once('_') else {
        return false;
    };
    !prefix.is_empty()
        && prefix
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && prefix
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_lowercase)
        && !suffix.is_empty()
        && suffix.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
        && suffix
            .as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

fn validate_utc_timestamp(value: &str) -> Result<(), EventStoreError> {
    if !crate::tx::has_canonical_utc_timestamp_shape(value) {
        return Err(EventStoreError::CorruptData(
            "event timestamp is not canonical UTC",
        ));
    }
    let timestamp = DateTime::parse_from_rfc3339(value)
        .map_err(|_| EventStoreError::CorruptData("invalid event timestamp"))?;
    if timestamp.offset().local_minus_utc() == 0 {
        Ok(())
    } else {
        Err(EventStoreError::CorruptData("event timestamp is not UTC"))
    }
}
