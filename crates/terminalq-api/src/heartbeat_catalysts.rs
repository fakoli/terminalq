//! Catalyst Calendar -> Heartbeat REST routes and durable SQLite scheduler
//! bridge (PRD-15 `R008` / `D005` / `T1508`):
//! - `GET /api/v1/rooms/{room_id}/catalyst-heartbeat`
//! - `PUT /api/v1/rooms/{room_id}/catalyst-heartbeat`
//!
//! Security & contract invariants:
//! - Requires authenticated session cookie (`enforce_authenticated_policy_guard`)
//!   and active room membership (`room_members` + `room_member_details`).
//! - `GET` is allowed for active room members (`owner`, `member`, `viewer`).
//! - `PUT` requires human room `owner` (`room_role == 'owner'`, `kind == 'human'`);
//!   `viewer`, `member`, and non-human principals are denied with `403 Forbidden`.
//! - Expired temporary rooms are inaccessible on both reads (`403 Forbidden`)
//!   and writes (`409 RoomExpired`); archived rooms deny writes (`409 RoomReadOnly`).
//! - Strict JSON parsing (`application/json`, bounded body size, duplicate-key
//!   rejection, `deny_unknown_fields`), optimistic concurrency (`expected_revision`
//!   -> `409 StaleRevision`), principal-scoped idempotency (`idempotency_key`),
//!   IANA timezone validation via pure safe-Rust RFC 8536 TZif (`UTC` default),
//!   `22:00–07:00` default quiet hours, and strict `$0` paid-spend enforcement
//!   (`paid_spend_allowed: false`).
//! - Room defaults (`D005` / `R008`):
//!   - Newly created owner-private rooms auto-enable Catalyst Heartbeats using
//!     only public/macro schedules and room-explicitly watched tickers until
//!     PRD-13's `portfolio:positions:read` / `portfolio:read` grant is enabled.
//!   - Newly created shared rooms and pre-existing rooms upgraded from V11->V12
//!     default to disabled (`opt_in_shared` / `opt_in_migrated`).
//! - Restart-safe durable deduplication per `(room_id, bot_id, catalyst_id)` in
//!   `catalyst_heartbeat_runs` ensures retries/restarts never post duplicate briefs.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::future::Future;

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router, middleware};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection, SqlitePool};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_live::catalysts::{
    CatalystEvent, CatalystTickerOrigin, MAX_WATCHED_TICKERS, normalize_validated_ticker,
    parse_rfc3339_utc,
};
use terminalq_live::quota_store::SqliteQuotaStore;
use terminalq_runtime::scheduler::{
    CatalystCandidate, CatalystHeartbeatDecision, CatalystHeartbeatDefaultPolicy,
    CatalystHeartbeatError, CatalystHeartbeatExecutionOutcome, CatalystHeartbeatPolicyConfig,
    CatalystHeartbeatRunStatus, IanaTimeZone, LocalWallClock, MAX_CATALYST_LEAD_TIME_HOURS,
    MIN_CATALYST_LEAD_TIME_HOURS, QuietHoursWindow, UpstreamBudgetSnapshot,
    enforce_zero_paid_spend, evaluate_catalyst_heartbeat_decision, parse_hhmm,
};
use terminalq_store::dispatch::EventDispatchHandle;
use terminalq_store::messages::{BotContributionKind, MessageStore, PersistBotMessageCommand};
use terminalq_store::room_lifecycle::{RoomConflictCode, is_contract_identifier};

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

pub const ROOM_CATALYST_HEARTBEAT_PATH: &str = "/api/v1/rooms/{room_id}/catalyst-heartbeat";
const SYNTHETIC_NOW_RFC3339: &str = "2026-12-31T22:15:00Z";

/// Runtime state for `/api/v1/rooms/{room_id}/catalyst-heartbeat`.
#[derive(Clone)]
pub struct CatalystHeartbeatRoutesState {
    pub auth: AuthState,
    pub mode: Mode,
    pub pool: SqlitePool,
    pub synthetic_now_override: Option<String>,
}

impl CatalystHeartbeatRoutesState {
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

pub fn router(state: CatalystHeartbeatRoutesState) -> Router {
    let guard_state = PolicyGuardState::new(state.auth.clone(), state.mode);
    Router::new()
        .route(
            ROOM_CATALYST_HEARTBEAT_PATH,
            get(get_room_catalyst_heartbeat).put(update_room_catalyst_heartbeat),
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

/// Deserializes an optional non-nullable field: omitted yields `None`, explicit
/// `null` fails deserialization (`400 ValidationProblem`).
fn deserialize_non_null_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomCatalystHeartbeatConfigWire {
    pub room_id: String,
    pub enabled: bool,
    pub default_policy: CatalystHeartbeatDefaultPolicy,
    pub timezone: String,
    pub quiet_hours_start: String,
    pub quiet_hours_end: String,
    pub watched_tickers: Vec<String>,
    pub include_portfolio_tickers: bool,
    pub portfolio_grant_active: bool,
    pub lead_time_hours: u16,
    pub daily_budget_guard_enabled: bool,
    pub paid_spend_allowed: bool,
    pub last_run_status: CatalystHeartbeatRunStatus,
    pub last_run_at: Option<String>,
    pub last_catalyst_id: Option<String>,
    pub last_deferred_reason: Option<String>,
    pub revision: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RoomCatalystHeartbeatUpdateRequestWire {
    expected_revision: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    timezone: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    quiet_hours_start: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    quiet_hours_end: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    watched_tickers: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    include_portfolio_tickers: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    lead_time_hours: Option<u16>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    daily_budget_guard_enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    idempotency_key: Option<String>,
}

// ============================================================================
// Helpers: clock, authorization, portfolio grant check, row decoding
// ============================================================================

fn now_utc_rfc3339(state: &CatalystHeartbeatRoutesState) -> String {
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

#[allow(clippy::result_large_err)]
async fn authorize_room_access_conn(
    conn: &mut SqliteConnection,
    room_id: &str,
    caller: &AuthenticatedCaller,
    require_owner_write: bool,
    instance: &str,
    now_utc: &str,
) -> Result<(), Response> {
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
         WHERE r.id = ?1
         LIMIT 1",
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
    .bind(&caller.session.principal.principal_id)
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

    if require_owner_write && (caller.session.principal.kind != "human" || room_role != "owner") {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }

    // Expired temporary rooms fail closed on BOTH reads (403) and writes (409 room_expired).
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
        return if require_owner_write {
            Err(room_conflict_response(
                RoomConflictCode::RoomExpired,
                instance,
            ))
        } else {
            Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response())
        };
    }

    if require_owner_write && room_status == "archived" {
        return Err(room_conflict_response(
            RoomConflictCode::RoomReadOnly,
            instance,
        ));
    }

    Ok(())
}

/// Checks whether the room has an explicitly enabled, connected, unrevoked,
/// unexpired PRD-13 `portfolio` `ServiceBinding` room grant with
/// `portfolio:positions:read` or `portfolio:read`.
pub async fn is_portfolio_grant_active_conn(
    conn: &mut SqliteConnection,
    room_id: &str,
    now_utc_rfc3339: &str,
) -> Result<bool, sqlx::Error> {
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT 1
         FROM service_binding_room_grants sbrg
         JOIN service_bindings sb ON sb.binding_id = sbrg.binding_id
         WHERE sbrg.room_id = ?1
           AND sb.provider = 'portfolio'
           AND sb.status = 'connected'
           AND sb.vault_status = 'available'
           AND sb.revoked_at IS NULL
           AND (sb.expires_at IS NULL OR sb.expires_at > ?2)
           AND EXISTS (
               SELECT 1
               FROM json_each(sb.granted_scopes_json) AS scope
               WHERE scope.value IN ('portfolio:positions:read', 'portfolio:read')
           )
         LIMIT 1",
    )
    .bind(room_id)
    .bind(now_utc_rfc3339)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(found.is_some())
}

async fn load_config_conn(
    conn: &mut SqliteConnection,
    room_id: &str,
    now_utc: &str,
) -> Result<Option<RoomCatalystHeartbeatConfigWire>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT room_id, enabled, default_policy, timezone, quiet_hours_start,
                quiet_hours_end, watched_tickers_json, include_portfolio_tickers,
                lead_time_hours, daily_budget_guard_enabled, paid_spend_allowed,
                last_run_status, last_run_at, last_catalyst_id, last_deferred_reason,
                revision, updated_at
         FROM room_catalyst_heartbeats
         WHERE room_id = ?1
         LIMIT 1",
    )
    .bind(room_id)
    .fetch_optional(&mut *conn)
    .await?;

    let Some(row) = row else {
        return Ok(None);
    };

    let portfolio_grant_active = is_portfolio_grant_active_conn(conn, room_id, now_utc).await?;
    let enabled_i64: i64 = row.try_get("enabled")?;
    let default_policy_raw: String = row.try_get("default_policy")?;
    let default_policy = CatalystHeartbeatDefaultPolicy::parse(&default_policy_raw)
        .ok_or_else(|| sqlx::Error::Protocol("invalid default_policy".to_owned()))?;
    let timezone: String = row.try_get("timezone")?;
    let quiet_hours_start: String = row.try_get("quiet_hours_start")?;
    let quiet_hours_end: String = row.try_get("quiet_hours_end")?;
    let watched_tickers_json: String = row.try_get("watched_tickers_json")?;
    let watched_tickers: Vec<String> = serde_json::from_str(&watched_tickers_json)
        .map_err(|_| sqlx::Error::Protocol("corrupt watched_tickers_json".to_owned()))?;
    let include_portfolio_i64: i64 = row.try_get("include_portfolio_tickers")?;
    let lead_time_i64: i64 = row.try_get("lead_time_hours")?;
    let lead_time_hours = u16::try_from(lead_time_i64)
        .map_err(|_| sqlx::Error::Protocol("corrupt lead_time_hours".to_owned()))?;
    let daily_budget_i64: i64 = row.try_get("daily_budget_guard_enabled")?;
    let paid_spend_i64: i64 = row.try_get("paid_spend_allowed")?;
    if paid_spend_i64 != 0 {
        return Err(sqlx::Error::Protocol(
            "paid_spend_allowed must remain false".to_owned(),
        ));
    }
    let last_run_status_raw: String = row.try_get("last_run_status")?;
    let last_run_status = CatalystHeartbeatRunStatus::parse(&last_run_status_raw)
        .ok_or_else(|| sqlx::Error::Protocol("invalid last_run_status".to_owned()))?;
    let last_run_at: Option<String> = row.try_get("last_run_at")?;
    let last_catalyst_id: Option<String> = row.try_get("last_catalyst_id")?;
    let last_deferred_reason: Option<String> = row.try_get("last_deferred_reason")?;
    let revision: i64 = row.try_get("revision")?;
    let updated_at: String = row.try_get("updated_at")?;

    Ok(Some(RoomCatalystHeartbeatConfigWire {
        room_id: row.try_get("room_id")?,
        enabled: enabled_i64 != 0,
        default_policy,
        timezone,
        quiet_hours_start,
        quiet_hours_end,
        watched_tickers,
        include_portfolio_tickers: include_portfolio_i64 != 0,
        portfolio_grant_active,
        lead_time_hours,
        daily_budget_guard_enabled: daily_budget_i64 != 0,
        paid_spend_allowed: false,
        last_run_status,
        last_run_at,
        last_catalyst_id,
        last_deferred_reason,
        revision,
        updated_at,
    }))
}

#[allow(clippy::result_large_err)]
fn validate_watched_tickers(raw: &[String], instance: &str) -> Result<Vec<String>, Response> {
    if raw.len() > MAX_WATCHED_TICKERS {
        return Err(validation(
            instance,
            "watched_tickers",
            "too_many_items",
            "watched_tickers may contain at most 50 market symbols.",
        ));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let trimmed = item.trim();
        if trimmed != item.as_str() || trimmed != trimmed.to_ascii_uppercase() {
            return Err(validation(
                instance,
                "watched_tickers",
                "invalid_ticker",
                "Each watched ticker must be an uppercase market symbol without surrounding spaces.",
            ));
        }
        let normalized = normalize_validated_ticker(trimmed).map_err(|_| {
            validation(
                instance,
                "watched_tickers",
                "invalid_ticker",
                "Each watched ticker must be a valid uppercase market symbol.",
            )
        })?;
        if !seen.insert(normalized.clone()) {
            return Err(validation(
                instance,
                "watched_tickers",
                "duplicate_items",
                "watched_tickers must not contain duplicate symbols.",
            ));
        }
        out.push(normalized);
    }
    Ok(out)
}

// ============================================================================
// HTTP Handlers: GET & PUT /api/v1/rooms/{room_id}/catalyst-heartbeat
// ============================================================================

async fn get_room_catalyst_heartbeat(
    State(state): State<CatalystHeartbeatRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    uri: Uri,
    path: Result<Path<String>, PathRejection>,
) -> Response {
    let Path(room_id) = match path {
        Ok(p) => p,
        Err(_) => {
            return validation(
                "/api/v1/rooms/catalyst-heartbeat",
                "room_id",
                "invalid_identifier",
                "Invalid room identifier.",
            );
        }
    };
    let instance = format!("/api/v1/rooms/{room_id}/catalyst-heartbeat");
    if let Err(resp) = reject_unexpected_query(&uri, &instance) {
        return resp;
    }

    let now_utc = now_utc_rfc3339(&state);
    let mut conn = match state.pool.acquire().await {
        Ok(c) => c,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };

    if let Err(resp) =
        authorize_room_access_conn(&mut conn, &room_id, &caller, false, &instance, &now_utc).await
    {
        return resp;
    }

    match load_config_conn(&mut conn, &room_id, &now_utc).await {
        Ok(Some(config)) => json_response(StatusCode::OK, &config),
        Ok(None) => ProblemDetails::not_found(NotFoundCode::NotFound, &instance).into_response(),
        Err(_) => internal_problem(&instance),
    }
}

async fn update_room_catalyst_heartbeat(
    State(state): State<CatalystHeartbeatRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    uri: Uri,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let Path(room_id) = match path {
        Ok(p) => p,
        Err(_) => {
            return validation(
                "/api/v1/rooms/catalyst-heartbeat",
                "room_id",
                "invalid_identifier",
                "Invalid room identifier.",
            );
        }
    };
    let instance = format!("/api/v1/rooms/{room_id}/catalyst-heartbeat");
    if let Err(resp) = reject_unexpected_query(&uri, &instance) {
        return resp;
    }
    if !is_application_json(&headers) {
        return validation(
            &instance,
            "content-type",
            "unsupported_media_type",
            "Content-Type must be application/json.",
        );
    }

    let raw_bytes = match extract_strict_json_bytes(&instance, body, DEFAULT_JSON_BODY_LIMIT_BYTES)
    {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let req: RoomCatalystHeartbeatUpdateRequestWire = match serde_json::from_slice(&raw_bytes) {
        Ok(parsed) => parsed,
        Err(_) => {
            return validation(
                &instance,
                "$body",
                "invalid_catalyst_heartbeat_request",
                "Invalid catalyst heartbeat configuration update request body.",
            );
        }
    };

    if req.expected_revision < 0 {
        return validation(
            &instance,
            "expected_revision",
            "invalid_revision",
            "expected_revision must be >= 0.",
        );
    }

    if let Some(ref key) = req.idempotency_key {
        if !valid_idempotency_key(key) {
            return validation(
                &instance,
                "idempotency_key",
                "invalid_idempotency_key",
                "idempotency_key must be 8..=128 printable ASCII characters without spaces.",
            );
        }
    }

    let validated_timezone = match req.timezone.as_deref() {
        Some(tz_raw) => match IanaTimeZone::parse_and_load(tz_raw) {
            Ok(tz) => Some(tz.name().to_owned()),
            Err(_) => {
                return validation(
                    &instance,
                    "timezone",
                    "invalid_timezone",
                    "timezone must be a valid IANA timezone identifier (e.g. UTC or America/New_York).",
                );
            }
        },
        None => None,
    };

    if let Some(ref start_raw) = req.quiet_hours_start {
        if parse_hhmm(start_raw).is_err() {
            return validation(
                &instance,
                "quiet_hours_start",
                "invalid_quiet_hours",
                "quiet_hours_start must match 24-hour HH:MM (00:00..23:59).",
            );
        }
    }
    if let Some(ref end_raw) = req.quiet_hours_end {
        if parse_hhmm(end_raw).is_err() {
            return validation(
                &instance,
                "quiet_hours_end",
                "invalid_quiet_hours",
                "quiet_hours_end must match 24-hour HH:MM (00:00..23:59).",
            );
        }
    }

    let validated_tickers = match req.watched_tickers.as_deref() {
        Some(list) => match validate_watched_tickers(list, &instance) {
            Ok(v) => Some(v),
            Err(resp) => return resp,
        },
        None => None,
    };

    if let Some(lead) = req.lead_time_hours {
        if !(MIN_CATALYST_LEAD_TIME_HOURS..=MAX_CATALYST_LEAD_TIME_HOURS).contains(&lead) {
            return validation(
                &instance,
                "lead_time_hours",
                "invalid_lead_time_hours",
                "lead_time_hours must be between 1 and 168.",
            );
        }
    }

    let fingerprint_payload = serde_json::json!({
        "expected_revision": req.expected_revision,
        "enabled": req.enabled,
        "timezone": validated_timezone,
        "quiet_hours_start": req.quiet_hours_start,
        "quiet_hours_end": req.quiet_hours_end,
        "watched_tickers": validated_tickers,
        "include_portfolio_tickers": req.include_portfolio_tickers,
        "lead_time_hours": req.lead_time_hours,
        "daily_budget_guard_enabled": req.daily_budget_guard_enabled,
    });
    let request_sha256 = sha256_hex(fingerprint_payload.to_string().as_bytes());
    let now_utc = now_utc_rfc3339(&state);

    let mut tx = match state.pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };

    if let Err(resp) =
        authorize_room_access_conn(&mut tx, &room_id, &caller, true, &instance, &now_utc).await
    {
        let _ = tx.rollback().await;
        return resp;
    }

    if let Some(ref idem_key) = req.idempotency_key {
        let existing = sqlx::query(
            "SELECT request_sha256, response_json
             FROM room_catalyst_heartbeat_idempotency
             WHERE room_id = ?1 AND principal_id = ?2 AND idempotency_key = ?3
             LIMIT 1",
        )
        .bind(&room_id)
        .bind(&caller.session.principal.principal_id)
        .bind(idem_key)
        .fetch_optional(&mut *tx)
        .await;

        match existing {
            Ok(Some(row)) => {
                let stored_hash: String = match row.try_get("request_sha256") {
                    Ok(h) => h,
                    Err(_) => {
                        let _ = tx.rollback().await;
                        return internal_problem(&instance);
                    }
                };
                if stored_hash != request_sha256 {
                    let _ = tx.rollback().await;
                    return room_conflict_response(
                        RoomConflictCode::ConflictingIdempotencyKey,
                        &instance,
                    );
                }
                let cached_json: String = match row.try_get("response_json") {
                    Ok(j) => j,
                    Err(_) => {
                        let _ = tx.rollback().await;
                        return internal_problem(&instance);
                    }
                };
                let parsed: RoomCatalystHeartbeatConfigWire =
                    match serde_json::from_str(&cached_json) {
                        Ok(cfg) => cfg,
                        Err(_) => {
                            let _ = tx.rollback().await;
                            return internal_problem(&instance);
                        }
                    };
                let _ = tx.commit().await;
                return json_response(StatusCode::OK, &parsed);
            }
            Ok(None) => {}
            Err(_) => {
                let _ = tx.rollback().await;
                return ProblemDetails::unavailable(&instance).into_response();
            }
        }
    }

    let current = match load_config_conn(&mut tx, &room_id, &now_utc).await {
        Ok(Some(cfg)) => cfg,
        Ok(None) => {
            let _ = tx.rollback().await;
            return ProblemDetails::not_found(NotFoundCode::NotFound, &instance).into_response();
        }
        Err(_) => {
            let _ = tx.rollback().await;
            return internal_problem(&instance);
        }
    };

    if current.revision != req.expected_revision {
        let _ = tx.rollback().await;
        return room_conflict_response(RoomConflictCode::StaleRevision, &instance);
    }

    let next_enabled = req.enabled.unwrap_or(current.enabled);
    let next_timezone = validated_timezone.unwrap_or(current.timezone);
    let next_quiet_start = req.quiet_hours_start.unwrap_or(current.quiet_hours_start);
    let next_quiet_end = req.quiet_hours_end.unwrap_or(current.quiet_hours_end);
    if QuietHoursWindow::parse(&next_quiet_start, &next_quiet_end).is_err() {
        let _ = tx.rollback().await;
        return validation(
            &instance,
            "quiet_hours_start",
            "invalid_quiet_hours",
            "Quiet hours bounds must match 24-hour HH:MM.",
        );
    }
    let next_tickers = validated_tickers.unwrap_or(current.watched_tickers);
    let next_tickers_json = match serde_json::to_string(&next_tickers) {
        Ok(j) => j,
        Err(_) => {
            let _ = tx.rollback().await;
            return internal_problem(&instance);
        }
    };
    let next_include_portfolio = req
        .include_portfolio_tickers
        .unwrap_or(current.include_portfolio_tickers);
    let next_lead_time_hours = req.lead_time_hours.unwrap_or(current.lead_time_hours);
    let next_budget_guard = req
        .daily_budget_guard_enabled
        .unwrap_or(current.daily_budget_guard_enabled);
    let next_revision = current.revision + 1;

    let update_res = sqlx::query(
        "UPDATE room_catalyst_heartbeats
         SET enabled = ?1,
             timezone = ?2,
             quiet_hours_start = ?3,
             quiet_hours_end = ?4,
             watched_tickers_json = ?5,
             include_portfolio_tickers = ?6,
             lead_time_hours = ?7,
             daily_budget_guard_enabled = ?8,
             paid_spend_allowed = 0,
             revision = ?9,
             updated_at = ?10
         WHERE room_id = ?11 AND revision = ?12",
    )
    .bind(if next_enabled { 1_i64 } else { 0_i64 })
    .bind(&next_timezone)
    .bind(&next_quiet_start)
    .bind(&next_quiet_end)
    .bind(&next_tickers_json)
    .bind(if next_include_portfolio { 1_i64 } else { 0_i64 })
    .bind(i64::from(next_lead_time_hours))
    .bind(if next_budget_guard { 1_i64 } else { 0_i64 })
    .bind(next_revision)
    .bind(&now_utc)
    .bind(&room_id)
    .bind(req.expected_revision)
    .execute(&mut *tx)
    .await;

    match update_res {
        Ok(done) if done.rows_affected() == 1 => {}
        Ok(_) => {
            let _ = tx.rollback().await;
            return room_conflict_response(RoomConflictCode::StaleRevision, &instance);
        }
        Err(_) => {
            let _ = tx.rollback().await;
            return ProblemDetails::unavailable(&instance).into_response();
        }
    }

    let updated = match load_config_conn(&mut tx, &room_id, &now_utc).await {
        Ok(Some(cfg)) => cfg,
        _ => {
            let _ = tx.rollback().await;
            return internal_problem(&instance);
        }
    };

    if let Some(ref idem_key) = req.idempotency_key {
        let response_json = match serde_json::to_string(&updated) {
            Ok(j) => j,
            Err(_) => {
                let _ = tx.rollback().await;
                return internal_problem(&instance);
            }
        };
        if sqlx::query(
            "INSERT INTO room_catalyst_heartbeat_idempotency (
                 room_id, principal_id, idempotency_key, request_sha256, response_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(&room_id)
        .bind(&caller.session.principal.principal_id)
        .bind(idem_key)
        .bind(&request_sha256)
        .bind(&response_json)
        .bind(&now_utc)
        .execute(&mut *tx)
        .await
        .is_err()
        {
            let _ = tx.rollback().await;
            return ProblemDetails::unavailable(&instance).into_response();
        }
    }

    if tx.commit().await.is_err() {
        return ProblemDetails::unavailable(&instance).into_response();
    }

    json_response(StatusCode::OK, &updated)
}

// ============================================================================
// Durable SQLite Catalyst Heartbeat Runner (Politeness, Budget, Deduplication)
// ============================================================================

/// Converts a PRD-15 `T1507` [`CatalystEvent`] into a scheduler [`CatalystCandidate`].
pub fn catalyst_candidate_from_event(
    event: &CatalystEvent,
) -> Result<CatalystCandidate, CatalystHeartbeatError> {
    let scheduled_at_utc = parse_rfc3339_utc(&event.scheduled_at)
        .map_err(|_| CatalystHeartbeatError::InvalidTimestamp(event.scheduled_at.clone()))?;
    let window_end_at_utc = match event.window_end_at.as_deref() {
        Some(raw) => Some(
            parse_rfc3339_utc(raw)
                .map_err(|_| CatalystHeartbeatError::InvalidTimestamp(raw.to_owned()))?,
        ),
        None => None,
    };
    let required_upstream_providers = vec![event.source_provider_id.clone()];
    Ok(CatalystCandidate {
        catalyst_id: event.catalyst_id.clone(),
        dedupe_key: event.dedupe_key.clone(),
        title: event.title.clone(),
        ticker: event.ticker.clone(),
        is_portfolio_granted: event.ticker_origin == CatalystTickerOrigin::PortfolioGranted,
        scheduled_at_utc,
        window_end_at_utc,
        required_upstream_providers,
    })
}

/// Builds an [`UpstreamBudgetSnapshot`] from PRD-12's persistent SQLite
/// [`SqliteQuotaStore`], failing closed (`remaining = 0`) if a quota lookup
/// fails so storage errors never bypass daily upstream limits.
pub async fn build_upstream_budget_snapshot(
    quota_store: &SqliteQuotaStore,
    provider_limits: &[(&str, u64)],
    now_utc: DateTime<Utc>,
) -> UpstreamBudgetSnapshot {
    let mut snapshot = UpstreamBudgetSnapshot::default();
    for (provider_id, daily_limit) in provider_limits {
        let remaining = quota_store
            .remaining(provider_id, *daily_limit, now_utc)
            .await
            .unwrap_or(0);
        snapshot = snapshot.with_remaining(*provider_id, remaining);
    }
    snapshot
}

/// Evaluates and executes one Catalyst Heartbeat run against SQLite
/// (`room_catalyst_heartbeats` + `catalyst_heartbeat_runs`) with:
/// - `$0` paid-spend enforcement (zero outbound calls if violated),
/// - Room enablement & expired/archived room fail-closed checks,
/// - Portfolio grant gating (never runs portfolio-held catalysts without active PRD-13 grant),
/// - Quiet-hours deferral (`deferred_quiet_hours`) evaluated in the room's IANA
///   timezone with deterministic DST transitions (zero outbound calls),
/// - Upstream daily budget deferral (`deferred_budget`, zero outbound calls),
/// - Restart-safe durable deduplication per `(room_id, bot_id, catalyst_id)` and
///   `(room_id, bot_id, dedupe_key)` so retries/restarts NEVER post duplicate briefs.
#[allow(clippy::too_many_arguments)]
pub async fn evaluate_and_run_catalyst_heartbeat<F, Fut>(
    pool: &SqlitePool,
    room_id: &str,
    bot_id: &str,
    candidate: &CatalystCandidate,
    now_utc: DateTime<Utc>,
    model_provider_alias: &str,
    estimated_cost_micros: u64,
    budget_snapshot: &UpstreamBudgetSnapshot,
    publish_brief: F,
) -> Result<CatalystHeartbeatExecutionOutcome, CatalystHeartbeatError>
where
    F: FnOnce(&CatalystCandidate, LocalWallClock) -> Fut,
    Fut: Future<Output = Result<String, CatalystHeartbeatError>>,
{
    enforce_zero_paid_spend(false, model_provider_alias, estimated_cost_micros)?;
    let now_str = now_utc.to_rfc3339_opts(SecondsFormat::Secs, true);

    // 1. Load room status, Catalyst Heartbeat config, live portfolio grant, and
    //    existing completion state atomically.
    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;

    let room_row = sqlx::query(
        "SELECT room_status, room_kind, expires_at FROM room_settings WHERE room_id = ?1 LIMIT 1",
    )
    .bind(room_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;

    let Some(room_row) = room_row else {
        return Ok(CatalystHeartbeatExecutionOutcome::SkippedDisabled);
    };
    let room_status: String = room_row
        .try_get("room_status")
        .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;
    let room_kind: String = room_row
        .try_get("room_kind")
        .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;
    let expires_at: Option<String> = room_row
        .try_get("expires_at")
        .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;
    if room_status != "active" {
        return Ok(CatalystHeartbeatExecutionOutcome::SkippedDisabled);
    }
    if room_kind == "temporary" {
        let Some(exp_raw) = expires_at.as_deref() else {
            return Err(CatalystHeartbeatError::LedgerFailure(
                "temporary room is missing expires_at".to_owned(),
            ));
        };
        let Some(exp_dt) = parse_utc_timestamp(exp_raw) else {
            return Err(CatalystHeartbeatError::LedgerFailure(
                "corrupt temporary room expires_at timestamp".to_owned(),
            ));
        };
        if now_utc >= exp_dt {
            return Ok(CatalystHeartbeatExecutionOutcome::SkippedDisabled);
        }
    }

    let Some(wire_cfg) = load_config_conn(&mut conn, room_id, &now_str)
        .await
        .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?
    else {
        return Ok(CatalystHeartbeatExecutionOutcome::SkippedDisabled);
    };

    let already_completed = is_catalyst_completed_conn(
        &mut conn,
        room_id,
        bot_id,
        &candidate.catalyst_id,
        &candidate.dedupe_key,
    )
    .await
    .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;

    drop(conn);

    let policy = CatalystHeartbeatPolicyConfig {
        room_id: wire_cfg.room_id,
        enabled: wire_cfg.enabled,
        default_policy: wire_cfg.default_policy,
        timezone: wire_cfg.timezone,
        quiet_hours_start: wire_cfg.quiet_hours_start,
        quiet_hours_end: wire_cfg.quiet_hours_end,
        watched_tickers: wire_cfg.watched_tickers,
        include_portfolio_tickers: wire_cfg.include_portfolio_tickers,
        portfolio_grant_active: wire_cfg.portfolio_grant_active,
        lead_time_hours: wire_cfg.lead_time_hours,
        daily_budget_guard_enabled: wire_cfg.daily_budget_guard_enabled,
        paid_spend_allowed: wire_cfg.paid_spend_allowed,
    };

    let decision = evaluate_catalyst_heartbeat_decision(
        &policy,
        candidate,
        now_utc,
        model_provider_alias,
        estimated_cost_micros,
        already_completed,
        budget_snapshot,
    )?;

    match decision {
        CatalystHeartbeatDecision::SkippedDisabled => {
            Ok(CatalystHeartbeatExecutionOutcome::SkippedDisabled)
        }
        CatalystHeartbeatDecision::SkippedPortfolioGrantRequired { catalyst_id } => {
            Ok(CatalystHeartbeatExecutionOutcome::SkippedPortfolioGrantRequired { catalyst_id })
        }
        CatalystHeartbeatDecision::NotDueYet { catalyst_id } => {
            Ok(CatalystHeartbeatExecutionOutcome::NotDueYet { catalyst_id })
        }
        CatalystHeartbeatDecision::Deduplicated { catalyst_id } => {
            update_room_last_run_status(
                pool,
                room_id,
                CatalystHeartbeatRunStatus::Deduplicated,
                &now_str,
                &catalyst_id,
                None,
            )
            .await?;
            Ok(CatalystHeartbeatExecutionOutcome::Deduplicated { catalyst_id })
        }
        CatalystHeartbeatDecision::DeferredQuietHours {
            catalyst_id,
            reason,
            ..
        } => {
            persist_deferred_run(
                pool,
                room_id,
                bot_id,
                &catalyst_id,
                &candidate.dedupe_key,
                CatalystHeartbeatRunStatus::DeferredQuietHours,
                &reason,
                &now_str,
            )
            .await?;
            Ok(CatalystHeartbeatExecutionOutcome::DeferredQuietHours {
                catalyst_id,
                reason,
            })
        }
        CatalystHeartbeatDecision::DeferredBudget {
            catalyst_id,
            provider_id,
            reason,
        } => {
            persist_deferred_run(
                pool,
                room_id,
                bot_id,
                &catalyst_id,
                &candidate.dedupe_key,
                CatalystHeartbeatRunStatus::DeferredBudget,
                &reason,
                &now_str,
            )
            .await?;
            Ok(CatalystHeartbeatExecutionOutcome::DeferredBudget {
                catalyst_id,
                provider_id,
                reason,
            })
        }
        CatalystHeartbeatDecision::Execute {
            catalyst_id,
            dedupe_key,
            local_wall_clock,
        } => {
            // Atomically claim the `(room_id, bot_id, catalyst_id)` / `dedupe_key`
            // slot as `in_progress` inside `BEGIN IMMEDIATE` BEFORE invoking
            // `publish_brief` so concurrent workers can never double-fire.
            let claimed = claim_catalyst_run_in_flight(
                pool,
                room_id,
                bot_id,
                &catalyst_id,
                &dedupe_key,
                &now_str,
            )
            .await?;
            if !claimed {
                update_room_last_run_status(
                    pool,
                    room_id,
                    CatalystHeartbeatRunStatus::Deduplicated,
                    &now_str,
                    &catalyst_id,
                    None,
                )
                .await?;
                return Ok(CatalystHeartbeatExecutionOutcome::Deduplicated { catalyst_id });
            }

            let contribution_id = match publish_brief(candidate, local_wall_clock).await {
                Ok(cid) => cid,
                Err(err) => {
                    let _ = release_in_flight_claim(pool, room_id, bot_id, &catalyst_id).await;
                    return Err(err);
                }
            };
            persist_completed_run(
                pool,
                room_id,
                bot_id,
                &catalyst_id,
                &dedupe_key,
                &contribution_id,
                &now_str,
            )
            .await?;
            Ok(CatalystHeartbeatExecutionOutcome::Completed {
                catalyst_id,
                contribution_id,
            })
        }
    }
}

/// Default room brief publisher for Catalyst Heartbeat dispatches using
/// [`MessageStore::persist_bot_message`] and waking `EventDispatchHandle`.
pub async fn publish_catalyst_brief_message(
    pool: &SqlitePool,
    dispatcher: Option<&EventDispatchHandle>,
    room_id: &str,
    bot_principal_id: &str,
    bot_display_name: &str,
    candidate: &CatalystCandidate,
    now_utc: DateTime<Utc>,
) -> Result<String, CatalystHeartbeatError> {
    let parsed_room_id =
        RoomId::parse(room_id).map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;
    let parsed_bot_principal = PrincipalId::parse(bot_principal_id)
        .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;
    let now_str = now_utc.to_rfc3339_opts(SecondsFormat::Secs, true);
    let scheduled_str = candidate
        .scheduled_at_utc
        .to_rfc3339_opts(SecondsFormat::Secs, true);
    let ticker_note = candidate
        .ticker
        .as_deref()
        .map(|t| format!(" ({t})"))
        .unwrap_or_default();
    let title = format!("Catalyst Prep: {}{ticker_note}", candidate.title);
    let summary = format!(
        "{bot_display_name} prepared catalyst briefing for {} scheduled at {scheduled_str}.",
        candidate.title
    );
    let body = format!(
        "{summary}\n\nCatalyst ID: `{}`\nDedupe Key: `{}`",
        candidate.catalyst_id, candidate.dedupe_key
    );

    let msg_store = MessageStore::new(pool.clone());
    let published = msg_store
        .persist_bot_message(PersistBotMessageCommand {
            room_id: parsed_room_id,
            bot_principal_id: parsed_bot_principal,
            kind: BotContributionKind::Dispatch,
            title,
            summary,
            body,
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: None,
            latency_display: None,
            query: None,
            parent_contribution_id: None,
            turn_id: None,
            bot_run_id: None,
            handoff_id: None,
            now: now_str,
        })
        .await
        .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;

    if let Some(d) = dispatcher {
        d.wake();
    }
    Ok(published.contribution_id)
}

async fn is_catalyst_completed_conn(
    conn: &mut SqliteConnection,
    room_id: &str,
    bot_id: &str,
    catalyst_id: &str,
    dedupe_key: &str,
) -> Result<bool, sqlx::Error> {
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT 1
         FROM catalyst_heartbeat_runs
         WHERE room_id = ?1
           AND bot_id = ?2
           AND status IN ('in_progress', 'completed')
           AND (catalyst_id = ?3 OR dedupe_key = ?4)
         LIMIT 1",
    )
    .bind(room_id)
    .bind(bot_id)
    .bind(catalyst_id)
    .bind(dedupe_key)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(found.is_some())
}

async fn claim_catalyst_run_in_flight(
    pool: &SqlitePool,
    room_id: &str,
    bot_id: &str,
    catalyst_id: &str,
    dedupe_key: &str,
    now_str: &str,
) -> Result<bool, CatalystHeartbeatError> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;

    let already_active =
        is_catalyst_completed_conn(&mut tx, room_id, bot_id, catalyst_id, dedupe_key)
            .await
            .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;
    if already_active {
        tx.commit()
            .await
            .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;
        return Ok(false);
    }

    let claim_res = sqlx::query(
        "INSERT INTO catalyst_heartbeat_runs (
             room_id, bot_id, catalyst_id, dedupe_key, status, defer_reason,
             published_contribution_id, attempt_count, first_seen_at,
             last_evaluated_at, completed_at
         ) VALUES (?1, ?2, ?3, ?4, 'in_progress', NULL, NULL, 1, ?5, ?5, NULL)
         ON CONFLICT(room_id, bot_id, catalyst_id) DO UPDATE SET
             status = 'in_progress',
             defer_reason = NULL,
             attempt_count = catalyst_heartbeat_runs.attempt_count + 1,
             last_evaluated_at = excluded.last_evaluated_at
         WHERE catalyst_heartbeat_runs.status NOT IN ('in_progress', 'completed')",
    )
    .bind(room_id)
    .bind(bot_id)
    .bind(catalyst_id)
    .bind(dedupe_key)
    .bind(now_str)
    .execute(&mut *tx)
    .await;

    let claimed = match claim_res {
        Ok(done) => done.rows_affected() == 1,
        Err(sqlx::Error::Database(db_err)) if db_err.is_unique_violation() => false,
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(CatalystHeartbeatError::LedgerFailure(err.to_string()));
        }
    };

    tx.commit()
        .await
        .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;
    Ok(claimed)
}

async fn release_in_flight_claim(
    pool: &SqlitePool,
    room_id: &str,
    bot_id: &str,
    catalyst_id: &str,
) -> Result<(), CatalystHeartbeatError> {
    sqlx::query(
        "DELETE FROM catalyst_heartbeat_runs
         WHERE room_id = ?1
           AND bot_id = ?2
           AND catalyst_id = ?3
           AND status = 'in_progress'
           AND published_contribution_id IS NULL",
    )
    .bind(room_id)
    .bind(bot_id)
    .bind(catalyst_id)
    .execute(pool)
    .await
    .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;
    Ok(())
}

async fn update_room_last_run_status(
    pool: &SqlitePool,
    room_id: &str,
    status: CatalystHeartbeatRunStatus,
    now_str: &str,
    catalyst_id: &str,
    deferred_reason: Option<&str>,
) -> Result<(), CatalystHeartbeatError> {
    let clipped_reason = deferred_reason.map(|r| r.chars().take(240).collect::<String>());
    sqlx::query(
        "UPDATE room_catalyst_heartbeats
         SET last_run_status = ?1,
             last_run_at = ?2,
             last_catalyst_id = ?3,
             last_deferred_reason = ?4
         WHERE room_id = ?5",
    )
    .bind(status.as_str())
    .bind(now_str)
    .bind(catalyst_id)
    .bind(clipped_reason.as_deref())
    .bind(room_id)
    .execute(pool)
    .await
    .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn persist_deferred_run(
    pool: &SqlitePool,
    room_id: &str,
    bot_id: &str,
    catalyst_id: &str,
    dedupe_key: &str,
    status: CatalystHeartbeatRunStatus,
    reason: &str,
    now_str: &str,
) -> Result<(), CatalystHeartbeatError> {
    let clipped_reason: String = reason.chars().take(240).collect();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;
    sqlx::query(
        "INSERT INTO catalyst_heartbeat_runs (
             room_id, bot_id, catalyst_id, dedupe_key, status, defer_reason,
             published_contribution_id, attempt_count, first_seen_at,
             last_evaluated_at, completed_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, 1, ?7, ?7, NULL)
         ON CONFLICT(room_id, bot_id, catalyst_id) DO UPDATE SET
             status = excluded.status,
             defer_reason = excluded.defer_reason,
             attempt_count = catalyst_heartbeat_runs.attempt_count + 1,
             last_evaluated_at = excluded.last_evaluated_at
         WHERE catalyst_heartbeat_runs.status NOT IN ('in_progress', 'completed')",
    )
    .bind(room_id)
    .bind(bot_id)
    .bind(catalyst_id)
    .bind(dedupe_key)
    .bind(status.as_str())
    .bind(&clipped_reason)
    .bind(now_str)
    .execute(&mut *tx)
    .await
    .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;

    sqlx::query(
        "UPDATE room_catalyst_heartbeats
         SET last_run_status = ?1,
             last_run_at = ?2,
             last_catalyst_id = ?3,
             last_deferred_reason = ?4
         WHERE room_id = ?5",
    )
    .bind(status.as_str())
    .bind(now_str)
    .bind(catalyst_id)
    .bind(&clipped_reason)
    .bind(room_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;

    tx.commit()
        .await
        .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;
    Ok(())
}

async fn persist_completed_run(
    pool: &SqlitePool,
    room_id: &str,
    bot_id: &str,
    catalyst_id: &str,
    _dedupe_key: &str,
    contribution_id: &str,
    now_str: &str,
) -> Result<(), CatalystHeartbeatError> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;

    let updated = sqlx::query(
        "UPDATE catalyst_heartbeat_runs
         SET status = 'completed',
             defer_reason = NULL,
             published_contribution_id = ?4,
             last_evaluated_at = ?5,
             completed_at = ?5
         WHERE room_id = ?1
           AND bot_id = ?2
           AND catalyst_id = ?3
           AND status = 'in_progress'",
    )
    .bind(room_id)
    .bind(bot_id)
    .bind(catalyst_id)
    .bind(contribution_id)
    .bind(now_str)
    .execute(&mut *tx)
    .await
    .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;

    if updated.rows_affected() != 1 {
        let _ = tx.rollback().await;
        return Err(CatalystHeartbeatError::LedgerFailure(
            "expected active in_progress catalyst heartbeat claim when finalizing completion"
                .to_owned(),
        ));
    }

    sqlx::query(
        "UPDATE room_catalyst_heartbeats
         SET last_run_status = 'completed',
             last_run_at = ?1,
             last_catalyst_id = ?2,
             last_deferred_reason = NULL
         WHERE room_id = ?3",
    )
    .bind(now_str)
    .bind(catalyst_id)
    .bind(room_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;

    tx.commit()
        .await
        .map_err(|e| CatalystHeartbeatError::LedgerFailure(e.to_string()))?;
    Ok(())
}

// ============================================================================
// Integration tests (`cargo test --locked -p terminalq-api heartbeat_catalysts`)
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;
    use terminalq_store::startup::open_local;
    use tower::ServiceExt;

    use crate::auth::{AuthState, LOCAL_OWNER_PRINCIPAL_ID, SessionPrincipal};

    fn app_and_cookie(
        pool: SqlitePool,
        principal_id: &'static str,
        kind: &'static str,
        role: &'static str,
    ) -> (Router, String) {
        let auth = AuthState::from_bootstrap_secret_for_principal(
            "test-secret-cat-hb-1234",
            Mode::Synthetic,
            SessionPrincipal {
                principal_id,
                kind,
                display_name: principal_id,
                role,
                owner_principal_id: if kind == "bot" {
                    Some(LOCAL_OWNER_PRINCIPAL_ID)
                } else {
                    None
                },
            },
        );
        let established = auth
            .exchange("test-secret-cat-hb-1234")
            .expect("exchange test session");
        let cookie = format!("tq_session={}", established.credential);
        let app = router(CatalystHeartbeatRoutesState::new(
            auth,
            Mode::Synthetic,
            pool,
        ));
        (app, cookie)
    }

    async fn setup_fixture() -> (TempDir, SqlitePool, String, Router) {
        let dir = TempDir::new().expect("temp dir");
        let db_path = dir.path().join("store.sqlite3");
        let pool = open_local(&db_path, true).await.expect("open V12 store");

        // Seed additional principals (guest member, viewer, bot).
        sqlx::query(
            "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_member_guest', 'human', 'Guest Member', '2026-01-10T09:00:00Z'),
             ('prn_viewer_guest', 'human', 'Read-Only Viewer', '2026-01-10T09:00:00Z'),
             ('prn_bot_mara', 'bot', 'Mara', '2026-01-10T09:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("seed principals");

        let (app, owner_cookie) =
            app_and_cookie(pool.clone(), LOCAL_OWNER_PRINCIPAL_ID, "human", "owner");
        (dir, pool, owner_cookie, app)
    }

    async fn send_json(
        app: &Router,
        method: Method,
        uri: &str,
        cookie: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "127.0.0.1:7313")
            .header("origin", "http://127.0.0.1:7313")
            .header("cookie", cookie);
        let req = match body {
            Some(payload) => builder
                .header("content-type", "application/json")
                .body(Body::from(payload.to_string()))
                .expect("build request"),
            None => builder.body(Body::empty()).expect("build request"),
        };
        let resp = app.clone().oneshot(req).await.expect("execute request");
        let status = resp.status();
        assert_eq!(
            resp.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let bytes = resp
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: Value = serde_json::from_slice(&bytes).expect("valid JSON response");
        (status, parsed)
    }

    fn parse_utc(raw: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(raw)
            .expect("valid test UTC")
            .with_timezone(&Utc)
    }

    #[tokio::test]
    async fn owner_private_room_auto_enables_while_shared_room_defaults_disabled() {
        let (_dir, pool, owner_cookie, app) = setup_fixture().await;

        // 1. Newly created owner-private room auto-enables with UTC + 22:00–07:00 + no portfolio grant.
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_owner_priv', ?1, 'Owner Private', '2026-01-12T10:00:00Z')",
        )
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("create owner-private room");

        let (status, cfg) = send_json(
            &app,
            Method::GET,
            "/api/v1/rooms/room_owner_priv/catalyst-heartbeat",
            &owner_cookie,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cfg["room_id"], "room_owner_priv");
        assert_eq!(cfg["enabled"], true);
        assert_eq!(cfg["default_policy"], "auto_enabled_owner_private");
        assert_eq!(cfg["timezone"], "UTC");
        assert_eq!(cfg["quiet_hours_start"], "22:00");
        assert_eq!(cfg["quiet_hours_end"], "07:00");
        assert_eq!(cfg["include_portfolio_tickers"], false);
        assert_eq!(cfg["portfolio_grant_active"], false);
        assert_eq!(cfg["paid_spend_allowed"], false);
        assert_eq!(cfg["last_run_status"], "idle");
        assert_eq!(cfg["revision"], 0);

        // 2. Newly created shared room (another human added) defaults disabled (opt-in).
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_shared_team', ?1, 'Shared Desk', '2026-01-12T10:05:00Z')",
        )
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("create shared room");
        sqlx::query(
            "INSERT INTO room_members (room_id, principal_id, role)
             VALUES ('room_shared_team', 'prn_member_guest', 'member')",
        )
        .execute(&pool)
        .await
        .expect("add second human");

        let (status2, shared_cfg) = send_json(
            &app,
            Method::GET,
            "/api/v1/rooms/room_shared_team/catalyst-heartbeat",
            &owner_cookie,
            None,
        )
        .await;
        assert_eq!(status2, StatusCode::OK);
        assert_eq!(shared_cfg["enabled"], false);
        assert_eq!(shared_cfg["default_policy"], "opt_in_shared");
    }

    #[tokio::test]
    async fn put_updates_timezone_quiet_hours_tickers_with_concurrency_and_idempotency() {
        let (_dir, pool, owner_cookie, app) = setup_fixture().await;

        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_cfg_test', ?1, 'Config Room', '2026-01-12T10:00:00Z')",
        )
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("create room");

        // Reject invalid timezone (traversal & unknown)
        let (bad_tz_status, _) = send_json(
            &app,
            Method::PUT,
            "/api/v1/rooms/room_cfg_test/catalyst-heartbeat",
            &owner_cookie,
            Some(json!({
                "expected_revision": 0,
                "timezone": "../etc/passwd"
            })),
        )
        .await;
        assert_eq!(bad_tz_status, StatusCode::BAD_REQUEST);

        // Valid update with America/New_York + watched tickers + idempotency key
        let update_body = json!({
            "expected_revision": 0,
            "enabled": true,
            "timezone": "America/New_York",
            "quiet_hours_start": "22:00",
            "quiet_hours_end": "07:00",
            "watched_tickers": ["NVDA", "AAPL"],
            "include_portfolio_tickers": true,
            "lead_time_hours": 36,
            "daily_budget_guard_enabled": true,
            "idempotency_key": "idem_cat_hb_0001"
        });
        let (ok_status, updated) = send_json(
            &app,
            Method::PUT,
            "/api/v1/rooms/room_cfg_test/catalyst-heartbeat",
            &owner_cookie,
            Some(update_body.clone()),
        )
        .await;
        assert_eq!(ok_status, StatusCode::OK);
        assert_eq!(updated["timezone"], "America/New_York");
        assert_eq!(updated["watched_tickers"], json!(["NVDA", "AAPL"]));
        assert_eq!(updated["include_portfolio_tickers"], true);
        // Never implicitly activates portfolio grant!
        assert_eq!(updated["portfolio_grant_active"], false);
        assert_eq!(updated["lead_time_hours"], 36);
        assert_eq!(updated["paid_spend_allowed"], false);
        assert_eq!(updated["revision"], 1);

        // Exact idempotent replay returns revision 1 cleanly
        let (replay_status, replayed) = send_json(
            &app,
            Method::PUT,
            "/api/v1/rooms/room_cfg_test/catalyst-heartbeat",
            &owner_cookie,
            Some(update_body),
        )
        .await;
        assert_eq!(replay_status, StatusCode::OK);
        assert_eq!(replayed["revision"], 1);

        // Conflicting payload on same idempotency_key -> 409
        let (conflict_idem, _) = send_json(
            &app,
            Method::PUT,
            "/api/v1/rooms/room_cfg_test/catalyst-heartbeat",
            &owner_cookie,
            Some(json!({
                "expected_revision": 0,
                "timezone": "UTC",
                "idempotency_key": "idem_cat_hb_0001"
            })),
        )
        .await;
        assert_eq!(conflict_idem, StatusCode::CONFLICT);

        // Stale expected_revision -> 409
        let (stale_status, _) = send_json(
            &app,
            Method::PUT,
            "/api/v1/rooms/room_cfg_test/catalyst-heartbeat",
            &owner_cookie,
            Some(json!({
                "expected_revision": 0,
                "enabled": false
            })),
        )
        .await;
        assert_eq!(stale_status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn expired_temporary_room_blocks_get_with_403_and_put_with_409() {
        let (_dir, pool, owner_cookie, app) = setup_fixture().await;

        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_temp_exp', ?1, 'Expired Temp', '2026-01-10T09:00:00Z')",
        )
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("create temp room");
        sqlx::query(
            "UPDATE room_settings
             SET room_kind = 'temporary',
                 temporary_ttl_hours = 24,
                 purge_within_minutes = 15,
                 backup_excluded = 1,
                 durable_memory_enabled = 0,
                 expires_at = '2026-01-11T09:00:00Z'
             WHERE room_id = 'room_temp_exp'",
        )
        .execute(&pool)
        .await
        .expect("mark temp room expired relative to synthetic now");

        let (get_status, _) = send_json(
            &app,
            Method::GET,
            "/api/v1/rooms/room_temp_exp/catalyst-heartbeat",
            &owner_cookie,
            None,
        )
        .await;
        assert_eq!(get_status, StatusCode::FORBIDDEN);

        let (put_status, _) = send_json(
            &app,
            Method::PUT,
            "/api/v1/rooms/room_temp_exp/catalyst-heartbeat",
            &owner_cookie,
            Some(json!({ "expected_revision": 0, "enabled": false })),
        )
        .await;
        assert_eq!(put_status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn durable_scheduler_defers_quiet_hours_and_budget_then_deduplicates_across_restart() {
        let (dir, pool, _owner_cookie, _app) = setup_fixture().await;
        let db_path = dir.path().join("store.sqlite3");

        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_sched_e2e', ?1, 'Catalyst Room', '2026-01-12T10:00:00Z')",
        )
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("create room");
        sqlx::query(
            "INSERT INTO room_members (room_id, principal_id, role)
             VALUES ('room_sched_e2e', 'prn_bot_mara', 'member')",
        )
        .execute(&pool)
        .await
        .expect("add bot");
        sqlx::query(
            "UPDATE room_catalyst_heartbeats
             SET timezone = 'America/New_York', revision = 1
             WHERE room_id = 'room_sched_e2e'",
        )
        .execute(&pool)
        .await
        .expect("set America/New_York timezone");

        let candidate = CatalystCandidate {
            catalyst_id: "cat_fomc_20260318".to_owned(),
            dedupe_key: "fomc:rate_decision:2026-03-18".to_owned(),
            title: "FOMC Rate Decision".to_owned(),
            ticker: None,
            is_portfolio_granted: false,
            scheduled_at_utc: parse_utc("2026-03-18T18:00:00Z"),
            window_end_at_utc: None,
            required_upstream_providers: vec!["fred".to_owned(), "bls".to_owned()],
        };

        let outbound_calls = Arc::new(AtomicUsize::new(0));
        let healthy = UpstreamBudgetSnapshot::default()
            .with_remaining("fred", 50)
            .with_remaining("bls", 20);

        // 1. Quiet hours in America/New_York (2026-03-17T03:00:00Z = 23:00 EDT):
        //    Must record deferred_quiet_hours with zero outbound requests.
        let calls_ref = Arc::clone(&outbound_calls);
        let q_out = evaluate_and_run_catalyst_heartbeat(
            &pool,
            "room_sched_e2e",
            "bot_mara",
            &candidate,
            parse_utc("2026-03-17T03:00:00Z"),
            "local_anvil",
            0,
            &healthy,
            move |_, _| async move {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                Ok("msg_never".to_owned())
            },
        )
        .await
        .expect("quiet deferral");
        assert!(matches!(
            q_out,
            CatalystHeartbeatExecutionOutcome::DeferredQuietHours { .. }
        ));
        assert_eq!(outbound_calls.load(Ordering::SeqCst), 0);

        // 2. Exhausted BLS daily quota via SqliteQuotaStore outside quiet hours:
        //    Must record deferred_budget with zero outbound requests.
        let quota_db_path = dir.path().join("quotas.sqlite3");
        let quota_store = SqliteQuotaStore::open(&quota_db_path)
            .await
            .expect("open quota store");
        let check_day = parse_utc("2026-03-17T12:30:00Z");
        quota_store
            .try_consume("bls", 20, 20, check_day)
            .await
            .expect("exhaust bls daily quota");
        let exhausted_snapshot =
            build_upstream_budget_snapshot(&quota_store, &[("bls", 20), ("fred", 100)], check_day)
                .await;

        let calls_ref = Arc::clone(&outbound_calls);
        let b_out = evaluate_and_run_catalyst_heartbeat(
            &pool,
            "room_sched_e2e",
            "bot_mara",
            &candidate,
            check_day,
            "local_anvil",
            0,
            &exhausted_snapshot,
            move |_, _| async move {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                Ok("msg_never_budget".to_owned())
            },
        )
        .await
        .expect("budget deferral");
        assert!(matches!(
            b_out,
            CatalystHeartbeatExecutionOutcome::DeferredBudget { ref provider_id, .. }
            if provider_id == "bls"
        ));
        assert_eq!(outbound_calls.load(Ordering::SeqCst), 0);

        // 3. Outside quiet hours with healthy budget -> publishes real room brief ONCE.
        let publish_now = parse_utc("2026-03-17T13:30:00Z");
        let calls_ref = Arc::clone(&outbound_calls);
        let pool_for_pub = pool.clone();
        let ok_out = evaluate_and_run_catalyst_heartbeat(
            &pool,
            "room_sched_e2e",
            "bot_mara",
            &candidate,
            publish_now,
            "local_anvil",
            0,
            &healthy,
            move |cand, _| {
                let cand = cand.clone();
                async move {
                    calls_ref.fetch_add(1, Ordering::SeqCst);
                    publish_catalyst_brief_message(
                        &pool_for_pub,
                        None,
                        "room_sched_e2e",
                        "prn_bot_mara",
                        "Mara",
                        &cand,
                        publish_now,
                    )
                    .await
                }
            },
        )
        .await
        .expect("publish brief");
        assert!(matches!(
            ok_out,
            CatalystHeartbeatExecutionOutcome::Completed { .. }
        ));
        assert_eq!(outbound_calls.load(Ordering::SeqCst), 1);

        let msg_count_before_restart: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_messages WHERE room_id = 'room_sched_e2e'",
        )
        .fetch_one(&pool)
        .await
        .expect("count messages");
        assert_eq!(msg_count_before_restart, 1);

        // 4. Simulate full process restart (close pool, reopen SQLite store from disk):
        //    Re-running the same catalyst MUST deduplicate and post ZERO duplicate briefs!
        pool.close().await;
        let reopened_pool = open_local(&db_path, false).await.expect("reopen store");

        let calls_ref = Arc::clone(&outbound_calls);
        let after_restart = evaluate_and_run_catalyst_heartbeat(
            &reopened_pool,
            "room_sched_e2e",
            "bot_mara",
            &candidate,
            parse_utc("2026-03-17T14:00:00Z"),
            "local_anvil",
            0,
            &healthy,
            move |_, _| async move {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                Ok("msg_duplicate".to_owned())
            },
        )
        .await
        .expect("deduplicate after restart");
        assert_eq!(
            after_restart,
            CatalystHeartbeatExecutionOutcome::Deduplicated {
                catalyst_id: "cat_fomc_20260318".to_owned()
            }
        );
        assert_eq!(outbound_calls.load(Ordering::SeqCst), 1);

        let msg_count_after_restart: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_messages WHERE room_id = 'room_sched_e2e'",
        )
        .fetch_one(&reopened_pool)
        .await
        .expect("count messages after restart");
        assert_eq!(msg_count_after_restart, 1);
    }

    #[tokio::test]
    async fn paid_spend_provider_is_rejected_with_zero_outbound_requests() {
        let (_dir, pool, _owner_cookie, _app) = setup_fixture().await;

        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_paid_guard', ?1, 'Zero Spend', '2026-01-12T10:00:00Z')",
        )
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("create room");

        let candidate = CatalystCandidate {
            catalyst_id: "cat_fomc_20260318".to_owned(),
            dedupe_key: "fomc:rate_decision:2026-03-18".to_owned(),
            title: "FOMC Rate Decision".to_owned(),
            ticker: None,
            is_portfolio_granted: false,
            scheduled_at_utc: parse_utc("2026-03-18T18:00:00Z"),
            window_end_at_utc: None,
            required_upstream_providers: vec!["fred".to_owned()],
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);

        let err = evaluate_and_run_catalyst_heartbeat(
            &pool,
            "room_paid_guard",
            "bot_mara",
            &candidate,
            parse_utc("2026-03-17T13:00:00Z"),
            "openai",
            0,
            &UpstreamBudgetSnapshot::default(),
            move |_, _| async move {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                Ok("msg_nope".to_owned())
            },
        )
        .await;
        assert!(matches!(
            err,
            Err(CatalystHeartbeatError::PaidSpendForbidden(_))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn non_owner_member_and_viewer_can_read_but_cannot_mutate_and_portfolio_grant_is_live() {
        let (_dir, pool, owner_cookie, app) = setup_fixture().await;

        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_role_check', ?1, 'Role Room', '2026-01-12T10:00:00Z')",
        )
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("create room");
        sqlx::query(
            "INSERT INTO room_members (room_id, principal_id, role)
             VALUES ('room_role_check', 'prn_viewer_guest', 'member')",
        )
        .execute(&pool)
        .await
        .expect("add viewer member");
        sqlx::query(
            "UPDATE room_member_details
             SET room_role = 'viewer'
             WHERE room_id = 'room_role_check' AND principal_id = 'prn_viewer_guest'",
        )
        .execute(&pool)
        .await
        .expect("set viewer role");

        let (owner_get_status, before_grant) = send_json(
            &app,
            Method::GET,
            "/api/v1/rooms/room_role_check/catalyst-heartbeat",
            &owner_cookie,
            None,
        )
        .await;
        assert_eq!(owner_get_status, StatusCode::OK);
        assert_eq!(before_grant["portfolio_grant_active"], false);
        assert_eq!(before_grant["enabled"], false);
        assert_eq!(before_grant["default_policy"], "opt_in_shared");

        // Grant PRD-13 portfolio:positions:read to this room and confirm GET reflects it.
        sqlx::query(
            "INSERT INTO service_bindings (
                 binding_id, owner_principal_id, provider, account_ref, account_label,
                 granted_scopes_json, read_only, status, vault_ref, vault_status,
                 processing_policy_json, expires_at, revoked_at, revocation_reason,
                 revocation_epoch, policy_version, revision, created_at, updated_at
             ) VALUES (
                 'bnd_port_hb_01', ?1, 'portfolio', 'acct_hb_1', 'Owner Portfolio',
                 '[\"portfolio:positions:read\"]', 1, 'connected', 'vlt_hb_01', 'available',
                 '{\"local_only\":true}', NULL, NULL, NULL,
                 1, 1, 1, '2026-01-12T10:00:00Z', '2026-01-12T10:00:00Z'
             )",
        )
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("insert portfolio binding");
        sqlx::query(
            "INSERT INTO service_binding_room_grants (
                 binding_id, room_id, granted_by_principal_id, policy_version, created_at
             ) VALUES (
                 'bnd_port_hb_01', 'room_role_check', ?1, 1, '2026-01-12T10:01:00Z'
             )",
        )
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("grant portfolio to room");

        let (after_status, after_grant) = send_json(
            &app,
            Method::GET,
            "/api/v1/rooms/room_role_check/catalyst-heartbeat",
            &owner_cookie,
            None,
        )
        .await;
        assert_eq!(after_status, StatusCode::OK);
        assert_eq!(after_grant["portfolio_grant_active"], true);

        // End-to-end HTTP test: viewer can GET (200) and is denied PUT (403).
        let (viewer_app, viewer_cookie) =
            app_and_cookie(pool.clone(), "prn_viewer_guest", "human", "member");
        let (viewer_get, viewer_body) = send_json(
            &viewer_app,
            Method::GET,
            "/api/v1/rooms/room_role_check/catalyst-heartbeat",
            &viewer_cookie,
            None,
        )
        .await;
        assert_eq!(viewer_get, StatusCode::OK);
        assert_eq!(viewer_body["room_id"], "room_role_check");

        let (viewer_put, _) = send_json(
            &viewer_app,
            Method::PUT,
            "/api/v1/rooms/room_role_check/catalyst-heartbeat",
            &viewer_cookie,
            Some(json!({ "expected_revision": 0, "enabled": true })),
        )
        .await;
        assert_eq!(viewer_put, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn concurrent_workers_claim_atomically_and_never_double_publish() {
        let (_dir, pool, _owner_cookie, _app) = setup_fixture().await;

        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_race_test', ?1, 'Race Room', '2026-01-12T10:00:00Z')",
        )
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("create room");
        sqlx::query(
            "INSERT INTO room_members (room_id, principal_id, role)
             VALUES ('room_race_test', 'prn_bot_mara', 'member')",
        )
        .execute(&pool)
        .await
        .expect("add bot");

        let candidate = CatalystCandidate {
            catalyst_id: "cat_fomc_race_20260318".to_owned(),
            dedupe_key: "fomc:race:2026-03-18".to_owned(),
            title: "FOMC Concurrent Test".to_owned(),
            ticker: None,
            is_portfolio_granted: false,
            scheduled_at_utc: parse_utc("2026-03-18T18:00:00Z"),
            window_end_at_utc: None,
            required_upstream_providers: vec!["fred".to_owned()],
        };
        let now = parse_utc("2026-03-17T13:30:00Z");
        let healthy = UpstreamBudgetSnapshot::default().with_remaining("fred", 50);
        let calls = Arc::new(AtomicUsize::new(0));

        let run_one = {
            let pool = pool.clone();
            let pool_for_pub = pool.clone();
            let cand = candidate.clone();
            let healthy = healthy.clone();
            let calls = Arc::clone(&calls);
            async move {
                evaluate_and_run_catalyst_heartbeat(
                    &pool,
                    "room_race_test",
                    "bot_mara",
                    &cand,
                    now,
                    "local_anvil",
                    0,
                    &healthy,
                    move |c, _| {
                        let c = c.clone();
                        let pool_inner = pool_for_pub.clone();
                        async move {
                            calls.fetch_add(1, Ordering::SeqCst);
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                            publish_catalyst_brief_message(
                                &pool_inner,
                                None,
                                "room_race_test",
                                "prn_bot_mara",
                                "Mara",
                                &c,
                                now,
                            )
                            .await
                        }
                    },
                )
                .await
            }
        };

        let run_two = {
            let pool = pool.clone();
            let pool_for_pub = pool.clone();
            let cand = candidate.clone();
            let healthy = healthy.clone();
            let calls = Arc::clone(&calls);
            async move {
                evaluate_and_run_catalyst_heartbeat(
                    &pool,
                    "room_race_test",
                    "bot_mara",
                    &cand,
                    now,
                    "local_anvil",
                    0,
                    &healthy,
                    move |c, _| {
                        let c = c.clone();
                        let pool_inner = pool_for_pub.clone();
                        async move {
                            calls.fetch_add(1, Ordering::SeqCst);
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                            publish_catalyst_brief_message(
                                &pool_inner,
                                None,
                                "room_race_test",
                                "prn_bot_mara",
                                "Mara",
                                &c,
                                now,
                            )
                            .await
                        }
                    },
                )
                .await
            }
        };

        let (r1, r2) = tokio::join!(run_one, run_two);
        let o1 = r1.expect("worker 1 succeeds");
        let o2 = r2.expect("worker 2 succeeds");

        let outcomes = [o1, o2];
        let completed_count = outcomes
            .iter()
            .filter(|o| matches!(o, CatalystHeartbeatExecutionOutcome::Completed { .. }))
            .count();
        let deduped_count = outcomes
            .iter()
            .filter(|o| matches!(o, CatalystHeartbeatExecutionOutcome::Deduplicated { .. }))
            .count();
        assert_eq!(
            completed_count, 1,
            "exactly one concurrent worker completes"
        );
        assert_eq!(deduped_count, 1, "losing concurrent worker deduplicates");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "publish_brief must run at most once under concurrency"
        );
        let msg_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_messages WHERE room_id = 'room_race_test'",
        )
        .fetch_one(&pool)
        .await
        .expect("count room messages");
        assert_eq!(msg_count, 1, "exactly one brief posted to room_messages");
    }
}
