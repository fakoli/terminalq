//! Authorized, room-scoped reads from the committed durable event log.

use chrono::DateTime;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::fmt;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, Revision};
use terminalq_domain::room::{ResourceId, RoomId};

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
}

impl ReplayWindow {
    pub const fn latest_sequence(self) -> i64 {
        self.latest_sequence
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
        let room_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rooms WHERE id = ?)")
                .bind(room_id.as_str())
                .fetch_one(&self.pool)
                .await?;
        if !room_exists {
            return Err(EventStoreError::RoomNotFound);
        }
        let authorized: bool = sqlx::query_scalar(
            "SELECT EXISTS( \
                 SELECT 1 FROM room_members WHERE room_id = ? AND principal_id = ? \
             )",
        )
        .bind(room_id.as_str())
        .bind(principal_id.as_str())
        .fetch_one(&self.pool)
        .await?;
        if authorized {
            Ok(())
        } else {
            Err(EventStoreError::Unauthorized)
        }
    }

    /// Opens an authorized, transactionally consistent replay window.
    pub async fn replay(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        after_sequence: Option<ReplayCursor>,
        limits: ReplayLimits,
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

        let room_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rooms WHERE id = ?)")
                .bind(room_id.as_str())
                .fetch_one(&mut *transaction)
                .await?;
        if !room_exists {
            return Err(EventStoreError::RoomNotFound);
        }
        let authorized: bool = sqlx::query_scalar(
            "SELECT EXISTS( \
                 SELECT 1 FROM room_members WHERE room_id = ? AND principal_id = ? \
             )",
        )
        .bind(room_id.as_str())
        .bind(principal_id.as_str())
        .fetch_one(&mut *transaction)
        .await?;
        if !authorized {
            return Err(EventStoreError::Unauthorized);
        }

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

        let earliest_sequence: Option<i64> =
            sqlx::query_scalar("SELECT MIN(room_sequence) FROM durable_events WHERE room_id = ?")
                .bind(room_id.as_str())
                .fetch_one(&mut *transaction)
                .await?;

        if cursor < latest_sequence {
            let Some(earliest_sequence) = earliest_sequence else {
                return Ok(ReplayDecision::Reset {
                    reason: ReplayReset::ReplayExpired,
                    latest_sequence,
                });
            };
            let expected_first = cursor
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
        Ok(ReplayDecision::Events(ReplayWindow { latest_sequence }))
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
        let event_cap =
            i64::try_from(limits.event_cap).map_err(|_| EventStoreError::InvalidCursor)?;
        let byte_cap =
            i64::try_from(limits.byte_cap).map_err(|_| EventStoreError::InvalidCursor)?;
        if event_cap < 1 || byte_cap < 1 || after_sequence < 0 || through_sequence < after_sequence
        {
            return Err(EventStoreError::InvalidCursor);
        }

        let mut transaction = self.pool.begin().await?;
        let room_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rooms WHERE id = ?)")
                .bind(room_id.as_str())
                .fetch_one(&mut *transaction)
                .await?;
        if !room_exists {
            return Err(EventStoreError::RoomNotFound);
        }
        let authorized: bool = sqlx::query_scalar(
            "SELECT EXISTS( \
                 SELECT 1 FROM room_members WHERE room_id = ? AND principal_id = ? \
             )",
        )
        .bind(room_id.as_str())
        .bind(principal_id.as_str())
        .fetch_one(&mut *transaction)
        .await?;
        if !authorized {
            return Err(EventStoreError::Unauthorized);
        }
        if after_sequence == through_sequence {
            transaction.commit().await?;
            return Ok(ReplayPageDecision::Events(ReplayPage {
                events: Vec::new(),
            }));
        }

        let expected_first = after_sequence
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
        .bind(after_sequence)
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

        let rows: Vec<(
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
        )> = sqlx::query_as(
            "SELECT event_id, room_id, room_sequence, event_type, entity_id, \
                    entity_revision, cause_kind, actor_principal_id, occurred_at, payload_json \
             FROM durable_events \
             WHERE room_id = ? AND room_sequence > ? AND room_sequence <= ? \
             ORDER BY room_sequence ASC",
        )
        .bind(room_id.as_str())
        .bind(after_sequence)
        .bind(page_end)
        .fetch_all(&mut *transaction)
        .await?;
        transaction.commit().await?;

        let expected_count = usize::try_from(page_end - after_sequence)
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
        let rows: Vec<(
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
        )> = sqlx::query_as(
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
        let rows: Vec<(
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
        )> = sqlx::query_as(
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

#[allow(clippy::type_complexity)]
fn decode_event(
    row: (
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
    ),
) -> Result<DurableEvent, EventStoreError> {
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
    if !matches!(
        event_type.as_str(),
        "submission.filing" | "contribution.created" | "artifact.published"
    ) {
        return Err(EventStoreError::CorruptData("undeclared event type"));
    }
    if !matches!(cause_kind.as_str(), "submission" | "mutation" | "system") {
        return Err(EventStoreError::CorruptData("invalid event cause kind"));
    }
    validate_utc_timestamp(&occurred_at)?;
    let payload: Value = serde_json::from_str(&payload_json)
        .map_err(|_| EventStoreError::CorruptData("invalid durable event payload"))?;
    if !payload.is_object() {
        return Err(EventStoreError::CorruptData(
            "durable event payload is not an object",
        ));
    }
    Ok(DurableEvent {
        event_id: EventId::parse(event_id)
            .map_err(|_| EventStoreError::CorruptData("invalid event id"))?,
        room_id: RoomId::parse(room_id)
            .map_err(|_| EventStoreError::CorruptData("invalid room id"))?,
        room_sequence,
        event_type,
        entity_id: ResourceId::parse(entity_id)
            .map_err(|_| EventStoreError::CorruptData("invalid entity id"))?,
        entity_revision: Revision::from_i64(entity_revision)
            .map_err(|_| EventStoreError::CorruptData("invalid entity revision"))?,
        cause_kind,
        actor_principal_id: actor_principal_id
            .map(PrincipalId::parse)
            .transpose()
            .map_err(|_| EventStoreError::CorruptData("invalid actor principal id"))?,
        occurred_at,
        payload_json,
    })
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
    if !value.ends_with('Z') {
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
