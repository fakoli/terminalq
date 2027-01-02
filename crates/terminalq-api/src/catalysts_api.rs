//! Local Catalyst Calendar REST route (PRD-15 `R007` / `T1507`):
//! - `GET /api/v1/rooms/{room_id}/catalysts`
//!
//! Security & contract invariants:
//! - Requires authenticated session cookie (`enforce_authenticated_policy_guard`)
//!   and active room membership (`room_members` + `room_member_details`).
//! - Aggregates official Federal Reserve FOMC and BLS release schedules (PRD-12),
//!   historical SEC EDGAR filing cadence estimates (always tagged
//!   `confidence: "estimated_from_filing_history"`), and optional opt-in BYO
//!   calendar dates in strict RFC3339 UTC.
//! - Portfolio-held tickers are included **only** when the room has an active,
//!   unrevoked, unexpired PRD-13 `portfolio` `ServiceBinding` room grant
//!   (`service_bindings` + `service_binding_room_grants`).
//! - Synthetic mode uses deterministic local fixtures with zero external network
//!   calls.
//! - Always sets `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`,
//!   and returns RFC 9457 Problem responses on all errors.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router, middleware};
use chrono::{DateTime, Utc};
use sqlx::{Row, SqlitePool};
use terminalq_live::adapters::release_calendar::ReleaseCalendarEvent;
use terminalq_live::catalysts::{
    ByoCatalystInput, CatalystCategory, CatalystFeedMode, CatalystFeedRequest,
    DEFAULT_CATALYST_HORIZON_DAYS, HistoricalSecFiling, MAX_CATALYST_HORIZON_DAYS,
    MIN_CATALYST_HORIZON_DAYS, SYNTHETIC_CATALYSTS_NOW_RFC3339, SYNTHETIC_DEFAULT_WATCHED_TICKERS,
    build_catalyst_feed, format_utc_rfc3339, normalize_validated_ticker, parse_byo_calendar_json,
    parse_rfc3339_utc, synthetic_official_release_calendar, synthetic_sec_filing_history,
};
use terminalq_live::portfolio_ingest::read_bounded_utf8_file;
use terminalq_store::room_lifecycle::is_contract_identifier;

use crate::auth::AuthState;
use crate::config::Mode;
use crate::errors::{ForbiddenCode, NotFoundCode, ProblemDetails};
use crate::policy_guard::{
    AuthenticatedCaller, PolicyGuardState, enforce_authenticated_policy_guard,
};
use crate::routes::{internal_problem, json_response, validation};

pub const ROOM_CATALYSTS_PATH: &str = "/api/v1/rooms/{room_id}/catalysts";
const MAX_BYO_CALENDAR_BYTES: usize = 512 * 1024;
const SYNTHETIC_DEFAULT_PORTFOLIO_TICKERS: &[&str] = &["NVDA", "VTI", "SGOV"];

/// Runtime state for `/api/v1/rooms/{room_id}/catalysts`.
#[derive(Clone)]
pub struct CatalystsRoutesState {
    pub auth: AuthState,
    pub mode: Mode,
    pub pool: SqlitePool,
    /// Optional local opt-in BYO calendar JSON path (`events: [...]`).
    pub byo_calendar_path: Option<PathBuf>,
    /// Optional room-scoped watched ticker overrides (primarily for tests and
    /// downstream Heartbeat config wiring in T1508 without requiring a schema bump).
    pub room_watched_tickers: BTreeMap<String, Vec<String>>,
    /// Optional in-memory BYO calendar entries (merged with `byo_calendar_path` if present).
    pub extra_byo_entries: Vec<ByoCatalystInput>,
    /// Optional custom official release calendar override (defaults to embedded FOMC/BLS schedule).
    pub custom_release_events: Option<Vec<ReleaseCalendarEvent>>,
    /// Optional custom historical SEC filing cadence records.
    pub custom_sec_history: Option<Vec<HistoricalSecFiling>>,
}

impl CatalystsRoutesState {
    pub fn new(auth: AuthState, mode: Mode, pool: SqlitePool) -> Self {
        Self {
            auth,
            mode,
            pool,
            byo_calendar_path: None,
            room_watched_tickers: BTreeMap::new(),
            extra_byo_entries: Vec::new(),
            custom_release_events: None,
            custom_sec_history: None,
        }
    }

    pub fn with_byo_calendar_path(mut self, path: PathBuf) -> Self {
        self.byo_calendar_path = Some(path);
        self
    }

    pub fn with_room_watched_tickers(
        mut self,
        room_id: impl Into<String>,
        tickers: Vec<String>,
    ) -> Self {
        self.room_watched_tickers.insert(room_id.into(), tickers);
        self
    }

    pub fn with_extra_byo_entries(mut self, entries: Vec<ByoCatalystInput>) -> Self {
        self.extra_byo_entries = entries;
        self
    }
}

pub fn router(state: CatalystsRoutesState) -> Router {
    let guard_state = PolicyGuardState::new(state.auth.clone(), state.mode);
    Router::new()
        .route(ROOM_CATALYSTS_PATH, get(list_room_catalysts))
        .layer(middleware::from_fn_with_state(
            guard_state,
            enforce_authenticated_policy_guard,
        ))
        .with_state(state)
}

#[derive(Debug)]
struct ParsedCatalystsQuery {
    horizon_days: u16,
    ticker: Option<String>,
    category: Option<CatalystCategory>,
}

fn parse_catalysts_query(
    pairs: Vec<(String, String)>,
    instance: &str,
) -> Result<ParsedCatalystsQuery, Response> {
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut horizon_days: u16 = DEFAULT_CATALYST_HORIZON_DAYS;
    let mut ticker: Option<String> = None;
    let mut category: Option<CatalystCategory> = None;

    for (key, value) in pairs {
        if !seen_keys.insert(key.clone()) {
            return Err(validation(
                instance,
                "$query",
                "duplicate_query_parameter",
                "Duplicate query parameter is not allowed.",
            ));
        }
        match key.as_str() {
            "horizon_days" => {
                let parsed: u16 = value.trim().parse().map_err(|_| {
                    validation(
                        instance,
                        "horizon_days",
                        "invalid_horizon_days",
                        "horizon_days must be an integer between 1 and 365.",
                    )
                })?;
                if !(MIN_CATALYST_HORIZON_DAYS..=MAX_CATALYST_HORIZON_DAYS).contains(&parsed) {
                    return Err(validation(
                        instance,
                        "horizon_days",
                        "invalid_horizon_days",
                        "horizon_days must be an integer between 1 and 365.",
                    ));
                }
                horizon_days = parsed;
            }
            "ticker" => {
                let trimmed = value.trim();
                if trimmed != trimmed.to_ascii_uppercase() {
                    return Err(validation(
                        instance,
                        "ticker",
                        "invalid_ticker",
                        "ticker must be an uppercase market symbol (A-Z, 0-9, '.', '-').",
                    ));
                }
                let normalized = normalize_validated_ticker(trimmed).map_err(|_| {
                    validation(
                        instance,
                        "ticker",
                        "invalid_ticker",
                        "ticker must be an uppercase market symbol (A-Z, 0-9, '.', '-').",
                    )
                })?;
                ticker = Some(normalized);
            }
            "category" => {
                let parsed = CatalystCategory::parse(value.trim()).ok_or_else(|| {
                    validation(
                        instance,
                        "category",
                        "invalid_category",
                        "category must be one of fomc, bls_macro, sec_filing_window, earnings_byo, or custom_byo.",
                    )
                })?;
                category = Some(parsed);
            }
            _ => {
                return Err(validation(
                    instance,
                    "$query",
                    "unknown_query_parameter",
                    "Unsupported query parameter.",
                ));
            }
        }
    }

    Ok(ParsedCatalystsQuery {
        horizon_days,
        ticker,
        category,
    })
}

fn current_now_utc(mode: Mode) -> DateTime<Utc> {
    match mode {
        Mode::Synthetic => {
            parse_rfc3339_utc(SYNTHETIC_CATALYSTS_NOW_RFC3339).expect("valid synthetic now")
        }
        Mode::Live => DateTime::<Utc>::from(std::time::SystemTime::now()),
    }
}

const fn mode_key(mode: Mode) -> &'static str {
    match mode {
        Mode::Synthetic => "synthetic",
        Mode::Live => "live",
    }
}

const fn feed_mode(mode: Mode) -> CatalystFeedMode {
    match mode {
        Mode::Synthetic => CatalystFeedMode::Synthetic,
        Mode::Live => CatalystFeedMode::Live,
    }
}

async fn authorize_room_member(
    pool: &SqlitePool,
    room_id: &str,
    caller_id: &str,
    instance: &str,
) -> Result<(), Response> {
    if !is_contract_identifier(room_id) {
        return Err(validation(
            instance,
            "room_id",
            "invalid_identifier",
            "Invalid room identifier.",
        ));
    }

    let room_exists = sqlx::query(
        "SELECT 1
         FROM rooms r
         JOIN room_settings rs ON rs.room_id = r.id
         WHERE r.id = ?1
         LIMIT 1",
    )
    .bind(room_id)
    .fetch_optional(pool)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    if room_exists.is_none() {
        return Err(ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response());
    }

    let member_row = sqlx::query(
        "SELECT rmd.status
         FROM room_members rm
         JOIN room_member_details rmd
           ON rmd.room_id = rm.room_id AND rmd.principal_id = rm.principal_id
         WHERE rm.room_id = ?1 AND rm.principal_id = ?2
         LIMIT 1",
    )
    .bind(room_id)
    .bind(caller_id)
    .fetch_optional(pool)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    let Some(member_row) = member_row else {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    };
    let status: String = member_row
        .try_get("status")
        .map_err(|_| internal_problem(instance))?;
    if status != "active" {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }
    Ok(())
}

/// Checks whether the room has an explicitly enabled, connected, unrevoked,
/// unexpired PRD-13 `portfolio` `ServiceBinding` grant carrying a positions-read
/// scope (`portfolio:positions:read` or `portfolio:read`).
///
/// Fails closed (`None`) whenever no qualifying active grant exists.
async fn active_portfolio_grant_owner(
    pool: &SqlitePool,
    room_id: &str,
    now_utc_rfc3339: &str,
) -> Result<Option<String>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT sb.owner_principal_id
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
         ORDER BY sb.updated_at DESC, sb.binding_id ASC
         LIMIT 1",
    )
    .bind(room_id)
    .bind(now_utc_rfc3339)
    .fetch_optional(pool)
    .await?;

    match row {
        Some(r) => {
            let owner_id: String = r.try_get("owner_principal_id")?;
            Ok(Some(owner_id))
        }
        None => Ok(None),
    }
}

/// Loads portfolio-held ticker symbols for `owner_principal_id` ONLY after
/// [`active_portfolio_grant_owner`] confirmed the room's portfolio grant is active.
async fn load_granted_portfolio_tickers(
    pool: &SqlitePool,
    mode: Mode,
    owner_principal_id: &str,
) -> Result<Vec<String>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT positions_json
         FROM owner_portfolio_state
         WHERE mode = ?1 AND owner_principal_id = ?2
         LIMIT 1",
    )
    .bind(mode_key(mode))
    .bind(owner_principal_id)
    .fetch_optional(pool)
    .await?;

    if let Some(row) = row {
        let positions_json: String = row.try_get("positions_json")?;
        if let Ok(entries) = serde_json::from_str::<Vec<serde_json::Value>>(&positions_json) {
            let mut symbols = Vec::new();
            for entry in entries {
                if let Some(sym) = entry.get("symbol").and_then(serde_json::Value::as_str) {
                    if let Ok(normalized) = normalize_validated_ticker(sym) {
                        symbols.push(normalized);
                    }
                }
            }
            return Ok(symbols);
        }
        return Ok(Vec::new());
    }

    // Mode isolation: live mode NEVER falls back to synthetic demo holdings.
    match mode {
        Mode::Synthetic => Ok(SYNTHETIC_DEFAULT_PORTFOLIO_TICKERS
            .iter()
            .map(|s| (*s).to_owned())
            .collect()),
        Mode::Live => Ok(Vec::new()),
    }
}

fn load_optional_byo_entries(
    state: &CatalystsRoutesState,
    instance: &str,
) -> Result<Vec<ByoCatalystInput>, Response> {
    let mut entries = state.extra_byo_entries.clone();
    if let Some(ref path) = state.byo_calendar_path {
        match std::fs::symlink_metadata(path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(ProblemDetails::unavailable(instance).into_response()),
            Ok(_) => {
                let raw = read_bounded_utf8_file(path, path.parent(), MAX_BYO_CALENDAR_BYTES)
                    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
                let parsed = parse_byo_calendar_json(&raw)
                    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
                entries.extend(parsed);
            }
        }
    }
    Ok(entries)
}

async fn list_room_catalysts(
    State(state): State<CatalystsRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<Vec<(String, String)>>, QueryRejection>,
) -> Response {
    let Path(room_id) = match path {
        Ok(p) => p,
        Err(_) => {
            return validation(
                "/api/v1/rooms/catalysts",
                "room_id",
                "invalid_identifier",
                "Invalid room identifier.",
            );
        }
    };
    let instance = format!("/api/v1/rooms/{room_id}/catalysts");

    if let Err(resp) = authorize_room_member(
        &state.pool,
        &room_id,
        &caller.session.principal.principal_id,
        &instance,
    )
    .await
    {
        return resp;
    }

    let query_pairs = match query {
        Ok(Query(pairs)) => pairs,
        Err(_) => {
            return validation(
                &instance,
                "$query",
                "invalid_query",
                "Malformed query string.",
            );
        }
    };
    let parsed_query = match parse_catalysts_query(query_pairs, &instance) {
        Ok(q) => q,
        Err(resp) => return resp,
    };

    let now = current_now_utc(state.mode);
    let now_rfc3339 = format_utc_rfc3339(now);

    let portfolio_owner =
        match active_portfolio_grant_owner(&state.pool, &room_id, &now_rfc3339).await {
            Ok(owner) => owner,
            Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
        };

    let (portfolio_grant_active, portfolio_tickers) = match portfolio_owner {
        Some(owner_id) => {
            let tickers =
                match load_granted_portfolio_tickers(&state.pool, state.mode, &owner_id).await {
                    Ok(t) => t,
                    Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
                };
            (true, tickers)
        }
        None => (false, Vec::new()),
    };

    let watched_tickers = match state.room_watched_tickers.get(&room_id) {
        Some(configured) => configured.clone(),
        None => {
            let persisted = match sqlx::query(
                "SELECT watched_tickers_json, revision
                 FROM room_catalyst_heartbeats
                 WHERE room_id = ?1
                 LIMIT 1",
            )
            .bind(&room_id)
            .fetch_optional(&state.pool)
            .await
            {
                Ok(row) => row,
                Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
            };
            match persisted {
                Some(row) => {
                    let raw_json: String = match row.try_get("watched_tickers_json") {
                        Ok(v) => v,
                        Err(_) => return internal_problem(&instance),
                    };
                    let revision: i64 = match row.try_get("revision") {
                        Ok(v) => v,
                        Err(_) => return internal_problem(&instance),
                    };
                    let parsed: Vec<String> = match serde_json::from_str(&raw_json) {
                        Ok(v) => v,
                        Err(_) => return internal_problem(&instance),
                    };
                    if !parsed.is_empty() || revision > 0 {
                        parsed
                    } else {
                        match state.mode {
                            Mode::Synthetic => SYNTHETIC_DEFAULT_WATCHED_TICKERS
                                .iter()
                                .map(|s| (*s).to_owned())
                                .collect(),
                            Mode::Live => Vec::new(),
                        }
                    }
                }
                None => match state.mode {
                    Mode::Synthetic => SYNTHETIC_DEFAULT_WATCHED_TICKERS
                        .iter()
                        .map(|s| (*s).to_owned())
                        .collect(),
                    Mode::Live => Vec::new(),
                },
            }
        }
    };

    let release_events = match &state.custom_release_events {
        Some(custom) => custom.clone(),
        None => match state.mode {
            Mode::Synthetic => synthetic_official_release_calendar(),
            Mode::Live => Vec::new(),
        },
    };
    let sec_filing_history = match &state.custom_sec_history {
        Some(custom) => custom.clone(),
        None => match state.mode {
            Mode::Synthetic => synthetic_sec_filing_history(),
            Mode::Live => Vec::new(),
        },
    };
    let byo_entries = match load_optional_byo_entries(&state, &instance) {
        Ok(entries) => entries,
        Err(resp) => return resp,
    };

    let req = CatalystFeedRequest {
        room_id,
        mode: feed_mode(state.mode),
        now,
        horizon_days: parsed_query.horizon_days,
        watched_tickers,
        portfolio_grant_active,
        portfolio_tickers,
        release_events,
        sec_filing_history,
        byo_entries,
        filter_ticker: parsed_query.ticker,
        filter_category: parsed_query.category,
    };

    match build_catalyst_feed(&req) {
        Ok(feed) => json_response(StatusCode::OK, &feed),
        Err(_) => internal_problem(&instance),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::header::{CACHE_CONTROL, COOKIE, HOST, X_CONTENT_TYPE_OPTIONS};
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use terminalq_live::catalysts::{CatalystConfidence, CatalystFeed, CatalystTickerOrigin};
    use terminalq_store::startup::open_local;
    use tower::ServiceExt;

    use crate::auth::{AuthState, SessionPrincipal};

    fn test_principal(
        id: &'static str,
        role: &'static str,
        display_name: &'static str,
    ) -> SessionPrincipal {
        SessionPrincipal {
            principal_id: id,
            kind: "human",
            display_name,
            role,
            owner_principal_id: None,
        }
    }

    fn build_app_for_principal(
        pool: SqlitePool,
        principal: SessionPrincipal,
        watched: Vec<String>,
    ) -> (Router, String) {
        let auth = AuthState::from_bootstrap_secret_for_principal(
            "test-secret-catalysts",
            Mode::Synthetic,
            principal,
        );
        let established = auth
            .exchange("test-secret-catalysts")
            .expect("exchange session");
        let state = CatalystsRoutesState::new(auth, Mode::Synthetic, pool)
            .with_room_watched_tickers("room_cat_test", watched);
        (router(state), established.credential)
    }

    async fn setup_test_pool() -> (tempfile::TempDir, SqlitePool) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("catalysts-test.sqlite3");
        let pool = open_local(&db_path, true).await.expect("open store");

        for (id, name) in [
            ("prn_owner", "Owner"),
            ("prn_member", "Member"),
            ("prn_outsider", "Outsider"),
        ] {
            sqlx::query(
                "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
                 VALUES (?1, 'human', ?2, '2026-01-10T09:00:00Z')",
            )
            .bind(id)
            .bind(name)
            .execute(&pool)
            .await
            .expect("principal");
        }

        sqlx::query(
            "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_cat_test', 'prn_owner', 'Catalyst Test Room', '2026-01-10T09:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("room");
        for (pid, role, handle) in [
            ("prn_owner", "owner", "@owner"),
            ("prn_member", "member", "@member"),
        ] {
            sqlx::query(
                "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
                 VALUES ('room_cat_test', ?1, ?2)",
            )
            .bind(pid)
            .bind(role)
            .execute(&pool)
            .await
            .expect("room_member");
            sqlx::query(
                "INSERT OR REPLACE INTO room_member_details (room_id, principal_id, room_role, status, handle, joined_at, history_visible_from_seq)
                 VALUES ('room_cat_test', ?1, ?2, 'active', ?3, '2026-01-10T09:00:00Z', 1)",
            )
            .bind(pid)
            .bind(role)
            .bind(handle)
            .execute(&pool)
            .await
            .expect("room_member_details");
        }

        // Seed owner_portfolio_state with AAPL + MSFT (distinct from watched NVDA).
        let positions_json = serde_json::json!([
            {
                "symbol": "AAPL",
                "name": "Apple Inc.",
                "asset_class": "single_name_equity",
                "shares": 100.0,
                "last_price_cents": 20000
            },
            {
                "symbol": "MSFT",
                "name": "Microsoft Corp.",
                "asset_class": "single_name_equity",
                "shares": 50.0,
                "last_price_cents": 40000
            }
        ])
        .to_string();
        sqlx::query(
            "INSERT OR REPLACE INTO owner_portfolio_state (
                mode, owner_principal_id, revision, base_currency,
                single_name_cap_tenths_pct, target_equity_tenths_pct,
                target_fixed_income_tenths_pct, target_cash_tenths_pct,
                positions_json, updated_at
             ) VALUES ('synthetic', 'prn_owner', 1, 'USD', 150, 800, 180, 20, ?1, '2026-12-31T22:00:00Z')",
        )
        .bind(positions_json)
        .execute(&pool)
        .await
        .expect("owner_portfolio_state");

        (dir, pool)
    }

    async fn get_catalysts(
        app: Router,
        uri: &str,
        cookie: Option<&str>,
    ) -> (StatusCode, Option<String>, Option<String>, Vec<u8>) {
        let mut builder = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .header(HOST, "127.0.0.1:7313");
        if let Some(c) = cookie {
            builder = builder.header(COOKIE, format!("tq_session={c}"));
        }
        let resp = app
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .expect("response");
        let status = resp.status();
        let cc = resp
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        let nosniff = resp
            .headers()
            .get(X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        let body = resp
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec();
        (status, cc, nosniff, body)
    }

    #[tokio::test]
    async fn synthetic_catalysts_endpoint_enforces_auth_headers_and_estimate_confidence() {
        let (_dir, pool) = setup_test_pool().await;
        let (member_app, member_cookie) = build_app_for_principal(
            pool.clone(),
            test_principal("prn_member", "member", "Member"),
            vec!["NVDA".to_owned()],
        );
        let (outsider_app, outsider_cookie) = build_app_for_principal(
            pool,
            test_principal("prn_outsider", "member", "Outsider"),
            vec!["NVDA".to_owned()],
        );

        // Unauthenticated -> 401
        let (status, cc, _, _) = get_catalysts(
            member_app.clone(),
            "/api/v1/rooms/room_cat_test/catalysts",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(cc.as_deref(), Some("no-store"));

        // Non-member -> 403
        let (status, cc, _, _) = get_catalysts(
            outsider_app,
            "/api/v1/rooms/room_cat_test/catalysts",
            Some(&outsider_cookie),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(cc.as_deref(), Some("no-store"));

        // Missing room -> 404
        let (status, cc, _, _) = get_catalysts(
            member_app.clone(),
            "/api/v1/rooms/room_missing/catalysts",
            Some(&member_cookie),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(cc.as_deref(), Some("no-store"));

        // Active member -> 200 with Cache-Control: no-store and honest SEC estimate confidence
        let (status, cc, nosniff, bytes) = get_catalysts(
            member_app,
            "/api/v1/rooms/room_cat_test/catalysts?horizon_days=60",
            Some(&member_cookie),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cc.as_deref(), Some("no-store"));
        assert_eq!(nosniff.as_deref(), Some("nosniff"));

        let feed: CatalystFeed = serde_json::from_slice(&bytes).expect("valid CatalystFeed JSON");
        assert_eq!(feed.room_id, "room_cat_test");
        assert_eq!(feed.mode, CatalystFeedMode::Synthetic);
        assert_eq!(feed.horizon_days, 60);
        assert!(!feed.portfolio_grant_active);
        assert_eq!(feed.watched_tickers, vec!["NVDA"]);
        assert!(feed.generated_at.ends_with('Z'));
        assert_eq!(feed.total, feed.items.len());

        // Official FOMC & BLS schedules present
        assert!(
            feed.items
                .iter()
                .any(|ev| ev.category == CatalystCategory::Fomc
                    && ev.confidence == CatalystConfidence::OfficialSchedule)
        );
        assert!(
            feed.items
                .iter()
                .any(|ev| ev.category == CatalystCategory::BlsMacro
                    && ev.confidence == CatalystConfidence::OfficialSchedule)
        );

        // NVDA SEC estimate carries estimated_from_filing_history
        let nvda = feed
            .items
            .iter()
            .find(|ev| ev.ticker.as_deref() == Some("NVDA"))
            .expect("NVDA SEC estimate");
        assert_eq!(
            nvda.confidence,
            CatalystConfidence::EstimatedFromFilingHistory
        );
        assert_eq!(nvda.ticker_origin, CatalystTickerOrigin::RoomWatched);

        // Portfolio tickers AAPL & MSFT must NOT leak without grant
        assert!(
            feed.items
                .iter()
                .all(|ev| ev.ticker.as_deref() != Some("AAPL")
                    && ev.ticker.as_deref() != Some("MSFT"))
        );
    }

    #[tokio::test]
    async fn portfolio_tickers_included_only_when_service_binding_grant_is_active() {
        let (_dir, pool) = setup_test_pool().await;

        // Grant an active portfolio ServiceBinding to room_cat_test.
        sqlx::query(
            "INSERT INTO service_bindings (
                binding_id, owner_principal_id, provider, account_ref, account_label,
                granted_scopes_json, read_only, status, vault_ref, vault_status,
                processing_policy_json, created_at, updated_at
             ) VALUES (
                'bnd_port_1', 'prn_owner', 'portfolio', 'acct_1', 'Main Book',
                '[\"portfolio:positions:read\"]', 1, 'connected', 'vlt_port_1', 'available',
                '{}', '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z'
             )",
        )
        .execute(&pool)
        .await
        .expect("service_binding");
        sqlx::query(
            "INSERT INTO service_binding_room_grants (
                binding_id, room_id, granted_by_principal_id, policy_version, created_at
             ) VALUES ('bnd_port_1', 'room_cat_test', 'prn_owner', 1, '2026-12-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("room_grant");

        let (app, owner_cookie) = build_app_for_principal(
            pool.clone(),
            test_principal("prn_owner", "owner", "Owner"),
            vec!["NVDA".to_owned()],
        );

        let (status, _, _, bytes) = get_catalysts(
            app.clone(),
            "/api/v1/rooms/room_cat_test/catalysts?horizon_days=60",
            Some(&owner_cookie),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let feed: CatalystFeed = serde_json::from_slice(&bytes).expect("feed");
        assert!(feed.portfolio_grant_active);
        let aapl = feed
            .items
            .iter()
            .find(|ev| ev.ticker.as_deref() == Some("AAPL"))
            .expect("AAPL included once portfolio grant is active");
        assert_eq!(aapl.ticker_origin, CatalystTickerOrigin::PortfolioGranted);
        assert_eq!(
            aapl.confidence,
            CatalystConfidence::EstimatedFromFilingHistory
        );

        // Revoking the binding immediately excludes portfolio tickers again.
        sqlx::query(
            "UPDATE service_bindings
             SET status = 'revoked', vault_status = 'revoked', revoked_at = '2026-12-31T20:00:00Z'
             WHERE binding_id = 'bnd_port_1'",
        )
        .execute(&pool)
        .await
        .expect("revoke binding");

        let (status2, _, _, bytes2) = get_catalysts(
            app,
            "/api/v1/rooms/room_cat_test/catalysts?horizon_days=60",
            Some(&owner_cookie),
        )
        .await;
        assert_eq!(status2, StatusCode::OK);
        let feed2: CatalystFeed = serde_json::from_slice(&bytes2).expect("feed2");
        assert!(!feed2.portfolio_grant_active);
        assert!(
            feed2
                .items
                .iter()
                .all(|ev| ev.ticker.as_deref() != Some("AAPL")
                    && ev.ticker.as_deref() != Some("MSFT"))
        );
    }

    #[tokio::test]
    async fn validates_query_parameters_with_rfc9457_400_and_supports_filtering() {
        let (_dir, pool) = setup_test_pool().await;
        let (app, owner_cookie) = build_app_for_principal(
            pool,
            test_principal("prn_owner", "owner", "Owner"),
            vec!["NVDA".to_owned()],
        );

        for bad_uri in [
            "/api/v1/rooms/room_cat_test/catalysts?horizon_days=0",
            "/api/v1/rooms/room_cat_test/catalysts?horizon_days=366",
            "/api/v1/rooms/room_cat_test/catalysts?horizon_days=abc",
            "/api/v1/rooms/room_cat_test/catalysts?ticker=nvda",
            "/api/v1/rooms/room_cat_test/catalysts?ticker=BAD!",
            "/api/v1/rooms/room_cat_test/catalysts?category=invalid_cat",
            "/api/v1/rooms/room_cat_test/catalysts?unknown_param=1",
        ] {
            let (status, cc, _, body) =
                get_catalysts(app.clone(), bad_uri, Some(&owner_cookie)).await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "expected 400 for {bad_uri}"
            );
            assert_eq!(cc.as_deref(), Some("no-store"));
            let problem: serde_json::Value = serde_json::from_slice(&body).expect("problem JSON");
            assert_eq!(problem["status"], 400);
        }

        // Valid filter by ticker + category
        let (status, _, _, body) = get_catalysts(
            app,
            "/api/v1/rooms/room_cat_test/catalysts?horizon_days=60&ticker=NVDA&category=sec_filing_window",
            Some(&owner_cookie),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let feed: CatalystFeed = serde_json::from_slice(&body).expect("filtered feed");
        assert_eq!(feed.total, 1);
        assert_eq!(feed.items[0].ticker.as_deref(), Some("NVDA"));
        assert_eq!(feed.items[0].category, CatalystCategory::SecFilingWindow);
    }

    #[tokio::test]
    async fn balances_only_portfolio_binding_does_not_expose_positions() {
        let (_dir, pool) = setup_test_pool().await;

        sqlx::query(
            "INSERT INTO service_bindings (
                binding_id, owner_principal_id, provider, account_ref, account_label,
                granted_scopes_json, read_only, status, vault_ref, vault_status,
                processing_policy_json, created_at, updated_at
             ) VALUES (
                'bnd_bal_only', 'prn_owner', 'portfolio', 'acct_bal', 'Balances Only',
                '[\"portfolio:balances:read\"]', 1, 'connected', 'vlt_bal_only', 'available',
                '{}', '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z'
             )",
        )
        .execute(&pool)
        .await
        .expect("service_binding");
        sqlx::query(
            "INSERT INTO service_binding_room_grants (
                binding_id, room_id, granted_by_principal_id, policy_version, created_at
             ) VALUES ('bnd_bal_only', 'room_cat_test', 'prn_owner', 1, '2026-12-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("room_grant");

        let (app, owner_cookie) = build_app_for_principal(
            pool,
            test_principal("prn_owner", "owner", "Owner"),
            vec!["NVDA".to_owned()],
        );

        let (status, _, _, bytes) = get_catalysts(
            app,
            "/api/v1/rooms/room_cat_test/catalysts?horizon_days=60",
            Some(&owner_cookie),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let feed: CatalystFeed = serde_json::from_slice(&bytes).expect("feed");
        assert!(!feed.portfolio_grant_active);
        assert!(
            feed.items
                .iter()
                .all(|ev| ev.ticker.as_deref() != Some("AAPL")
                    && ev.ticker.as_deref() != Some("MSFT"))
        );
    }

    #[tokio::test]
    async fn live_mode_never_falls_back_to_synthetic_fixtures_and_malformed_byo_fails_closed() {
        let (dir, pool) = setup_test_pool().await;
        let auth = AuthState::from_bootstrap_secret_for_principal(
            "test-secret-live-cat",
            Mode::Live,
            test_principal("prn_owner", "owner", "Owner"),
        );
        let established = auth
            .exchange("test-secret-live-cat")
            .expect("exchange session");

        // Live mode without custom_release_events must emit 0 items (never synthetic fixtures).
        let live_app = router(CatalystsRoutesState::new(
            auth.clone(),
            Mode::Live,
            pool.clone(),
        ));
        let (status, cc, _, bytes) = get_catalysts(
            live_app,
            "/api/v1/rooms/room_cat_test/catalysts?horizon_days=60",
            Some(&established.credential),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cc.as_deref(), Some("no-store"));
        let feed: CatalystFeed = serde_json::from_slice(&bytes).expect("live feed");
        assert_eq!(feed.mode, CatalystFeedMode::Live);
        assert_eq!(feed.total, 0);
        assert!(feed.items.is_empty());

        // Malformed BYO file must fail closed with 503 Unavailable (never silently 200 OK).
        let bad_byo_path = dir.path().join("byo_catalysts.json");
        std::fs::write(&bad_byo_path, "{ not valid json").expect("write bad byo");
        let byo_app = router(
            CatalystsRoutesState::new(auth, Mode::Live, pool).with_byo_calendar_path(bad_byo_path),
        );
        let (bad_status, bad_cc, _, _) = get_catalysts(
            byo_app,
            "/api/v1/rooms/room_cat_test/catalysts?horizon_days=60",
            Some(&established.credential),
        )
        .await;
        assert_eq!(bad_status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(bad_cc.as_deref(), Some("no-store"));
    }
}
