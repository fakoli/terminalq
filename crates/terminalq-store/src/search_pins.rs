//! Authorized SQLite FTS5 room search and personal or owner-curated shared
//! room pins (`terminalq-02-rooms:T209`, D009, D010).
//!
//! All search queries enforce active room membership, temporary-room expiry,
//! and each caller's `history_visible_from_seq` strictly inside SQL so zero
//! restricted snippets or counts can leak. Personal pins remain private to
//! their creator; shared room pins require room-owner authority and commit
//! durable `pin.updated` events atomically inside `BEGIN IMMEDIATE`
//! transactions.

#![forbid(unsafe_code)]

use crate::idempotency::{NewIdempotencyRecord, RequestFingerprint, insert_record, load_record};
use crate::room_lifecycle::{RoomConflictCode, RoomValidationError, is_contract_identifier};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool, Transaction};
use std::fmt;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{RoomKind, RoomStatus};

/// Default maximum number of search hits returned per page.
pub const DEFAULT_SEARCH_LIMIT: u32 = 25;

/// Hard upper bound on search hits returned per page (`1..=100`).
pub const MAX_SEARCH_LIMIT: u32 = 100;

/// Maximum Unicode scalar values accepted in a room search query `q`.
pub const MAX_SEARCH_QUERY_CHARS: usize = 200;

/// Maximum Unicode scalar values accepted in a `bot_name` filter.
pub const MAX_BOT_NAME_FILTER_CHARS: usize = 120;

/// Maximum Unicode scalar values accepted in an optional pin `label`.
pub const MAX_PIN_LABEL_CHARS: usize = 120;

/// Maximum Unicode scalar values returned in a search hit snippet.
pub const MAX_SNIPPET_CHARS: usize = 240;

const OP_ROOM_PIN_CREATE: &str = "roomPinCreate";
const EVENT_PIN_UPDATED: &str = "pin.updated";
const SEARCH_CURSOR_PREFIX: &str = "v1:";

/// Search document kind matching `room_search_documents.kind` and `RoomSearchHit.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchDocumentKind {
    Message,
    Artifact,
}

impl SearchDocumentKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Artifact => "artifact",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "message" => Some(Self::Message),
            "artifact" => Some(Self::Artifact),
            _ => None,
        }
    }
}

/// Pin visibility scope matching `room_pins.scope` and `RoomPinScope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomPinScope {
    Personal,
    Room,
}

impl RoomPinScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Room => "room",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "personal" => Some(Self::Personal),
            "room" => Some(Self::Room),
            _ => None,
        }
    }
}

/// Pinned entity target kind matching `room_pins.target_kind` and `RoomPin.target_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomPinTargetKind {
    Contribution,
    Artifact,
}

impl RoomPinTargetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Contribution => "contribution",
            Self::Artifact => "artifact",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "contribution" => Some(Self::Contribution),
            "artifact" => Some(Self::Artifact),
            _ => None,
        }
    }
}

/// Wire-compatible search hit matching `components.schemas.RoomSearchHit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomSearchHitRecord {
    pub hit_id: String,
    pub kind: String,
    pub entity_id: String,
    pub room_seq: u64,
    pub title: String,
    pub snippet: String,
    pub author_principal_id: Option<String>,
    pub author_display_name: Option<String>,
    pub created_at: String,
}

/// Wire-compatible search result matching `components.schemas.RoomSearchResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomSearchResultRecord {
    pub room_id: String,
    pub query: String,
    pub history_visible_from_seq: u64,
    pub total_hits: u64,
    pub hits: Vec<RoomSearchHitRecord>,
    pub next_cursor: Option<String>,
}

/// Wire-compatible pin record matching `components.schemas.RoomPin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomPinRecord {
    pub pin_id: String,
    pub room_id: String,
    pub scope: String,
    pub target_kind: String,
    pub target_id: String,
    pub target_seq: u64,
    pub revision: u64,
    pub label: Option<String>,
    pub created_by_principal_id: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_pill: Option<String>,
}

fn has_pinned_prefix(label: &str) -> bool {
    let bytes = label.as_bytes();
    if bytes.len() < 6 || !bytes[..6].eq_ignore_ascii_case(b"PINNED") {
        return false;
    }
    match label[6..].chars().next() {
        None => true,
        Some(ch) => ch.is_whitespace() || matches!(ch, '·' | ':' | '-'),
    }
}

/// Formats a concise server-authored channel header pill label for a pin
/// matching `RoomPin.summary_pill` (`maxLength: 120`).
pub fn format_pin_summary_pill(label: Option<&str>, target_kind: &str, target_id: &str) -> String {
    let raw = match label.map(str::trim).filter(|s| !s.is_empty()) {
        Some(lbl) => {
            if has_pinned_prefix(lbl) {
                lbl.to_owned()
            } else {
                format!("PINNED · {lbl}")
            }
        }
        None => format!("PINNED · {target_kind} {target_id}"),
    };
    if raw.chars().count() <= 120 {
        raw
    } else {
        let mut truncated: String = raw.chars().take(119).collect();
        truncated.push('…');
        truncated
    }
}

/// Wire-compatible pin list matching `components.schemas.RoomPinList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomPinListRecord {
    pub room_id: String,
    pub history_visible_from_seq: u64,
    pub personal_pins: Vec<RoomPinRecord>,
    pub room_pins: Vec<RoomPinRecord>,
}

/// Wire-compatible pin deletion receipt matching `components.schemas.RoomPinDeleteResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomPinDeleteResultRecord {
    pub pin_id: String,
    pub room_id: String,
    pub scope: String,
    pub removed: bool,
    pub revision: u64,
    pub room_revision: u64,
}

/// Command to index or update a room message or artifact document in FTS5.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexSearchDocumentCommand {
    pub room_id: RoomId,
    pub kind: SearchDocumentKind,
    pub entity_id: String,
    pub room_seq: u64,
    pub author_principal_id: Option<PrincipalId>,
    pub author_display_name: String,
    pub title: String,
    pub body: String,
    pub created_at: String,
}

/// Authorized history-bounded FTS5 search query parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomSearchQuery {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub query: String,
    pub bot_name: Option<String>,
    pub from_utc: Option<String>,
    pub to_utc: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
    pub now: String,
}

/// Authorized pin list query parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListPinsQuery {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub now: String,
}

/// Command to create a personal or owner-curated shared room pin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatePinCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub scope: RoomPinScope,
    pub target_kind: RoomPinTargetKind,
    pub target_id: String,
    pub label: Option<String>,
    pub idempotency_key: Option<IdempotencyKey>,
    pub now: String,
}

/// Command to delete a personal or owner-curated shared room pin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletePinCommand {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub pin_id: String,
    pub now: String,
}

/// Controlled failures returned by [`SearchPinsStore`].
#[derive(Debug)]
pub enum SearchPinsError {
    Validation(Vec<RoomValidationError>),
    Conflict { code: RoomConflictCode },
    Forbidden,
    RoomNotFound,
    NotFound,
    RoomExpired,
    Storage(sqlx::Error),
    CorruptData(&'static str),
}

impl fmt::Display for SearchPinsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errors) => {
                write!(
                    f,
                    "search/pins validation failed ({} error(s))",
                    errors.len()
                )
            }
            Self::Conflict { code } => write!(f, "search/pins conflict: {}", code.as_str()),
            Self::Forbidden => f.write_str("principal is not permitted to perform this operation"),
            Self::RoomNotFound => f.write_str("room does not exist"),
            Self::NotFound => f.write_str("requested resource does not exist"),
            Self::RoomExpired => f.write_str("temporary room has expired"),
            Self::Storage(error) => write!(f, "search/pins storage error: {error}"),
            Self::CorruptData(detail) => write!(f, "corrupt search/pins state: {detail}"),
        }
    }
}

impl std::error::Error for SearchPinsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for SearchPinsError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

/// Durable SQLite store for authorized FTS5 room search and personal/room pins.
#[derive(Debug, Clone)]
pub struct SearchPinsStore {
    pool: SqlitePool,
}

impl SearchPinsStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Indexes or updates a room message or artifact document in
    /// `room_search_documents`, firing the FTS5 synchronization triggers.
    pub async fn index_document(
        &self,
        command: IndexSearchDocumentCommand,
    ) -> Result<String, SearchPinsError> {
        if !is_contract_identifier(&command.entity_id) {
            return Err(validation_error(
                "entity_id",
                "invalid_identifier",
                "Entity identifier must match the contract identifier pattern.",
            ));
        }
        if command.room_seq == 0 {
            return Err(validation_error(
                "room_seq",
                "out_of_range",
                "Document room sequence must be at least 1.",
            ));
        }
        let room_seq_i64 = i64::try_from(command.room_seq)
            .map_err(|_| validation_error("room_seq", "out_of_range", "Room sequence overflow."))?;
        let created_at = normalize_utc_timestamp(&command.created_at, "created_at")?;

        let mut tx = begin_immediate(&self.pool).await?;
        let existing: Option<(i64, String)> = sqlx::query_as(
            "SELECT doc_id, hit_id FROM room_search_documents \
             WHERE room_id = ? AND kind = ? AND entity_id = ?",
        )
        .bind(command.room_id.as_str())
        .bind(command.kind.as_str())
        .bind(&command.entity_id)
        .fetch_optional(&mut *tx)
        .await?;

        let hit_id = if let Some((doc_id, existing_hit_id)) = existing {
            sqlx::query(
                "UPDATE room_search_documents \
                 SET room_seq = ?, author_principal_id = ?, author_display_name = ?, \
                     title = ?, body = ?, created_at = ? \
                 WHERE doc_id = ?",
            )
            .bind(room_seq_i64)
            .bind(
                command
                    .author_principal_id
                    .as_ref()
                    .map(PrincipalId::as_str),
            )
            .bind(&command.author_display_name)
            .bind(&command.title)
            .bind(&command.body)
            .bind(&created_at)
            .bind(doc_id)
            .execute(&mut *tx)
            .await?;
            existing_hit_id
        } else {
            let derived = derive_hit_id(&command.room_id, command.kind, &command.entity_id);
            sqlx::query(
                "INSERT INTO room_search_documents ( \
                     hit_id, room_id, kind, entity_id, room_seq, author_principal_id, \
                     author_display_name, title, body, created_at \
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&derived)
            .bind(command.room_id.as_str())
            .bind(command.kind.as_str())
            .bind(&command.entity_id)
            .bind(room_seq_i64)
            .bind(
                command
                    .author_principal_id
                    .as_ref()
                    .map(PrincipalId::as_str),
            )
            .bind(&command.author_display_name)
            .bind(&command.title)
            .bind(&command.body)
            .bind(&created_at)
            .execute(&mut *tx)
            .await?;
            derived
        };

        tx.commit().await?;
        Ok(hit_id)
    }

    /// Executes an authorized, history-bounded FTS5 search over room messages,
    /// artifact titles/body, and bot attribution in deterministic order.
    pub async fn search_room(
        &self,
        query: RoomSearchQuery,
    ) -> Result<RoomSearchResultRecord, SearchPinsError> {
        let trimmed_q = query.query.trim();
        let q_chars = trimmed_q.chars().count();
        if q_chars == 0 || q_chars > MAX_SEARCH_QUERY_CHARS {
            return Err(validation_error(
                "q",
                "invalid_length",
                "Search query must be non-blank and at most 200 characters.",
            ));
        }

        let bot_filter = match query.bot_name.as_deref() {
            Some(raw) => {
                let trimmed = raw.trim();
                let chars = trimmed.chars().count();
                if chars == 0 || chars > MAX_BOT_NAME_FILTER_CHARS {
                    return Err(validation_error(
                        "bot_name",
                        "invalid_length",
                        "Bot name filter must be non-blank and at most 120 characters.",
                    ));
                }
                let normalized = trimmed.trim_start_matches('@').to_ascii_lowercase();
                if normalized.is_empty() {
                    return Err(validation_error(
                        "bot_name",
                        "invalid_length",
                        "Bot name filter must contain at least one non-prefix character.",
                    ));
                }
                Some(normalized)
            }
            None => None,
        };

        let from_utc_norm = match query.from_utc.as_deref() {
            Some(ts) => Some(parse_and_normalize_filter_utc(ts, "from_utc")?),
            None => None,
        };
        let to_utc_norm = match query.to_utc.as_deref() {
            Some(ts) => Some(parse_and_normalize_filter_utc(ts, "to_utc")?),
            None => None,
        };
        if let (Some((from_dt, _)), Some((to_dt, _))) = (&from_utc_norm, &to_utc_norm) {
            if from_dt > to_dt {
                return Err(validation_error(
                    "from_utc",
                    "invalid_range",
                    "from_utc must not be later than to_utc.",
                ));
            }
        }

        let limit = match query.limit {
            Some(n) if (1..=MAX_SEARCH_LIMIT).contains(&n) => n,
            Some(_) => {
                return Err(validation_error(
                    "limit",
                    "out_of_range",
                    "Search limit must be between 1 and 100.",
                ));
            }
            None => DEFAULT_SEARCH_LIMIT,
        };

        let cursor_key = match query.cursor.as_deref() {
            Some(raw) => Some(parse_search_cursor(raw)?),
            None => None,
        };

        let now_epoch = parse_utc_epoch_secs(&query.now, "now")?;

        let mut conn = self.pool.acquire().await?;
        let auth = authorize_active_member_for_read(
            &mut conn,
            &query.room_id,
            &query.actor_principal_id,
            now_epoch,
        )
        .await?;

        let Some(fts_expr) = build_fts5_match_expression(trimmed_q) else {
            return Ok(RoomSearchResultRecord {
                room_id: query.room_id.as_str().to_owned(),
                query: trimmed_q.to_owned(),
                history_visible_from_seq: auth.history_visible_from_seq,
                total_hits: 0,
                hits: Vec::new(),
                next_cursor: None,
            });
        };

        let visible_from_i64 = i64::try_from(auth.history_visible_from_seq)
            .map_err(|_| SearchPinsError::CorruptData("history_visible_from_seq overflow"))?;
        let from_sql = from_utc_norm.as_ref().map(|(_, s)| s.as_str());
        let to_sql = to_utc_norm.as_ref().map(|(_, s)| s.as_str());

        let total_hits_i64: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) \
             FROM room_search_fts AS f \
             JOIN room_search_documents AS d ON d.doc_id = f.rowid \
             LEFT JOIN principals AS p ON p.id = d.author_principal_id \
             LEFT JOIN room_member_details AS rmd \
               ON rmd.room_id = d.room_id AND rmd.principal_id = d.author_principal_id \
             WHERE room_search_fts MATCH ? \
               AND d.room_id = ? \
               AND d.room_seq >= ? \
               AND (? IS NULL OR ( \
                     p.kind = 'bot' AND ( \
                       LOWER(d.author_display_name) = ? \
                       OR LOWER(p.display_name) = ? \
                       OR LTRIM(LOWER(COALESCE(rmd.handle, '')), '@') = ? \
                       OR LOWER(p.id) = ? \
                     ) \
                   )) \
               AND (? IS NULL OR strftime('%Y-%m-%dT%H:%M:%fZ', d.created_at) >= ?) \
               AND (? IS NULL OR strftime('%Y-%m-%dT%H:%M:%fZ', d.created_at) <= ?)",
        )
        .bind(&fts_expr)
        .bind(query.room_id.as_str())
        .bind(visible_from_i64)
        .bind(bot_filter.as_deref())
        .bind(bot_filter.as_deref())
        .bind(bot_filter.as_deref())
        .bind(bot_filter.as_deref())
        .bind(bot_filter.as_deref())
        .bind(from_sql)
        .bind(from_sql)
        .bind(to_sql)
        .bind(to_sql)
        .fetch_one(&mut *conn)
        .await?;

        let total_hits = non_neg_u64(total_hits_i64, "negative search hit count")?;
        let fetch_limit = i64::from(limit) + 1;

        let (cursor_seq, cursor_doc_id) = match cursor_key {
            Some((seq, doc_id)) => (Some(seq), Some(doc_id)),
            None => (None, None),
        };

        let rows: Vec<SearchHitRow> = sqlx::query_as(
            "SELECT d.doc_id, d.hit_id, d.kind, d.entity_id, d.room_seq, d.title, \
                    snippet(room_search_fts, -1, '', '', '...', 24) AS snippet_text, \
                    d.body, d.author_principal_id, d.author_display_name, d.created_at \
             FROM room_search_fts AS f \
             JOIN room_search_documents AS d ON d.doc_id = f.rowid \
             LEFT JOIN principals AS p ON p.id = d.author_principal_id \
             LEFT JOIN room_member_details AS rmd \
               ON rmd.room_id = d.room_id AND rmd.principal_id = d.author_principal_id \
             WHERE room_search_fts MATCH ? \
               AND d.room_id = ? \
               AND d.room_seq >= ? \
               AND (? IS NULL OR ( \
                     p.kind = 'bot' AND ( \
                       LOWER(d.author_display_name) = ? \
                       OR LOWER(p.display_name) = ? \
                       OR LTRIM(LOWER(COALESCE(rmd.handle, '')), '@') = ? \
                       OR LOWER(p.id) = ? \
                     ) \
                   )) \
               AND (? IS NULL OR strftime('%Y-%m-%dT%H:%M:%fZ', d.created_at) >= ?) \
               AND (? IS NULL OR strftime('%Y-%m-%dT%H:%M:%fZ', d.created_at) <= ?) \
               AND (? IS NULL OR d.room_seq < ? OR (d.room_seq = ? AND d.doc_id < ?)) \
             ORDER BY d.room_seq DESC, d.doc_id DESC \
             LIMIT ?",
        )
        .bind(&fts_expr)
        .bind(query.room_id.as_str())
        .bind(visible_from_i64)
        .bind(bot_filter.as_deref())
        .bind(bot_filter.as_deref())
        .bind(bot_filter.as_deref())
        .bind(bot_filter.as_deref())
        .bind(bot_filter.as_deref())
        .bind(from_sql)
        .bind(from_sql)
        .bind(to_sql)
        .bind(to_sql)
        .bind(cursor_seq)
        .bind(cursor_seq)
        .bind(cursor_seq)
        .bind(cursor_doc_id)
        .bind(fetch_limit)
        .fetch_all(&mut *conn)
        .await?;

        let has_more = rows.len() > limit as usize;
        let page_rows = if has_more {
            &rows[..limit as usize]
        } else {
            &rows[..]
        };

        let next_cursor = if has_more {
            page_rows
                .last()
                .map(|last| format!("{SEARCH_CURSOR_PREFIX}{}:{}", last.room_seq, last.doc_id))
        } else {
            None
        };

        let mut hits = Vec::with_capacity(page_rows.len());
        for row in page_rows {
            let room_seq = non_neg_u64(row.room_seq, "negative search hit room_seq")?;
            let raw_snippet = row
                .snippet_text
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    if !row.body.trim().is_empty() {
                        row.body.as_str()
                    } else {
                        row.title.as_str()
                    }
                });
            let snippet = truncate_chars(raw_snippet.trim(), MAX_SNIPPET_CHARS);
            let author_display_name = if row.author_display_name.trim().is_empty() {
                None
            } else {
                Some(row.author_display_name.clone())
            };
            hits.push(RoomSearchHitRecord {
                hit_id: row.hit_id.clone(),
                kind: row.kind.clone(),
                entity_id: row.entity_id.clone(),
                room_seq,
                title: row.title.clone(),
                snippet,
                author_principal_id: row.author_principal_id.clone(),
                author_display_name,
                created_at: row.created_at.clone(),
            });
        }

        Ok(RoomSearchResultRecord {
            room_id: query.room_id.as_str().to_owned(),
            query: trimmed_q.to_owned(),
            history_visible_from_seq: auth.history_visible_from_seq,
            total_hits,
            hits,
            next_cursor,
        })
    }

    /// Lists visible room and personal pins for snapshot enrichment, returning an
    /// empty list only when the SQLite database predates the pins/room-settings
    /// schema or the legacy seeded room has no `room_settings`/`room_member_details`
    /// metadata rows yet. Real authorization, room-expiry, corruption, and SQLite
    /// storage errors are propagated faithfully.
    pub async fn list_visible_pins_for_snapshot(
        &self,
        query: ListPinsQuery,
    ) -> Result<Vec<RoomPinRecord>, SearchPinsError> {
        let mut conn = self.pool.acquire().await?;
        let table_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema \
             WHERE type = 'table' AND name IN ('room_pins', 'room_settings', 'room_member_details')",
        )
        .fetch_one(&mut *conn)
        .await?;
        if table_count < 3 {
            return Ok(Vec::new());
        }

        let has_settings: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM room_settings WHERE room_id = ?)")
                .bind(query.room_id.as_str())
                .fetch_one(&mut *conn)
                .await?;
        if !has_settings {
            return Ok(Vec::new());
        }

        let has_member_detail: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM room_member_details WHERE room_id = ? AND principal_id = ?)",
        )
        .bind(query.room_id.as_str())
        .bind(query.actor_principal_id.as_str())
        .fetch_one(&mut *conn)
        .await?;
        if !has_member_detail {
            return Ok(Vec::new());
        }
        drop(conn);

        let list = self.list_pins(query).await?;
        let mut pins = list.room_pins;
        pins.extend(list.personal_pins);
        Ok(pins)
    }

    /// Lists the caller's personal pins and shared room pins, omitting any
    /// pinned reference below the caller's `history_visible_from_seq`.
    pub async fn list_pins(
        &self,
        query: ListPinsQuery,
    ) -> Result<RoomPinListRecord, SearchPinsError> {
        let now_epoch = parse_utc_epoch_secs(&query.now, "now")?;
        let mut conn = self.pool.acquire().await?;
        let auth = authorize_active_member_for_read(
            &mut conn,
            &query.room_id,
            &query.actor_principal_id,
            now_epoch,
        )
        .await?;

        let visible_from_i64 = i64::try_from(auth.history_visible_from_seq)
            .map_err(|_| SearchPinsError::CorruptData("history_visible_from_seq overflow"))?;

        let personal_rows: Vec<PinRow> = sqlx::query_as(
            "SELECT pin_id, room_id, scope, owner_principal_id, target_kind, target_id, \
                    target_seq, revision, label, created_by_principal_id, created_at \
             FROM room_pins \
             WHERE room_id = ? AND scope = 'personal' AND owner_principal_id = ? \
               AND target_seq >= ? \
             ORDER BY target_seq DESC, pin_id ASC",
        )
        .bind(query.room_id.as_str())
        .bind(query.actor_principal_id.as_str())
        .bind(visible_from_i64)
        .fetch_all(&mut *conn)
        .await?;

        let room_rows: Vec<PinRow> = sqlx::query_as(
            "SELECT pin_id, room_id, scope, owner_principal_id, target_kind, target_id, \
                    target_seq, revision, label, created_by_principal_id, created_at \
             FROM room_pins \
             WHERE room_id = ? AND scope = 'room' AND target_seq >= ? \
             ORDER BY target_seq DESC, pin_id ASC",
        )
        .bind(query.room_id.as_str())
        .bind(visible_from_i64)
        .fetch_all(&mut *conn)
        .await?;

        let personal_pins = personal_rows
            .into_iter()
            .map(pin_row_to_record)
            .collect::<Result<Vec<_>, _>>()?;
        let room_pins = room_rows
            .into_iter()
            .map(pin_row_to_record)
            .collect::<Result<Vec<_>, _>>()?;

        Ok(RoomPinListRecord {
            room_id: query.room_id.as_str().to_owned(),
            history_visible_from_seq: auth.history_visible_from_seq,
            personal_pins,
            room_pins,
        })
    }

    /// Creates (or updates the label of) a personal user pin or an
    /// owner-curated shared room pin. Shared room pins commit durable
    /// `pin.updated` events atomically in the same SQLite transaction.
    pub async fn create_pin(
        &self,
        command: CreatePinCommand,
    ) -> Result<RoomPinRecord, SearchPinsError> {
        if !is_contract_identifier(&command.target_id) {
            return Err(validation_error(
                "target_id",
                "invalid_identifier",
                "Target identifier must match the contract identifier pattern.",
            ));
        }
        let normalized_label = validate_optional_pin_label(command.label)?;
        let now_str = normalize_utc_timestamp(&command.now, "now")?;
        let now_epoch = parse_utc_epoch_secs(&now_str, "now")?;

        let mut tx = begin_immediate(&self.pool).await?;
        let auth = authorize_active_member_for_pin_mutation(
            &mut tx,
            &command.room_id,
            &command.actor_principal_id,
            command.scope,
            now_epoch,
        )
        .await?;

        let fingerprint = fingerprint_create_pin(
            &command.room_id,
            command.scope,
            command.target_kind,
            &command.target_id,
            normalized_label.as_deref(),
        );

        if let Some(key) = command.idempotency_key.as_ref() {
            if let Some(existing) = load_record(
                &mut tx,
                &command.actor_principal_id,
                OP_ROOM_PIN_CREATE,
                key,
            )
            .await?
            {
                if existing.room_id != command.room_id.as_str()
                    || existing.request_fingerprint.as_slice() != fingerprint.as_bytes()
                {
                    return Err(SearchPinsError::Conflict {
                        code: RoomConflictCode::ConflictingIdempotencyKey,
                    });
                }
                let raw_json =
                    load_receipt_json(&mut tx, &command.room_id, &existing.resource_id).await?;
                let receipt_json = raw_json.ok_or(SearchPinsError::CorruptData(
                    "missing idempotency receipt for roomPinCreate",
                ))?;
                let record: RoomPinRecord = serde_json::from_str(&receipt_json).map_err(|_| {
                    SearchPinsError::CorruptData("corrupt roomPinCreate idempotency receipt")
                })?;
                tx.commit().await?;
                return Ok(record);
            }
        }

        let target_seq = resolve_pin_target_seq_tx(
            &mut tx,
            &command.room_id,
            command.target_kind,
            &command.target_id,
        )
        .await?;
        if target_seq < auth.history_visible_from_seq {
            return Err(SearchPinsError::Forbidden);
        }
        let target_seq_i64 = i64::try_from(target_seq)
            .map_err(|_| SearchPinsError::CorruptData("target_seq overflow"))?;

        let existing_pin: Option<PinRow> =
            match command.scope {
                RoomPinScope::Personal => sqlx::query_as(
                    "SELECT pin_id, room_id, scope, owner_principal_id, target_kind, target_id, \
                            target_seq, revision, label, created_by_principal_id, created_at \
                     FROM room_pins \
                     WHERE room_id = ? AND scope = 'personal' AND owner_principal_id = ? \
                       AND target_kind = ? AND target_id = ?",
                )
                .bind(command.room_id.as_str())
                .bind(command.actor_principal_id.as_str())
                .bind(command.target_kind.as_str())
                .bind(&command.target_id)
                .fetch_optional(&mut *tx)
                .await?,
                RoomPinScope::Room => sqlx::query_as(
                    "SELECT pin_id, room_id, scope, owner_principal_id, target_kind, target_id, \
                            target_seq, revision, label, created_by_principal_id, created_at \
                     FROM room_pins \
                     WHERE room_id = ? AND scope = 'room' \
                       AND target_kind = ? AND target_id = ?",
                )
                .bind(command.room_id.as_str())
                .bind(command.target_kind.as_str())
                .bind(&command.target_id)
                .fetch_optional(&mut *tx)
                .await?,
            };

        let (record, event_room_revision, event_seq) = if let Some(existing) = existing_pin {
            let next_revision = existing
                .revision
                .checked_add(1)
                .ok_or(SearchPinsError::CorruptData("pin revision overflow"))?;
            sqlx::query("UPDATE room_pins SET revision = ?, label = ? WHERE pin_id = ?")
                .bind(next_revision)
                .bind(normalized_label.as_deref())
                .bind(&existing.pin_id)
                .execute(&mut *tx)
                .await?;

            let (room_rev, seq) = if command.scope == RoomPinScope::Room {
                emit_shared_pin_updated_event_tx(
                    &mut tx,
                    &command.room_id,
                    &existing.pin_id,
                    command.target_kind,
                    &command.target_id,
                    "pinned",
                    next_revision,
                    &command.actor_principal_id,
                    &now_str,
                )
                .await?
            } else {
                current_room_head_tx(&mut tx, &command.room_id).await?
            };

            let summary_pill = Some(format_pin_summary_pill(
                normalized_label.as_deref(),
                &existing.target_kind,
                &existing.target_id,
            ));
            let updated = RoomPinRecord {
                pin_id: existing.pin_id,
                room_id: existing.room_id,
                scope: existing.scope,
                target_kind: existing.target_kind,
                target_id: existing.target_id,
                target_seq: non_neg_u64(existing.target_seq, "negative target_seq")?,
                revision: non_neg_u64(next_revision, "negative pin revision")?,
                label: normalized_label,
                created_by_principal_id: existing.created_by_principal_id,
                created_at: existing.created_at,
                summary_pill,
            };
            (updated, room_rev, seq)
        } else {
            let pin_id = allocate_unique_pin_id_tx(
                &mut tx,
                &command.room_id,
                command.scope,
                &command.actor_principal_id,
                command.target_kind,
                &command.target_id,
                &now_str,
            )
            .await?;
            let owner_col = match command.scope {
                RoomPinScope::Personal => Some(command.actor_principal_id.as_str()),
                RoomPinScope::Room => None,
            };
            sqlx::query(
                "INSERT INTO room_pins ( \
                     pin_id, room_id, scope, owner_principal_id, target_kind, target_id, \
                     target_seq, revision, label, created_by_principal_id, created_at \
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, 1, ?, ?, ?)",
            )
            .bind(&pin_id)
            .bind(command.room_id.as_str())
            .bind(command.scope.as_str())
            .bind(owner_col)
            .bind(command.target_kind.as_str())
            .bind(&command.target_id)
            .bind(target_seq_i64)
            .bind(normalized_label.as_deref())
            .bind(command.actor_principal_id.as_str())
            .bind(&now_str)
            .execute(&mut *tx)
            .await?;

            let (room_rev, seq) = if command.scope == RoomPinScope::Room {
                emit_shared_pin_updated_event_tx(
                    &mut tx,
                    &command.room_id,
                    &pin_id,
                    command.target_kind,
                    &command.target_id,
                    "pinned",
                    1,
                    &command.actor_principal_id,
                    &now_str,
                )
                .await?
            } else {
                current_room_head_tx(&mut tx, &command.room_id).await?
            };

            let summary_pill = Some(format_pin_summary_pill(
                normalized_label.as_deref(),
                command.target_kind.as_str(),
                &command.target_id,
            ));
            let created = RoomPinRecord {
                pin_id,
                room_id: command.room_id.as_str().to_owned(),
                scope: command.scope.as_str().to_owned(),
                target_kind: command.target_kind.as_str().to_owned(),
                target_id: command.target_id,
                target_seq,
                revision: 1,
                label: normalized_label,
                created_by_principal_id: command.actor_principal_id.as_str().to_owned(),
                created_at: now_str.clone(),
                summary_pill,
            };
            (created, room_rev, seq)
        };

        if let Some(key) = command.idempotency_key.as_ref() {
            let receipt_id = derive_receipt_id(&command.room_id, &command.actor_principal_id, key);
            let entity_rev = i64::try_from(record.revision).unwrap_or(1).max(1);
            store_receipt_and_idempotency(
                &mut tx,
                &command.room_id,
                &command.actor_principal_id,
                OP_ROOM_PIN_CREATE,
                key,
                &fingerprint,
                &receipt_id,
                &record,
                event_room_revision.max(1),
                entity_rev,
                event_seq.max(1),
                event_seq.max(1),
                &now_str,
            )
            .await?;
        }

        tx.commit().await?;
        Ok(record)
    }

    /// Deletes a personal pin (creator only) or a shared room pin (room owner
    /// only). Shared room pin removals commit durable `pin.updated` events
    /// atomically in the same SQLite transaction.
    pub async fn delete_pin(
        &self,
        command: DeletePinCommand,
    ) -> Result<RoomPinDeleteResultRecord, SearchPinsError> {
        if !is_contract_identifier(&command.pin_id) {
            return Err(validation_error(
                "pin_id",
                "invalid_identifier",
                "Pin identifier must match the contract identifier pattern.",
            ));
        }
        let now_str = normalize_utc_timestamp(&command.now, "now")?;
        let now_epoch = parse_utc_epoch_secs(&now_str, "now")?;

        let mut tx = begin_immediate(&self.pool).await?;

        let room = load_room_context_tx(&mut tx, &command.room_id).await?;
        let member =
            load_active_member_tx(&mut tx, &command.room_id, &command.actor_principal_id).await?;

        let pin: Option<PinRow> = sqlx::query_as(
            "SELECT pin_id, room_id, scope, owner_principal_id, target_kind, target_id, \
                    target_seq, revision, label, created_by_principal_id, created_at \
             FROM room_pins \
             WHERE room_id = ? AND pin_id = ?",
        )
        .bind(command.room_id.as_str())
        .bind(&command.pin_id)
        .fetch_optional(&mut *tx)
        .await?;

        let Some(pin) = pin else {
            return Err(SearchPinsError::NotFound);
        };

        let pin_scope = RoomPinScope::parse(&pin.scope)
            .ok_or(SearchPinsError::CorruptData("invalid room_pins.scope"))?;
        let target_kind = RoomPinTargetKind::parse(&pin.target_kind).ok_or(
            SearchPinsError::CorruptData("invalid room_pins.target_kind"),
        )?;

        match pin_scope {
            RoomPinScope::Personal => {
                if pin.owner_principal_id.as_deref() != Some(command.actor_principal_id.as_str()) {
                    // Never disclose existence of another principal's private pin.
                    return Err(SearchPinsError::NotFound);
                }
            }
            RoomPinScope::Room => {
                if !member.is_owner
                    || room.owner_principal_id != command.actor_principal_id.as_str()
                {
                    return Err(SearchPinsError::Forbidden);
                }
            }
        }

        let effective_status = effective_room_status(&room, now_epoch)?;
        match effective_status {
            RoomStatus::Expired => {
                return Err(SearchPinsError::Conflict {
                    code: RoomConflictCode::RoomExpired,
                });
            }
            RoomStatus::Archived => {
                return Err(SearchPinsError::Conflict {
                    code: RoomConflictCode::RoomReadOnly,
                });
            }
            RoomStatus::Active => {}
        }

        let deleted = sqlx::query("DELETE FROM room_pins WHERE room_id = ? AND pin_id = ?")
            .bind(command.room_id.as_str())
            .bind(&pin.pin_id)
            .execute(&mut *tx)
            .await?;
        if deleted.rows_affected() == 0 {
            return Err(SearchPinsError::NotFound);
        }

        let final_revision = pin
            .revision
            .checked_add(1)
            .ok_or(SearchPinsError::CorruptData("pin revision overflow"))?;

        let room_revision = if pin_scope == RoomPinScope::Room {
            let (rev, _seq) = emit_shared_pin_updated_event_tx(
                &mut tx,
                &command.room_id,
                &pin.pin_id,
                target_kind,
                &pin.target_id,
                "unpinned",
                final_revision,
                &command.actor_principal_id,
                &now_str,
            )
            .await?;
            rev
        } else {
            current_room_head_tx(&mut tx, &command.room_id).await?.0
        };

        tx.commit().await?;
        Ok(RoomPinDeleteResultRecord {
            pin_id: pin.pin_id,
            room_id: pin.room_id,
            scope: pin.scope,
            removed: true,
            revision: non_neg_u64(final_revision, "negative final pin revision")?,
            room_revision: non_neg_u64(room_revision, "negative room revision")?,
        })
    }
}

// ============================================================================
// Internal SQL rows, authorization & transaction helpers
// ============================================================================

#[derive(sqlx::FromRow)]
struct RoomContextRow {
    owner_principal_id: String,
    room_kind: String,
    room_status: String,
    expires_at: Option<String>,
}

struct RoomContext {
    owner_principal_id: String,
    room_kind: RoomKind,
    room_status: RoomStatus,
    expires_at: Option<String>,
}

struct ActiveMemberAuth {
    is_owner: bool,
    history_visible_from_seq: u64,
}

#[derive(sqlx::FromRow)]
struct SearchHitRow {
    doc_id: i64,
    hit_id: String,
    kind: String,
    entity_id: String,
    room_seq: i64,
    title: String,
    snippet_text: Option<String>,
    body: String,
    author_principal_id: Option<String>,
    author_display_name: String,
    created_at: String,
}

#[derive(sqlx::FromRow)]
struct PinRow {
    pin_id: String,
    room_id: String,
    scope: String,
    owner_principal_id: Option<String>,
    target_kind: String,
    target_id: String,
    target_seq: i64,
    revision: i64,
    label: Option<String>,
    created_by_principal_id: String,
    created_at: String,
}

fn pin_row_to_record(row: PinRow) -> Result<RoomPinRecord, SearchPinsError> {
    let summary_pill = Some(format_pin_summary_pill(
        row.label.as_deref(),
        &row.target_kind,
        &row.target_id,
    ));
    Ok(RoomPinRecord {
        pin_id: row.pin_id,
        room_id: row.room_id,
        scope: row.scope,
        target_kind: row.target_kind,
        target_id: row.target_id,
        target_seq: non_neg_u64(row.target_seq, "negative pin target_seq")?,
        revision: non_neg_u64(row.revision, "negative pin revision")?,
        label: row.label,
        created_by_principal_id: row.created_by_principal_id,
        created_at: row.created_at,
        summary_pill,
    })
}

async fn begin_immediate(pool: &SqlitePool) -> Result<Transaction<'_, sqlx::Sqlite>, sqlx::Error> {
    pool.begin_with("BEGIN IMMEDIATE").await
}

async fn load_room_context_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<RoomContext, SearchPinsError> {
    let row: Option<RoomContextRow> = sqlx::query_as(
        "SELECT r.owner_principal_id, rs.room_kind, rs.room_status, rs.expires_at \
         FROM rooms r \
         JOIN room_settings rs ON rs.room_id = r.id \
         WHERE r.id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(conn)
    .await?;

    let Some(row) = row else {
        return Err(SearchPinsError::RoomNotFound);
    };

    let room_kind = match row.room_kind.as_str() {
        "persistent" => RoomKind::Persistent,
        "temporary" => RoomKind::Temporary,
        _ => return Err(SearchPinsError::CorruptData("invalid room_kind")),
    };
    let room_status = match row.room_status.as_str() {
        "active" => RoomStatus::Active,
        "archived" => RoomStatus::Archived,
        "expired" => RoomStatus::Expired,
        _ => return Err(SearchPinsError::CorruptData("invalid room_status")),
    };

    Ok(RoomContext {
        owner_principal_id: row.owner_principal_id,
        room_kind,
        room_status,
        expires_at: row.expires_at,
    })
}

fn effective_room_status(
    room: &RoomContext,
    now_epoch: u64,
) -> Result<RoomStatus, SearchPinsError> {
    if room.room_status == RoomStatus::Expired {
        return Ok(RoomStatus::Expired);
    }
    if room.room_kind == RoomKind::Temporary {
        if let Some(expires_at) = room.expires_at.as_deref() {
            let expires_epoch = parse_utc_epoch_secs(expires_at, "expires_at")
                .map_err(|_| SearchPinsError::CorruptData("invalid room expires_at"))?;
            if now_epoch >= expires_epoch {
                return Ok(RoomStatus::Expired);
            }
        }
    }
    Ok(room.room_status)
}

async fn load_active_member_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
) -> Result<ActiveMemberAuth, SearchPinsError> {
    let row: Option<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT rmd.room_role, rmd.status, rmd.history_visible_from_seq, \
                CASE WHEN rm.principal_id IS NOT NULL THEN 1 ELSE 0 END AS in_room_members \
         FROM room_member_details rmd \
         LEFT JOIN room_members rm \
           ON rm.room_id = rmd.room_id AND rm.principal_id = rmd.principal_id \
         WHERE rmd.room_id = ? AND rmd.principal_id = ?",
    )
    .bind(room_id.as_str())
    .bind(actor_principal_id.as_str())
    .fetch_optional(conn)
    .await?;

    let Some((room_role, status, history_visible_from_seq, in_room_members)) = row else {
        return Err(SearchPinsError::Forbidden);
    };
    if status != "active" || in_room_members == 0 {
        return Err(SearchPinsError::Forbidden);
    }

    Ok(ActiveMemberAuth {
        is_owner: room_role == "owner",
        history_visible_from_seq: non_neg_u64(
            history_visible_from_seq,
            "negative history_visible_from_seq",
        )?,
    })
}

async fn authorize_active_member_for_read(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    now_epoch: u64,
) -> Result<ActiveMemberAuth, SearchPinsError> {
    let room = load_room_context_tx(conn, room_id).await?;
    let member = load_active_member_tx(conn, room_id, actor_principal_id).await?;
    if effective_room_status(&room, now_epoch)? == RoomStatus::Expired {
        return Err(SearchPinsError::RoomExpired);
    }
    Ok(member)
}

async fn authorize_active_member_for_pin_mutation(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    scope: RoomPinScope,
    now_epoch: u64,
) -> Result<ActiveMemberAuth, SearchPinsError> {
    let room = load_room_context_tx(conn, room_id).await?;
    let member = load_active_member_tx(conn, room_id, actor_principal_id).await?;
    if scope == RoomPinScope::Room
        && (!member.is_owner || room.owner_principal_id != actor_principal_id.as_str())
    {
        return Err(SearchPinsError::Forbidden);
    }
    match effective_room_status(&room, now_epoch)? {
        RoomStatus::Expired => {
            return Err(SearchPinsError::Conflict {
                code: RoomConflictCode::RoomExpired,
            });
        }
        RoomStatus::Archived => {
            return Err(SearchPinsError::Conflict {
                code: RoomConflictCode::RoomReadOnly,
            });
        }
        RoomStatus::Active => {}
    }
    Ok(member)
}

async fn resolve_pin_target_seq_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    target_kind: RoomPinTargetKind,
    target_id: &str,
) -> Result<u64, SearchPinsError> {
    match target_kind {
        RoomPinTargetKind::Contribution => {
            let from_messages: Option<i64> = sqlx::query_scalar(
                "SELECT room_seq FROM room_messages WHERE room_id = ? AND contribution_id = ?",
            )
            .bind(room_id.as_str())
            .bind(target_id)
            .fetch_optional(&mut *conn)
            .await?;
            if let Some(seq) = from_messages {
                return non_neg_u64(seq, "negative message room_seq");
            }
            let from_search: Option<i64> = sqlx::query_scalar(
                "SELECT room_seq FROM room_search_documents \
                 WHERE room_id = ? AND kind = 'message' AND entity_id = ?",
            )
            .bind(room_id.as_str())
            .bind(target_id)
            .fetch_optional(&mut *conn)
            .await?;
            match from_search {
                Some(seq) => non_neg_u64(seq, "negative search doc room_seq"),
                None => Err(SearchPinsError::NotFound),
            }
        }
        RoomPinTargetKind::Artifact => {
            let from_search: Option<i64> = sqlx::query_scalar(
                "SELECT room_seq FROM room_search_documents \
                 WHERE room_id = ? AND kind = 'artifact' AND entity_id = ?",
            )
            .bind(room_id.as_str())
            .bind(target_id)
            .fetch_optional(&mut *conn)
            .await?;
            if let Some(seq) = from_search {
                return non_neg_u64(seq, "negative artifact room_seq");
            }
            let from_events: Option<i64> = sqlx::query_scalar(
                "SELECT MIN(room_sequence) FROM durable_events \
                 WHERE room_id = ? AND entity_id = ?",
            )
            .bind(room_id.as_str())
            .bind(target_id)
            .fetch_optional(&mut *conn)
            .await?
            .flatten();
            if let Some(seq) = from_events {
                return non_neg_u64(seq, "negative event room_sequence");
            }
            let from_mandate: Option<i64> = sqlx::query_scalar(
                "SELECT version FROM room_mandate_versions \
                 WHERE room_id = ? AND artifact_id = ?",
            )
            .bind(room_id.as_str())
            .bind(target_id)
            .fetch_optional(&mut *conn)
            .await?;
            match from_mandate {
                Some(seq) => non_neg_u64(seq, "negative mandate version"),
                None => Err(SearchPinsError::NotFound),
            }
        }
    }
}

async fn ensure_room_scoped_resource(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    resource_id: &str,
    created_at: &str,
) -> Result<(), SearchPinsError> {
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

async fn current_room_head_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<(i64, i64), SearchPinsError> {
    let row: Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(conn)
    .await?;
    Ok(row.unwrap_or((0, 0)))
}

async fn advance_room_head_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<(i64, i64), SearchPinsError> {
    let current: Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let (next_revision, next_seq) = match current {
        Some((rev, seq)) => (
            rev.checked_add(1)
                .ok_or(SearchPinsError::CorruptData("room revision overflow"))?,
            seq.checked_add(1)
                .ok_or(SearchPinsError::CorruptData("room sequence overflow"))?,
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
async fn emit_shared_pin_updated_event_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    pin_id: &str,
    target_kind: RoomPinTargetKind,
    target_id: &str,
    action: &'static str,
    pin_revision: i64,
    actor_principal_id: &PrincipalId,
    occurred_at: &str,
) -> Result<(i64, i64), SearchPinsError> {
    ensure_room_scoped_resource(conn, room_id, pin_id, occurred_at).await?;
    let (room_revision, room_sequence) = advance_room_head_tx(conn, room_id).await?;
    let event_id = derive_event_id(room_id, room_sequence, EVENT_PIN_UPDATED, occurred_at);
    let payload = serde_json::json!({
        "pin_id": pin_id,
        "scope": "room",
        "target_kind": target_kind.as_str(),
        "target_id": target_id,
        "action": action,
        "revision": pin_revision,
    });
    let payload_json = serde_json::to_string(&payload)
        .map_err(|_| SearchPinsError::CorruptData("failed to serialize pin.updated payload"))?;
    sqlx::query(
        "INSERT INTO durable_events ( \
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision, \
             cause_kind, actor_principal_id, occurred_at, payload_json \
         ) VALUES (?, ?, ?, ?, ?, ?, 'mutation', ?, ?, ?)",
    )
    .bind(event_id)
    .bind(room_id.as_str())
    .bind(room_sequence)
    .bind(EVENT_PIN_UPDATED)
    .bind(pin_id)
    .bind(pin_revision)
    .bind(actor_principal_id.as_str())
    .bind(occurred_at)
    .bind(payload_json)
    .execute(conn)
    .await?;
    Ok((room_revision, room_sequence))
}

async fn load_receipt_json(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    resource_id: &str,
) -> Result<Option<String>, SearchPinsError> {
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
) -> Result<(), SearchPinsError> {
    ensure_room_scoped_resource(tx, room_id, receipt_id, now).await?;
    let state_json = serde_json::to_string(receipt)
        .map_err(|_| SearchPinsError::CorruptData("failed to serialize pin receipt"))?;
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

// ============================================================================
// Validation, FTS5 query builder, cursor & deterministic ID helpers
// ============================================================================

fn validation_error(
    field: &'static str,
    code: &'static str,
    message: &'static str,
) -> SearchPinsError {
    SearchPinsError::Validation(vec![RoomValidationError::new(field, code, message)])
}

fn validate_optional_pin_label(label: Option<String>) -> Result<Option<String>, SearchPinsError> {
    let Some(raw) = label else {
        return Ok(None);
    };
    let char_len = raw.chars().count();
    if raw.trim().is_empty() || char_len > MAX_PIN_LABEL_CHARS {
        return Err(validation_error(
            "label",
            "invalid_length",
            "Pin label must be non-blank and at most 120 characters when provided.",
        ));
    }
    Ok(Some(raw))
}

/// Converts arbitrary user search text into a safe, injection-proof FTS5
/// `MATCH` expression by quoting each unicode61 token sequence.
fn build_fts5_match_expression(raw: &str) -> Option<String> {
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

fn parse_search_cursor(raw: &str) -> Result<(i64, i64), SearchPinsError> {
    let Some(rest) = raw.strip_prefix(SEARCH_CURSOR_PREFIX) else {
        return Err(validation_error(
            "cursor",
            "invalid_cursor",
            "Search pagination cursor is invalid.",
        ));
    };
    let Some((seq_part, doc_part)) = rest.split_once(':') else {
        return Err(validation_error(
            "cursor",
            "invalid_cursor",
            "Search pagination cursor is invalid.",
        ));
    };
    let seq = seq_part.parse::<i64>().map_err(|_| {
        validation_error(
            "cursor",
            "invalid_cursor",
            "Search pagination cursor is invalid.",
        )
    })?;
    let doc_id = doc_part.parse::<i64>().map_err(|_| {
        validation_error(
            "cursor",
            "invalid_cursor",
            "Search pagination cursor is invalid.",
        )
    })?;
    if seq < 1 || doc_id < 1 {
        return Err(validation_error(
            "cursor",
            "invalid_cursor",
            "Search pagination cursor is invalid.",
        ));
    }
    Ok((seq, doc_id))
}

fn parse_and_normalize_filter_utc(
    raw: &str,
    field: &'static str,
) -> Result<(DateTime<Utc>, String), SearchPinsError> {
    if !raw.ends_with('Z') {
        return Err(validation_error(
            field,
            "invalid_timestamp",
            "Timestamp filter must be a valid UTC RFC 3339 timestamp ending in Z.",
        ));
    }
    let parsed = DateTime::parse_from_rfc3339(raw)
        .map_err(|_| {
            validation_error(
                field,
                "invalid_timestamp",
                "Timestamp filter must be a valid UTC RFC 3339 timestamp ending in Z.",
            )
        })?
        .with_timezone(&Utc);
    let formatted = parsed.to_rfc3339_opts(SecondsFormat::Millis, true);
    Ok((parsed, formatted))
}

fn normalize_utc_timestamp(raw: &str, field: &'static str) -> Result<String, SearchPinsError> {
    if !raw.ends_with('Z') {
        return Err(validation_error(
            field,
            "invalid_timestamp",
            "Timestamp must be a valid UTC RFC 3339 timestamp ending in Z.",
        ));
    }
    let parsed = DateTime::parse_from_rfc3339(raw)
        .map_err(|_| {
            validation_error(
                field,
                "invalid_timestamp",
                "Timestamp must be a valid UTC RFC 3339 timestamp ending in Z.",
            )
        })?
        .with_timezone(&Utc);
    Ok(parsed.to_rfc3339_opts(SecondsFormat::Secs, true))
}

fn parse_utc_epoch_secs(raw: &str, field: &'static str) -> Result<u64, SearchPinsError> {
    let parsed = DateTime::parse_from_rfc3339(raw)
        .map_err(|_| {
            validation_error(
                field,
                "invalid_timestamp",
                "Timestamp must be a valid RFC 3339 UTC timestamp.",
            )
        })?
        .with_timezone(&Utc);
    u64::try_from(parsed.timestamp())
        .map_err(|_| validation_error(field, "invalid_timestamp", "Timestamp is out of range."))
}

fn non_neg_u64(value: i64, detail: &'static str) -> Result<u64, SearchPinsError> {
    u64::try_from(value).map_err(|_| SearchPinsError::CorruptData(detail))
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn fingerprint_create_pin(
    room_id: &RoomId,
    scope: RoomPinScope,
    target_kind: RoomPinTargetKind,
    target_id: &str,
    label: Option<&str>,
) -> RequestFingerprint {
    let canonical = serde_json::json!({
        "op": OP_ROOM_PIN_CREATE,
        "room_id": room_id.as_str(),
        "scope": scope.as_str(),
        "target_kind": target_kind.as_str(),
        "target_id": target_id,
        "label": label,
    });
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    RequestFingerprint::from_bytes(bytes)
}

fn derive_hex_id(prefix: &str, parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update(b"\x1f");
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(prefix.len() + 24);
    hex.push_str(prefix);
    for byte in &digest[..12] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn derive_hit_id(room_id: &RoomId, kind: SearchDocumentKind, entity_id: &str) -> String {
    derive_hex_id("hit_", &[room_id.as_str(), kind.as_str(), entity_id])
}

async fn allocate_unique_pin_id_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    scope: RoomPinScope,
    actor: &PrincipalId,
    target_kind: RoomPinTargetKind,
    target_id: &str,
    created_at: &str,
) -> Result<String, SearchPinsError> {
    let (_, last_seq) = current_room_head_tx(conn, room_id).await?;
    for attempt in 0u32..1024 {
        let salt = format!("{last_seq}:{attempt}");
        let candidate = derive_hex_id(
            "pin_",
            &[
                room_id.as_str(),
                scope.as_str(),
                actor.as_str(),
                target_kind.as_str(),
                target_id,
                created_at,
                &salt,
            ],
        );
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM room_pins WHERE pin_id = ?) \
                 OR EXISTS(SELECT 1 FROM resources WHERE id = ?)",
        )
        .bind(&candidate)
        .bind(&candidate)
        .fetch_one(&mut *conn)
        .await?;
        if !exists {
            return Ok(candidate);
        }
    }
    Err(SearchPinsError::CorruptData(
        "exhausted unique pin_id allocation attempts",
    ))
}

fn derive_event_id(
    room_id: &RoomId,
    room_sequence: i64,
    event_type: &str,
    occurred_at: &str,
) -> String {
    let seq_str = room_sequence.to_string();
    derive_hex_id(
        "evt_",
        &[room_id.as_str(), &seq_str, event_type, occurred_at],
    )
}

fn derive_receipt_id(
    room_id: &RoomId,
    actor: &PrincipalId,
    idempotency_key: &IdempotencyKey,
) -> String {
    derive_hex_id(
        "rcpt_",
        &[
            OP_ROOM_PIN_CREATE,
            room_id.as_str(),
            actor.as_str(),
            idempotency_key.as_str(),
        ],
    )
}
