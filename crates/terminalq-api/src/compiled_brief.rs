//! Immutable versioned `CompiledBrief` compiler and offline redaction-safe
//! Markdown export routes (PRD-15 `T1504`):
//! - `GET  /api/v1/rooms/{room_id}/briefs`
//! - `POST /api/v1/rooms/{room_id}/briefs`
//! - `GET  /api/v1/rooms/{room_id}/briefs/{brief_id}/markdown`
//!
//! Security & contract invariants:
//! - Requires authenticated session cookie and active room membership via
//!   `room_member_details`. Read-only `viewer` principals retain read access
//!   (`GET`) while being denied compile mutations (`POST` -> `403 Forbidden`).
//! - Non-human principals (bots) are denied compile mutations (`403 Forbidden`).
//! - Expired temporary rooms are inaccessible on both reads (`403 Forbidden`)
//!   and writes (`409 RoomExpired`), even before background purge runs.
//! - Late-joining members obey `history_visible_from_seq` both when compiling
//!   and when reading stored briefs.
//! - Fail-closed redaction-by-default: on shared rooms, unapproved owner-private
//!   portfolio positions and `owner_private` document excerpts are NEVER read,
//!   cited, quoted, or counted in the compiled artifact or Markdown export.
//! - Strict JSON parsing (`application/json`, bounded body size, duplicate-key
//!   rejection, `deny_unknown_fields`), RFC 9457 Problem errors, UTC RFC3339
//!   timestamps, and `Cache-Control: no-store` + `X-Content-Type-Options: nosniff`.

#![forbid(unsafe_code)]

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router, middleware};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::collections::HashSet;
use terminalq_store::room_lifecycle::{RoomConflictCode, is_contract_identifier};
use terminalq_store::thesis_journal::validate_ticker;

use crate::auth::AuthState;
use crate::config::Mode;
use crate::errors::{ForbiddenCode, NotFoundCode, ProblemDetails};
use crate::policy_guard::{
    AuthenticatedCaller, PolicyGuardState, enforce_authenticated_policy_guard,
};
use crate::rooms_lifecycle::room_conflict_response;
use crate::routes::{
    DEFAULT_JSON_BODY_LIMIT_BYTES, extract_strict_json_bytes, internal_problem,
    is_application_json, json_response, validation,
};
use crate::submission::valid_idempotency_key;

pub const ROOM_BRIEFS_PATH: &str = "/api/v1/rooms/{room_id}/briefs";
pub const ROOM_BRIEF_MARKDOWN_PATH: &str = "/api/v1/rooms/{room_id}/briefs/{brief_id}/markdown";

const SYNTHETIC_NOW_RFC3339: &str = "2026-12-31T22:10:00Z";
const MAX_TITLE_CHARS: usize = 160;
const MAX_TICKERS: usize = 5;
const MAX_VERDICT_CHARS: usize = 2000;
const MAX_BULLET_CHARS: usize = 600;
const MAX_BULLETS: usize = 20;
const MAX_KEY_NUMBERS: usize = 40;
const MAX_CITATIONS: usize = 64;
const MAX_DISCLAIMERS: usize = 16;
const MAX_LIST_ITEMS: i64 = 200;

#[derive(Clone)]
pub struct CompiledBriefRoutesState {
    pub auth: AuthState,
    pub mode: Mode,
    pub pool: SqlitePool,
    pub synthetic_now_override: Option<String>,
}

impl CompiledBriefRoutesState {
    pub fn new(auth: AuthState, mode: Mode, pool: SqlitePool) -> Self {
        Self {
            auth,
            mode,
            pool,
            synthetic_now_override: None,
        }
    }

    pub fn with_synthetic_now(mut self, now_utc: impl Into<String>) -> Self {
        self.synthetic_now_override = Some(now_utc.into());
        self
    }
}

pub fn router(state: CompiledBriefRoutesState) -> Router {
    let guard_state = PolicyGuardState::new(state.auth.clone(), state.mode);
    Router::new()
        .route(ROOM_BRIEFS_PATH, get(list_briefs).post(compile_brief))
        .route(ROOM_BRIEF_MARKDOWN_PATH, get(get_brief_markdown))
        .layer(DefaultBodyLimit::max(DEFAULT_JSON_BODY_LIMIT_BYTES))
        .layer(middleware::from_fn_with_state(
            guard_state,
            enforce_authenticated_policy_guard,
        ))
        .with_state(state)
}

// ============================================================================
// Wire types matching `contracts/openapi.yaml`
// ============================================================================

#[derive(Debug, Clone, Default)]
enum NullableOption<T> {
    #[default]
    Missing,
    Null,
    Value(T),
}

fn deserialize_nullable_option<'de, D, T>(deserializer: D) -> Result<NullableOption<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    match Option::<T>::deserialize(deserializer)? {
        Some(v) => Ok(NullableOption::Value(v)),
        None => Ok(NullableOption::Null),
    }
}

fn deserialize_non_null_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompiledBriefCompileRequestWire {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    title: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    subject_tickers: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable_option")]
    supersedes_brief_id: NullableOption<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    include_approved_disclosures: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomVisibility {
    OwnerPrivate,
    Shared,
}

impl RoomVisibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OwnerPrivate => "owner_private",
            Self::Shared => "shared",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "owner_private" => Some(Self::OwnerPrivate),
            "shared" => Some(Self::Shared),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompiledBriefRedactionMode {
    OwnerPrivateExcluded,
    ApprovedDisclosureIncluded,
    OwnerRoomUnredacted,
}

impl CompiledBriefRedactionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OwnerPrivateExcluded => "owner_private_excluded",
            Self::ApprovedDisclosureIncluded => "approved_disclosure_included",
            Self::OwnerRoomUnredacted => "owner_room_unredacted",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "owner_private_excluded" => Some(Self::OwnerPrivateExcluded),
            "approved_disclosure_included" => Some(Self::ApprovedDisclosureIncluded),
            "owner_room_unredacted" => Some(Self::OwnerRoomUnredacted),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledBriefKeyNumber {
    pub metric: String,
    pub value_display: String,
    pub as_of: Option<String>,
    pub source_label: String,
    pub citation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledBriefCitation {
    pub citation_id: String,
    pub title: String,
    pub source_label: String,
    pub provider_id: Option<String>,
    pub locator: Option<String>,
    pub source_url: Option<String>,
    pub license_class: String,
    pub redistribution_allowed: bool,
    pub observed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledBrief {
    pub brief_id: String,
    pub room_id: String,
    pub version: i64,
    pub supersedes_brief_id: Option<String>,
    pub title: String,
    pub subject_tickers: Vec<String>,
    pub compiled_by_principal_id: String,
    pub room_visibility: RoomVisibility,
    pub redaction_mode: CompiledBriefRedactionMode,
    pub verdict: String,
    pub stance_label: Option<String>,
    pub bull_case: Vec<String>,
    pub dissent_bear_case: Vec<String>,
    pub key_numbers: Vec<CompiledBriefKeyNumber>,
    pub cited_sources: Vec<CompiledBriefCitation>,
    pub open_risks: Vec<String>,
    pub disclaimers: Vec<String>,
    pub source_watermark_seq: i64,
    pub markdown_url: String,
    pub compiled_at: String,
}

#[derive(Debug, Clone, Serialize)]
struct CompiledBriefListResponseWire {
    room_id: String,
    items: Vec<CompiledBrief>,
    total: usize,
}

// ============================================================================
// Helpers: timestamps, auth, validation, deterministic IDs
// ============================================================================

fn now_utc_rfc3339(state: &CompiledBriefRoutesState) -> String {
    match state.mode {
        Mode::Synthetic => state
            .synthetic_now_override
            .clone()
            .unwrap_or_else(|| SYNTHETIC_NOW_RFC3339.to_owned()),
        Mode::Live => DateTime::<Utc>::from(std::time::SystemTime::now())
            .to_rfc3339_opts(SecondsFormat::Secs, true),
    }
}

fn parse_utc_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    if !raw.ends_with('Z') {
        return None;
    }
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn is_valid_brief_id(raw: &str) -> bool {
    if raw.len() < 7 || raw.len() > 128 || !raw.starts_with("brief_") {
        return false;
    }
    is_contract_identifier(raw)
}

#[allow(clippy::result_large_err)]
fn reject_unexpected_query(uri: &Uri, instance: &str) -> Result<(), Response> {
    if uri.query().is_some() {
        return Err(validation(
            instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        ));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn deterministic_brief_id(room_id: &str, version: i64) -> String {
    let hash = sha256_hex(room_id.as_bytes());
    let prefix = &hash[..8];
    format!("brief_{prefix}_{version:04}")
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut out = String::new();
    for ch in trimmed.chars().take(max_chars.saturating_sub(1)) {
        out.push(ch);
    }
    out.push('…');
    out
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, max_chars)
}

struct RoomAccessContext {
    room_title: String,
    owner_principal_id: String,
    room_role: String,
    history_visible_from_seq: i64,
}

#[allow(clippy::result_large_err)]
async fn authorize_room_access_conn(
    conn: &mut SqliteConnection,
    room_id: &str,
    caller_id: &str,
    require_writer: bool,
    instance: &str,
    now_utc: &str,
) -> Result<RoomAccessContext, Response> {
    if !is_contract_identifier(room_id) {
        return Err(validation(
            instance,
            "room_id",
            "invalid_identifier",
            "Invalid room identifier.",
        ));
    }
    let room_row = sqlx::query(
        "SELECT r.title, r.owner_principal_id, rs.room_status, rs.room_kind, rs.expires_at
         FROM rooms r
         JOIN room_settings rs ON rs.room_id = r.id
         WHERE r.id = ?1",
    )
    .bind(room_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    let Some(room_row) = room_row else {
        return Err(ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response());
    };
    let room_title: String = room_row
        .try_get("title")
        .map_err(|_| internal_problem(instance))?;
    let owner_principal_id: String = room_row
        .try_get("owner_principal_id")
        .map_err(|_| internal_problem(instance))?;
    let room_status: String = room_row
        .try_get("room_status")
        .map_err(|_| internal_problem(instance))?;
    let room_kind: String = room_row
        .try_get("room_kind")
        .map_err(|_| internal_problem(instance))?;
    let expires_at: Option<String> = room_row
        .try_get("expires_at")
        .map_err(|_| internal_problem(instance))?;

    let member_row = sqlx::query(
        "SELECT rmd.room_role, rmd.status, rmd.history_visible_from_seq
         FROM room_members rm
         JOIN room_member_details rmd
           ON rmd.room_id = rm.room_id AND rmd.principal_id = rm.principal_id
         WHERE rm.room_id = ?1 AND rm.principal_id = ?2
         LIMIT 1",
    )
    .bind(room_id)
    .bind(caller_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    let Some(member_row) = member_row else {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    };
    let room_role: String = member_row
        .try_get("room_role")
        .map_err(|_| internal_problem(instance))?;
    let status: String = member_row
        .try_get("status")
        .map_err(|_| internal_problem(instance))?;
    let history_visible_from_seq: i64 = member_row
        .try_get("history_visible_from_seq")
        .map_err(|_| internal_problem(instance))?;
    if status != "active" {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }
    if require_writer && !matches!(room_role.as_str(), "owner" | "member") {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }

    // Expired temporary rooms must be inaccessible on BOTH reads (403) and
    // writes (409 room_expired), even before a background purge runs.
    let mut is_expired = room_status == "expired";
    if !is_expired && room_kind == "temporary" {
        if let Some(exp_raw) = expires_at.as_deref() {
            let exp_dt = parse_utc_timestamp(exp_raw).ok_or_else(|| internal_problem(instance))?;
            let now_dt = parse_utc_timestamp(now_utc).ok_or_else(|| internal_problem(instance))?;
            if now_dt >= exp_dt {
                is_expired = true;
            }
        }
    }
    if is_expired {
        return if require_writer {
            Err(room_conflict_response(
                RoomConflictCode::RoomExpired,
                instance,
            ))
        } else {
            Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response())
        };
    }

    if require_writer && room_status == "archived" {
        return Err(room_conflict_response(
            RoomConflictCode::RoomReadOnly,
            instance,
        ));
    }

    Ok(RoomAccessContext {
        room_title,
        owner_principal_id,
        room_role,
        history_visible_from_seq,
    })
}

async fn determine_room_visibility_conn(
    conn: &mut SqliteConnection,
    room_id: &str,
    owner_principal_id: &str,
    caller_id: &str,
) -> Result<RoomVisibility, sqlx::Error> {
    let other_humans: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM room_members rm
         JOIN principals p ON p.id = rm.principal_id
         WHERE rm.room_id = ?1
           AND p.kind = 'human'
           AND rm.principal_id <> ?2",
    )
    .bind(room_id)
    .bind(owner_principal_id)
    .fetch_one(&mut *conn)
    .await?;
    if other_humans == 0 && caller_id == owner_principal_id {
        Ok(RoomVisibility::OwnerPrivate)
    } else {
        Ok(RoomVisibility::Shared)
    }
}

fn decode_compiled_brief_row(row: &sqlx::sqlite::SqliteRow) -> Option<CompiledBrief> {
    let brief_id: String = row.try_get("brief_id").ok()?;
    let room_id: String = row.try_get("room_id").ok()?;
    let version: i64 = row.try_get("version").ok()?;
    let supersedes_brief_id: Option<String> = row.try_get("supersedes_brief_id").ok()?;
    let title: String = row.try_get("title").ok()?;
    let subject_tickers_json: String = row.try_get("subject_tickers_json").ok()?;
    let compiled_by_principal_id: String = row.try_get("compiled_by_principal_id").ok()?;
    let room_visibility_raw: String = row.try_get("room_visibility").ok()?;
    let redaction_mode_raw: String = row.try_get("redaction_mode").ok()?;
    let verdict: String = row.try_get("verdict").ok()?;
    let stance_label: Option<String> = row.try_get("stance_label").ok()?;
    let bull_case_json: String = row.try_get("bull_case_json").ok()?;
    let dissent_bear_case_json: String = row.try_get("dissent_bear_case_json").ok()?;
    let key_numbers_json: String = row.try_get("key_numbers_json").ok()?;
    let cited_sources_json: String = row.try_get("cited_sources_json").ok()?;
    let open_risks_json: String = row.try_get("open_risks_json").ok()?;
    let disclaimers_json: String = row.try_get("disclaimers_json").ok()?;
    let source_watermark_seq: i64 = row.try_get("source_watermark_seq").ok()?;
    let compiled_at: String = row.try_get("compiled_at").ok()?;

    let room_visibility = RoomVisibility::parse(&room_visibility_raw)?;
    let redaction_mode = CompiledBriefRedactionMode::parse(&redaction_mode_raw)?;
    let subject_tickers: Vec<String> = serde_json::from_str(&subject_tickers_json).ok()?;
    let bull_case: Vec<String> = serde_json::from_str(&bull_case_json).ok()?;
    let dissent_bear_case: Vec<String> = serde_json::from_str(&dissent_bear_case_json).ok()?;
    let key_numbers: Vec<CompiledBriefKeyNumber> = serde_json::from_str(&key_numbers_json).ok()?;
    let cited_sources: Vec<CompiledBriefCitation> =
        serde_json::from_str(&cited_sources_json).ok()?;
    let open_risks: Vec<String> = serde_json::from_str(&open_risks_json).ok()?;
    let disclaimers: Vec<String> = serde_json::from_str(&disclaimers_json).ok()?;

    let markdown_url = format!("/api/v1/rooms/{room_id}/briefs/{brief_id}/markdown");
    Some(CompiledBrief {
        brief_id,
        room_id,
        version,
        supersedes_brief_id,
        title,
        subject_tickers,
        compiled_by_principal_id,
        room_visibility,
        redaction_mode,
        verdict,
        stance_label,
        bull_case,
        dissent_bear_case,
        key_numbers,
        cited_sources,
        open_risks,
        disclaimers,
        source_watermark_seq,
        markdown_url,
        compiled_at,
    })
}

fn brief_visible_to_member(brief: &CompiledBrief, access: &RoomAccessContext) -> bool {
    if access.room_role != "owner"
        && (brief.room_visibility == RoomVisibility::OwnerPrivate
            || brief.redaction_mode == CompiledBriefRedactionMode::OwnerRoomUnredacted)
    {
        return false;
    }
    if access.room_role == "owner" || access.history_visible_from_seq <= 1 {
        return true;
    }
    brief.source_watermark_seq >= access.history_visible_from_seq
}

// ============================================================================
// Deterministic Markdown renderer
// ============================================================================

fn escape_md_cell(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ")
        .replace('|', "\\|")
        .trim()
        .to_owned()
}

fn safe_markdown_filename(brief: &CompiledBrief) -> String {
    let sanitized_id: String = brief
        .brief_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    let stem = if sanitized_id.is_empty() {
        "compiled_brief".to_owned()
    } else {
        sanitized_id
    };
    format!("{stem}-v{}.md", brief.version)
}

/// Renders a deterministic, offline UTF-8 Markdown document from an immutable
/// `CompiledBrief` artifact. Contains zero private identifiers or counts on
/// shared rooms.
pub fn render_compiled_brief_markdown(brief: &CompiledBrief) -> String {
    let mut out = String::with_capacity(2048);
    out.push_str("# ");
    out.push_str(&brief.title);
    out.push_str("\n\n");

    out.push_str("- **Brief ID:** ");
    out.push_str(&brief.brief_id);
    out.push('\n');
    out.push_str("- **Room ID:** ");
    out.push_str(&brief.room_id);
    out.push('\n');
    out.push_str(&format!("- **Version:** v{}\n", brief.version));
    if let Some(prev) = brief.supersedes_brief_id.as_deref() {
        out.push_str("- **Supersedes:** ");
        out.push_str(prev);
        out.push('\n');
    }
    if !brief.subject_tickers.is_empty() {
        out.push_str("- **Subject Tickers:** ");
        out.push_str(&brief.subject_tickers.join(", "));
        out.push('\n');
    }
    if let Some(stance) = brief.stance_label.as_deref() {
        out.push_str("- **Stance:** ");
        out.push_str(stance);
        out.push('\n');
    }
    out.push_str("- **Room Visibility:** ");
    out.push_str(brief.room_visibility.as_str());
    out.push('\n');
    out.push_str("- **Redaction Mode:** ");
    out.push_str(brief.redaction_mode.as_str());
    out.push('\n');
    out.push_str(&format!(
        "- **Source Watermark Seq:** {}\n",
        brief.source_watermark_seq
    ));
    out.push_str("- **Compiled At (UTC):** ");
    out.push_str(&brief.compiled_at);
    out.push_str("\n\n");

    out.push_str("## Verdict\n\n");
    out.push_str(&brief.verdict);
    out.push_str("\n\n");

    out.push_str("## Bull Case\n\n");
    if brief.bull_case.is_empty() {
        out.push_str("_No supporting bull-case points recorded in room-visible evidence._\n\n");
    } else {
        for item in &brief.bull_case {
            out.push_str("- ");
            out.push_str(item);
            out.push('\n');
        }
        out.push('\n');
    }

    out.push_str("## Dissent / Bear Case\n\n");
    if brief.dissent_bear_case.is_empty() {
        out.push_str("_No dissent or bear-case challenges recorded in room-visible evidence._\n\n");
    } else {
        for item in &brief.dissent_bear_case {
            out.push_str("- ");
            out.push_str(item);
            out.push('\n');
        }
        out.push('\n');
    }

    out.push_str("## Key Numbers\n\n");
    if brief.key_numbers.is_empty() {
        out.push_str("_No structured key numbers recorded in room-visible evidence._\n\n");
    } else {
        out.push_str("| Metric | Value | As Of | Source | Citation |\n");
        out.push_str("| --- | --- | --- | --- | --- |\n");
        for row in &brief.key_numbers {
            let as_of = row.as_of.as_deref().unwrap_or("—");
            let cit = row.citation_id.as_deref().unwrap_or("—");
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} |\n",
                escape_md_cell(&row.metric),
                escape_md_cell(&row.value_display),
                escape_md_cell(as_of),
                escape_md_cell(&row.source_label),
                escape_md_cell(cit),
            ));
        }
        out.push('\n');
    }

    out.push_str("## Cited Sources\n\n");
    if brief.cited_sources.is_empty() {
        out.push_str("_No external or vault sources cited in room-visible evidence._\n\n");
    } else {
        for src in &brief.cited_sources {
            let mut details = vec![
                src.source_label.clone(),
                format!("license: {}", src.license_class),
            ];
            if let Some(locator) = src.locator.as_deref() {
                details.push(format!("locator: {locator}"));
            }
            if let Some(observed) = src.observed_at.as_deref() {
                details.push(format!("observed: {observed}"));
            }
            out.push_str(&format!(
                "- `[{}]` **{}** ({})\n",
                src.citation_id,
                src.title,
                details.join("; ")
            ));
        }
        out.push('\n');
    }

    out.push_str("## Open Risks\n\n");
    if brief.open_risks.is_empty() {
        out.push_str("_No open risks flagged in room-visible evidence._\n\n");
    } else {
        for risk in &brief.open_risks {
            out.push_str("- ");
            out.push_str(risk);
            out.push('\n');
        }
        out.push('\n');
    }

    out.push_str("## License & Disclaimers\n\n");
    for disc in &brief.disclaimers {
        out.push_str("- ");
        out.push_str(disc);
        out.push('\n');
    }

    out
}

// ============================================================================
// Evidence compiler (strictly room-visible, fail-closed redaction)
// ============================================================================

fn extract_stance_label(text: &str) -> Option<String> {
    let upper = text.to_ascii_uppercase();
    for label in ["HOLD", "TRIM", "WATCH", "PASS"] {
        let patterns = [
            format!("STANCE: {label}"),
            format!("VERDICT: {label}"),
            format!("{label} CORE"),
            format!("{label} EXPOSURE"),
            format!("{label} POSITION"),
        ];
        if patterns.iter().any(|p| upper.contains(p)) {
            return Some(label.to_owned());
        }
    }
    None
}

fn push_unique_capped(target: &mut Vec<String>, candidate: String, max_len: usize) {
    if target.len() >= max_len || candidate.is_empty() {
        return;
    }
    if !target.iter().any(|existing| existing == &candidate) {
        target.push(candidate);
    }
}

fn normalize_license_class(raw: &str) -> String {
    match raw {
        "open_government" | "open_reference" | "personal_free_tier" | "byo_commercial"
        | "user_supplied" => raw.to_owned(),
        _ => "user_supplied".to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn compile_from_room_evidence_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
    access: &RoomAccessContext,
    room_visibility: RoomVisibility,
    include_approved_disclosures: bool,
    requested_title: Option<&str>,
    subject_tickers: &[String],
    mode: Mode,
) -> Result<CompiledEvidence, sqlx::Error> {
    let min_seq = if access.room_role == "owner" {
        1_i64
    } else {
        access.history_visible_from_seq.max(1)
    };

    // 1. Gather room-visible messages (respecting history_visible_from_seq).
    let message_rows = sqlx::query(
        "SELECT rm.contribution_id, rm.room_seq, rm.contribution_kind, rm.title,
                rm.body, rm.summary, rm.stance, rm.created_at,
                p.display_name, p.kind AS author_kind
         FROM room_messages rm
         JOIN principals p ON p.id = rm.author_principal_id
         WHERE rm.room_id = ?1
           AND rm.room_seq >= ?2
           AND rm.status <> 'superseded'
         ORDER BY rm.room_seq ASC, rm.message_order ASC",
    )
    .bind(room_id)
    .bind(min_seq)
    .fetch_all(&mut *conn)
    .await?;

    let mut watermark_seq: i64 = 0;
    let mut latest_synthesis: Option<String> = None;
    let mut latest_bot_body: Option<String> = None;
    let mut stance_label: Option<String> = None;
    let mut bull_case: Vec<String> = Vec::new();
    let mut dissent_bear_case: Vec<String> = Vec::new();
    let mut open_risks: Vec<String> = Vec::new();

    for row in &message_rows {
        let seq: i64 = row.try_get("room_seq")?;
        if seq > watermark_seq {
            watermark_seq = seq;
        }
        let kind: String = row.try_get("contribution_kind")?;
        let body: String = row.try_get("body")?;
        let summary: String = row.try_get("summary")?;
        let stance: Option<String> = row.try_get("stance")?;
        let author_name: String = row.try_get("display_name")?;
        let author_kind: String = row.try_get("author_kind")?;

        let primary_text = if !summary.trim().is_empty() {
            summary.trim()
        } else {
            body.trim()
        };
        if let Some(inferred) = extract_stance_label(primary_text) {
            stance_label = Some(inferred);
        }

        if kind == "synthesis" {
            latest_synthesis = Some(truncate_chars(primary_text, MAX_VERDICT_CHARS));
        } else if author_kind == "bot" {
            latest_bot_body = Some(truncate_chars(primary_text, MAX_VERDICT_CHARS));
        }

        match stance.as_deref() {
            Some("supports") => {
                let line = sanitize_single_line(primary_text, MAX_BULLET_CHARS);
                push_unique_capped(&mut bull_case, line, MAX_BULLETS);
            }
            Some("challenges") => {
                let prefixed = format!(
                    "{}: {}",
                    author_name.trim(),
                    sanitize_single_line(primary_text, MAX_BULLET_CHARS.saturating_sub(40))
                );
                push_unique_capped(
                    &mut dissent_bear_case,
                    truncate_chars(&prefixed, MAX_BULLET_CHARS),
                    MAX_BULLETS,
                );
                let risk_line = sanitize_single_line(primary_text, MAX_BULLET_CHARS);
                push_unique_capped(&mut open_risks, risk_line, MAX_BULLETS);
            }
            _ => {}
        }
    }

    // 2. Gather room-visible documents.
    // FAIL-CLOSED: on shared rooms, ONLY `scope = 'room_shared'` is ever queried!
    // Unapproved `owner_private` documents are NEVER queried, cited, or counted.
    let doc_rows = match room_visibility {
        RoomVisibility::Shared => {
            sqlx::query(
                "SELECT d.document_id, d.filename, d.license_class, d.room_seq, d.created_at,
                        (SELECT dc.page_or_row FROM document_chunks dc
                         WHERE dc.document_id = d.document_id
                         ORDER BY dc.chunk_seq ASC LIMIT 1) AS first_page_or_row
                 FROM documents d
                 WHERE d.room_id = ?1
                   AND d.scope = 'room_shared'
                   AND d.room_seq >= ?2
                 ORDER BY d.room_seq ASC, d.document_id ASC",
            )
            .bind(room_id)
            .bind(min_seq)
            .fetch_all(&mut *conn)
            .await?
        }
        RoomVisibility::OwnerPrivate => {
            sqlx::query(
                "SELECT d.document_id, d.filename, d.license_class, d.room_seq, d.created_at,
                        (SELECT dc.page_or_row FROM document_chunks dc
                         WHERE dc.document_id = d.document_id
                         ORDER BY dc.chunk_seq ASC LIMIT 1) AS first_page_or_row
                 FROM documents d
                 WHERE d.room_id = ?1
                   AND (
                       d.scope = 'room_shared'
                       OR (d.scope = 'owner_private' AND d.owner_principal_id = ?2)
                   )
                 ORDER BY d.room_seq ASC, d.document_id ASC",
            )
            .bind(room_id)
            .bind(&access.owner_principal_id)
            .fetch_all(&mut *conn)
            .await?
        }
    };

    let mut cited_sources: Vec<CompiledBriefCitation> = Vec::new();
    let mut seen_citations: HashSet<String> = HashSet::new();
    for row in &doc_rows {
        let doc_seq: i64 = row.try_get("room_seq")?;
        if doc_seq > watermark_seq {
            watermark_seq = doc_seq;
        }
        if cited_sources.len() >= MAX_CITATIONS {
            continue;
        }
        let doc_id: String = row.try_get("document_id")?;
        let filename: String = row.try_get("filename")?;
        let license_raw: String = row.try_get("license_class")?;
        let created_at: String = row.try_get("created_at")?;
        let first_page: Option<i64> = row.try_get("first_page_or_row")?;
        let page = first_page.unwrap_or(1).max(1);
        let locator = format!("{doc_id}#p{page}");
        let citation_id = truncate_chars(&locator, 160);
        if seen_citations.insert(citation_id.clone()) {
            let observed_at = if parse_utc_timestamp(&created_at).is_some() {
                Some(created_at)
            } else {
                None
            };
            cited_sources.push(CompiledBriefCitation {
                citation_id,
                title: truncate_chars(&filename, 200),
                source_label: "Room Document Vault".to_owned(),
                provider_id: None,
                locator: Some(truncate_chars(&locator, 120)),
                source_url: None,
                license_class: normalize_license_class(&license_raw),
                redistribution_allowed: false,
                observed_at,
            });
        }
    }

    // 3. Determine redaction mode & handle owner-private portfolio / approved disclosures.
    let mut key_numbers: Vec<CompiledBriefKeyNumber> = Vec::new();
    let redaction_mode = match room_visibility {
        RoomVisibility::OwnerPrivate => {
            // In strictly owner-private rooms, owner's own portfolio positions
            // matching subject_tickers (or top positions) may be summarized.
            let mode_str = match mode {
                Mode::Synthetic => "synthetic",
                Mode::Live => "live",
            };
            let portfolio_row = sqlx::query(
                "SELECT positions_json, updated_at
                 FROM owner_portfolio_state
                 WHERE mode = ?1 AND owner_principal_id = ?2",
            )
            .bind(mode_str)
            .bind(&access.owner_principal_id)
            .fetch_optional(&mut *conn)
            .await?;
            if let Some(p_row) = portfolio_row {
                let positions_json: String = p_row.try_get("positions_json")?;
                let updated_at: String = p_row.try_get("updated_at")?;
                if let Ok(positions) =
                    serde_json::from_str::<Vec<serde_json::Value>>(&positions_json)
                {
                    let as_of_date = updated_at.get(..10).map(str::to_owned);
                    for pos in positions {
                        if key_numbers.len() >= MAX_KEY_NUMBERS {
                            break;
                        }
                        let ticker = pos
                            .get("ticker")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("");
                        if ticker.is_empty() {
                            continue;
                        }
                        if !subject_tickers.is_empty()
                            && !subject_tickers.iter().any(|t| t == ticker)
                        {
                            continue;
                        }
                        let qty = pos
                            .get("quantity")
                            .and_then(serde_json::Value::as_f64)
                            .map(|q| format!("{q:.2} sh"))
                            .unwrap_or_else(|| "Held".to_owned());
                        key_numbers.push(CompiledBriefKeyNumber {
                            metric: truncate_chars(&format!("{ticker} owner position"), 120),
                            value_display: truncate_chars(&qty, 120),
                            as_of: as_of_date.clone(),
                            source_label: "Owner Portfolio Desk".to_owned(),
                            citation_id: None,
                        });
                    }
                }
            }
            CompiledBriefRedactionMode::OwnerRoomUnredacted
        }
        RoomVisibility::Shared => {
            // NEVER query `owner_portfolio_state` on shared rooms!
            if include_approved_disclosures {
                let approved_rows = sqlx::query(
                    "SELECT disclosure_id, proposed_summary, created_at
                     FROM disclosure_proposals
                     WHERE destination_room_id = ?1
                       AND status = 'approved'
                       AND audience_scope IN ('room_members', 'room_all_participants')
                     ORDER BY created_at ASC, disclosure_id ASC",
                )
                .bind(room_id)
                .fetch_all(&mut *conn)
                .await?;
                if approved_rows.is_empty() {
                    CompiledBriefRedactionMode::OwnerPrivateExcluded
                } else {
                    for a_row in &approved_rows {
                        let disc_id: String = a_row.try_get("disclosure_id")?;
                        let summary: String = a_row.try_get("proposed_summary")?;
                        let created_at: String = a_row.try_get("created_at")?;
                        push_unique_capped(
                            &mut bull_case,
                            sanitize_single_line(&summary, MAX_BULLET_CHARS),
                            MAX_BULLETS,
                        );
                        if cited_sources.len() < MAX_CITATIONS
                            && seen_citations.insert(disc_id.clone())
                        {
                            let observed_at = if parse_utc_timestamp(&created_at).is_some() {
                                Some(created_at)
                            } else {
                                None
                            };
                            cited_sources.push(CompiledBriefCitation {
                                citation_id: truncate_chars(&disc_id, 160),
                                title: "Approved Room Disclosure".to_owned(),
                                source_label: "04-memory-services Disclosure".to_owned(),
                                provider_id: None,
                                locator: Some(truncate_chars(&disc_id, 120)),
                                source_url: None,
                                license_class: "user_supplied".to_owned(),
                                redistribution_allowed: false,
                                observed_at,
                            });
                        }
                    }
                    CompiledBriefRedactionMode::ApprovedDisclosureIncluded
                }
            } else {
                CompiledBriefRedactionMode::OwnerPrivateExcluded
            }
        }
    };

    // 4. Include latest room-visible thesis stance if no message stance was inferred.
    if stance_label.is_none() {
        let thesis_stance: Option<String> = sqlx::query_scalar(
            "SELECT stance FROM thesis_entries
             WHERE room_id = ?1
             ORDER BY updated_at DESC, thesis_id DESC
             LIMIT 1",
        )
        .bind(room_id)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(st) = thesis_stance {
            stance_label = Some(st.to_ascii_uppercase());
        }
    }

    let title = if let Some(custom) = requested_title {
        truncate_chars(custom, MAX_TITLE_CHARS)
    } else if !subject_tickers.is_empty() {
        truncate_chars(
            &format!("{} Research Brief", subject_tickers.join(" / ")),
            MAX_TITLE_CHARS,
        )
    } else {
        truncate_chars(
            &format!("{} Research Brief", access.room_title),
            MAX_TITLE_CHARS,
        )
    };

    let verdict = latest_synthesis.or(latest_bot_body).unwrap_or_else(|| {
        "No desk synthesis recorded yet; brief compiled from current room-visible evidence."
            .to_owned()
    });

    let mut disclaimers = Vec::with_capacity(2);
    match redaction_mode {
        CompiledBriefRedactionMode::OwnerPrivateExcluded => {
            disclaimers.push(
                "Compiled strictly from room-visible evidence; unapproved owner-private holdings and documents are excluded."
                    .to_owned(),
            );
        }
        CompiledBriefRedactionMode::ApprovedDisclosureIncluded => {
            disclaimers.push(
                "Compiled from room-visible evidence and explicitly approved room disclosures; unapproved owner-private holdings and documents are excluded."
                    .to_owned(),
            );
        }
        CompiledBriefRedactionMode::OwnerRoomUnredacted => {
            disclaimers.push(
                "Compiled in an owner-private room; verify redaction policy before sharing outside this room."
                    .to_owned(),
            );
        }
    }
    disclaimers.push(
        "Informational research artifact only; not personalized investment advice or trade execution."
            .to_owned(),
    );
    disclaimers.truncate(MAX_DISCLAIMERS);

    if watermark_seq == 0 && access.room_role != "owner" && access.history_visible_from_seq > 1 {
        watermark_seq = access.history_visible_from_seq;
    }

    Ok(CompiledEvidence {
        title,
        redaction_mode,
        verdict,
        stance_label,
        bull_case,
        dissent_bear_case,
        key_numbers,
        cited_sources,
        open_risks,
        disclaimers,
        source_watermark_seq: watermark_seq,
    })
}

struct CompiledEvidence {
    title: String,
    redaction_mode: CompiledBriefRedactionMode,
    verdict: String,
    stance_label: Option<String>,
    bull_case: Vec<String>,
    dissent_bear_case: Vec<String>,
    key_numbers: Vec<CompiledBriefKeyNumber>,
    cited_sources: Vec<CompiledBriefCitation>,
    open_risks: Vec<String>,
    disclaimers: Vec<String>,
    source_watermark_seq: i64,
}

// ============================================================================
// Route handlers
// ============================================================================

async fn list_briefs(
    State(state): State<CompiledBriefRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    uri: Uri,
    room_path: Result<Path<String>, PathRejection>,
) -> Response {
    let Path(room_id) = match room_path {
        Ok(p) => p,
        Err(_) => {
            return validation(
                "/api/v1/rooms/briefs",
                "room_id",
                "invalid_identifier",
                "Invalid room path.",
            );
        }
    };
    let instance = format!("/api/v1/rooms/{room_id}/briefs");
    if let Err(resp) = reject_unexpected_query(&uri, &instance) {
        return resp;
    }

    let now_utc = now_utc_rfc3339(&state);
    let caller_id = caller.session.principal.principal_id.as_str();
    let mut conn = match state.pool.acquire().await {
        Ok(c) => c,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };
    let access = match authorize_room_access_conn(
        &mut conn, &room_id, caller_id, false, &instance, &now_utc,
    )
    .await
    {
        Ok(a) => a,
        Err(resp) => return resp,
    };

    let rows = match sqlx::query(
        "SELECT brief_id, room_id, version, supersedes_brief_id, title,
                subject_tickers_json, compiled_by_principal_id, room_visibility,
                redaction_mode, verdict, stance_label, bull_case_json,
                dissent_bear_case_json, key_numbers_json, cited_sources_json,
                open_risks_json, disclaimers_json, source_watermark_seq, compiled_at
         FROM compiled_briefs
         WHERE room_id = ?1
         ORDER BY version DESC, brief_id DESC
         LIMIT ?2",
    )
    .bind(&room_id)
    .bind(MAX_LIST_ITEMS)
    .fetch_all(&mut *conn)
    .await
    {
        Ok(r) => r,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };

    let mut items = Vec::with_capacity(rows.len());
    for row in &rows {
        let Some(brief) = decode_compiled_brief_row(row) else {
            return internal_problem(&instance);
        };
        if brief_visible_to_member(&brief, &access) {
            items.push(brief);
        }
    }
    let total = items.len();
    json_response(
        StatusCode::OK,
        &CompiledBriefListResponseWire {
            room_id,
            items,
            total,
        },
    )
}

async fn compile_brief(
    State(state): State<CompiledBriefRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    headers: HeaderMap,
    uri: Uri,
    room_path: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let Path(room_id) = match room_path {
        Ok(p) => p,
        Err(_) => {
            return validation(
                "/api/v1/rooms/briefs",
                "room_id",
                "invalid_identifier",
                "Invalid room path.",
            );
        }
    };
    let instance = format!("/api/v1/rooms/{room_id}/briefs");
    if let Err(resp) = reject_unexpected_query(&uri, &instance) {
        return resp;
    }
    if caller.session.principal.kind != "human" {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
    }
    if !is_application_json(&headers) {
        return validation(
            &instance,
            "Content-Type",
            "unsupported_media_type",
            "Content-Type must be application/json.",
        );
    }
    let raw_bytes = match extract_strict_json_bytes(&instance, body, DEFAULT_JSON_BODY_LIMIT_BYTES)
    {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let req: CompiledBriefCompileRequestWire = match serde_json::from_slice(&raw_bytes) {
        Ok(v) => v,
        Err(_) => {
            return validation(
                &instance,
                "$body",
                "invalid_brief_request",
                "Invalid compiled brief request body.",
            );
        }
    };

    // Validate request fields before opening a write transaction.
    let requested_title = match req.title.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.chars().count() > MAX_TITLE_CHARS
                || trimmed.contains('\0')
            {
                return validation(
                    &instance,
                    "title",
                    "invalid_length",
                    "Title must be between 1 and 160 characters.",
                );
            }
            Some(trimmed.to_owned())
        }
        None => None,
    };

    let mut subject_tickers = Vec::new();
    if let Some(tickers) = req.subject_tickers {
        if tickers.len() > MAX_TICKERS {
            return validation(
                &instance,
                "subject_tickers",
                "too_many_items",
                "At most 5 subject_tickers may be specified.",
            );
        }
        let mut seen = HashSet::new();
        for ticker in tickers {
            if validate_ticker(&ticker).is_err() {
                return validation(
                    &instance,
                    "subject_tickers",
                    "invalid_ticker",
                    "Each subject ticker must match MarketSymbol syntax (uppercase A-Z, 0-9, ., -).",
                );
            }
            if !seen.insert(ticker.clone()) {
                return validation(
                    &instance,
                    "subject_tickers",
                    "duplicate_ticker",
                    "subject_tickers must contain unique symbols.",
                );
            }
            subject_tickers.push(ticker);
        }
    }

    if let NullableOption::Value(ref prev_id) = req.supersedes_brief_id {
        if !is_valid_brief_id(prev_id) {
            return validation(
                &instance,
                "supersedes_brief_id",
                "invalid_identifier",
                "Invalid supersedes_brief_id identifier format.",
            );
        }
    }

    if let Some(ref key) = req.idempotency_key {
        if !valid_idempotency_key(key) {
            return validation(
                &instance,
                "idempotency_key",
                "invalid_idempotency_key",
                "Invalid idempotency_key format.",
            );
        }
    }

    let include_approved_disclosures = req.include_approved_disclosures.unwrap_or(false);
    let supersedes_marker = match &req.supersedes_brief_id {
        NullableOption::Missing => serde_json::json!({"state": "missing"}),
        NullableOption::Null => serde_json::json!({"state": "null"}),
        NullableOption::Value(id) => serde_json::json!({"state": "value", "id": id}),
    };
    let request_sha256 = sha256_hex(
        serde_json::json!({
            "op": "compile_brief",
            "room_id": room_id,
            "title": requested_title,
            "subject_tickers": subject_tickers,
            "supersedes_brief_id": supersedes_marker,
            "include_approved_disclosures": include_approved_disclosures,
        })
        .to_string()
        .as_bytes(),
    );

    let now_utc = now_utc_rfc3339(&state);
    let caller_id = caller.session.principal.principal_id.as_str();

    let mut tx = match state.pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(t) => t,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };
    let access =
        match authorize_room_access_conn(&mut tx, &room_id, caller_id, true, &instance, &now_utc)
            .await
        {
            Ok(a) => a,
            Err(resp) => return resp,
        };

    // Idempotency lookup inside the write transaction.
    if let Some(ref idem_key) = req.idempotency_key {
        let existing = match sqlx::query(
            "SELECT request_sha256, response_json
             FROM compiled_brief_idempotency
             WHERE room_id = ?1 AND principal_id = ?2 AND idempotency_key = ?3",
        )
        .bind(&room_id)
        .bind(caller_id)
        .bind(idem_key)
        .fetch_optional(&mut *tx)
        .await
        {
            Ok(r) => r,
            Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
        };
        if let Some(row) = existing {
            let stored_hash: String = match row.try_get("request_sha256") {
                Ok(h) => h,
                Err(_) => return internal_problem(&instance),
            };
            if stored_hash != request_sha256 {
                return room_conflict_response(
                    RoomConflictCode::ConflictingIdempotencyKey,
                    &instance,
                );
            }
            let stored_json: String = match row.try_get("response_json") {
                Ok(j) => j,
                Err(_) => return internal_problem(&instance),
            };
            let brief: CompiledBrief = match serde_json::from_str(&stored_json) {
                Ok(b) => b,
                Err(_) => return internal_problem(&instance),
            };
            let _ = tx.rollback().await;
            return json_response(StatusCode::CREATED, &brief);
        }
    }

    // Determine monotonic room-wide next_version while scoping supersedes_brief_id
    // strictly to briefs visible to the caller (never leaking hidden owner-private
    // or pre-join brief IDs).
    let max_version: i64 = match sqlx::query_scalar(
        "SELECT COALESCE(MAX(version), 0)
         FROM compiled_briefs
         WHERE room_id = ?1",
    )
    .bind(&room_id)
    .fetch_one(&mut *tx)
    .await
    {
        Ok(v) => v,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };
    let next_version = max_version + 1;

    let supersedes_brief_id = match req.supersedes_brief_id {
        NullableOption::Missing => {
            let prior_rows = match sqlx::query(
                "SELECT brief_id, room_id, version, supersedes_brief_id, title,
                        subject_tickers_json, compiled_by_principal_id, room_visibility,
                        redaction_mode, verdict, stance_label, bull_case_json,
                        dissent_bear_case_json, key_numbers_json, cited_sources_json,
                        open_risks_json, disclaimers_json, source_watermark_seq, compiled_at
                 FROM compiled_briefs
                 WHERE room_id = ?1
                 ORDER BY version DESC, brief_id DESC",
            )
            .bind(&room_id)
            .fetch_all(&mut *tx)
            .await
            {
                Ok(r) => r,
                Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
            };
            let mut visible_latest = None;
            for row in &prior_rows {
                let Some(candidate) = decode_compiled_brief_row(row) else {
                    return internal_problem(&instance);
                };
                if brief_visible_to_member(&candidate, &access) {
                    visible_latest = Some(candidate.brief_id);
                    break;
                }
            }
            visible_latest
        }
        NullableOption::Null => None,
        NullableOption::Value(prev_id) => {
            let prev_row = match sqlx::query(
                "SELECT brief_id, room_id, version, supersedes_brief_id, title,
                        subject_tickers_json, compiled_by_principal_id, room_visibility,
                        redaction_mode, verdict, stance_label, bull_case_json,
                        dissent_bear_case_json, key_numbers_json, cited_sources_json,
                        open_risks_json, disclaimers_json, source_watermark_seq, compiled_at
                 FROM compiled_briefs
                 WHERE brief_id = ?1 AND room_id = ?2
                 LIMIT 1",
            )
            .bind(&prev_id)
            .bind(&room_id)
            .fetch_optional(&mut *tx)
            .await
            {
                Ok(r) => r,
                Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
            };
            let Some(prev_row) = prev_row else {
                return validation(
                    &instance,
                    "supersedes_brief_id",
                    "invalid_brief_reference",
                    "Referenced prior brief does not exist in this room.",
                );
            };
            let Some(prev_brief) = decode_compiled_brief_row(&prev_row) else {
                return internal_problem(&instance);
            };
            if !brief_visible_to_member(&prev_brief, &access) {
                return validation(
                    &instance,
                    "supersedes_brief_id",
                    "invalid_brief_reference",
                    "Referenced prior brief does not exist in this room.",
                );
            }
            Some(prev_id)
        }
    };

    let room_visibility = match determine_room_visibility_conn(
        &mut tx,
        &room_id,
        &access.owner_principal_id,
        caller_id,
    )
    .await
    {
        Ok(v) => v,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };

    let compiled = match compile_from_room_evidence_tx(
        &mut tx,
        &room_id,
        &access,
        room_visibility,
        include_approved_disclosures,
        requested_title.as_deref(),
        &subject_tickers,
        state.mode,
    )
    .await
    {
        Ok(c) => c,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };

    let brief_id = deterministic_brief_id(&room_id, next_version);
    let markdown_url = format!("/api/v1/rooms/{room_id}/briefs/{brief_id}/markdown");

    let brief = CompiledBrief {
        brief_id: brief_id.clone(),
        room_id: room_id.clone(),
        version: next_version,
        supersedes_brief_id: supersedes_brief_id.clone(),
        title: compiled.title,
        subject_tickers,
        compiled_by_principal_id: caller_id.to_owned(),
        room_visibility,
        redaction_mode: compiled.redaction_mode,
        verdict: compiled.verdict,
        stance_label: compiled.stance_label,
        bull_case: compiled.bull_case,
        dissent_bear_case: compiled.dissent_bear_case,
        key_numbers: compiled.key_numbers,
        cited_sources: compiled.cited_sources,
        open_risks: compiled.open_risks,
        disclaimers: compiled.disclaimers,
        source_watermark_seq: compiled.source_watermark_seq,
        markdown_url,
        compiled_at: now_utc.clone(),
    };

    let subject_tickers_json = match serde_json::to_string(&brief.subject_tickers) {
        Ok(s) => s,
        Err(_) => return internal_problem(&instance),
    };
    let bull_case_json = match serde_json::to_string(&brief.bull_case) {
        Ok(s) => s,
        Err(_) => return internal_problem(&instance),
    };
    let dissent_bear_case_json = match serde_json::to_string(&brief.dissent_bear_case) {
        Ok(s) => s,
        Err(_) => return internal_problem(&instance),
    };
    let key_numbers_json = match serde_json::to_string(&brief.key_numbers) {
        Ok(s) => s,
        Err(_) => return internal_problem(&instance),
    };
    let cited_sources_json = match serde_json::to_string(&brief.cited_sources) {
        Ok(s) => s,
        Err(_) => return internal_problem(&instance),
    };
    let open_risks_json = match serde_json::to_string(&brief.open_risks) {
        Ok(s) => s,
        Err(_) => return internal_problem(&instance),
    };
    let disclaimers_json = match serde_json::to_string(&brief.disclaimers) {
        Ok(s) => s,
        Err(_) => return internal_problem(&instance),
    };

    if sqlx::query(
        "INSERT INTO compiled_briefs (
             brief_id, room_id, version, supersedes_brief_id, title,
             subject_tickers_json, compiled_by_principal_id, room_visibility,
             redaction_mode, verdict, stance_label, bull_case_json,
             dissent_bear_case_json, key_numbers_json, cited_sources_json,
             open_risks_json, disclaimers_json, source_watermark_seq, compiled_at
         ) VALUES (
             ?1, ?2, ?3, ?4, ?5,
             ?6, ?7, ?8,
             ?9, ?10, ?11, ?12,
             ?13, ?14, ?15,
             ?16, ?17, ?18, ?19
         )",
    )
    .bind(&brief.brief_id)
    .bind(&brief.room_id)
    .bind(brief.version)
    .bind(&brief.supersedes_brief_id)
    .bind(&brief.title)
    .bind(&subject_tickers_json)
    .bind(&brief.compiled_by_principal_id)
    .bind(brief.room_visibility.as_str())
    .bind(brief.redaction_mode.as_str())
    .bind(&brief.verdict)
    .bind(&brief.stance_label)
    .bind(&bull_case_json)
    .bind(&dissent_bear_case_json)
    .bind(&key_numbers_json)
    .bind(&cited_sources_json)
    .bind(&open_risks_json)
    .bind(&disclaimers_json)
    .bind(brief.source_watermark_seq)
    .bind(&brief.compiled_at)
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return ProblemDetails::unavailable(&instance).into_response();
    }

    if let Some(ref idem_key) = req.idempotency_key {
        let response_json = match serde_json::to_string(&brief) {
            Ok(s) => s,
            Err(_) => return internal_problem(&instance),
        };
        if sqlx::query(
            "INSERT INTO compiled_brief_idempotency (
                 room_id, principal_id, idempotency_key,
                 request_sha256, response_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(&room_id)
        .bind(caller_id)
        .bind(idem_key)
        .bind(&request_sha256)
        .bind(&response_json)
        .bind(&now_utc)
        .execute(&mut *tx)
        .await
        .is_err()
        {
            return ProblemDetails::unavailable(&instance).into_response();
        }
    }

    if tx.commit().await.is_err() {
        return ProblemDetails::unavailable(&instance).into_response();
    }

    json_response(StatusCode::CREATED, &brief)
}

async fn get_brief_markdown(
    State(state): State<CompiledBriefRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    uri: Uri,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let Path((room_id, brief_id)) = match path {
        Ok(p) => p,
        Err(_) => {
            return validation(
                "/api/v1/rooms/briefs/markdown",
                "brief_id",
                "invalid_identifier",
                "Invalid brief path.",
            );
        }
    };
    let instance = format!("/api/v1/rooms/{room_id}/briefs/{brief_id}/markdown");
    if let Err(resp) = reject_unexpected_query(&uri, &instance) {
        return resp;
    }
    if !is_valid_brief_id(&brief_id) {
        return validation(
            &instance,
            "brief_id",
            "invalid_identifier",
            "Invalid brief identifier.",
        );
    }

    let now_utc = now_utc_rfc3339(&state);
    let caller_id = caller.session.principal.principal_id.as_str();
    let mut conn = match state.pool.acquire().await {
        Ok(c) => c,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };
    let access = match authorize_room_access_conn(
        &mut conn, &room_id, caller_id, false, &instance, &now_utc,
    )
    .await
    {
        Ok(a) => a,
        Err(resp) => return resp,
    };

    let row = match sqlx::query(
        "SELECT brief_id, room_id, version, supersedes_brief_id, title,
                subject_tickers_json, compiled_by_principal_id, room_visibility,
                redaction_mode, verdict, stance_label, bull_case_json,
                dissent_bear_case_json, key_numbers_json, cited_sources_json,
                open_risks_json, disclaimers_json, source_watermark_seq, compiled_at
         FROM compiled_briefs
         WHERE room_id = ?1 AND brief_id = ?2
         LIMIT 1",
    )
    .bind(&room_id)
    .bind(&brief_id)
    .fetch_optional(&mut *conn)
    .await
    {
        Ok(r) => r,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };
    let Some(row) = row else {
        return ProblemDetails::not_found(NotFoundCode::NotFound, &instance).into_response();
    };
    let Some(brief) = decode_compiled_brief_row(&row) else {
        return internal_problem(&instance);
    };
    if !brief_visible_to_member(&brief, &access) {
        return ProblemDetails::not_found(NotFoundCode::NotFound, &instance).into_response();
    }

    let markdown = render_compiled_brief_markdown(&brief);
    let filename = safe_markdown_filename(&brief);
    let disposition = format!("attachment; filename=\"{filename}\"");
    let mut response = (StatusCode::OK, markdown).into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/markdown"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(val) = HeaderValue::from_str(&disposition) {
        headers.insert(CONTENT_DISPOSITION, val);
    }
    response
}

// ============================================================================
// Unit & integration tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::SessionPrincipal;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use terminalq_store::migrations;
    use tower::ServiceExt;

    async fn setup_test_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(":memory:")
                    .foreign_keys(true),
            )
            .await
            .unwrap();
        migrations::migrate(&pool).await.unwrap();

        sqlx::query(
            "INSERT INTO principals (id, kind, display_name, created_at)
             VALUES
               ('prn_owner_human', 'human', 'Owner', '2026-01-10T09:00:00Z'),
               ('prn_member_human', 'human', 'Analyst', '2026-01-10T09:00:00Z'),
               ('prn_viewer_human', 'human', 'Viewer', '2026-01-10T09:00:00Z'),
               ('prn_bot_atlas', 'bot', 'ATLAS', '2026-01-10T09:00:00Z'),
               ('prn_bot_vigil', 'bot', 'VIGIL', '2026-01-10T09:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        // Shared room with owner + member + viewer + bots
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES
               ('room_shared_wire', 'prn_owner_human', 'Shared Night Wire', '2026-01-10T09:00:00Z'),
               ('room_owner_desk', 'prn_owner_human', 'Owner Private Desk', '2026-01-10T09:00:00Z'),
               ('room_temp_exp', 'prn_owner_human', 'Expired Temp Room', '2026-01-10T09:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        for (room_id, pid, role, seq) in [
            ("room_shared_wire", "prn_owner_human", "owner", 1),
            ("room_shared_wire", "prn_member_human", "member", 1),
            ("room_shared_wire", "prn_viewer_human", "viewer", 1),
            ("room_owner_desk", "prn_owner_human", "owner", 1),
            ("room_temp_exp", "prn_owner_human", "owner", 1),
        ] {
            let table_role = if role == "viewer" { "member" } else { role };
            sqlx::query(
                "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
                 VALUES (?1, ?2, ?3)",
            )
            .bind(room_id)
            .bind(pid)
            .bind(table_role)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT OR REPLACE INTO room_member_details
                     (room_id, principal_id, room_role, status, handle, joined_at, history_visible_from_seq)
                 VALUES (?1, ?2, ?3, 'active', ?4, '2026-01-10T09:00:00Z', ?5)",
            )
            .bind(room_id)
            .bind(pid)
            .bind(role)
            .bind(format!("@{pid}"))
            .bind(seq)
            .execute(&pool)
            .await
            .unwrap();
        }

        // Configure expired temp room
        sqlx::query(
            "UPDATE room_settings
             SET room_kind = 'temporary', room_status = 'active',
                 backup_excluded = 1, durable_memory_enabled = 0,
                 expires_at = '2026-06-01T00:00:00Z', updated_at = '2026-01-10T09:00:00Z'
             WHERE room_id = 'room_temp_exp'",
        )
        .execute(&pool)
        .await
        .unwrap();

        // Seed owner-private portfolio position with secret ticker & quantity
        sqlx::query(
            "INSERT INTO owner_portfolio_state (
                 mode, owner_principal_id, revision, base_currency,
                 single_name_cap_tenths_pct, target_equity_tenths_pct,
                 target_fixed_income_tenths_pct, target_cash_tenths_pct,
                 positions_json, updated_at
             ) VALUES (
                 'synthetic', 'prn_owner_human', 1, 'USD',
                 250, 700, 200, 100,
                 '[{\"ticker\":\"NVDA\",\"quantity\":9999.0,\"avg_cost_usd\":110.0},{\"ticker\":\"SECRETCO\",\"quantity\":7777.0,\"avg_cost_usd\":50.0}]',
                 '2026-12-31T20:00:00Z'
             )",
        )
        .execute(&pool)
        .await
        .unwrap();

        // Seed blobs & documents: one owner_private, one room_shared in room_shared_wire
        let sha_priv = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let sha_pub = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        sqlx::query(
            "INSERT INTO document_blobs (sha256, byte_size, ref_count, relative_path, created_at)
             VALUES
               (?1, 128, 1, 'blobs/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', '2026-12-31T21:00:00Z'),
               (?2, 256, 1, 'blobs/bb/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', '2026-12-31T21:01:00Z')",
        )
        .bind(sha_priv)
        .bind(sha_pub)
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO documents (
                 document_id, room_id, owner_principal_id, filename, mime_type,
                 kind, scope, sha256, byte_size, extraction_status, unit_count,
                 chunk_count, license_class, warnings_json, room_seq, created_at
             ) VALUES
               ('doc_priv_0001', 'room_shared_wire', 'prn_owner_human', 'PRIVATE-TAX-LOT-SECRET.pdf',
                'application/pdf', 'pdf', 'owner_private', ?1, 128, 'extracted', 1, 1, 'user_supplied', '[]', 2, '2026-12-31T21:00:00Z'),
               ('doc_pub_0001', 'room_shared_wire', 'prn_owner_human', 'Q3-public-transcript.pdf',
                'application/pdf', 'pdf', 'room_shared', ?2, 256, 'extracted', 1, 1, 'user_supplied', '[]', 3, '2026-12-31T21:01:00Z')",
        )
        .bind(sha_priv)
        .bind(sha_pub)
        .execute(&pool)
        .await
        .unwrap();

        // Seed room-visible synthesis + bull + VIGIL dissent messages in room_shared_wire
        sqlx::query(
            "INSERT INTO room_messages (
                 contribution_id, room_id, room_seq, message_order, author_principal_id,
                 contribution_kind, title, body, summary, status, stance, created_at
             ) VALUES
               ('msg_001', 'room_shared_wire', 1, 1, 'prn_bot_atlas', 'synthesis', 'NVDA Brief',
                'STANCE: HOLD core exposure pending next 10-Q gross margin print.',
                'STANCE: HOLD core exposure pending next 10-Q gross margin print.',
                'filed', 'supports', '2026-12-31T21:05:00Z'),
               ('msg_002', 'room_shared_wire', 4, 2, 'prn_bot_vigil', 'message', 'Dissent',
                'Hyperscale capex concentration creates downside elasticity.',
                'Hyperscale capex concentration creates downside elasticity.',
                'filed', 'challenges', '2026-12-31T21:06:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        pool
    }

    fn app_and_cookie(
        pool: SqlitePool,
        principal_id: &'static str,
        kind: &'static str,
        role: &'static str,
    ) -> (Router, String) {
        let auth = AuthState::from_bootstrap_secret_for_principal(
            "test-secret-1234",
            Mode::Synthetic,
            SessionPrincipal {
                principal_id,
                kind,
                display_name: principal_id,
                role,
                owner_principal_id: if kind == "bot" {
                    Some("prn_owner_human")
                } else {
                    None
                },
            },
        );
        let established = auth.exchange("test-secret-1234").expect("exchange");
        let app = router(CompiledBriefRoutesState::new(auth, Mode::Synthetic, pool));
        (app, format!("tq_session={}", established.credential))
    }

    #[tokio::test]
    async fn shared_room_compile_and_markdown_strictly_exclude_owner_private_data() {
        let pool = setup_test_pool().await;
        let (owner_app, owner_cookie) =
            app_and_cookie(pool.clone(), "prn_owner_human", "human", "owner");
        let (viewer_app, viewer_cookie) =
            app_and_cookie(pool.clone(), "prn_viewer_human", "human", "member");

        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/rooms/room_shared_wire/briefs")
            .header("host", "127.0.0.1:7313")
            .header("origin", "http://127.0.0.1:7313")
            .header("cookie", &owner_cookie)
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"title":"NVDA Shared Brief","subject_tickers":["NVDA"],"idempotency_key":"idem-brief-0001"}"#,
            ))
            .unwrap();
        let resp = owner_app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        assert_eq!(
            resp.headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body_str = std::str::from_utf8(&bytes).unwrap();

        // Zero private portfolio or owner_private document leaks in JSON!
        assert!(!body_str.contains("PRIVATE-TAX-LOT-SECRET"));
        assert!(!body_str.contains("doc_priv_0001"));
        assert!(!body_str.contains("SECRETCO"));
        assert!(!body_str.contains("9999"));
        assert!(!body_str.contains("7777"));

        let brief: CompiledBrief = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(brief.version, 1);
        assert_eq!(brief.room_visibility, RoomVisibility::Shared);
        assert_eq!(
            brief.redaction_mode,
            CompiledBriefRedactionMode::OwnerPrivateExcluded
        );
        assert_eq!(brief.stance_label.as_deref(), Some("HOLD"));
        assert!(brief.dissent_bear_case.iter().any(|d| d.contains("VIGIL")));
        assert!(
            brief
                .cited_sources
                .iter()
                .any(|s| s.title == "Q3-public-transcript.pdf")
        );
        assert!(
            !brief
                .cited_sources
                .iter()
                .any(|s| s.citation_id.contains("doc_priv_0001"))
        );

        // Idempotent retry returns exact same brief without incrementing version
        let retry_req = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/rooms/room_shared_wire/briefs")
            .header("host", "127.0.0.1:7313")
            .header("origin", "http://127.0.0.1:7313")
            .header("cookie", &owner_cookie)
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"title":"NVDA Shared Brief","subject_tickers":["NVDA"],"idempotency_key":"idem-brief-0001"}"#,
            ))
            .unwrap();
        let retry_resp = owner_app.clone().oneshot(retry_req).await.unwrap();
        assert_eq!(retry_resp.status(), StatusCode::CREATED);
        let retry_bytes = retry_resp.into_body().collect().await.unwrap().to_bytes();
        let retry_brief: CompiledBrief = serde_json::from_slice(&retry_bytes).unwrap();
        assert_eq!(retry_brief.brief_id, brief.brief_id);
        assert_eq!(retry_brief.version, 1);

        // Viewer can download deterministic Markdown export with strict headers & zero private leaks
        let md_req = Request::builder()
            .method(Method::GET)
            .uri(&brief.markdown_url)
            .header("host", "127.0.0.1:7313")
            .header("cookie", &viewer_cookie)
            .body(Body::empty())
            .unwrap();
        let md_resp = viewer_app.clone().oneshot(md_req).await.unwrap();
        assert_eq!(md_resp.status(), StatusCode::OK);
        assert_eq!(
            md_resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/markdown")
        );
        assert_eq!(
            md_resp
                .headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert_eq!(
            md_resp
                .headers()
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        let disp = md_resp
            .headers()
            .get(CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap();
        assert!(disp.starts_with("attachment; filename=\""));
        assert!(disp.ends_with(".md\""));
        let md_bytes = md_resp.into_body().collect().await.unwrap().to_bytes();
        let md_text = std::str::from_utf8(&md_bytes).unwrap();
        assert!(md_text.contains("# NVDA Shared Brief"));
        assert!(md_text.contains("## Verdict"));
        assert!(md_text.contains("## Dissent / Bear Case"));
        assert!(md_text.contains("VIGIL:"));
        assert!(md_text.contains("Q3-public-transcript.pdf"));
        assert!(!md_text.contains("PRIVATE-TAX-LOT-SECRET"));
        assert!(!md_text.contains("doc_priv_0001"));
        assert!(!md_text.contains("SECRETCO"));
        assert!(!md_text.contains("9999"));

        // Viewer is denied compile mutation (403 Forbidden)
        let viewer_post = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/rooms/room_shared_wire/briefs")
            .header("host", "127.0.0.1:7313")
            .header("origin", "http://127.0.0.1:7313")
            .header("cookie", &viewer_cookie)
            .header("content-type", "application/json")
            .body(Body::from(r#"{}"#))
            .unwrap();
        let viewer_resp = viewer_app.clone().oneshot(viewer_post).await.unwrap();
        assert_eq!(viewer_resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn owner_private_room_unredacted_and_expired_temp_room_blocked() {
        let pool = setup_test_pool().await;
        let (app, owner_cookie) = app_and_cookie(pool, "prn_owner_human", "human", "owner");

        // Owner-private room gets owner_room_unredacted & version lineage v1 -> v2
        let req1 = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/rooms/room_owner_desk/briefs")
            .header("host", "127.0.0.1:7313")
            .header("origin", "http://127.0.0.1:7313")
            .header("cookie", &owner_cookie)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"subject_tickers":["NVDA"]}"#))
            .unwrap();
        let resp1 = app.clone().oneshot(req1).await.unwrap();
        assert_eq!(resp1.status(), StatusCode::CREATED);
        let b1: CompiledBrief =
            serde_json::from_slice(&resp1.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(b1.room_visibility, RoomVisibility::OwnerPrivate);
        assert_eq!(
            b1.redaction_mode,
            CompiledBriefRedactionMode::OwnerRoomUnredacted
        );
        assert_eq!(b1.version, 1);
        assert!(b1.supersedes_brief_id.is_none());
        assert!(b1.key_numbers.iter().any(|k| k.metric.contains("NVDA")));

        let req2 = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/rooms/room_owner_desk/briefs")
            .header("host", "127.0.0.1:7313")
            .header("origin", "http://127.0.0.1:7313")
            .header("cookie", &owner_cookie)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"subject_tickers":["NVDA"]}"#))
            .unwrap();
        let resp2 = app.clone().oneshot(req2).await.unwrap();
        assert_eq!(resp2.status(), StatusCode::CREATED);
        let b2: CompiledBrief =
            serde_json::from_slice(&resp2.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(b2.version, 2);
        assert_eq!(
            b2.supersedes_brief_id.as_deref(),
            Some(b1.brief_id.as_str())
        );

        // Expired temp room: GET -> 403, POST -> 409
        let exp_get = Request::builder()
            .method(Method::GET)
            .uri("/api/v1/rooms/room_temp_exp/briefs")
            .header("host", "127.0.0.1:7313")
            .header("cookie", &owner_cookie)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(exp_get).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );

        let exp_post = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/rooms/room_temp_exp/briefs")
            .header("host", "127.0.0.1:7313")
            .header("origin", "http://127.0.0.1:7313")
            .header("cookie", &owner_cookie)
            .header("content-type", "application/json")
            .body(Body::from(r#"{}"#))
            .unwrap();
        assert_eq!(
            app.clone().oneshot(exp_post).await.unwrap().status(),
            StatusCode::CONFLICT
        );
    }

    #[tokio::test]
    async fn sharing_owner_private_room_never_exposes_prior_unredacted_briefs_to_non_owners() {
        let pool = setup_test_pool().await;
        let (owner_app, owner_cookie) =
            app_and_cookie(pool.clone(), "prn_owner_human", "human", "owner");

        // 1. Compile an unredacted brief while room_owner_desk is strictly owner-private.
        let compile_req = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/rooms/room_owner_desk/briefs")
            .header("host", "127.0.0.1:7313")
            .header("origin", "http://127.0.0.1:7313")
            .header("cookie", &owner_cookie)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"subject_tickers":["NVDA"]}"#))
            .unwrap();
        let compile_resp = owner_app.clone().oneshot(compile_req).await.unwrap();
        assert_eq!(compile_resp.status(), StatusCode::CREATED);
        let unredacted: CompiledBrief =
            serde_json::from_slice(&compile_resp.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(unredacted.room_visibility, RoomVisibility::OwnerPrivate);
        assert_eq!(
            unredacted.redaction_mode,
            CompiledBriefRedactionMode::OwnerRoomUnredacted
        );

        // 2. Later invite a non-owner member & viewer to room_owner_desk (with full history seq=1).
        for (pid, room_role) in [
            ("prn_member_human", "member"),
            ("prn_viewer_human", "viewer"),
        ] {
            sqlx::query(
                "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
                 VALUES ('room_owner_desk', ?1, 'member')",
            )
            .bind(pid)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT OR REPLACE INTO room_member_details
                     (room_id, principal_id, room_role, status, handle, joined_at, history_visible_from_seq)
                 VALUES ('room_owner_desk', ?1, ?2, 'active', ?3, '2026-12-31T22:15:00Z', 1)",
            )
            .bind(pid)
            .bind(room_role)
            .bind(format!("@{pid}"))
            .execute(&pool)
            .await
            .unwrap();
        }

        // 3. Neither invited member nor viewer can list or export the prior unredacted brief.
        for pid in ["prn_member_human", "prn_viewer_human"] {
            let (member_app, member_cookie) = app_and_cookie(pool.clone(), pid, "human", "member");
            let list_req = Request::builder()
                .method(Method::GET)
                .uri("/api/v1/rooms/room_owner_desk/briefs")
                .header("host", "127.0.0.1:7313")
                .header("cookie", &member_cookie)
                .body(Body::empty())
                .unwrap();
            let list_resp = member_app.clone().oneshot(list_req).await.unwrap();
            assert_eq!(list_resp.status(), StatusCode::OK);
            let list_bytes = list_resp.into_body().collect().await.unwrap().to_bytes();
            let list_val: serde_json::Value = serde_json::from_slice(&list_bytes).unwrap();
            assert_eq!(list_val["total"], 0);
            assert!(list_val["items"].as_array().unwrap().is_empty());

            let md_req = Request::builder()
                .method(Method::GET)
                .uri(&unredacted.markdown_url)
                .header("host", "127.0.0.1:7313")
                .header("cookie", &member_cookie)
                .body(Body::empty())
                .unwrap();
            let md_resp = member_app.clone().oneshot(md_req).await.unwrap();
            assert_eq!(md_resp.status(), StatusCode::NOT_FOUND);
        }

        // 4. Owner still sees and exports their prior brief.
        let owner_md_req = Request::builder()
            .method(Method::GET)
            .uri(&unredacted.markdown_url)
            .header("host", "127.0.0.1:7313")
            .header("cookie", &owner_cookie)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            owner_app
                .clone()
                .oneshot(owner_md_req)
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        // 5. Non-owner compiling after sharing does NOT link supersedes_brief_id
        //    to the hidden unredacted brief, and explicit reference is rejected (400).
        let (member_app, member_cookie) =
            app_and_cookie(pool.clone(), "prn_member_human", "human", "member");
        let explicit_hidden = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/rooms/room_owner_desk/briefs")
            .header("host", "127.0.0.1:7313")
            .header("origin", "http://127.0.0.1:7313")
            .header("cookie", &member_cookie)
            .header("content-type", "application/json")
            .body(Body::from(format!(
                r#"{{"supersedes_brief_id":"{}"}}"#,
                unredacted.brief_id
            )))
            .unwrap();
        assert_eq!(
            member_app
                .clone()
                .oneshot(explicit_hidden)
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );

        // Give member a late-join history boundary (seq 10) with no post-join messages yet.
        sqlx::query(
            "UPDATE room_member_details
             SET history_visible_from_seq = 10
             WHERE room_id = 'room_owner_desk' AND principal_id = 'prn_member_human'",
        )
        .execute(&pool)
        .await
        .unwrap();

        let member_compile = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/rooms/room_owner_desk/briefs")
            .header("host", "127.0.0.1:7313")
            .header("origin", "http://127.0.0.1:7313")
            .header("cookie", &member_cookie)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"title":"Post-Join Shared Brief"}"#))
            .unwrap();
        let member_resp = member_app.clone().oneshot(member_compile).await.unwrap();
        assert_eq!(member_resp.status(), StatusCode::CREATED);
        let member_brief: CompiledBrief =
            serde_json::from_slice(&member_resp.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(member_brief.version, 2);
        assert!(member_brief.supersedes_brief_id.is_none());
        assert_eq!(member_brief.source_watermark_seq, 10);

        // Late-joining member can immediately list and export the brief they just compiled.
        let member_list = Request::builder()
            .method(Method::GET)
            .uri("/api/v1/rooms/room_owner_desk/briefs")
            .header("host", "127.0.0.1:7313")
            .header("cookie", &member_cookie)
            .body(Body::empty())
            .unwrap();
        let list_resp = member_app.clone().oneshot(member_list).await.unwrap();
        assert_eq!(list_resp.status(), StatusCode::OK);
        let list_val: serde_json::Value =
            serde_json::from_slice(&list_resp.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(list_val["total"], 1);
        assert_eq!(list_val["items"][0]["brief_id"], member_brief.brief_id);

        let member_md = Request::builder()
            .method(Method::GET)
            .uri(&member_brief.markdown_url)
            .header("host", "127.0.0.1:7313")
            .header("cookie", &member_cookie)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            member_app
                .clone()
                .oneshot(member_md)
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
}
