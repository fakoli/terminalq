//! Local SQLite Thesis & Decision Journal REST routes (PRD-15 `T1505`):
//! - `GET    /api/v1/rooms/{room_id}/theses`
//! - `POST   /api/v1/rooms/{room_id}/theses`
//! - `PATCH  /api/v1/rooms/{room_id}/theses/{thesis_id}`
//! - `DELETE /api/v1/rooms/{room_id}/theses/{thesis_id}`
//!
//! Security & contract invariants:
//! - Requires authenticated session cookie and active room membership via
//!   `room_member_details`. Read-only `viewer` principals retain permitted read
//!   access (`GET`) while being denied all mutations (`POST`/`PATCH`/`DELETE`)
//!   with HTTP `403 Forbidden`.
//! - Non-human principals (bots) are denied mutations (`403 Forbidden`).
//! - `PATCH` and `DELETE` enforce author/room-owner scoping (`author_principal_id`
//!   or room `owner`).
//! - All timestamps normalize strictly to RFC3339 UTC ending with `Z`.
//! - Server owns derived truth: `stance_label`, `review_status` (`due` computed
//!   against `now_utc >= target_review_at`), `review_status_label`, `due_count`,
//!   and server-verified `reference_price_*` snapshot (deterministic offline
//!   fixtures in synthetic mode; bounded non-blocking adapter lookup in live mode).
//! - Linked brief and artifact references are validated atomically inside the
//!   write transaction against `room_id`.
//! - Strict JSON parsing (`application/json`, bounded body size, duplicate-key
//!   rejection, `deny_unknown_fields`), RFC 9457 Problem errors, and
//!   `Cache-Control: no-store` + `X-Content-Type-Options: nosniff` on all responses.

#![forbid(unsafe_code)]

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch};
use axum::{Extension, Router, middleware};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::collections::HashSet;
use terminalq_domain::identity::PrincipalId;
use terminalq_live::adapters::AdapterRequestContext;
use terminalq_live::adapters::market_quotes::{MarketQuotesAdapter, MarketQuotesProviderConfig};
use terminalq_live::cache::RevocationBus as LiveRevocationBus;
use terminalq_live::http_client::{BoundedHttpClient, HttpClientConfig};
use terminalq_store::room_lifecycle::{RoomConflictCode, is_contract_identifier};
use terminalq_store::thesis_journal::{
    CreateThesisInput, PatchField, PersistedThesisReviewStatus, ReferencePriceSnapshot,
    ThesisEntry, ThesisJournalError, ThesisListFilter, ThesisStance, UpdateThesisInput,
    create_thesis_tx, delete_thesis_tx, list_room_theses_tx, lookup_idempotency_tx,
    normalize_rfc3339_utc, update_thesis_tx, validate_thesis_id, validate_ticker,
};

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

pub const ROOM_THESES_PATH: &str = "/api/v1/rooms/{room_id}/theses";
pub const ROOM_THESIS_ITEM_PATH: &str = "/api/v1/rooms/{room_id}/theses/{thesis_id}";

const SYNTHETIC_NOW_RFC3339: &str = "2026-12-31T22:12:00Z";
const LIVE_MARKET_QUOTES_BASE_URL_ENV: &str = "TERMINALQ_LIVE_MARKET_QUOTES_BASE_URL";

#[derive(Clone)]
pub struct ThesisRoutesState {
    pub auth: AuthState,
    pub mode: Mode,
    pub pool: SqlitePool,
    pub market_quotes_base_url: Option<String>,
    pub synthetic_now_override: Option<String>,
}

impl ThesisRoutesState {
    pub fn new(auth: AuthState, mode: Mode, pool: SqlitePool) -> Self {
        Self {
            auth,
            mode,
            pool,
            market_quotes_base_url: std::env::var(LIVE_MARKET_QUOTES_BASE_URL_ENV)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty()),
            synthetic_now_override: None,
        }
    }

    pub fn with_synthetic_now(mut self, now_utc: impl Into<String>) -> Self {
        self.synthetic_now_override = Some(now_utc.into());
        self
    }

    pub fn with_market_quotes_base_url(mut self, base_url: Option<String>) -> Self {
        self.market_quotes_base_url = base_url;
        self
    }
}

pub fn router(state: ThesisRoutesState) -> Router {
    let guard_state = PolicyGuardState::new(state.auth.clone(), state.mode);
    Router::new()
        .route(ROOM_THESES_PATH, get(list_theses).post(create_thesis))
        .route(
            ROOM_THESIS_ITEM_PATH,
            patch(update_thesis).delete(delete_thesis),
        )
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
enum PatchOption<T> {
    #[default]
    Missing,
    Clear,
    Set(T),
}

fn deserialize_patch_option<'de, D, T>(deserializer: D) -> Result<PatchOption<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    match Option::<T>::deserialize(deserializer)? {
        Some(value) => Ok(PatchOption::Set(value)),
        None => Ok(PatchOption::Clear),
    }
}

/// Deserializes an optional field that is NOT nullable in OpenAPI: omitting the
/// key yields `None` (via `#[serde(default)]`), whereas an explicit JSON `null`
/// fails deserialization cleanly so the endpoint returns `400 ValidationProblem`.
fn deserialize_non_null_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

impl<T> From<PatchOption<T>> for PatchField<T> {
    fn from(value: PatchOption<T>) -> Self {
        match value {
            PatchOption::Missing => Self::Missing,
            PatchOption::Clear => Self::Clear,
            PatchOption::Set(v) => Self::Set(v),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThesisCreateRequestWire {
    #[serde(default)]
    ticker: Option<String>,
    topic: String,
    stance: ThesisStance,
    thesis_summary: String,
    invalidation_trigger: String,
    target_review_at: String,
    #[serde(default)]
    linked_brief_id: Option<String>,
    #[serde(default)]
    linked_artifact_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThesisUpdateRequestWire {
    expected_revision: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    topic: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    stance: Option<ThesisStance>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    thesis_summary: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    invalidation_trigger: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    target_review_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    review_status: Option<PersistedThesisReviewStatus>,
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    outcome_note: PatchOption<String>,
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    linked_brief_id: PatchOption<String>,
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    linked_artifact_id: PatchOption<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    idempotency_key: Option<String>,
}

#[derive(Debug, Serialize)]
struct ThesisEntryListResponseWire {
    room_id: String,
    items: Vec<ThesisEntry>,
    total: usize,
    due_count: usize,
}

#[derive(Debug, Serialize)]
struct ThesisDeleteResultWire {
    thesis_id: String,
    room_id: String,
    deleted: bool,
}

struct RoomAccessContext {
    room_role: String,
}

// ============================================================================
// Helpers: clock, query parsing, authorization, reference prices, fingerprints
// ============================================================================

fn now_utc_rfc3339(state: &ThesisRoutesState) -> String {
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
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn decode_query_component(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return None;
                }
                let hi = (bytes[i + 1] as char).to_digit(16)?;
                let lo = (bytes[i + 2] as char).to_digit(16)?;
                out.push(((hi << 4) | lo) as u8);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

#[allow(clippy::result_large_err)]
fn parse_list_query(uri: &Uri, instance: &str) -> Result<ThesisListFilter, Response> {
    let Some(raw_query) = uri.query() else {
        return Ok(ThesisListFilter::default());
    };
    if raw_query.is_empty() {
        return Ok(ThesisListFilter::default());
    }
    let mut filter = ThesisListFilter::default();
    let mut seen_keys = HashSet::new();

    for segment in raw_query.split('&') {
        if segment.is_empty() {
            return Err(validation(
                instance,
                "$query",
                "invalid_query_param",
                "Empty query segment is not permitted.",
            ));
        }
        let Some((raw_key, raw_val)) = segment.split_once('=') else {
            return Err(validation(
                instance,
                "$query",
                "invalid_query_param",
                "Query parameters must have key=value format.",
            ));
        };
        let (Some(key), Some(value)) = (
            decode_query_component(raw_key),
            decode_query_component(raw_val),
        ) else {
            return Err(validation(
                instance,
                "$query",
                "invalid_query_param",
                "Malformed percent-encoded query parameter.",
            ));
        };
        if !seen_keys.insert(key.clone()) {
            return Err(validation(
                instance,
                "$query",
                "duplicate_query_param",
                "Duplicate query parameter is not permitted.",
            ));
        }
        match key.as_str() {
            "ticker" => {
                if validate_ticker(&value).is_err() {
                    return Err(validation(
                        instance,
                        "ticker",
                        "invalid_ticker",
                        "Invalid ticker filter.",
                    ));
                }
                filter.ticker = Some(value);
            }
            "stance" => {
                let Some(stance) = ThesisStance::parse(&value) else {
                    return Err(validation(
                        instance,
                        "stance",
                        "invalid_stance",
                        "Stance must be one of watch, hold, trim, pass.",
                    ));
                };
                filter.stance = Some(stance);
            }
            "due_only" => match value.as_str() {
                "true" => filter.due_only = true,
                "false" => filter.due_only = false,
                _ => {
                    return Err(validation(
                        instance,
                        "due_only",
                        "invalid_boolean",
                        "due_only must be true or false.",
                    ));
                }
            },
            _ => {
                return Err(validation(
                    instance,
                    "$query",
                    "unknown_query_param",
                    "Unsupported query parameter.",
                ));
            }
        }
    }
    Ok(filter)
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
        "SELECT rs.room_status, rs.room_kind, rs.expires_at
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
        "SELECT rmd.room_role, rmd.status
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
    if status != "active" {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }
    if require_writer && !matches!(room_role.as_str(), "owner" | "member") {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }

    // Expired temporary rooms must become inaccessible on BOTH reads (403) and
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
    Ok(RoomAccessContext { room_role })
}

fn synthetic_reference_price(symbol: &str, as_of_utc: &str) -> Option<ReferencePriceSnapshot> {
    let price_cents: i64 = match symbol {
        "NVDA" => 13_842,
        "AAPL" => 22_915,
        "MSFT" => 44_680,
        "SPY" => 59_620,
        "QQQ" => 51_874,
        "TSM" => 19_830,
        "AMZN" => 21_204,
        "AMD" => 14_250,
        "SOXX" => 22_410,
        _ => {
            // Deterministic FNV-1a price matching `market_ticker::synthetic_quote`.
            let mut hash: u64 = 14_695_981_039_346_656_037;
            for b in symbol.bytes() {
                hash ^= u64::from(b);
                hash = hash.wrapping_mul(1_099_511_628_211);
            }
            2_500 + (hash % 47_500) as i64
        }
    };
    ReferencePriceSnapshot::from_cents(price_cents, "USD", as_of_utc).ok()
}

/// Resolves a server-verified reference price strictly BEFORE opening any SQLite
/// write transaction. Never issues outbound network requests in synthetic mode.
async fn resolve_reference_price(
    state: &ThesisRoutesState,
    caller_id: &str,
    ticker: Option<&str>,
    now_utc: &str,
) -> Option<ReferencePriceSnapshot> {
    let symbol = ticker?;
    match state.mode {
        Mode::Synthetic => synthetic_reference_price(symbol, now_utc),
        Mode::Live => {
            let base_url = state.market_quotes_base_url.as_deref()?;
            let http = BoundedHttpClient::new(HttpClientConfig::default()).ok()?;
            let cfg = MarketQuotesProviderConfig::new(
                "market_quotes",
                "Market Quotes",
                base_url.to_owned(),
            );
            let adapter = MarketQuotesAdapter::new(http, cfg, LiveRevocationBus::new()).ok()?;
            let pid = PrincipalId::parse(caller_id).ok()?;
            let now_dt = parse_utc_timestamp(now_utc)?;
            let ctx = AdapterRequestContext::without_binding(pid, 1, now_dt);
            let env = adapter.fetch_quote(&ctx, symbol).await.ok()?;
            let quote = env.payload?;
            if !quote.price.is_finite() || quote.price < 0.0 || quote.price > 1e12 {
                return None;
            }
            let cents = (quote.price * 100.0).round() as i64;
            let currency = quote.currency.to_ascii_uppercase();
            let as_of = env
                .observation_time
                .map(|ts| ts.to_rfc3339_opts(SecondsFormat::Secs, true))
                .unwrap_or_else(|| now_utc.to_owned());
            ReferencePriceSnapshot::from_cents(cents, &currency, &as_of).ok()
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn create_request_sha256(
    room_id: &str,
    req: &ThesisCreateRequestWire,
    normalized_target_review_at: &str,
) -> String {
    let canonical = serde_json::json!({
        "op": "create",
        "room_id": room_id,
        "ticker": req.ticker,
        "topic": req.topic.trim(),
        "stance": req.stance.as_str(),
        "thesis_summary": req.thesis_summary.trim(),
        "invalidation_trigger": req.invalidation_trigger.trim(),
        "target_review_at": normalized_target_review_at,
        "linked_brief_id": req.linked_brief_id,
        "linked_artifact_id": req.linked_artifact_id,
    });
    sha256_hex(canonical.to_string().as_bytes())
}

fn patch_option_marker(opt: &PatchOption<String>) -> serde_json::Value {
    match opt {
        PatchOption::Missing => serde_json::json!({"state": "missing"}),
        PatchOption::Clear => serde_json::json!({"state": "clear"}),
        PatchOption::Set(v) => serde_json::json!({"state": "set", "value": v.trim()}),
    }
}

fn update_request_sha256(
    room_id: &str,
    thesis_id: &str,
    req: &ThesisUpdateRequestWire,
    normalized_target_review_at: Option<&str>,
) -> String {
    let canonical = serde_json::json!({
        "op": "update",
        "room_id": room_id,
        "thesis_id": thesis_id,
        "expected_revision": req.expected_revision,
        "topic": req.topic.as_deref().map(str::trim),
        "stance": req.stance.map(ThesisStance::as_str),
        "thesis_summary": req.thesis_summary.as_deref().map(str::trim),
        "invalidation_trigger": req.invalidation_trigger.as_deref().map(str::trim),
        "target_review_at": normalized_target_review_at,
        "review_status": req.review_status.map(PersistedThesisReviewStatus::as_str),
        "outcome_note": patch_option_marker(&req.outcome_note),
        "linked_brief_id": patch_option_marker(&req.linked_brief_id),
        "linked_artifact_id": patch_option_marker(&req.linked_artifact_id),
    });
    sha256_hex(canonical.to_string().as_bytes())
}

fn map_store_error(err: ThesisJournalError, instance: &str) -> Response {
    match err {
        ThesisJournalError::Validation {
            field,
            code,
            message,
        } => validation(instance, field, code, message),
        ThesisJournalError::Forbidden => {
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
        }
        ThesisJournalError::NotFound => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        ThesisJournalError::StaleRevision => {
            room_conflict_response(RoomConflictCode::StaleRevision, instance)
        }
        ThesisJournalError::ConflictingIdempotencyKey => {
            room_conflict_response(RoomConflictCode::ConflictingIdempotencyKey, instance)
        }
        ThesisJournalError::Database(_) => ProblemDetails::unavailable(instance).into_response(),
        ThesisJournalError::CorruptData(_) => internal_problem(instance),
    }
}

// ============================================================================
// Route handlers
// ============================================================================

async fn list_theses(
    State(state): State<ThesisRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    uri: Uri,
    room_path: Result<Path<String>, PathRejection>,
) -> Response {
    let Path(room_id) = match room_path {
        Ok(p) => p,
        Err(_) => {
            return validation(
                "/api/v1/rooms/theses",
                "room_id",
                "invalid_identifier",
                "Invalid room path.",
            );
        }
    };
    let instance = format!("/api/v1/rooms/{room_id}/theses");
    let filter = match parse_list_query(&uri, &instance) {
        Ok(f) => f,
        Err(resp) => return resp,
    };
    let now_utc = now_utc_rfc3339(&state);
    let caller_id = caller.session.principal.principal_id.as_str();

    let mut conn = match state.pool.acquire().await {
        Ok(c) => c,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };
    if let Err(resp) =
        authorize_room_access_conn(&mut conn, &room_id, caller_id, false, &instance, &now_utc).await
    {
        return resp;
    }

    match list_room_theses_tx(&mut conn, &room_id, &filter, &now_utc).await {
        Ok(res) => json_response(
            StatusCode::OK,
            ThesisEntryListResponseWire {
                room_id: res.room_id,
                items: res.items,
                total: res.total,
                due_count: res.due_count,
            },
        ),
        Err(err) => map_store_error(err, &instance),
    }
}

async fn create_thesis(
    State(state): State<ThesisRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    uri: Uri,
    room_path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let Path(room_id) = match room_path {
        Ok(p) => p,
        Err(_) => {
            return validation(
                "/api/v1/rooms/theses",
                "room_id",
                "invalid_identifier",
                "Invalid room path.",
            );
        }
    };
    let instance = format!("/api/v1/rooms/{room_id}/theses");
    if let Err(resp) = reject_unexpected_query(&uri, &instance) {
        return resp;
    }
    if caller.session.principal.kind != "human" {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
    }
    if !is_application_json(&headers) {
        return validation(
            &instance,
            "content-type",
            "invalid_content_type",
            "Expected application/json request body.",
        );
    }
    let raw_bytes = match extract_strict_json_bytes(&instance, body, DEFAULT_JSON_BODY_LIMIT_BYTES)
    {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let req: ThesisCreateRequestWire = match serde_json::from_slice(&raw_bytes) {
        Ok(r) => r,
        Err(_) => {
            return validation(
                &instance,
                "$body",
                "invalid_thesis_request",
                "Invalid thesis creation request body.",
            );
        }
    };

    if let Some(ticker) = req.ticker.as_deref() {
        if let Err(err) = validate_ticker(ticker) {
            return map_store_error(err, &instance);
        }
    }
    if let Some(key) = req.idempotency_key.as_deref() {
        if !valid_idempotency_key(key) {
            return validation(
                &instance,
                "idempotency_key",
                "invalid_idempotency_key",
                "Invalid idempotency key.",
            );
        }
    }
    let normalized_target = match normalize_rfc3339_utc(&req.target_review_at, "target_review_at") {
        Ok(ts) => ts,
        Err(err) => return map_store_error(err, &instance),
    };

    let caller_id = caller.session.principal.principal_id.as_str();
    let now_utc = now_utc_rfc3339(&state);
    let request_sha = req
        .idempotency_key
        .as_ref()
        .map(|_| create_request_sha256(&room_id, &req, &normalized_target));

    // Pre-check room write authorization and idempotent replay before any
    // optional Live quote fetch so unauthorized callers and idempotent retries
    // never issue avoidable outbound network requests.
    {
        let mut conn = match state.pool.acquire().await {
            Ok(c) => c,
            Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
        };
        if let Err(resp) =
            authorize_room_access_conn(&mut conn, &room_id, caller_id, true, &instance, &now_utc)
                .await
        {
            return resp;
        }
        if let (Some(key), Some(sha)) = (req.idempotency_key.as_deref(), request_sha.as_deref()) {
            match lookup_idempotency_tx(&mut conn, &room_id, caller_id, "create", key, sha).await {
                Ok(Some(replayed)) => return json_response(StatusCode::CREATED, replayed),
                Ok(None) => {}
                Err(err) => return map_store_error(err, &instance),
            }
        }
    }

    let reference_price =
        resolve_reference_price(&state, caller_id, req.ticker.as_deref(), &now_utc).await;

    let mut tx = match state.pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(t) => t,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };

    let tx_result: Result<ThesisEntry, Response> = async {
        let _ = authorize_room_access_conn(&mut tx, &room_id, caller_id, true, &instance, &now_utc)
            .await?;

        create_thesis_tx(
            &mut tx,
            CreateThesisInput {
                room_id: room_id.clone(),
                author_principal_id: caller_id.to_owned(),
                ticker: req.ticker,
                topic: req.topic,
                stance: req.stance,
                reference_price,
                thesis_summary: req.thesis_summary,
                invalidation_trigger: req.invalidation_trigger,
                target_review_at: normalized_target,
                linked_brief_id: req.linked_brief_id,
                linked_artifact_id: req.linked_artifact_id,
                idempotency_key: req.idempotency_key,
                request_sha256: request_sha,
                now_utc,
            },
        )
        .await
        .map_err(|err| map_store_error(err, &instance))
    }
    .await;

    match tx_result {
        Ok(entry) => {
            if tx.commit().await.is_err() {
                return internal_problem(&instance);
            }
            json_response(StatusCode::CREATED, entry)
        }
        Err(resp) => {
            let _ = tx.rollback().await;
            resp
        }
    }
}

async fn update_thesis(
    State(state): State<ThesisRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    uri: Uri,
    path: Result<Path<(String, String)>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let Path((room_id, thesis_id)) = match path {
        Ok(p) => p,
        Err(_) => {
            return validation(
                "/api/v1/rooms/theses",
                "path",
                "invalid_identifier",
                "Invalid thesis path.",
            );
        }
    };
    let instance = format!("/api/v1/rooms/{room_id}/theses/{thesis_id}");
    if let Err(resp) = reject_unexpected_query(&uri, &instance) {
        return resp;
    }
    if caller.session.principal.kind != "human" {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
    }
    if let Err(err) = validate_thesis_id(&thesis_id) {
        return map_store_error(err, &instance);
    }
    if !is_application_json(&headers) {
        return validation(
            &instance,
            "content-type",
            "invalid_content_type",
            "Expected application/json request body.",
        );
    }
    let raw_bytes = match extract_strict_json_bytes(&instance, body, DEFAULT_JSON_BODY_LIMIT_BYTES)
    {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let req: ThesisUpdateRequestWire = match serde_json::from_slice(&raw_bytes) {
        Ok(r) => r,
        Err(_) => {
            return validation(
                &instance,
                "$body",
                "invalid_thesis_request",
                "Invalid thesis update request body.",
            );
        }
    };
    if req.expected_revision < 1 {
        return validation(
            &instance,
            "expected_revision",
            "invalid_revision",
            "expected_revision must be >= 1.",
        );
    }
    if let Some(key) = req.idempotency_key.as_deref() {
        if !valid_idempotency_key(key) {
            return validation(
                &instance,
                "idempotency_key",
                "invalid_idempotency_key",
                "Invalid idempotency key.",
            );
        }
    }
    let normalized_target = match req.target_review_at.as_deref() {
        Some(ts) => match normalize_rfc3339_utc(ts, "target_review_at") {
            Ok(norm) => Some(norm),
            Err(err) => return map_store_error(err, &instance),
        },
        None => None,
    };

    let request_sha = req
        .idempotency_key
        .as_ref()
        .map(|_| update_request_sha256(&room_id, &thesis_id, &req, normalized_target.as_deref()));
    let caller_id = caller.session.principal.principal_id.as_str();
    let now_utc = now_utc_rfc3339(&state);

    let mut tx = match state.pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(t) => t,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };

    let tx_result: Result<ThesisEntry, Response> = async {
        let access =
            authorize_room_access_conn(&mut tx, &room_id, caller_id, true, &instance, &now_utc)
                .await?;
        let caller_is_room_owner = access.room_role == "owner";

        update_thesis_tx(
            &mut tx,
            UpdateThesisInput {
                room_id: room_id.clone(),
                thesis_id: thesis_id.clone(),
                caller_principal_id: caller_id.to_owned(),
                caller_is_room_owner,
                expected_revision: req.expected_revision,
                topic: req.topic,
                stance: req.stance,
                thesis_summary: req.thesis_summary,
                invalidation_trigger: req.invalidation_trigger,
                target_review_at: normalized_target,
                review_status: req.review_status,
                outcome_note: req.outcome_note.into(),
                linked_brief_id: req.linked_brief_id.into(),
                linked_artifact_id: req.linked_artifact_id.into(),
                idempotency_key: req.idempotency_key,
                request_sha256: request_sha,
                now_utc,
            },
        )
        .await
        .map_err(|err| map_store_error(err, &instance))
    }
    .await;

    match tx_result {
        Ok(entry) => {
            if tx.commit().await.is_err() {
                return internal_problem(&instance);
            }
            json_response(StatusCode::OK, entry)
        }
        Err(resp) => {
            let _ = tx.rollback().await;
            resp
        }
    }
}

async fn delete_thesis(
    State(state): State<ThesisRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    uri: Uri,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let Path((room_id, thesis_id)) = match path {
        Ok(p) => p,
        Err(_) => {
            return validation(
                "/api/v1/rooms/theses",
                "path",
                "invalid_identifier",
                "Invalid thesis path.",
            );
        }
    };
    let instance = format!("/api/v1/rooms/{room_id}/theses/{thesis_id}");
    if let Err(resp) = reject_unexpected_query(&uri, &instance) {
        return resp;
    }
    if caller.session.principal.kind != "human" {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
    }
    if let Err(err) = validate_thesis_id(&thesis_id) {
        return map_store_error(err, &instance);
    }

    let caller_id = caller.session.principal.principal_id.as_str();
    let now_utc = now_utc_rfc3339(&state);

    let mut tx = match state.pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(t) => t,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };

    let tx_result: Result<bool, Response> = async {
        let access =
            authorize_room_access_conn(&mut tx, &room_id, caller_id, true, &instance, &now_utc)
                .await?;
        let caller_is_room_owner = access.room_role == "owner";

        delete_thesis_tx(
            &mut tx,
            &room_id,
            &thesis_id,
            caller_id,
            caller_is_room_owner,
        )
        .await
        .map_err(|err| map_store_error(err, &instance))
    }
    .await;

    match tx_result {
        Ok(deleted) => {
            if tx.commit().await.is_err() {
                return internal_problem(&instance);
            }
            json_response(
                StatusCode::OK,
                ThesisDeleteResultWire {
                    thesis_id,
                    room_id,
                    deleted,
                },
            )
        }
        Err(resp) => {
            let _ = tx.rollback().await;
            resp
        }
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::SessionPrincipal;
    use axum::body::Body;
    use axum::http::{Request, header};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;
    use terminalq_store::migrations;
    use tower::ServiceExt;

    async fn setup_test_pool() -> SqlitePool {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")
            .unwrap()
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        migrations::migrate(&pool).await.unwrap();

        sqlx::query(
            "INSERT INTO principals (id, kind, display_name, created_at)
             VALUES
               ('prn_owner_human', 'human', 'Owner', '2026-01-10T09:00:00Z'),
               ('prn_member_human', 'human', 'Member', '2026-01-10T09:00:00Z'),
               ('prn_viewer_human', 'human', 'Viewer', '2026-01-10T09:00:00Z'),
               ('prn_outsider_human', 'human', 'Outsider', '2026-01-10T09:00:00Z'),
               ('prn_wire_bot', 'bot', 'Wire Bot', '2026-01-10T09:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES
               ('room_night_wire', 'prn_owner_human', 'Night Wire', '2026-01-10T09:00:00Z'),
               ('room_other', 'prn_outsider_human', 'Other Room', '2026-01-10T09:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO room_members (room_id, principal_id, role)
             VALUES
               ('room_night_wire', 'prn_member_human', 'member'),
               ('room_night_wire', 'prn_viewer_human', 'member'),
               ('room_night_wire', 'prn_wire_bot', 'member')",
        )
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "UPDATE room_member_details
             SET room_role = 'viewer'
             WHERE room_id = 'room_night_wire' AND principal_id = 'prn_viewer_human'",
        )
        .execute(&pool)
        .await
        .unwrap();

        // Seed a valid room brief and a cross-room brief.
        sqlx::query(
            "INSERT INTO resources (id, owner_principal_id, room_id, created_at)
             VALUES
               ('brief_cmp_0001', NULL, 'room_night_wire', '2026-12-31T22:00:00Z'),
               ('brief_other_0001', NULL, 'room_other', '2026-12-31T22:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        pool
    }

    fn principal_router(
        pool: SqlitePool,
        id: &'static str,
        kind: &'static str,
        role: &'static str,
        synthetic_now: Option<&str>,
    ) -> (Router, String) {
        let auth = AuthState::from_bootstrap_secret_for_principal(
            "test-secret-1234",
            Mode::Synthetic,
            SessionPrincipal {
                principal_id: id,
                kind,
                display_name: id,
                role,
                owner_principal_id: if kind == "bot" {
                    Some("prn_owner_human")
                } else {
                    None
                },
            },
        );
        let established = auth.exchange("test-secret-1234").expect("exchange");
        let cookie = format!("tq_session={}", established.credential);
        let mut state = ThesisRoutesState::new(auth, Mode::Synthetic, pool);
        if let Some(now) = synthetic_now {
            state = state.with_synthetic_now(now);
        }
        (router(state), cookie)
    }

    async fn send_json(
        app: &Router,
        method: &str,
        uri: &str,
        cookie: &str,
        body: Option<String>,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "127.0.0.1:7313")
            .header(header::COOKIE, cookie);
        if method != "GET" {
            builder = builder.header(header::ORIGIN, "http://127.0.0.1:7313");
        }
        let req = match body {
            Some(b) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(b))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        };
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, headers, json)
    }

    #[tokio::test]
    async fn crud_lifecycle_normalizes_utc_verifies_reference_price_and_computes_due_status() {
        let pool = setup_test_pool().await;
        let (app, owner_cookie) = principal_router(
            pool.clone(),
            "prn_owner_human",
            "human",
            "owner",
            Some("2026-12-31T22:12:00Z"),
        );

        let create_body = json!({
            "ticker": "NVDA",
            "topic": "NVDA Data-Center Margin Durability",
            "stance": "hold",
            "thesis_summary": "Maintain core exposure while gross margins remain above 72%.",
            "invalidation_trigger": "GAAP gross margin falls below 70% for two consecutive quarters.",
            "target_review_at": "2027-01-31T09:00:00-05:00",
            "linked_brief_id": "brief_cmp_0001",
            "idempotency_key": "thesis-nvda-create-01"
        })
        .to_string();

        let (status, headers, created) = send_json(
            &app,
            "POST",
            "/api/v1/rooms/room_night_wire/theses",
            &owner_cookie,
            Some(create_body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(
            headers
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert_eq!(
            headers
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        let thesis_id = created["thesis_id"].as_str().unwrap().to_owned();
        assert!(thesis_id.starts_with("ths_"));
        assert_eq!(created["target_review_at"], "2027-01-31T14:00:00Z");
        assert_eq!(created["stance"], "hold");
        assert_eq!(created["stance_label"], "Hold");
        assert_eq!(created["reference_price_cents"], 13842);
        assert_eq!(created["reference_price_display"], "$138.42");
        assert_eq!(created["reference_price_currency"], "USD");
        assert_eq!(created["reference_as_of"], "2026-12-31T22:12:00Z");
        assert_eq!(created["review_status"], "upcoming");
        assert_eq!(created["review_status_label"], "Upcoming");
        assert_eq!(created["linked_brief_id"], "brief_cmp_0001");
        assert_eq!(created["revision"], 1);

        // Idempotent replay returns exact same entry.
        let (replay_status, _, replayed) = send_json(
            &app,
            "POST",
            "/api/v1/rooms/room_night_wire/theses",
            &owner_cookie,
            Some(create_body),
        )
        .await;
        assert_eq!(replay_status, StatusCode::CREATED);
        assert_eq!(replayed["thesis_id"], thesis_id);

        // Conflicting reuse of idempotency key returns 409 RoomConflict.
        let conflict_body = json!({
            "ticker": "NVDA",
            "topic": "Different topic",
            "stance": "trim",
            "thesis_summary": "Different summary.",
            "invalidation_trigger": "Different trigger.",
            "target_review_at": "2027-01-31T14:00:00Z",
            "idempotency_key": "thesis-nvda-create-01"
        })
        .to_string();
        let (conflict_status, _, conflict_json) = send_json(
            &app,
            "POST",
            "/api/v1/rooms/room_night_wire/theses",
            &owner_cookie,
            Some(conflict_body),
        )
        .await;
        assert_eq!(conflict_status, StatusCode::CONFLICT);
        assert_eq!(conflict_json["code"], "conflicting_idempotency_key");

        // Advance synthetic clock past target_review_at -> server computes `due`.
        let (due_app, due_cookie) = principal_router(
            pool.clone(),
            "prn_owner_human",
            "human",
            "owner",
            Some("2027-02-01T00:00:00Z"),
        );
        let (list_status, _, list_json) = send_json(
            &due_app,
            "GET",
            "/api/v1/rooms/room_night_wire/theses?ticker=NVDA&stance=hold&due_only=true",
            &due_cookie,
            None,
        )
        .await;
        assert_eq!(list_status, StatusCode::OK);
        assert_eq!(list_json["total"], 1);
        assert_eq!(list_json["due_count"], 1);
        assert_eq!(list_json["items"][0]["review_status"], "due");
        assert_eq!(
            list_json["items"][0]["review_status_label"],
            "Due for review"
        );

        // Update with PATCH: mark reviewed, add outcome_note, clear linked_brief_id.
        let patch_body = json!({
            "expected_revision": 1,
            "stance": "trim",
            "review_status": "reviewed",
            "outcome_note": "Gross margin held at 73%; trimming 2% into strength.",
            "linked_brief_id": null,
            "idempotency_key": "thesis-nvda-patch-01"
        })
        .to_string();
        let item_path = format!("/api/v1/rooms/room_night_wire/theses/{thesis_id}");
        let (patch_status, _, patched) = send_json(
            &due_app,
            "PATCH",
            &item_path,
            &due_cookie,
            Some(patch_body.clone()),
        )
        .await;
        assert_eq!(patch_status, StatusCode::OK);
        assert_eq!(patched["revision"], 2);
        assert_eq!(patched["stance"], "trim");
        assert_eq!(patched["stance_label"], "Trim");
        assert_eq!(patched["review_status"], "reviewed");
        assert_eq!(patched["reviewed_at"], "2027-02-01T00:00:00Z");
        assert_eq!(
            patched["outcome_note"],
            "Gross margin held at 73%; trimming 2% into strength."
        );
        assert!(patched["linked_brief_id"].is_null());

        // Idempotent replay of PATCH with original expected_revision=1 still succeeds.
        let (patch_replay_status, _, patch_replayed) =
            send_json(&due_app, "PATCH", &item_path, &due_cookie, Some(patch_body)).await;
        assert_eq!(patch_replay_status, StatusCode::OK);
        assert_eq!(patch_replayed["revision"], 2);

        // Stale revision without matching idempotency key fails with 409 stale_revision.
        let stale_body = json!({
            "expected_revision": 1,
            "stance": "pass"
        })
        .to_string();
        let (stale_status, _, stale_json) =
            send_json(&due_app, "PATCH", &item_path, &due_cookie, Some(stale_body)).await;
        assert_eq!(stale_status, StatusCode::CONFLICT);
        assert_eq!(stale_json["code"], "stale_revision");

        // Delete removes entry cleanly.
        let (del_status, _, del_json) =
            send_json(&due_app, "DELETE", &item_path, &due_cookie, None).await;
        assert_eq!(del_status, StatusCode::OK);
        assert_eq!(del_json["thesis_id"], thesis_id);
        assert_eq!(del_json["room_id"], "room_night_wire");
        assert_eq!(del_json["deleted"], true);

        // Subsequent delete returns 404.
        let (del2_status, _, _) =
            send_json(&due_app, "DELETE", &item_path, &due_cookie, None).await;
        assert_eq!(del2_status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn viewer_can_read_but_is_denied_all_mutations_and_member_cannot_mutate_others() {
        let pool = setup_test_pool().await;
        let (owner_app, owner_cookie) =
            principal_router(pool.clone(), "prn_owner_human", "human", "owner", None);
        let (member_app, member_cookie) =
            principal_router(pool.clone(), "prn_member_human", "human", "member", None);
        let (viewer_app, viewer_cookie) =
            principal_router(pool.clone(), "prn_viewer_human", "human", "member", None);
        let (outsider_app, outsider_cookie) =
            principal_router(pool.clone(), "prn_outsider_human", "human", "member", None);
        let (bot_app, bot_cookie) =
            principal_router(pool.clone(), "prn_wire_bot", "bot", "bot", None);

        // Owner creates a thesis without a ticker (topic-only macro thesis -> null ref price).
        let create_body = json!({
            "topic": "FOMC Rate Path 2027",
            "stance": "watch",
            "thesis_summary": "Monitor core PCE disinflation trajectory.",
            "invalidation_trigger": "Core PCE re-accelerates above 3.2% YoY.",
            "target_review_at": "2027-03-19T18:00:00Z"
        })
        .to_string();
        let (status, _, created) = send_json(
            &owner_app,
            "POST",
            "/api/v1/rooms/room_night_wire/theses",
            &owner_cookie,
            Some(create_body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert!(created["ticker"].is_null());
        assert!(created["reference_price_cents"].is_null());
        let thesis_id = created["thesis_id"].as_str().unwrap().to_owned();
        let item_path = format!("/api/v1/rooms/room_night_wire/theses/{thesis_id}");

        // Viewer CAN read list.
        let (v_get, _, v_list) = send_json(
            &viewer_app,
            "GET",
            "/api/v1/rooms/room_night_wire/theses",
            &viewer_cookie,
            None,
        )
        .await;
        assert_eq!(v_get, StatusCode::OK);
        assert_eq!(v_list["total"], 1);

        // Outsider CANNOT read list.
        let (o_get, _, _) = send_json(
            &outsider_app,
            "GET",
            "/api/v1/rooms/room_night_wire/theses",
            &outsider_cookie,
            None,
        )
        .await;
        assert_eq!(o_get, StatusCode::FORBIDDEN);

        // Viewer is denied POST, PATCH, DELETE.
        let (v_post, _, _) = send_json(
            &viewer_app,
            "POST",
            "/api/v1/rooms/room_night_wire/theses",
            &viewer_cookie,
            Some(create_body.clone()),
        )
        .await;
        assert_eq!(v_post, StatusCode::FORBIDDEN);

        let patch_body = json!({"expected_revision": 1, "stance": "pass"}).to_string();
        let (v_patch, _, _) = send_json(
            &viewer_app,
            "PATCH",
            &item_path,
            &viewer_cookie,
            Some(patch_body.clone()),
        )
        .await;
        assert_eq!(v_patch, StatusCode::FORBIDDEN);

        let (v_del, _, _) =
            send_json(&viewer_app, "DELETE", &item_path, &viewer_cookie, None).await;
        assert_eq!(v_del, StatusCode::FORBIDDEN);

        // Bot is denied POST (policy guard rejects bot sessions with 401/403).
        let (b_post, _, _) = send_json(
            &bot_app,
            "POST",
            "/api/v1/rooms/room_night_wire/theses",
            &bot_cookie,
            Some(create_body),
        )
        .await;
        assert!(matches!(
            b_post,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ));

        // Regular member cannot mutate owner's thesis.
        let (m_patch, _, _) = send_json(
            &member_app,
            "PATCH",
            &item_path,
            &member_cookie,
            Some(patch_body),
        )
        .await;
        assert_eq!(m_patch, StatusCode::FORBIDDEN);

        let (m_del, _, _) =
            send_json(&member_app, "DELETE", &item_path, &member_cookie, None).await;
        assert_eq!(m_del, StatusCode::FORBIDDEN);

        // Regular member CAN create, update, and delete their OWN thesis.
        let own_body = json!({
            "ticker": "AAPL",
            "topic": "Member AAPL Conviction",
            "stance": "hold",
            "thesis_summary": "Steady cash generation.",
            "invalidation_trigger": "Services margin drops below 68%.",
            "target_review_at": "2027-04-01T14:00:00Z"
        })
        .to_string();
        let (mc_status, _, mc_json) = send_json(
            &member_app,
            "POST",
            "/api/v1/rooms/room_night_wire/theses",
            &member_cookie,
            Some(own_body),
        )
        .await;
        assert_eq!(mc_status, StatusCode::CREATED);
        let own_id = mc_json["thesis_id"].as_str().unwrap().to_owned();
        let own_path = format!("/api/v1/rooms/room_night_wire/theses/{own_id}");

        let (mu_status, _, mu_json) = send_json(
            &member_app,
            "PATCH",
            &own_path,
            &member_cookie,
            Some(json!({"expected_revision": 1, "stance": "trim"}).to_string()),
        )
        .await;
        assert_eq!(mu_status, StatusCode::OK);
        assert_eq!(mu_json["stance"], "trim");

        let (md_status, _, _) =
            send_json(&member_app, "DELETE", &own_path, &member_cookie, None).await;
        assert_eq!(md_status, StatusCode::OK);
    }

    #[tokio::test]
    async fn rejects_invalid_inputs_duplicate_keys_bad_queries_and_cross_room_briefs() {
        let pool = setup_test_pool().await;
        let (app, owner_cookie) =
            principal_router(pool.clone(), "prn_owner_human", "human", "owner", None);

        // Unknown query parameter rejected.
        let (q_status, _, _) = send_json(
            &app,
            "GET",
            "/api/v1/rooms/room_night_wire/theses?foo=bar",
            &owner_cookie,
            None,
        )
        .await;
        assert_eq!(q_status, StatusCode::BAD_REQUEST);

        // Duplicate JSON key rejected.
        let dup_body = r#"{"topic":"A","topic":"B","stance":"hold","thesis_summary":"S","invalidation_trigger":"T","target_review_at":"2027-01-31T14:00:00Z"}"#;
        let (dup_status, _, _) = send_json(
            &app,
            "POST",
            "/api/v1/rooms/room_night_wire/theses",
            &owner_cookie,
            Some(dup_body.to_owned()),
        )
        .await;
        assert_eq!(dup_status, StatusCode::BAD_REQUEST);

        // Unknown field rejected (`deny_unknown_fields`).
        let extra_body = json!({
            "topic": "A",
            "stance": "hold",
            "thesis_summary": "S",
            "invalidation_trigger": "T",
            "target_review_at": "2027-01-31T14:00:00Z",
            "reference_price_cents": 99999
        })
        .to_string();
        let (extra_status, _, _) = send_json(
            &app,
            "POST",
            "/api/v1/rooms/room_night_wire/theses",
            &owner_cookie,
            Some(extra_body),
        )
        .await;
        assert_eq!(extra_status, StatusCode::BAD_REQUEST);

        // Cross-room brief reference rejected.
        let cross_body = json!({
            "topic": "A",
            "stance": "hold",
            "thesis_summary": "S",
            "invalidation_trigger": "T",
            "target_review_at": "2027-01-31T14:00:00Z",
            "linked_brief_id": "brief_other_0001"
        })
        .to_string();
        let (cross_status, _, _) = send_json(
            &app,
            "POST",
            "/api/v1/rooms/room_night_wire/theses",
            &owner_cookie,
            Some(cross_body),
        )
        .await;
        assert_eq!(cross_status, StatusCode::BAD_REQUEST);

        // Archived room rejects POST with 409 room_read_only.
        sqlx::query(
            "UPDATE room_settings
             SET room_status = 'archived', archived_at = '2026-12-31T23:00:00Z'
             WHERE room_id = 'room_night_wire'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let valid_body = json!({
            "topic": "A",
            "stance": "hold",
            "thesis_summary": "S",
            "invalidation_trigger": "T",
            "target_review_at": "2027-01-31T14:00:00Z"
        })
        .to_string();
        let (arch_status, _, arch_json) = send_json(
            &app,
            "POST",
            "/api/v1/rooms/room_night_wire/theses",
            &owner_cookie,
            Some(valid_body),
        )
        .await;
        assert_eq!(arch_status, StatusCode::CONFLICT);
        assert_eq!(arch_json["code"], "room_read_only");

        // Archived room remains readable via GET.
        let (arch_get, _, _) = send_json(
            &app,
            "GET",
            "/api/v1/rooms/room_night_wire/theses",
            &owner_cookie,
            None,
        )
        .await;
        assert_eq!(arch_get, StatusCode::OK);
    }

    #[tokio::test]
    async fn rejects_explicit_null_on_non_nullable_fields_and_blocks_expired_temp_room_reads() {
        let pool = setup_test_pool().await;
        let (app, owner_cookie) = principal_router(
            pool.clone(),
            "prn_owner_human",
            "human",
            "owner",
            Some("2026-12-31T22:12:00Z"),
        );

        // Explicit null on non-nullable `idempotency_key` in POST must return 400.
        let null_idem_post = json!({
            "topic": "Null Idem Test",
            "stance": "watch",
            "thesis_summary": "Summary.",
            "invalidation_trigger": "Trigger.",
            "target_review_at": "2027-01-31T14:00:00Z",
            "idempotency_key": null
        })
        .to_string();
        let (bad_post, _, _) = send_json(
            &app,
            "POST",
            "/api/v1/rooms/room_night_wire/theses",
            &owner_cookie,
            Some(null_idem_post),
        )
        .await;
        assert_eq!(bad_post, StatusCode::BAD_REQUEST);

        // Create a valid thesis entry.
        let create_body = json!({
            "ticker": "MSFT",
            "topic": "MSFT Cloud Margin",
            "stance": "hold",
            "thesis_summary": "Azure demand supports margins.",
            "invalidation_trigger": "Azure growth slows below 20%.",
            "target_review_at": "2027-01-31T14:00:00Z"
        })
        .to_string();
        let (created_status, _, created) = send_json(
            &app,
            "POST",
            "/api/v1/rooms/room_night_wire/theses",
            &owner_cookie,
            Some(create_body),
        )
        .await;
        assert_eq!(created_status, StatusCode::CREATED);
        let thesis_id = created["thesis_id"].as_str().unwrap().to_owned();
        let item_path = format!("/api/v1/rooms/room_night_wire/theses/{thesis_id}");

        // Explicit null on any non-nullable PATCH field must return 400 without bumping revision.
        for bad_patch in [
            json!({"expected_revision": 1, "topic": null}),
            json!({"expected_revision": 1, "stance": null}),
            json!({"expected_revision": 1, "thesis_summary": null}),
            json!({"expected_revision": 1, "invalidation_trigger": null}),
            json!({"expected_revision": 1, "target_review_at": null}),
            json!({"expected_revision": 1, "review_status": null}),
            json!({"expected_revision": 1, "idempotency_key": null}),
        ] {
            let (st, _, _) = send_json(
                &app,
                "PATCH",
                &item_path,
                &owner_cookie,
                Some(bad_patch.to_string()),
            )
            .await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "payload={bad_patch}");
        }

        // Confirm revision was NOT incremented by rejected null patches.
        let (list_st, _, list_json) = send_json(
            &app,
            "GET",
            "/api/v1/rooms/room_night_wire/theses",
            &owner_cookie,
            None,
        )
        .await;
        assert_eq!(list_st, StatusCode::OK);
        assert_eq!(list_json["items"][0]["revision"], 1);

        // Temporary room past expires_at (even while room_status is still 'active') must return
        // 403 Forbidden on GET and 409 room_expired on POST.
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_temp_exp', 'prn_owner_human', 'Temp Exp', '2026-12-30T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE room_settings
             SET room_kind = 'temporary',
                 room_status = 'active',
                 expires_at = '2026-12-31T22:00:00Z',
                 backup_excluded = 1,
                 durable_memory_enabled = 0,
                 updated_at = '2026-12-30T00:00:00Z'
             WHERE room_id = 'room_temp_exp'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO thesis_entries (
                 thesis_id, room_id, author_principal_id, ticker, topic, stance,
                 thesis_summary, invalidation_trigger, target_review_at,
                 review_status, revision, created_at, updated_at
             ) VALUES (
                 'ths_temp_leak_01', 'room_temp_exp', 'prn_owner_human', 'NVDA', 'Secret Temp',
                 'watch', 'Must not leak after expiry', 'Trigger', '2027-01-31T14:00:00Z',
                 'upcoming', 1, '2026-12-30T00:00:00Z', '2026-12-30T00:00:00Z'
             )",
        )
        .execute(&pool)
        .await
        .unwrap();

        let (exp_get, _, _) = send_json(
            &app,
            "GET",
            "/api/v1/rooms/room_temp_exp/theses",
            &owner_cookie,
            None,
        )
        .await;
        assert_eq!(exp_get, StatusCode::FORBIDDEN);

        let (exp_post, _, exp_post_json) = send_json(
            &app,
            "POST",
            "/api/v1/rooms/room_temp_exp/theses",
            &owner_cookie,
            Some(
                json!({
                    "topic": "Blocked",
                    "stance": "watch",
                    "thesis_summary": "S",
                    "invalidation_trigger": "T",
                    "target_review_at": "2027-01-31T14:00:00Z"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(exp_post, StatusCode::CONFLICT);
        assert_eq!(exp_post_json["code"], "room_expired");
    }

    #[tokio::test]
    async fn brief_and_earnings_recall_authorized_same_room_theses_without_cross_room_leakage() {
        let pool = setup_test_pool().await;

        let make_app = |id: &'static str, role: &'static str| {
            let auth = AuthState::from_bootstrap_secret_for_principal(
                "test-secret-1234",
                Mode::Synthetic,
                SessionPrincipal {
                    principal_id: id,
                    kind: "human",
                    display_name: id,
                    role,
                    owner_principal_id: None,
                },
            );
            let established = auth.exchange("test-secret-1234").expect("exchange");
            let cookie = format!("tq_session={}", established.credential);
            let app = Router::new()
                .merge(router(ThesisRoutesState::new(
                    auth.clone(),
                    Mode::Synthetic,
                    pool.clone(),
                )))
                .merge(crate::research_workflows_api::router(
                    crate::research_workflows_api::ResearchWorkflowsRoutesState::new(
                        auth,
                        Mode::Synthetic,
                        pool.clone(),
                    ),
                ));
            (app, cookie)
        };

        // Create a second room (`room_private_desk`) owned strictly by `prn_owner_human`.
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_private_desk', 'prn_owner_human', 'Owner Private Desk', '2026-12-30T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let (owner_app, owner_cookie) = make_app("prn_owner_human", "owner");
        let (member_app, member_cookie) = make_app("prn_member_human", "member");

        // 1. Record a PRIVATE-room thesis for NVDA that must NEVER leak into `room_night_wire`.
        let (priv_st, _, priv_json) = send_json(
            &owner_app,
            "POST",
            "/api/v1/rooms/room_private_desk/theses",
            &owner_cookie,
            Some(
                json!({
                    "ticker": "NVDA",
                    "topic": "Private NVDA Trim Plan",
                    "stance": "trim",
                    "thesis_summary": "SECRET_PRIVATE_ROOM_SUMMARY_DO_NOT_LEAK",
                    "invalidation_trigger": "SECRET_PRIVATE_INVALIDATION_TRIGGER_999",
                    "target_review_at": "2027-01-15T14:00:00Z"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(priv_st, StatusCode::CREATED);
        let private_thesis_id = priv_json["thesis_id"].as_str().unwrap().to_owned();

        // 2. Record a SHARED-room thesis for NVDA in `room_night_wire`.
        let (shared_st, _, shared_json) = send_json(
            &owner_app,
            "POST",
            "/api/v1/rooms/room_night_wire/theses",
            &owner_cookie,
            Some(
                json!({
                    "ticker": "NVDA",
                    "topic": "NVDA Data-Center Margin Durability",
                    "stance": "hold",
                    "thesis_summary": "Maintain core position while hyperscale inference demand sustains margins.",
                    "invalidation_trigger": "GAAP gross margin falls below 70% for two consecutive quarters.",
                    "target_review_at": "2027-01-31T14:00:00Z"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(shared_st, StatusCode::CREATED);
        let shared_thesis_id = shared_json["thesis_id"].as_str().unwrap().to_owned();

        // 3. Run `/brief NVDA` in `room_night_wire` as the owner (who is in BOTH rooms)
        //    and verify ONLY the shared room's thesis is recalled verbatim—never the private room's!
        let (brief_st, _, brief_json) = send_json(
            &owner_app,
            "POST",
            "/api/v1/rooms/room_night_wire/workflows/run",
            &owner_cookie,
            Some(
                json!({
                    "command": "brief",
                    "tickers": ["NVDA"]
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(brief_st, StatusCode::CREATED);
        let recalled = brief_json["prior_theses_recalled"]
            .as_array()
            .expect("prior_theses_recalled array");
        assert_eq!(recalled.len(), 1);
        assert_eq!(recalled[0]["thesis_id"], shared_thesis_id);
        assert_eq!(recalled[0]["ticker"], "NVDA");
        assert_eq!(recalled[0]["stance"], "hold");
        assert_eq!(
            recalled[0]["invalidation_trigger"],
            "GAAP gross margin falls below 70% for two consecutive quarters."
        );
        assert_eq!(recalled[0]["target_review_at"], "2027-01-31T14:00:00Z");
        assert_eq!(recalled[0]["reference_price_display"], "$138.42");

        // Verify ATLAS synthesis cites the shared thesis verbatim and never leaks private text.
        let serialized_brief = brief_json.to_string();
        assert!(
            serialized_brief
                .contains("GAAP gross margin falls below 70% for two consecutive quarters."),
            "ATLAS synthesis must cite prior invalidation trigger verbatim"
        );
        assert!(
            serialized_brief.contains("2027-01-31T14:00:00Z"),
            "ATLAS synthesis must cite target review date verbatim"
        );
        assert!(
            serialized_brief.contains("What changed:"),
            "ATLAS synthesis must highlight what changed"
        );
        assert!(
            !serialized_brief.contains(&private_thesis_id)
                && !serialized_brief.contains("SECRET_PRIVATE_INVALIDATION_TRIGGER_999")
                && !serialized_brief.contains("SECRET_PRIVATE_ROOM_SUMMARY_DO_NOT_LEAK"),
            "Private-room thesis must NEVER leak into shared room workflow"
        );

        // 4. Run `/earnings NVDA` in `room_night_wire` as an authorized member and verify recall works.
        let (earn_st, _, earn_json) = send_json(
            &member_app,
            "POST",
            "/api/v1/rooms/room_night_wire/workflows/run",
            &member_cookie,
            Some(
                json!({
                    "command": "earnings",
                    "tickers": ["NVDA"]
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(earn_st, StatusCode::CREATED);
        let earn_recalled = earn_json["prior_theses_recalled"]
            .as_array()
            .expect("prior_theses_recalled array");
        assert_eq!(earn_recalled.len(), 1);
        assert_eq!(earn_recalled[0]["thesis_id"], shared_thesis_id);
        assert!(!earn_json.to_string().contains(&private_thesis_id));

        // 5. Disable `memory_recall_enabled` in `room_privacy_policies` for `room_night_wire`
        //    and verify recall fails closed (returns empty `prior_theses_recalled`).
        sqlx::query(
            "UPDATE room_privacy_policies
             SET memory_recall_enabled = 0
             WHERE room_id = 'room_night_wire'",
        )
        .execute(&pool)
        .await
        .unwrap();

        let (disabled_st, _, disabled_json) = send_json(
            &owner_app,
            "POST",
            "/api/v1/rooms/room_night_wire/workflows/run",
            &owner_cookie,
            Some(
                json!({
                    "command": "brief",
                    "tickers": ["NVDA"]
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(disabled_st, StatusCode::CREATED);
        assert_eq!(
            disabled_json["prior_theses_recalled"]
                .as_array()
                .expect("array")
                .len(),
            0,
            "Prior-thesis recall must fail closed when room memory_recall_enabled is disabled"
        );

        // 6. Verify `bot_tools_live` helper directly: non-member gets empty, owner in private room gets private thesis.
        let non_member_recalled = crate::bot_tools_live::recall_authorized_prior_theses(
            &pool,
            "room_private_desk",
            "prn_member_human",
            &["NVDA".to_owned()],
            "2026-12-31T22:12:00Z",
        )
        .await;
        assert!(
            non_member_recalled.is_empty(),
            "Non-member must never recall private-room theses"
        );

        let owner_priv_recalled = crate::bot_tools_live::recall_authorized_prior_theses(
            &pool,
            "room_private_desk",
            "prn_owner_human",
            &["NVDA".to_owned()],
            "2026-12-31T22:12:00Z",
        )
        .await;
        assert_eq!(owner_priv_recalled.len(), 1);
        assert_eq!(owner_priv_recalled[0].thesis_id, private_thesis_id);

        let extracted = crate::bot_tools_live::extract_slash_thesis_recall_tickers(
            "/brief NVDA focus on margins",
        );
        assert_eq!(extracted, vec!["NVDA".to_owned()]);
        assert!(
            crate::bot_tools_live::extract_slash_thesis_recall_tickers("Tell me about NVDA")
                .is_empty()
        );
        assert!(crate::bot_tools_live::extract_slash_thesis_recall_tickers("/macro").is_empty());

        let evidence = crate::bot_tools_live::format_prior_thesis_recall_evidence(
            &owner_priv_recalled,
            42,
            terminalq_domain::room::RoomId::parse("room_private_desk").unwrap(),
            terminalq_domain::identity::PrincipalId::parse("prn_owner_human").unwrap(),
        )
        .expect("evidence generated");
        assert!(
            evidence
                .content
                .contains("SECRET_PRIVATE_INVALIDATION_TRIGGER_999")
        );
        assert!(evidence.content.contains("2027-01-15T14:00:00Z"));
        assert!(evidence.content.contains("what changed"));
    }
}
