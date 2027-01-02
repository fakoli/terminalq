//! Local SQLite Thesis & Decision Journal store (PRD-15 `T1505`, Schema V10).
//!
//! Persists room-scoped dated conviction entries (`Watch`/`Hold`/`Trim`/`Pass`),
//! server-verified reference prices, explicit invalidation triggers, UTC review
//! dates, validated brief/artifact references, and principal-scoped idempotency
//! records.
//!
//! Security & integrity invariants:
//! - All timestamps are parsed strictly as RFC3339 and normalized to canonical
//!   UTC ending in `Z` (`YYYY-MM-DDTHH:MM:SSZ`).
//! - Review status `due` is strictly server-computed when persisted status is
//!   `upcoming` and `now_utc >= target_review_at`.
//! - Artifact/brief links are validated inside the write transaction against
//!   the target `room_id`; cross-room references and unauthorized
//!   `owner_private` vault documents are rejected without leaking existence.
//! - Optimistic concurrency (`expected_revision`) and idempotency keys execute
//!   atomically inside `BEGIN IMMEDIATE` transactions.

#![forbid(unsafe_code)]

use crate::room_lifecycle::is_contract_identifier;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::fmt;

/// Maximum entries returned in a single room listing (matches OpenAPI `maxItems: 500`).
pub const MAX_THESIS_LIST_ITEMS: usize = 500;
/// Maximum character length for `topic`.
pub const MAX_TOPIC_CHARS: usize = 160;
/// Maximum character length for `thesis_summary`.
pub const MAX_THESIS_SUMMARY_CHARS: usize = 2_000;
/// Maximum character length for `invalidation_trigger`.
pub const MAX_INVALIDATION_TRIGGER_CHARS: usize = 600;
/// Maximum character length for `outcome_note`.
pub const MAX_OUTCOME_NOTE_CHARS: usize = 1_000;
/// Maximum character length for `reference_price_display`.
pub const MAX_REFERENCE_PRICE_DISPLAY_CHARS: usize = 40;

/// Dated conviction stance matching `components.schemas.ThesisStance`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThesisStance {
    Watch,
    Hold,
    Trim,
    Pass,
}

impl ThesisStance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Watch => "watch",
            Self::Hold => "hold",
            Self::Trim => "trim",
            Self::Pass => "pass",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Watch => "Watch",
            Self::Hold => "Hold",
            Self::Trim => "Trim",
            Self::Pass => "Pass",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "watch" => Some(Self::Watch),
            "hold" => Some(Self::Hold),
            "trim" => Some(Self::Trim),
            "pass" => Some(Self::Pass),
            _ => None,
        }
    }
}

/// Persisted review lifecycle status stored in `thesis_entries.review_status`.
///
/// The `due` state is never stored statically; it is computed dynamically
/// against `now_utc >= target_review_at` when persisted status is `Upcoming`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedThesisReviewStatus {
    Upcoming,
    Reviewed,
    Invalidated,
    Archived,
}

impl PersistedThesisReviewStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Upcoming => "upcoming",
            Self::Reviewed => "reviewed",
            Self::Invalidated => "invalidated",
            Self::Archived => "archived",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "upcoming" => Some(Self::Upcoming),
            "reviewed" => Some(Self::Reviewed),
            "invalidated" => Some(Self::Invalidated),
            "archived" => Some(Self::Archived),
            _ => None,
        }
    }
}

/// Server-computed review status matching `components.schemas.ThesisReviewStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThesisReviewStatus {
    Upcoming,
    Due,
    Reviewed,
    Invalidated,
    Archived,
}

impl ThesisReviewStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Upcoming => "upcoming",
            Self::Due => "due",
            Self::Reviewed => "reviewed",
            Self::Invalidated => "invalidated",
            Self::Archived => "archived",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Upcoming => "Upcoming",
            Self::Due => "Due for review",
            Self::Reviewed => "Reviewed",
            Self::Invalidated => "Invalidated",
            Self::Archived => "Archived",
        }
    }

    /// Computes effective review status against `now_utc`.
    pub fn compute(
        persisted: PersistedThesisReviewStatus,
        target_review_at: DateTime<Utc>,
        now_utc: DateTime<Utc>,
    ) -> Self {
        match persisted {
            PersistedThesisReviewStatus::Upcoming => {
                if now_utc >= target_review_at {
                    Self::Due
                } else {
                    Self::Upcoming
                }
            }
            PersistedThesisReviewStatus::Reviewed => Self::Reviewed,
            PersistedThesisReviewStatus::Invalidated => Self::Invalidated,
            PersistedThesisReviewStatus::Archived => Self::Archived,
        }
    }
}

/// Server-verified reference price snapshot captured at creation time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferencePriceSnapshot {
    pub price_cents: i64,
    pub price_display: String,
    pub currency: String,
    pub as_of: String,
}

impl ReferencePriceSnapshot {
    /// Builds a validated snapshot from integer minor units (cents), 3-letter
    /// uppercase ISO currency code, and RFC3339 timestamp (normalized to UTC).
    pub fn from_cents(
        price_cents: i64,
        currency: &str,
        as_of: &str,
    ) -> Result<Self, ThesisJournalError> {
        if price_cents < 0 {
            return Err(ThesisJournalError::Validation {
                field: "reference_price_cents",
                code: "invalid_reference_price",
                message: "Reference price must be non-negative.",
            });
        }
        if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(ThesisJournalError::Validation {
                field: "reference_price_currency",
                code: "invalid_currency",
                message: "Reference currency must be a 3-letter uppercase ISO code.",
            });
        }
        let normalized_as_of = normalize_rfc3339_utc(as_of, "reference_as_of")?;
        let whole = price_cents / 100;
        let frac = price_cents % 100;
        let price_display = if currency == "USD" {
            format!("${whole}.{frac:02}")
        } else {
            format!("{currency} {whole}.{frac:02}")
        };
        if price_display.chars().count() > MAX_REFERENCE_PRICE_DISPLAY_CHARS {
            return Err(ThesisJournalError::Validation {
                field: "reference_price_display",
                code: "invalid_reference_price",
                message: "Formatted reference price exceeds maximum length.",
            });
        }
        Ok(Self {
            price_cents,
            price_display,
            currency: currency.to_owned(),
            as_of: normalized_as_of,
        })
    }
}

/// Wire-compatible Thesis & Decision Journal entry matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThesisEntry {
    pub thesis_id: String,
    pub room_id: String,
    pub author_principal_id: String,
    pub ticker: Option<String>,
    pub topic: String,
    pub stance: ThesisStance,
    pub stance_label: String,
    pub reference_price_cents: Option<i64>,
    pub reference_price_display: Option<String>,
    pub reference_price_currency: Option<String>,
    pub reference_as_of: Option<String>,
    pub thesis_summary: String,
    pub invalidation_trigger: String,
    pub target_review_at: String,
    pub review_status: ThesisReviewStatus,
    pub review_status_label: String,
    pub reviewed_at: Option<String>,
    pub outcome_note: Option<String>,
    pub linked_brief_id: Option<String>,
    pub linked_artifact_id: Option<String>,
    pub revision: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// Filter options for listing room thesis entries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThesisListFilter {
    pub ticker: Option<String>,
    pub stance: Option<ThesisStance>,
    pub due_only: bool,
}

/// Result of listing thesis entries for one room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThesisListResult {
    pub room_id: String,
    pub items: Vec<ThesisEntry>,
    pub total: usize,
    pub due_count: usize,
}

/// Three-state update semantics for nullable optional patch fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PatchField<T> {
    #[default]
    Missing,
    Clear,
    Set(T),
}

/// Input to create a new thesis entry inside a transaction.
#[derive(Debug, Clone)]
pub struct CreateThesisInput {
    pub room_id: String,
    pub author_principal_id: String,
    pub ticker: Option<String>,
    pub topic: String,
    pub stance: ThesisStance,
    pub reference_price: Option<ReferencePriceSnapshot>,
    pub thesis_summary: String,
    pub invalidation_trigger: String,
    pub target_review_at: String,
    pub linked_brief_id: Option<String>,
    pub linked_artifact_id: Option<String>,
    pub idempotency_key: Option<String>,
    pub request_sha256: Option<String>,
    pub now_utc: String,
}

/// Input to update an existing thesis entry inside a transaction.
#[derive(Debug, Clone)]
pub struct UpdateThesisInput {
    pub room_id: String,
    pub thesis_id: String,
    pub caller_principal_id: String,
    pub caller_is_room_owner: bool,
    pub expected_revision: i64,
    pub topic: Option<String>,
    pub stance: Option<ThesisStance>,
    pub thesis_summary: Option<String>,
    pub invalidation_trigger: Option<String>,
    pub target_review_at: Option<String>,
    pub review_status: Option<PersistedThesisReviewStatus>,
    pub outcome_note: PatchField<String>,
    pub linked_brief_id: PatchField<String>,
    pub linked_artifact_id: PatchField<String>,
    pub idempotency_key: Option<String>,
    pub request_sha256: Option<String>,
    pub now_utc: String,
}

/// Controlled errors returned by [`ThesisJournalStore`].
#[derive(Debug)]
pub enum ThesisJournalError {
    Validation {
        field: &'static str,
        code: &'static str,
        message: &'static str,
    },
    Forbidden,
    NotFound,
    StaleRevision,
    ConflictingIdempotencyKey,
    Database(sqlx::Error),
    CorruptData(&'static str),
}

impl fmt::Display for ThesisJournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation {
                field,
                code,
                message,
            } => write!(f, "validation error on {field} ({code}): {message}"),
            Self::Forbidden => f.write_str("principal is not permitted to mutate this thesis"),
            Self::NotFound => f.write_str("thesis entry not found"),
            Self::StaleRevision => f.write_str("thesis revision does not match expected_revision"),
            Self::ConflictingIdempotencyKey => {
                f.write_str("idempotency key was reused with different request parameters")
            }
            Self::Database(err) => write!(f, "thesis journal database error: {err}"),
            Self::CorruptData(msg) => write!(f, "corrupt thesis journal data: {msg}"),
        }
    }
}

impl std::error::Error for ThesisJournalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(err) => Some(err),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for ThesisJournalError {
    fn from(err: sqlx::Error) -> Self {
        Self::Database(err)
    }
}

// ============================================================================
// Validation & normalization helpers
// ============================================================================

/// Validates a `MarketSymbol` (`^[A-Z0-9][A-Z0-9.-]{0,15}$`).
pub fn validate_ticker(raw: &str) -> Result<(), ThesisJournalError> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes.len() > 16 {
        return Err(ThesisJournalError::Validation {
            field: "ticker",
            code: "invalid_ticker",
            message: "Ticker must be 1 to 16 uppercase alphanumeric characters (., - allowed).",
        });
    }
    let first_ok = bytes[0].is_ascii_uppercase() || bytes[0].is_ascii_digit();
    let rest_ok = bytes[1..]
        .iter()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(*b, b'.' | b'-'));
    if !first_ok || !rest_ok {
        return Err(ThesisJournalError::Validation {
            field: "ticker",
            code: "invalid_ticker",
            message: "Ticker must match uppercase market symbol format (e.g. NVDA, BRK.B).",
        });
    }
    Ok(())
}

/// Validates a thesis entry identifier (`ths_<id>`).
pub fn validate_thesis_id(raw: &str) -> Result<(), ThesisJournalError> {
    if raw.len() < 5 || raw.len() > 128 || !raw.starts_with("ths_") || !is_contract_identifier(raw)
    {
        return Err(ThesisJournalError::Validation {
            field: "thesis_id",
            code: "invalid_identifier",
            message: "Invalid thesis identifier.",
        });
    }
    Ok(())
}

/// Parses an RFC3339 timestamp (with `Z` or numeric offset) and normalizes it
/// to canonical RFC3339 UTC ending with `Z` (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn normalize_rfc3339_utc(raw: &str, field: &'static str) -> Result<String, ThesisJournalError> {
    if raw.is_empty() || raw != raw.trim() || raw.contains('\0') {
        return Err(ThesisJournalError::Validation {
            field,
            code: "invalid_timestamp",
            message: "Timestamp must be a valid RFC3339 date-time value.",
        });
    }
    let parsed = DateTime::parse_from_rfc3339(raw).map_err(|_| ThesisJournalError::Validation {
        field,
        code: "invalid_timestamp",
        message: "Timestamp must be a valid RFC3339 date-time value.",
    })?;
    Ok(parsed
        .with_timezone(&Utc)
        .to_rfc3339_opts(SecondsFormat::Secs, true))
}

/// Parses an already-stored RFC3339 UTC timestamp.
fn parse_stored_utc(raw: &str) -> Result<DateTime<Utc>, ThesisJournalError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| ThesisJournalError::CorruptData("invalid RFC3339 UTC timestamp in store"))
}

fn validate_required_text(
    raw: &str,
    field: &'static str,
    max_chars: usize,
) -> Result<String, ThesisJournalError> {
    if raw.contains('\0') {
        return Err(ThesisJournalError::Validation {
            field,
            code: "invalid_text",
            message: "Text field must not contain NUL bytes.",
        });
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ThesisJournalError::Validation {
            field,
            code: "empty_text",
            message: "Required text field must not be empty.",
        });
    }
    if trimmed.chars().count() > max_chars {
        return Err(ThesisJournalError::Validation {
            field,
            code: "text_too_long",
            message: "Text field exceeds maximum allowed length.",
        });
    }
    Ok(trimmed.to_owned())
}

fn validate_optional_outcome_note(raw: &str) -> Result<String, ThesisJournalError> {
    if raw.contains('\0') {
        return Err(ThesisJournalError::Validation {
            field: "outcome_note",
            code: "invalid_text",
            message: "Outcome note must not contain NUL bytes.",
        });
    }
    let trimmed = raw.trim();
    if trimmed.chars().count() > MAX_OUTCOME_NOTE_CHARS {
        return Err(ThesisJournalError::Validation {
            field: "outcome_note",
            code: "text_too_long",
            message: "Outcome note exceeds 1000 characters.",
        });
    }
    Ok(trimmed.to_owned())
}

fn validate_idempotency_key_shape(raw: &str) -> Result<(), ThesisJournalError> {
    let bytes = raw.as_bytes();
    if !(8..=128).contains(&bytes.len()) {
        return Err(ThesisJournalError::Validation {
            field: "idempotency_key",
            code: "invalid_idempotency_key",
            message: "Idempotency key must be 8 to 128 characters.",
        });
    }
    let first_ok = bytes[0].is_ascii_alphanumeric();
    let rest_ok = bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'.' | b':' | b'-'));
    if !first_ok || !rest_ok {
        return Err(ThesisJournalError::Validation {
            field: "idempotency_key",
            code: "invalid_idempotency_key",
            message: "Idempotency key contains unsupported characters.",
        });
    }
    Ok(())
}

// ============================================================================
// Artifact reference validation
// ============================================================================

/// Validates that `linked_brief_id` refers to an existing briefing artifact in
/// the exact target `room_id` (and never to a vault document or another room).
pub async fn validate_linked_brief_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
    brief_id: &str,
) -> Result<(), ThesisJournalError> {
    if brief_id.len() > 128 || !is_contract_identifier(brief_id) {
        return Err(ThesisJournalError::Validation {
            field: "linked_brief_id",
            code: "invalid_identifier",
            message: "Invalid linked_brief_id identifier format.",
        });
    }
    // Reject vault documents even though documents register a row in `resources`.
    let is_vault_doc: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM documents WHERE document_id = ?1 AND room_id = ?2",
    )
    .bind(brief_id)
    .bind(room_id)
    .fetch_one(&mut *conn)
    .await?;
    if is_vault_doc > 0 {
        return Err(ThesisJournalError::Validation {
            field: "linked_brief_id",
            code: "invalid_brief_reference",
            message: "Referenced brief does not exist in this room.",
        });
    }

    let in_resources: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM resources r
         LEFT JOIN resource_states rs
           ON rs.resource_id = r.id AND rs.room_id = r.room_id
         WHERE r.id = ?1
           AND r.room_id = ?2
           AND (
               r.id GLOB 'brief*'
               OR json_extract(rs.state_json, '$.artifact_kind') IN ('briefing', 'compiled_brief')
           )",
    )
    .bind(brief_id)
    .bind(room_id)
    .fetch_one(&mut *conn)
    .await?;
    if in_resources > 0 {
        return Ok(());
    }

    let in_rebrief_links: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM room_rebrief_links
         WHERE room_id = ?2
           AND (source_briefing_artifact_id = ?1 OR result_briefing_artifact_id = ?1)",
    )
    .bind(brief_id)
    .bind(room_id)
    .fetch_one(&mut *conn)
    .await?;
    if in_rebrief_links > 0 {
        return Ok(());
    }

    let in_mandates: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM room_mandate_versions
         WHERE room_id = ?2 AND linked_briefing_artifact_id = ?1",
    )
    .bind(brief_id)
    .bind(room_id)
    .fetch_one(&mut *conn)
    .await?;
    if in_mandates > 0 {
        return Ok(());
    }

    let has_compiled_briefs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'compiled_briefs'",
    )
    .fetch_one(&mut *conn)
    .await?;
    if has_compiled_briefs > 0 {
        let in_compiled_briefs: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
             FROM compiled_briefs
             WHERE brief_id = ?1 AND room_id = ?2",
        )
        .bind(brief_id)
        .bind(room_id)
        .fetch_one(&mut *conn)
        .await?;
        if in_compiled_briefs > 0 {
            return Ok(());
        }
    }

    Err(ThesisJournalError::Validation {
        field: "linked_brief_id",
        code: "invalid_brief_reference",
        message: "Referenced brief does not exist in this room.",
    })
}

/// Validates that `linked_artifact_id` refers to an existing, scope-permitted
/// artifact in the exact target `room_id`.
///
/// Privacy rule: `owner_private` vault documents may only be linked by their
/// owner inside a strictly owner-private room (zero other human members).
pub async fn validate_linked_artifact_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
    caller_principal_id: &str,
    artifact_id: &str,
) -> Result<(), ThesisJournalError> {
    if artifact_id.len() > 128 || !is_contract_identifier(artifact_id) {
        return Err(ThesisJournalError::Validation {
            field: "linked_artifact_id",
            code: "invalid_identifier",
            message: "Invalid linked_artifact_id identifier format.",
        });
    }

    // Check vault documents FIRST because uploads also register rows in `resources`.
    let doc_row = sqlx::query(
        "SELECT scope, owner_principal_id
         FROM documents
         WHERE document_id = ?1 AND room_id = ?2",
    )
    .bind(artifact_id)
    .bind(room_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(doc) = doc_row {
        let scope: String = doc.try_get("scope")?;
        let doc_owner: String = doc.try_get("owner_principal_id")?;
        if scope == "room_shared" {
            return Ok(());
        }
        if scope == "owner_private" && doc_owner == caller_principal_id {
            let other_humans: i64 = sqlx::query_scalar(
                "SELECT COUNT(*)
                 FROM room_members rm
                 JOIN principals p ON p.id = rm.principal_id
                 WHERE rm.room_id = ?1
                   AND p.kind = 'human'
                   AND rm.principal_id <> ?2",
            )
            .bind(room_id)
            .bind(caller_principal_id)
            .fetch_one(&mut *conn)
            .await?;
            if other_humans == 0 {
                return Ok(());
            }
        }
        return Err(ThesisJournalError::Validation {
            field: "linked_artifact_id",
            code: "invalid_artifact_reference",
            message: "Referenced artifact is not available in this room.",
        });
    }

    let in_resources: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM resources WHERE id = ?1 AND room_id = ?2")
            .bind(artifact_id)
            .bind(room_id)
            .fetch_one(&mut *conn)
            .await?;
    if in_resources > 0 {
        return Ok(());
    }

    let in_mandates: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_mandate_versions WHERE artifact_id = ?1 AND room_id = ?2",
    )
    .bind(artifact_id)
    .bind(room_id)
    .fetch_one(&mut *conn)
    .await?;
    if in_mandates > 0 {
        return Ok(());
    }

    let in_chart_snapshots: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_chart_snapshots WHERE snapshot_id = ?1 AND room_id = ?2",
    )
    .bind(artifact_id)
    .bind(room_id)
    .fetch_one(&mut *conn)
    .await?;
    if in_chart_snapshots > 0 {
        return Ok(());
    }

    Err(ThesisJournalError::Validation {
        field: "linked_artifact_id",
        code: "invalid_artifact_reference",
        message: "Referenced artifact is not available in this room.",
    })
}

// ============================================================================
// Store facade & transactional operations
// ============================================================================

/// SQLite-backed store for room-scoped Thesis & Decision Journal entries.
#[derive(Clone)]
pub struct ThesisJournalStore {
    pool: SqlitePool,
}

impl ThesisJournalStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Lists thesis entries scoped strictly to `room_id`, computing effective
    /// `review_status` and `due_count` against `now_utc`.
    pub async fn list_room_theses(
        &self,
        room_id: &str,
        filter: &ThesisListFilter,
        now_utc: &str,
    ) -> Result<ThesisListResult, ThesisJournalError> {
        let mut conn = self.pool.acquire().await?;
        list_room_theses_tx(&mut conn, room_id, filter, now_utc).await
    }

    /// Reads one thesis entry scoped to `room_id`.
    pub async fn get_thesis(
        &self,
        room_id: &str,
        thesis_id: &str,
        now_utc: &str,
    ) -> Result<Option<ThesisEntry>, ThesisJournalError> {
        let mut conn = self.pool.acquire().await?;
        get_thesis_tx(&mut conn, room_id, thesis_id, now_utc).await
    }

    /// Lists authorized prior room theses for one ticker (ordered newest first),
    /// suitable for `/brief` and `/earnings` recall (`T1506`).
    pub async fn list_prior_theses_for_ticker(
        &self,
        room_id: &str,
        ticker: &str,
        now_utc: &str,
    ) -> Result<Vec<ThesisEntry>, ThesisJournalError> {
        validate_ticker(ticker)?;
        let res = self
            .list_room_theses(
                room_id,
                &ThesisListFilter {
                    ticker: Some(ticker.to_owned()),
                    stance: None,
                    due_only: false,
                },
                now_utc,
            )
            .await?;
        Ok(res.items)
    }
}

/// Lists room thesis entries on an existing SQLite connection.
pub async fn list_room_theses_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
    filter: &ThesisListFilter,
    now_utc: &str,
) -> Result<ThesisListResult, ThesisJournalError> {
    if let Some(ticker) = filter.ticker.as_deref() {
        validate_ticker(ticker)?;
    }
    let now_dt = parse_stored_utc(&normalize_rfc3339_utc(now_utc, "now_utc")?)?;

    let rows = sqlx::query(
        "SELECT thesis_id, room_id, author_principal_id, ticker, topic, stance,
                reference_price_cents, reference_price_display, reference_price_currency,
                reference_as_of, thesis_summary, invalidation_trigger, target_review_at,
                review_status, reviewed_at, outcome_note, linked_brief_id,
                linked_artifact_id, revision, created_at, updated_at
         FROM thesis_entries
         WHERE room_id = ?1
           AND (?2 IS NULL OR ticker = ?2)
           AND (?3 IS NULL OR stance = ?3)
         ORDER BY updated_at DESC, created_at DESC, thesis_id ASC",
    )
    .bind(room_id)
    .bind(filter.ticker.as_deref())
    .bind(filter.stance.map(ThesisStance::as_str))
    .fetch_all(&mut *conn)
    .await?;

    let mut all_entries = Vec::with_capacity(rows.len());
    for row in &rows {
        all_entries.push(decode_thesis_row(row, now_dt)?);
    }

    let due_count = all_entries
        .iter()
        .filter(|entry| entry.review_status == ThesisReviewStatus::Due)
        .count();

    let filtered: Vec<ThesisEntry> = if filter.due_only {
        all_entries
            .into_iter()
            .filter(|entry| entry.review_status == ThesisReviewStatus::Due)
            .collect()
    } else {
        all_entries
    };

    let total = filtered.len();
    let items: Vec<ThesisEntry> = filtered.into_iter().take(MAX_THESIS_LIST_ITEMS).collect();

    Ok(ThesisListResult {
        room_id: room_id.to_owned(),
        items,
        total,
        due_count,
    })
}

/// Fetches a single thesis entry scoped to `room_id`.
pub async fn get_thesis_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
    thesis_id: &str,
    now_utc: &str,
) -> Result<Option<ThesisEntry>, ThesisJournalError> {
    let now_dt = parse_stored_utc(&normalize_rfc3339_utc(now_utc, "now_utc")?)?;
    let row = sqlx::query(
        "SELECT thesis_id, room_id, author_principal_id, ticker, topic, stance,
                reference_price_cents, reference_price_display, reference_price_currency,
                reference_as_of, thesis_summary, invalidation_trigger, target_review_at,
                review_status, reviewed_at, outcome_note, linked_brief_id,
                linked_artifact_id, revision, created_at, updated_at
         FROM thesis_entries
         WHERE room_id = ?1 AND thesis_id = ?2",
    )
    .bind(room_id)
    .bind(thesis_id)
    .fetch_optional(&mut *conn)
    .await?;

    match row {
        Some(r) => Ok(Some(decode_thesis_row(&r, now_dt)?)),
        None => Ok(None),
    }
}

/// Creates a thesis entry inside an active `BEGIN IMMEDIATE` transaction.
///
/// Validates all fields, normalizes timestamps to RFC3339 UTC, verifies linked
/// brief/artifact references inside `room_id`, and enforces principal-scoped
/// idempotency when `idempotency_key` is supplied.
pub async fn create_thesis_tx(
    conn: &mut SqliteConnection,
    input: CreateThesisInput,
) -> Result<ThesisEntry, ThesisJournalError> {
    if let Some(ticker) = input.ticker.as_deref() {
        validate_ticker(ticker)?;
    }
    let topic = validate_required_text(&input.topic, "topic", MAX_TOPIC_CHARS)?;
    let thesis_summary = validate_required_text(
        &input.thesis_summary,
        "thesis_summary",
        MAX_THESIS_SUMMARY_CHARS,
    )?;
    let invalidation_trigger = validate_required_text(
        &input.invalidation_trigger,
        "invalidation_trigger",
        MAX_INVALIDATION_TRIGGER_CHARS,
    )?;
    let target_review_at = normalize_rfc3339_utc(&input.target_review_at, "target_review_at")?;
    let now_utc = normalize_rfc3339_utc(&input.now_utc, "now_utc")?;
    let now_dt = parse_stored_utc(&now_utc)?;

    if let Some(key) = input.idempotency_key.as_deref() {
        validate_idempotency_key_shape(key)?;
    }

    // Check idempotency record BEFORE mutating state.
    if let (Some(key), Some(req_sha)) = (
        input.idempotency_key.as_deref(),
        input.request_sha256.as_deref(),
    ) {
        if let Some(replayed) = lookup_idempotency_tx(
            conn,
            &input.room_id,
            &input.author_principal_id,
            "create",
            key,
            req_sha,
        )
        .await?
        {
            return Ok(replayed);
        }
    }

    // Validate artifact references inside the write transaction.
    if let Some(brief_id) = input.linked_brief_id.as_deref() {
        validate_linked_brief_tx(conn, &input.room_id, brief_id).await?;
    }
    if let Some(artifact_id) = input.linked_artifact_id.as_deref() {
        validate_linked_artifact_tx(
            conn,
            &input.room_id,
            &input.author_principal_id,
            artifact_id,
        )
        .await?;
    }

    let thesis_id = allocate_thesis_id_tx(
        conn,
        &input.room_id,
        &input.author_principal_id,
        input.ticker.as_deref(),
        &topic,
        &now_utc,
    )
    .await?;

    let (ref_cents, ref_display, ref_currency, ref_as_of) = match input.reference_price {
        Some(snap) => (
            Some(snap.price_cents),
            Some(snap.price_display),
            Some(snap.currency),
            Some(normalize_rfc3339_utc(&snap.as_of, "reference_as_of")?),
        ),
        None => (None, None, None, None),
    };

    sqlx::query(
        "INSERT INTO thesis_entries (
             thesis_id, room_id, author_principal_id, ticker, topic, stance,
             reference_price_cents, reference_price_display, reference_price_currency,
             reference_as_of, thesis_summary, invalidation_trigger, target_review_at,
             review_status, reviewed_at, outcome_note, linked_brief_id,
             linked_artifact_id, revision, created_at, updated_at
         ) VALUES (
             ?1, ?2, ?3, ?4, ?5, ?6,
             ?7, ?8, ?9, ?10, ?11, ?12, ?13,
             'upcoming', NULL, NULL, ?14, ?15, 1, ?16, ?16
         )",
    )
    .bind(&thesis_id)
    .bind(&input.room_id)
    .bind(&input.author_principal_id)
    .bind(input.ticker.as_deref())
    .bind(&topic)
    .bind(input.stance.as_str())
    .bind(ref_cents)
    .bind(ref_display.as_deref())
    .bind(ref_currency.as_deref())
    .bind(ref_as_of.as_deref())
    .bind(&thesis_summary)
    .bind(&invalidation_trigger)
    .bind(&target_review_at)
    .bind(input.linked_brief_id.as_deref())
    .bind(input.linked_artifact_id.as_deref())
    .bind(&now_utc)
    .execute(&mut *conn)
    .await?;

    let target_dt = parse_stored_utc(&target_review_at)?;
    let review_status =
        ThesisReviewStatus::compute(PersistedThesisReviewStatus::Upcoming, target_dt, now_dt);

    let entry = ThesisEntry {
        thesis_id,
        room_id: input.room_id.clone(),
        author_principal_id: input.author_principal_id.clone(),
        ticker: input.ticker,
        topic,
        stance: input.stance,
        stance_label: input.stance.label().to_owned(),
        reference_price_cents: ref_cents,
        reference_price_display: ref_display,
        reference_price_currency: ref_currency,
        reference_as_of: ref_as_of,
        thesis_summary,
        invalidation_trigger,
        target_review_at,
        review_status,
        review_status_label: review_status.label().to_owned(),
        reviewed_at: None,
        outcome_note: None,
        linked_brief_id: input.linked_brief_id,
        linked_artifact_id: input.linked_artifact_id,
        revision: 1,
        created_at: now_utc.clone(),
        updated_at: now_utc.clone(),
    };

    if let (Some(key), Some(req_sha)) = (
        input.idempotency_key.as_deref(),
        input.request_sha256.as_deref(),
    ) {
        record_idempotency_tx(
            conn,
            &input.room_id,
            &input.author_principal_id,
            "create",
            key,
            req_sha,
            &entry,
            &now_utc,
        )
        .await?;
    }

    Ok(entry)
}

/// Updates an existing thesis entry inside an active `BEGIN IMMEDIATE` transaction
/// with optimistic concurrency (`expected_revision`) and author/owner scoping.
pub async fn update_thesis_tx(
    conn: &mut SqliteConnection,
    input: UpdateThesisInput,
) -> Result<ThesisEntry, ThesisJournalError> {
    validate_thesis_id(&input.thesis_id)?;
    if input.expected_revision < 1 {
        return Err(ThesisJournalError::Validation {
            field: "expected_revision",
            code: "invalid_revision",
            message: "expected_revision must be >= 1.",
        });
    }
    if let Some(key) = input.idempotency_key.as_deref() {
        validate_idempotency_key_shape(key)?;
    }

    let now_utc = normalize_rfc3339_utc(&input.now_utc, "now_utc")?;
    let now_dt = parse_stored_utc(&now_utc)?;

    // Check idempotency BEFORE checking expected_revision so a retry of an
    // already-committed update returns the original committed response cleanly.
    if let (Some(key), Some(req_sha)) = (
        input.idempotency_key.as_deref(),
        input.request_sha256.as_deref(),
    ) {
        if let Some(replayed) = lookup_idempotency_tx(
            conn,
            &input.room_id,
            &input.caller_principal_id,
            "update",
            key,
            req_sha,
        )
        .await?
        {
            return Ok(replayed);
        }
    }

    let existing_row = sqlx::query(
        "SELECT thesis_id, room_id, author_principal_id, ticker, topic, stance,
                reference_price_cents, reference_price_display, reference_price_currency,
                reference_as_of, thesis_summary, invalidation_trigger, target_review_at,
                review_status, reviewed_at, outcome_note, linked_brief_id,
                linked_artifact_id, revision, created_at, updated_at
         FROM thesis_entries
         WHERE room_id = ?1 AND thesis_id = ?2",
    )
    .bind(&input.room_id)
    .bind(&input.thesis_id)
    .fetch_optional(&mut *conn)
    .await?;

    let Some(row) = existing_row else {
        return Err(ThesisJournalError::NotFound);
    };

    let existing_author: String = row.try_get("author_principal_id")?;
    if existing_author != input.caller_principal_id && !input.caller_is_room_owner {
        return Err(ThesisJournalError::Forbidden);
    }

    let current_revision: i64 = row.try_get("revision")?;
    if current_revision != input.expected_revision {
        return Err(ThesisJournalError::StaleRevision);
    }

    let existing_topic: String = row.try_get("topic")?;
    let existing_stance_raw: String = row.try_get("stance")?;
    let existing_stance = ThesisStance::parse(&existing_stance_raw)
        .ok_or(ThesisJournalError::CorruptData("invalid stance in store"))?;
    let existing_summary: String = row.try_get("thesis_summary")?;
    let existing_trigger: String = row.try_get("invalidation_trigger")?;
    let existing_target_review_at: String = row.try_get("target_review_at")?;
    let existing_persisted_status_raw: String = row.try_get("review_status")?;
    let existing_persisted_status =
        PersistedThesisReviewStatus::parse(&existing_persisted_status_raw).ok_or(
            ThesisJournalError::CorruptData("invalid review_status in store"),
        )?;
    let existing_reviewed_at: Option<String> = row.try_get("reviewed_at")?;
    let existing_outcome_note: Option<String> = row.try_get("outcome_note")?;
    let existing_linked_brief_id: Option<String> = row.try_get("linked_brief_id")?;
    let existing_linked_artifact_id: Option<String> = row.try_get("linked_artifact_id")?;

    let new_topic = match input.topic {
        Some(t) => validate_required_text(&t, "topic", MAX_TOPIC_CHARS)?,
        None => existing_topic,
    };
    let new_stance = input.stance.unwrap_or(existing_stance);
    let new_summary = match input.thesis_summary {
        Some(s) => validate_required_text(&s, "thesis_summary", MAX_THESIS_SUMMARY_CHARS)?,
        None => existing_summary,
    };
    let new_trigger = match input.invalidation_trigger {
        Some(t) => {
            validate_required_text(&t, "invalidation_trigger", MAX_INVALIDATION_TRIGGER_CHARS)?
        }
        None => existing_trigger,
    };
    let new_target_review_at = match input.target_review_at {
        Some(ts) => normalize_rfc3339_utc(&ts, "target_review_at")?,
        None => existing_target_review_at,
    };

    let (new_persisted_status, new_reviewed_at) = match input.review_status {
        Some(status) => {
            let reviewed_at = match status {
                PersistedThesisReviewStatus::Upcoming => None,
                PersistedThesisReviewStatus::Reviewed
                | PersistedThesisReviewStatus::Invalidated => Some(now_utc.clone()),
                PersistedThesisReviewStatus::Archived => existing_reviewed_at,
            };
            (status, reviewed_at)
        }
        None => (existing_persisted_status, existing_reviewed_at),
    };

    let new_outcome_note = match input.outcome_note {
        PatchField::Missing => existing_outcome_note,
        PatchField::Clear => None,
        PatchField::Set(note) => Some(validate_optional_outcome_note(&note)?),
    };

    let new_linked_brief_id = match input.linked_brief_id {
        PatchField::Missing => existing_linked_brief_id,
        PatchField::Clear => None,
        PatchField::Set(brief_id) => {
            validate_linked_brief_tx(conn, &input.room_id, &brief_id).await?;
            Some(brief_id)
        }
    };

    let new_linked_artifact_id = match input.linked_artifact_id {
        PatchField::Missing => existing_linked_artifact_id,
        PatchField::Clear => None,
        PatchField::Set(artifact_id) => {
            validate_linked_artifact_tx(
                conn,
                &input.room_id,
                &input.caller_principal_id,
                &artifact_id,
            )
            .await?;
            Some(artifact_id)
        }
    };

    let next_revision = current_revision
        .checked_add(1)
        .ok_or(ThesisJournalError::CorruptData("revision overflow"))?;

    let updated = sqlx::query(
        "UPDATE thesis_entries
         SET topic = ?1,
             stance = ?2,
             thesis_summary = ?3,
             invalidation_trigger = ?4,
             target_review_at = ?5,
             review_status = ?6,
             reviewed_at = ?7,
             outcome_note = ?8,
             linked_brief_id = ?9,
             linked_artifact_id = ?10,
             revision = ?11,
             updated_at = ?12
         WHERE room_id = ?13 AND thesis_id = ?14 AND revision = ?15",
    )
    .bind(&new_topic)
    .bind(new_stance.as_str())
    .bind(&new_summary)
    .bind(&new_trigger)
    .bind(&new_target_review_at)
    .bind(new_persisted_status.as_str())
    .bind(new_reviewed_at.as_deref())
    .bind(new_outcome_note.as_deref())
    .bind(new_linked_brief_id.as_deref())
    .bind(new_linked_artifact_id.as_deref())
    .bind(next_revision)
    .bind(&now_utc)
    .bind(&input.room_id)
    .bind(&input.thesis_id)
    .bind(current_revision)
    .execute(&mut *conn)
    .await?;

    if updated.rows_affected() != 1 {
        return Err(ThesisJournalError::StaleRevision);
    }

    let target_dt = parse_stored_utc(&new_target_review_at)?;
    let effective_status = ThesisReviewStatus::compute(new_persisted_status, target_dt, now_dt);

    let entry = ThesisEntry {
        thesis_id: input.thesis_id,
        room_id: input.room_id.clone(),
        author_principal_id: existing_author,
        ticker: row.try_get("ticker")?,
        topic: new_topic,
        stance: new_stance,
        stance_label: new_stance.label().to_owned(),
        reference_price_cents: row.try_get("reference_price_cents")?,
        reference_price_display: row.try_get("reference_price_display")?,
        reference_price_currency: row.try_get("reference_price_currency")?,
        reference_as_of: row.try_get("reference_as_of")?,
        thesis_summary: new_summary,
        invalidation_trigger: new_trigger,
        target_review_at: new_target_review_at,
        review_status: effective_status,
        review_status_label: effective_status.label().to_owned(),
        reviewed_at: new_reviewed_at,
        outcome_note: new_outcome_note,
        linked_brief_id: new_linked_brief_id,
        linked_artifact_id: new_linked_artifact_id,
        revision: next_revision,
        created_at: row.try_get("created_at")?,
        updated_at: now_utc.clone(),
    };

    if let (Some(key), Some(req_sha)) = (
        input.idempotency_key.as_deref(),
        input.request_sha256.as_deref(),
    ) {
        record_idempotency_tx(
            conn,
            &input.room_id,
            &input.caller_principal_id,
            "update",
            key,
            req_sha,
            &entry,
            &now_utc,
        )
        .await?;
    }

    Ok(entry)
}

/// Deletes a thesis entry inside an active `BEGIN IMMEDIATE` transaction,
/// enforcing author/owner scoping.
pub async fn delete_thesis_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
    thesis_id: &str,
    caller_principal_id: &str,
    caller_is_room_owner: bool,
) -> Result<bool, ThesisJournalError> {
    validate_thesis_id(thesis_id)?;
    let existing = sqlx::query(
        "SELECT author_principal_id
         FROM thesis_entries
         WHERE room_id = ?1 AND thesis_id = ?2",
    )
    .bind(room_id)
    .bind(thesis_id)
    .fetch_optional(&mut *conn)
    .await?;

    let Some(row) = existing else {
        return Err(ThesisJournalError::NotFound);
    };
    let author: String = row.try_get("author_principal_id")?;
    if author != caller_principal_id && !caller_is_room_owner {
        return Err(ThesisJournalError::Forbidden);
    }

    let res = sqlx::query("DELETE FROM thesis_entries WHERE room_id = ?1 AND thesis_id = ?2")
        .bind(room_id)
        .bind(thesis_id)
        .execute(&mut *conn)
        .await?;
    Ok(res.rows_affected() == 1)
}

/// Purges all thesis journal entries and idempotency rows for `room_id`.
///
/// Called by temporary-room expiry purge (`room_lifecycle::purge_room_content`)
/// and encrypted backup scrubbing (`encrypted_backup::scrub_one_temporary_room_tx`).
pub(crate) async fn purge_room_theses_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
) -> Result<u64, sqlx::Error> {
    let has_idem: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'thesis_idempotency'",
    )
    .fetch_one(&mut *conn)
    .await?;
    if has_idem > 0 {
        sqlx::query("DELETE FROM thesis_idempotency WHERE room_id = ?1")
            .bind(room_id)
            .execute(&mut *conn)
            .await?;
    }
    let has_entries: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'thesis_entries'",
    )
    .fetch_one(&mut *conn)
    .await?;
    if has_entries > 0 {
        let deleted = sqlx::query("DELETE FROM thesis_entries WHERE room_id = ?1")
            .bind(room_id)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        return Ok(deleted);
    }
    Ok(0)
}

// ============================================================================
// Internal helpers
// ============================================================================

/// Looks up an existing principal-scoped idempotency record for a room thesis
/// operation, returning the recorded entry on exact fingerprint match or
/// [`ThesisJournalError::ConflictingIdempotencyKey`] on fingerprint mismatch.
pub async fn lookup_idempotency_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
    principal_id: &str,
    operation: &str,
    idempotency_key: &str,
    request_sha256: &str,
) -> Result<Option<ThesisEntry>, ThesisJournalError> {
    let existing = sqlx::query(
        "SELECT request_sha256, response_json
         FROM thesis_idempotency
         WHERE room_id = ?1
           AND principal_id = ?2
           AND operation = ?3
           AND idempotency_key = ?4",
    )
    .bind(room_id)
    .bind(principal_id)
    .bind(operation)
    .bind(idempotency_key)
    .fetch_optional(&mut *conn)
    .await?;

    let Some(row) = existing else {
        return Ok(None);
    };
    let stored_sha: String = row.try_get("request_sha256")?;
    if stored_sha != request_sha256 {
        return Err(ThesisJournalError::ConflictingIdempotencyKey);
    }
    let response_json: String = row.try_get("response_json")?;
    let entry: ThesisEntry = serde_json::from_str(&response_json)
        .map_err(|_| ThesisJournalError::CorruptData("invalid stored idempotency JSON"))?;
    Ok(Some(entry))
}

#[allow(clippy::too_many_arguments)]
async fn record_idempotency_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
    principal_id: &str,
    operation: &str,
    idempotency_key: &str,
    request_sha256: &str,
    entry: &ThesisEntry,
    created_at: &str,
) -> Result<(), ThesisJournalError> {
    let response_json = serde_json::to_string(entry)
        .map_err(|_| ThesisJournalError::CorruptData("failed to serialize thesis entry"))?;
    sqlx::query(
        "INSERT INTO thesis_idempotency (
             room_id, principal_id, operation, idempotency_key,
             request_sha256, response_json, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )
    .bind(room_id)
    .bind(principal_id)
    .bind(operation)
    .bind(idempotency_key)
    .bind(request_sha256)
    .bind(&response_json)
    .bind(created_at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn allocate_thesis_id_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
    author_principal_id: &str,
    ticker: Option<&str>,
    topic: &str,
    created_at: &str,
) -> Result<String, ThesisJournalError> {
    let existing_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM thesis_entries WHERE room_id = ?1")
            .bind(room_id)
            .fetch_one(&mut *conn)
            .await?;

    for attempt in 0_u32..1024 {
        let mut hasher = Sha256::new();
        hasher.update(b"thesis.entry.v1\0");
        hasher.update(room_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(author_principal_id.as_bytes());
        hasher.update(b"\0");
        if let Some(sym) = ticker {
            hasher.update(sym.as_bytes());
        }
        hasher.update(b"\0");
        hasher.update(topic.as_bytes());
        hasher.update(b"\0");
        hasher.update(created_at.as_bytes());
        hasher.update(b"\0");
        hasher.update(existing_count.to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(attempt.to_string().as_bytes());
        let digest = hasher.finalize();
        let mut suffix = String::with_capacity(16);
        for b in &digest[..8] {
            suffix.push_str(&format!("{b:02x}"));
        }
        let candidate = format!("ths_{suffix}");
        let exists: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM thesis_entries WHERE thesis_id = ?1")
                .bind(&candidate)
                .fetch_one(&mut *conn)
                .await?;
        if exists == 0 {
            return Ok(candidate);
        }
    }
    Err(ThesisJournalError::CorruptData(
        "exhausted deterministic thesis identifier attempts",
    ))
}

fn decode_thesis_row(
    row: &sqlx::sqlite::SqliteRow,
    now_dt: DateTime<Utc>,
) -> Result<ThesisEntry, ThesisJournalError> {
    let stance_raw: String = row.try_get("stance")?;
    let stance = ThesisStance::parse(&stance_raw)
        .ok_or(ThesisJournalError::CorruptData("invalid stance in store"))?;
    let persisted_raw: String = row.try_get("review_status")?;
    let persisted = PersistedThesisReviewStatus::parse(&persisted_raw).ok_or(
        ThesisJournalError::CorruptData("invalid review_status in store"),
    )?;
    let target_review_at: String = row.try_get("target_review_at")?;
    let target_dt = parse_stored_utc(&target_review_at)?;
    let review_status = ThesisReviewStatus::compute(persisted, target_dt, now_dt);

    Ok(ThesisEntry {
        thesis_id: row.try_get("thesis_id")?,
        room_id: row.try_get("room_id")?,
        author_principal_id: row.try_get("author_principal_id")?,
        ticker: row.try_get("ticker")?,
        topic: row.try_get("topic")?,
        stance,
        stance_label: stance.label().to_owned(),
        reference_price_cents: row.try_get("reference_price_cents")?,
        reference_price_display: row.try_get("reference_price_display")?,
        reference_price_currency: row.try_get("reference_price_currency")?,
        reference_as_of: row.try_get("reference_as_of")?,
        thesis_summary: row.try_get("thesis_summary")?,
        invalidation_trigger: row.try_get("invalidation_trigger")?,
        target_review_at,
        review_status,
        review_status_label: review_status.label().to_owned(),
        reviewed_at: row.try_get("reviewed_at")?,
        outcome_note: row.try_get("outcome_note")?,
        linked_brief_id: row.try_get("linked_brief_id")?,
        linked_artifact_id: row.try_get("linked_artifact_id")?,
        revision: row.try_get("revision")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

// ============================================================================
// Unit & migration tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations::{self, MIGRATIONS};
    use crate::room_lifecycle::purge_room_content;
    use crate::{STORE_SCHEMA_VERSION, startup};
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;
    use terminalq_domain::room::RoomId;

    async fn open_memory_v10() -> SqlitePool {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")
            .unwrap()
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let report = migrations::migrate(&pool).await.unwrap();
        assert_eq!(report.to_version, STORE_SCHEMA_VERSION);
        assert!(report.to_version >= 10);
        pool
    }

    async fn seed_room_and_users(pool: &SqlitePool) {
        sqlx::query(
            "INSERT INTO principals (id, kind, display_name, created_at)
             VALUES
               ('prn_owner_human', 'human', 'Owner', '2026-01-10T09:00:00Z'),
               ('prn_member_human', 'human', 'Analyst', '2026-01-10T09:00:00Z'),
               ('prn_other_human', 'human', 'Other', '2026-01-10T09:00:00Z')",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES
               ('room_night_wire', 'prn_owner_human', 'Night Wire', '2026-01-10T09:00:00Z'),
               ('room_private_desk', 'prn_owner_human', 'Private Desk', '2026-01-10T09:00:00Z'),
               ('room_other', 'prn_other_human', 'Other Room', '2026-01-10T09:00:00Z')",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO room_members (room_id, principal_id, role)
             VALUES ('room_night_wire', 'prn_member_human', 'member')",
        )
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn upgrades_cleanly_from_v9_to_v10_and_passes_startup_validation() {
        let dir = std::env::temp_dir().join(format!(
            "terminalq-thesis-v9-upgrade-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("v9.sqlite3");

        // Build an exact V9 store manually using MIGRATIONS[..9].
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&db_path)
                    .create_if_missing(true)
                    .foreign_keys(true),
            )
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../migrations/0001_initial.sql"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../migrations/0002_preferences.sql"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../schema/0002_versioned_migrations.sql"))
            .execute(&pool)
            .await
            .unwrap();
        for m in MIGRATIONS
            .iter()
            .filter(|m| m.version >= 3 && m.version <= 9)
        {
            sqlx::raw_sql(m.sql).execute(&pool).await.unwrap();
        }
        for m in MIGRATIONS.iter().filter(|m| m.version <= 9) {
            let digest = Sha256::digest(m.sql.as_bytes());
            sqlx::query(
                "INSERT INTO terminalq_schema_migrations (version, name, checksum)
                 VALUES (?1, ?2, ?3)",
            )
            .bind(i64::from(m.version))
            .bind(m.name)
            .bind(digest.as_slice())
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query("PRAGMA user_version = 9")
            .execute(&pool)
            .await
            .unwrap();

        let inspected = migrations::inspect(&pool).await.unwrap();
        assert_eq!(inspected.version, 9);

        // Migrate V9 -> latest (STORE_SCHEMA_VERSION).
        let report = migrations::migrate(&pool).await.unwrap();
        assert_eq!(report.from_version, 9);
        assert_eq!(report.to_version, STORE_SCHEMA_VERSION);
        let expected_applied: Vec<u32> = (10..=STORE_SCHEMA_VERSION).collect();
        assert_eq!(report.applied_versions, expected_applied);

        // Ensure startup::ensure_managed_store_ready accepts the upgraded V10 store.
        startup::ensure_managed_store_ready(&pool, true)
            .await
            .unwrap();
        pool.close().await;

        // Re-open through startup::open_local to verify canonical schema & ledger checks.
        let reopened = startup::open_local(&db_path, true).await.unwrap();
        let ver: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&reopened)
            .await
            .unwrap();
        assert_eq!(ver, i64::from(STORE_SCHEMA_VERSION));
        reopened.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn normalizes_utc_timestamps_and_computes_due_review_status() {
        let pool = open_memory_v10().await;
        seed_room_and_users(&pool).await;

        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let created = create_thesis_tx(
            &mut tx,
            CreateThesisInput {
                room_id: "room_night_wire".to_owned(),
                author_principal_id: "prn_owner_human".to_owned(),
                ticker: Some("NVDA".to_owned()),
                topic: "NVDA Margin Durability".to_owned(),
                stance: ThesisStance::Hold,
                reference_price: Some(
                    ReferencePriceSnapshot::from_cents(13800, "USD", "2026-12-31T17:00:00-05:00")
                        .unwrap(),
                ),
                thesis_summary: "Hold while data-center gross margins stay above 72%.".to_owned(),
                invalidation_trigger: "GAAP gross margin drops below 70% for 2 quarters."
                    .to_owned(),
                // Non-UTC offset must normalize to 2027-01-31T14:00:00Z.
                target_review_at: "2027-01-31T09:00:00-05:00".to_owned(),
                linked_brief_id: None,
                linked_artifact_id: None,
                idempotency_key: Some("thesis-create-0001".to_owned()),
                request_sha256: Some("a".repeat(64)),
                now_utc: "2026-12-31T22:12:00Z".to_owned(),
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        assert!(created.thesis_id.starts_with("ths_"));
        assert_eq!(created.target_review_at, "2027-01-31T14:00:00Z");
        assert_eq!(
            created.reference_as_of.as_deref(),
            Some("2026-12-31T22:00:00Z")
        );
        assert_eq!(created.reference_price_display.as_deref(), Some("$138.00"));
        assert_eq!(created.stance_label, "Hold");
        assert_eq!(created.review_status, ThesisReviewStatus::Upcoming);
        assert_eq!(created.review_status_label, "Upcoming");

        let store = ThesisJournalStore::new(pool.clone());
        // Before target_review_at -> Upcoming, due_count = 0.
        let before = store
            .list_room_theses(
                "room_night_wire",
                &ThesisListFilter::default(),
                "2027-01-31T13:59:59Z",
            )
            .await
            .unwrap();
        assert_eq!(before.total, 1);
        assert_eq!(before.due_count, 0);
        assert_eq!(before.items[0].review_status, ThesisReviewStatus::Upcoming);

        // At target_review_at -> Due, due_count = 1.
        let at_due = store
            .list_room_theses(
                "room_night_wire",
                &ThesisListFilter {
                    ticker: Some("NVDA".to_owned()),
                    stance: Some(ThesisStance::Hold),
                    due_only: true,
                },
                "2027-01-31T14:00:00Z",
            )
            .await
            .unwrap();
        assert_eq!(at_due.total, 1);
        assert_eq!(at_due.due_count, 1);
        assert_eq!(at_due.items[0].review_status, ThesisReviewStatus::Due);
        assert_eq!(at_due.items[0].review_status_label, "Due for review");
    }

    #[tokio::test]
    async fn validates_artifact_and_brief_references_and_blocks_private_or_cross_room_links() {
        let pool = open_memory_v10().await;
        seed_room_and_users(&pool).await;

        // Seed a valid brief in room_night_wire and another in room_other.
        sqlx::query(
            "INSERT INTO resources (id, owner_principal_id, room_id, created_at)
             VALUES
               ('brief_cmp_0001', NULL, 'room_night_wire', '2026-12-31T22:00:00Z'),
               ('brief_other_0001', NULL, 'room_other', '2026-12-31T22:00:00Z'),
               ('doc_shared_0001', NULL, 'room_night_wire', '2026-12-31T22:00:00Z'),
               ('doc_priv_0001', NULL, 'room_night_wire', '2026-12-31T22:00:00Z'),
               ('doc_priv_solo', NULL, 'room_private_desk', '2026-12-31T22:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let sha = "b".repeat(64);
        let rel = format!("blobs/{}/{sha}", &sha[..2]);
        sqlx::query(
            "INSERT INTO document_blobs (sha256, byte_size, ref_count, relative_path, created_at)
             VALUES (?1, 128, 3, ?2, '2026-12-31T22:00:00Z')",
        )
        .bind(&sha)
        .bind(&rel)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO documents (
                 document_id, room_id, owner_principal_id, filename, mime_type, kind, scope,
                 sha256, byte_size, extraction_status, unit_count, chunk_count, license_class,
                 warnings_json, room_seq, created_at
             ) VALUES
               ('doc_shared_0001', 'room_night_wire', 'prn_owner_human', 'a.txt', 'text/plain', 'plain_text', 'room_shared', ?1, 128, 'extracted', 1, 1, 'user_supplied', '[]', 1, '2026-12-31T22:00:00Z'),
               ('doc_priv_0001', 'room_night_wire', 'prn_owner_human', 'b.txt', 'text/plain', 'plain_text', 'owner_private', ?1, 128, 'extracted', 1, 1, 'user_supplied', '[]', 2, '2026-12-31T22:00:00Z'),
               ('doc_priv_solo', 'room_private_desk', 'prn_owner_human', 'c.txt', 'text/plain', 'plain_text', 'owner_private', ?1, 128, 'extracted', 1, 1, 'user_supplied', '[]', 1, '2026-12-31T22:00:00Z')",
        )
        .bind(&sha)
        .execute(&pool)
        .await
        .unwrap();

        let mut conn = pool.acquire().await.unwrap();
        // Valid same-room brief and shared document pass.
        validate_linked_brief_tx(&mut conn, "room_night_wire", "brief_cmp_0001")
            .await
            .unwrap();
        validate_linked_artifact_tx(
            &mut conn,
            "room_night_wire",
            "prn_member_human",
            "doc_shared_0001",
        )
        .await
        .unwrap();

        // Cross-room brief is rejected.
        assert!(matches!(
            validate_linked_brief_tx(&mut conn, "room_night_wire", "brief_other_0001").await,
            Err(ThesisJournalError::Validation {
                field: "linked_brief_id",
                ..
            })
        ));
        // Vault document cannot be passed as linked_brief_id.
        assert!(matches!(
            validate_linked_brief_tx(&mut conn, "room_night_wire", "doc_shared_0001").await,
            Err(ThesisJournalError::Validation {
                field: "linked_brief_id",
                ..
            })
        ));
        // owner_private document inside a shared room is rejected even for owner.
        assert!(matches!(
            validate_linked_artifact_tx(
                &mut conn,
                "room_night_wire",
                "prn_owner_human",
                "doc_priv_0001"
            )
            .await,
            Err(ThesisJournalError::Validation {
                field: "linked_artifact_id",
                ..
            })
        ));
        // owner_private document inside a strictly owner-private room is permitted for owner.
        validate_linked_artifact_tx(
            &mut conn,
            "room_private_desk",
            "prn_owner_human",
            "doc_priv_solo",
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn enforces_optimistic_concurrency_idempotency_author_scope_and_room_purge() {
        let pool = open_memory_v10().await;
        seed_room_and_users(&pool).await;

        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let created = create_thesis_tx(
            &mut tx,
            CreateThesisInput {
                room_id: "room_night_wire".to_owned(),
                author_principal_id: "prn_member_human".to_owned(),
                ticker: Some("AAPL".to_owned()),
                topic: "AAPL Services Mix".to_owned(),
                stance: ThesisStance::Watch,
                reference_price: None,
                thesis_summary: "Watch services margin expansion.".to_owned(),
                invalidation_trigger: "Services growth slows below 8% YoY.".to_owned(),
                target_review_at: "2027-02-15T15:00:00Z".to_owned(),
                linked_brief_id: None,
                linked_artifact_id: None,
                idempotency_key: Some("create-aapl-0001".to_owned()),
                request_sha256: Some("1".repeat(64)),
                now_utc: "2026-12-31T22:12:00Z".to_owned(),
            },
        )
        .await
        .unwrap();
        // Exact idempotent replay returns identical entry.
        let replayed = create_thesis_tx(
            &mut tx,
            CreateThesisInput {
                room_id: "room_night_wire".to_owned(),
                author_principal_id: "prn_member_human".to_owned(),
                ticker: Some("AAPL".to_owned()),
                topic: "AAPL Services Mix".to_owned(),
                stance: ThesisStance::Watch,
                reference_price: None,
                thesis_summary: "Watch services margin expansion.".to_owned(),
                invalidation_trigger: "Services growth slows below 8% YoY.".to_owned(),
                target_review_at: "2027-02-15T15:00:00Z".to_owned(),
                linked_brief_id: None,
                linked_artifact_id: None,
                idempotency_key: Some("create-aapl-0001".to_owned()),
                request_sha256: Some("1".repeat(64)),
                now_utc: "2026-12-31T22:12:00Z".to_owned(),
            },
        )
        .await
        .unwrap();
        assert_eq!(created.thesis_id, replayed.thesis_id);

        // Reusing idempotency key with different payload fails with conflict.
        let conflict = create_thesis_tx(
            &mut tx,
            CreateThesisInput {
                room_id: "room_night_wire".to_owned(),
                author_principal_id: "prn_member_human".to_owned(),
                ticker: Some("AAPL".to_owned()),
                topic: "Different Topic".to_owned(),
                stance: ThesisStance::Trim,
                reference_price: None,
                thesis_summary: "Different".to_owned(),
                invalidation_trigger: "Different".to_owned(),
                target_review_at: "2027-02-15T15:00:00Z".to_owned(),
                linked_brief_id: None,
                linked_artifact_id: None,
                idempotency_key: Some("create-aapl-0001".to_owned()),
                request_sha256: Some("2".repeat(64)),
                now_utc: "2026-12-31T22:12:00Z".to_owned(),
            },
        )
        .await;
        assert!(matches!(
            conflict,
            Err(ThesisJournalError::ConflictingIdempotencyKey)
        ));

        // Non-author non-owner cannot mutate.
        let forbidden = update_thesis_tx(
            &mut tx,
            UpdateThesisInput {
                room_id: "room_night_wire".to_owned(),
                thesis_id: created.thesis_id.clone(),
                caller_principal_id: "prn_other_human".to_owned(),
                caller_is_room_owner: false,
                expected_revision: 1,
                topic: None,
                stance: Some(ThesisStance::Trim),
                thesis_summary: None,
                invalidation_trigger: None,
                target_review_at: None,
                review_status: None,
                outcome_note: PatchField::Missing,
                linked_brief_id: PatchField::Missing,
                linked_artifact_id: PatchField::Missing,
                idempotency_key: None,
                request_sha256: None,
                now_utc: "2027-01-05T10:00:00Z".to_owned(),
            },
        )
        .await;
        assert!(matches!(forbidden, Err(ThesisJournalError::Forbidden)));

        // Room owner CAN update and advance revision to 2.
        let updated = update_thesis_tx(
            &mut tx,
            UpdateThesisInput {
                room_id: "room_night_wire".to_owned(),
                thesis_id: created.thesis_id.clone(),
                caller_principal_id: "prn_owner_human".to_owned(),
                caller_is_room_owner: true,
                expected_revision: 1,
                topic: None,
                stance: Some(ThesisStance::Hold),
                thesis_summary: None,
                invalidation_trigger: None,
                target_review_at: None,
                review_status: Some(PersistedThesisReviewStatus::Reviewed),
                outcome_note: PatchField::Set("Confirmed in Q1 earnings call.".to_owned()),
                linked_brief_id: PatchField::Missing,
                linked_artifact_id: PatchField::Missing,
                idempotency_key: Some("update-aapl-0001".to_owned()),
                request_sha256: Some("3".repeat(64)),
                now_utc: "2027-01-05T10:00:00Z".to_owned(),
            },
        )
        .await
        .unwrap();
        assert_eq!(updated.revision, 2);
        assert_eq!(updated.stance, ThesisStance::Hold);
        assert_eq!(updated.review_status, ThesisReviewStatus::Reviewed);
        assert_eq!(updated.reviewed_at.as_deref(), Some("2027-01-05T10:00:00Z"));
        assert_eq!(
            updated.outcome_note.as_deref(),
            Some("Confirmed in Q1 earnings call.")
        );

        // Stale revision fails cleanly when no matching idempotency key is sent.
        let stale = update_thesis_tx(
            &mut tx,
            UpdateThesisInput {
                room_id: "room_night_wire".to_owned(),
                thesis_id: created.thesis_id.clone(),
                caller_principal_id: "prn_owner_human".to_owned(),
                caller_is_room_owner: true,
                expected_revision: 1,
                topic: None,
                stance: Some(ThesisStance::Pass),
                thesis_summary: None,
                invalidation_trigger: None,
                target_review_at: None,
                review_status: None,
                outcome_note: PatchField::Missing,
                linked_brief_id: PatchField::Missing,
                linked_artifact_id: PatchField::Missing,
                idempotency_key: None,
                request_sha256: None,
                now_utc: "2027-01-06T10:00:00Z".to_owned(),
            },
        )
        .await;
        assert!(matches!(stale, Err(ThesisJournalError::StaleRevision)));

        // Room purge deletes both thesis_entries and thesis_idempotency cleanly.
        let room_id = RoomId::parse("room_night_wire").unwrap();
        purge_room_content(&mut tx, &room_id).await.unwrap();
        tx.commit().await.unwrap();

        let remaining_entries: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM thesis_entries WHERE room_id = 'room_night_wire'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let remaining_idem: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM thesis_idempotency WHERE room_id = 'room_night_wire'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(remaining_entries, 0);
        assert_eq!(remaining_idem, 0);
    }
}
