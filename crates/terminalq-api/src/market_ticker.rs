//! Authenticated `/api/v1/market/ticker` endpoint returning server-formatted
//! quotes for the scrolling header ticker tape.
//!
//! Source & privacy invariants:
//! - Mode honesty:
//!   - `Mode::Synthetic`: zero external network requests; deterministic local
//!     fixture quotes labeled `"Synthetic tape"`.
//!   - `Mode::Live`: hybrid provider — uses a configured `market_quotes`
//!     adapter when present, otherwise falls back to cached read-only Yahoo
//!     Finance quotes (60 s fresh TTL, 5 min stale grace, max 4 concurrent).
//! - Access control: any authenticated human caller (`owner`, `member`,
//!   `viewer`) may read public delayed market quotes.
//! - Portfolio privacy: owner portfolio symbols are seeded ONLY for the
//!   workspace `owner` — never queried for or exposed to non-owner members.
//! - Room awareness: when `room_aware` is true (default) and `room_id` is
//!   supplied, explicit `$TICKER` cashtags are extracted only from messages
//!   visible to the caller inside rooms where the caller is an active member.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row, SqlitePool};
use terminalq_domain::identity::PrincipalId;
use terminalq_finance::AssetClass;
use terminalq_live::adapters::AdapterRequestContext;
use terminalq_live::adapters::market_quotes::{MarketQuotesAdapter, MarketQuotesProviderConfig};
use terminalq_live::cache::RevocationBus as LiveRevocationBus;
use terminalq_live::http_client::{BoundedHttpClient, HttpClientConfig};
use tokio::sync::{RwLock, Semaphore};
use tokio::task::JoinSet;

use crate::auth::AuthState;
use crate::bot_egress::BotEgressPolicy;
use crate::bot_tools_live::{fetch_market_chart, market_chart_url};
use crate::config::Mode;
use crate::errors::{ForbiddenCode, ProblemDetails};
use crate::live_portfolio::LivePortfolioService;
use crate::policy_guard::{
    AuthenticatedCaller, PolicyGuardState, enforce_authenticated_policy_guard,
};
use crate::routes::{json_response, validation};

pub(crate) const PATH: &str = "/api/v1/market/ticker";
pub(crate) const MAX_TICKER_SYMBOLS: usize = 16;
const MAX_CONCURRENT_UPSTREAM: usize = 4;
const MAX_CACHE_ENTRIES: usize = 256;
const MAX_SYMBOLS_PARAM_LEN: usize = 512;
const MAX_ROOM_ID_LEN: usize = 128;
const FRESH_CACHE_TTL: Duration = Duration::from_secs(60);
const STALE_CACHE_GRACE: Duration = Duration::from_secs(5 * 60);
const ROOM_MESSAGES_SCAN_LIMIT: i64 = 40;

const DEFAULT_DESK_SYMBOLS: &[&str] =
    &["NVDA", "AAPL", "MSFT", "SPY", "QQQ", "TSM", "AMZN", "^VIX"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TickerDirection {
    Up,
    Down,
    Flat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TickerOrigin {
    Custom,
    Portfolio,
    Room,
    Default,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TickerStatus {
    Ok,
    Stale,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketTickerQuote {
    pub symbol: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    pub price_display: String,
    pub change_pct_display: String,
    pub direction: TickerDirection,
    pub origin: TickerOrigin,
    pub status: TickerStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketTickerResponse {
    pub mode: &'static str,
    pub source_label: String,
    pub delayed: bool,
    pub fetched_at: String,
    pub room_aware_applied: bool,
    pub default_symbols: Vec<String>,
    pub quotes: Vec<MarketTickerQuote>,
}

#[derive(Debug, Clone)]
struct CachedQuote {
    name: Option<String>,
    currency: Option<String>,
    price_display: String,
    change_pct_display: String,
    direction: TickerDirection,
    observed_at: Option<String>,
    source_label: String,
    delayed: bool,
    cached_at: Instant,
}

/// Thread-safe bounded in-memory quote cache and upstream concurrency limiter
/// shared across requests.
pub struct MarketTickerCache {
    entries: RwLock<HashMap<String, CachedQuote>>,
    upstream_semaphore: Arc<Semaphore>,
}

impl Default for MarketTickerCache {
    fn default() -> Self {
        Self::new()
    }
}

impl MarketTickerCache {
    pub fn new() -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
            upstream_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_UPSTREAM)),
        }
    }

    #[cfg(test)]
    async fn len(&self) -> usize {
        self.entries.read().await.len()
    }

    async fn get_fresh(&self, symbol: &str, now: Instant) -> Option<CachedQuote> {
        let guard = self.entries.read().await;
        let entry = guard.get(symbol)?;
        if now.duration_since(entry.cached_at) <= FRESH_CACHE_TTL {
            Some(entry.clone())
        } else {
            None
        }
    }

    async fn get_stale(&self, symbol: &str, now: Instant) -> Option<CachedQuote> {
        let guard = self.entries.read().await;
        let entry = guard.get(symbol)?;
        if now.duration_since(entry.cached_at) <= STALE_CACHE_GRACE {
            Some(entry.clone())
        } else {
            None
        }
    }

    async fn put(&self, symbol: String, entry: CachedQuote) {
        let mut guard = self.entries.write().await;
        if guard.len() >= MAX_CACHE_ENTRIES && !guard.contains_key(&symbol) {
            let now = Instant::now();
            guard.retain(|_, v| now.duration_since(v.cached_at) <= STALE_CACHE_GRACE);
            while guard.len() >= MAX_CACHE_ENTRIES {
                let oldest = guard
                    .iter()
                    .min_by_key(|(_, v)| v.cached_at)
                    .map(|(k, _)| k.clone());
                if let Some(key) = oldest {
                    guard.remove(&key);
                } else {
                    break;
                }
            }
        }
        guard.insert(symbol, entry);
    }
}

#[derive(Clone)]
pub struct MarketTickerRoutesState {
    pub auth: AuthState,
    pub mode: Mode,
    pub pool: Option<SqlitePool>,
    pub live_portfolio: Option<LivePortfolioService>,
    pub cache: Arc<MarketTickerCache>,
}

#[derive(Debug, Deserialize)]
pub struct TickerQuery {
    pub symbols: Option<String>,
    pub room_id: Option<String>,
    pub room_aware: Option<String>,
}

pub fn router(state: MarketTickerRoutesState) -> Router {
    let policy_state = PolicyGuardState::new(state.auth.clone(), state.mode);
    Router::new()
        .route(PATH, get(get_ticker))
        .layer(middleware::from_fn_with_state(
            policy_state,
            enforce_authenticated_policy_guard,
        ))
        .with_state(state)
}

fn is_valid_ticker_symbol(sym: &str) -> bool {
    if sym.is_empty() || sym.len() > 16 {
        return false;
    }
    let bytes = sym.as_bytes();
    let first_ok = bytes[0].is_ascii_alphanumeric() || bytes[0] == b'^';
    first_ok
        && bytes.iter().all(|b| {
            b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'^' | b'=')
        })
}

fn parse_symbols_param(raw: &str) -> Result<Vec<String>, Response> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for part in raw.split(',') {
        let trimmed = part.trim().to_ascii_uppercase();
        if trimmed.is_empty() {
            continue;
        }
        if !is_valid_ticker_symbol(&trimmed) {
            return Err(validation(
                PATH,
                "symbols",
                "invalid_symbol",
                "Ticker symbols must use uppercase letters, digits, '.', '-', '^', or '=' (max 16 chars).",
            ));
        }
        if seen.insert(trimmed.clone()) {
            out.push(trimmed);
            if out.len() > MAX_TICKER_SYMBOLS {
                return Err(validation(
                    PATH,
                    "symbols",
                    "too_many_symbols",
                    "Request at most 16 ticker symbols.",
                ));
            }
        }
    }
    Ok(out)
}

/// Regex-free ASCII scanner that extracts explicit `$TICKER` cashtags from room message prose.
pub fn extract_cashtags(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            let prev_ok = i == 0
                || !bytes[i - 1].is_ascii_alphanumeric()
                    && !matches!(bytes[i - 1], b'/' | b'_' | b'.' | b'$');
            if prev_ok && i + 1 < bytes.len() {
                let start = i + 1;
                if bytes[start].is_ascii_alphabetic() || bytes[start] == b'^' {
                    let mut end = start;
                    while end < bytes.len()
                        && end - start < 12
                        && (bytes[end].is_ascii_alphanumeric()
                            || matches!(bytes[end], b'.' | b'-' | b'^'))
                    {
                        end += 1;
                    }
                    let token = &text[start..end];
                    // Trim trailing punctuation like `$NVDA.` when followed by end/space.
                    let trimmed = token.trim_end_matches(['.', '-']);
                    let is_upper_alpha_core = trimmed
                        .chars()
                        .take(6)
                        .all(|c| c.is_ascii_uppercase() || matches!(c, '^' | '-' | '.'))
                        && trimmed.chars().any(|c| c.is_ascii_uppercase());
                    let after_ok = start + trimmed.len() == bytes.len()
                        || !bytes[start + trimmed.len()].is_ascii_alphanumeric();
                    if is_upper_alpha_core
                        && after_ok
                        && (1..=10).contains(&trimmed.len())
                        && is_valid_ticker_symbol(trimmed)
                        && !trimmed.starts_with("USD")
                    {
                        let upper = trimmed.to_ascii_uppercase();
                        if !out.contains(&upper) {
                            out.push(upper);
                        }
                    }
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

async fn extract_room_symbols(pool: &SqlitePool, room_id: &str, principal_id: &str) -> Vec<String> {
    let trimmed_room = room_id.trim();
    if trimmed_room.is_empty() || trimmed_room.len() > 128 {
        return Vec::new();
    }
    let membership = sqlx::query(
        "SELECT history_visible_from_seq FROM room_member_details \
         WHERE room_id = ?1 AND principal_id = ?2 AND status = 'active'",
    )
    .bind(trimmed_room)
    .bind(principal_id)
    .fetch_optional(pool)
    .await;
    let Ok(Some(member_row)) = membership else {
        return Vec::new();
    };
    let visible_from: i64 = member_row.try_get("history_visible_from_seq").unwrap_or(0);

    let rows = sqlx::query(
        "SELECT body FROM room_messages \
         WHERE room_id = ?1 AND room_seq >= ?2 AND status = 'filed' \
         ORDER BY message_order DESC LIMIT ?3",
    )
    .bind(trimmed_room)
    .bind(visible_from)
    .bind(ROOM_MESSAGES_SCAN_LIMIT)
    .fetch_all(pool)
    .await;
    let Ok(rows) = rows else {
        return Vec::new();
    };

    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for row in rows {
        let Ok(body) = row.try_get::<String, _>("body") else {
            continue;
        };
        for tag in extract_cashtags(&body) {
            if seen.insert(tag.clone()) {
                found.push(tag);
                if found.len() >= MAX_TICKER_SYMBOLS {
                    return found;
                }
            }
        }
    }
    found
}

async fn resolve_default_symbols(
    mode: Mode,
    is_owner: bool,
    owner_principal_id: &str,
    live_portfolio: Option<&LivePortfolioService>,
) -> (Vec<String>, TickerOrigin) {
    // CRITICAL PRIVACY INVARIANT: Only the workspace owner can seed from imported holdings.
    if mode == Mode::Live && is_owner {
        if let Some(service) = live_portfolio {
            if let Ok(Some(bundle)) = service
                .latest_bundle_for_owner(owner_principal_id, None)
                .await
            {
                let mut symbols = Vec::new();
                let mut seen = HashSet::new();
                for holding in bundle.book.imported_holdings() {
                    let sym = holding.symbol.trim().to_ascii_uppercase();
                    if holding.asset_class != AssetClass::Cash
                        && is_valid_ticker_symbol(&sym)
                        && seen.insert(sym.clone())
                    {
                        symbols.push(sym);
                        if symbols.len() >= MAX_TICKER_SYMBOLS {
                            break;
                        }
                    }
                }
                if let Some(watchlist) = bundle.book.watchlist {
                    for entry in watchlist.entries {
                        if symbols.len() >= MAX_TICKER_SYMBOLS {
                            break;
                        }
                        let sym = entry.symbol.trim().to_ascii_uppercase();
                        if is_valid_ticker_symbol(&sym) && seen.insert(sym.clone()) {
                            symbols.push(sym);
                        }
                    }
                }
                if !symbols.is_empty() {
                    return (symbols, TickerOrigin::Portfolio);
                }
            }
        }
    }
    (
        DEFAULT_DESK_SYMBOLS
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        TickerOrigin::Default,
    )
}

fn synthetic_quote(symbol: &str, origin: TickerOrigin, now_iso: &str) -> MarketTickerQuote {
    let fixture = match symbol {
        "NVDA" => Some(("NVIDIA Corp.", "USD", 138.42_f64, 2.41_f64)),
        "AAPL" => Some(("Apple Inc.", "USD", 229.15, -0.38)),
        "MSFT" => Some(("Microsoft Corp.", "USD", 446.80, 0.94)),
        "SPY" => Some(("SPDR S&P 500 ETF", "USD", 596.20, 0.62)),
        "QQQ" => Some(("Invesco QQQ Trust", "USD", 518.74, 1.12)),
        "TSM" => Some(("TSMC ADR", "USD", 198.30, 1.85)),
        "AMZN" => Some(("Amazon.com Inc.", "USD", 212.04, -0.52)),
        "^VIX" => Some(("CBOE Volatility Index", "USD", 14.18, -4.10)),
        "^TNX" => Some(("10-Year Treasury Yield", "USD", 4.24, 0.47)),
        _ => None,
    };

    let (name, currency, price, pct) = match fixture {
        Some((n, c, p, chg)) => (Some(n.to_owned()), Some(c.to_owned()), p, chg),
        None => {
            // Deterministic hash-derived synthetic quote so arbitrary tickers render predictably.
            let mut hash: u64 = 14695981039346656037;
            for b in symbol.bytes() {
                hash ^= u64::from(b);
                hash = hash.wrapping_mul(1099511628211);
            }
            let base_price = 25.0 + ((hash % 47500) as f64) / 100.0;
            let raw_bps = ((hash >> 16) % 801) as i64 - 400; // -4.00% .. +4.00%
            (
                None,
                Some("USD".to_owned()),
                base_price,
                raw_bps as f64 / 100.0,
            )
        }
    };

    let (change_pct_display, direction) = format_change_pct(pct);
    MarketTickerQuote {
        symbol: symbol.to_owned(),
        name,
        currency,
        price_display: format!("{price:.2}"),
        change_pct_display,
        direction,
        origin,
        status: TickerStatus::Ok,
        observed_at: Some(now_iso.to_owned()),
    }
}

fn format_change_pct(pct: f64) -> (String, TickerDirection) {
    if !pct.is_finite() {
        return ("—".to_owned(), TickerDirection::Flat);
    }
    let rounded = (pct * 100.0).round() / 100.0;
    if rounded > 0.0 {
        (format!("+{rounded:.2}%"), TickerDirection::Up)
    } else if rounded < 0.0 {
        (format!("{rounded:.2}%"), TickerDirection::Down)
    } else {
        ("0.00%".to_owned(), TickerDirection::Flat)
    }
}

fn format_price(price: f64, precision: usize) -> String {
    format!("{price:.precision$}")
}

/// Display-ready fields extracted from a Yahoo Finance chart response.
pub struct ParsedYahooQuote {
    pub name: Option<String>,
    pub currency: Option<String>,
    pub price_display: String,
    pub change_pct_display: String,
    pub direction: TickerDirection,
    pub observed_at: Option<String>,
}

/// Parses a Yahoo Finance `/v8/finance/chart/{symbol}?interval=1d&range=5d` JSON
/// body into display-ready quote fields (zero client-side arithmetic).
pub fn parse_yahoo_ticker_quote(
    symbol: &str,
    body: &str,
    source_label: &str,
) -> Option<ParsedYahooQuote> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    let result = parsed.pointer("/chart/result/0")?;
    let meta = result.get("meta")?.as_object()?;
    let price = meta
        .get("regularMarketPrice")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0 && *v < 1e12)?;
    let precision = meta
        .get("priceHint")
        .and_then(Value::as_u64)
        .map(|p| (p as usize).clamp(2, 4))
        .unwrap_or(2);
    let prev = meta
        .get("previousClose")
        .and_then(Value::as_f64)
        .or_else(|| prior_session_close_from_chart(result))
        .or_else(|| meta.get("chartPreviousClose").and_then(Value::as_f64))
        .filter(|v| v.is_finite() && *v > 0.0 && *v < 1e12);
    let (change_pct_display, direction) = match prev {
        Some(pc) if pc > 0.0 => format_change_pct(((price - pc) / pc) * 100.0),
        _ => ("—".to_owned(), TickerDirection::Flat),
    };
    let observed_at = meta
        .get("regularMarketTime")
        .and_then(Value::as_i64)
        .and_then(|ts| DateTime::from_timestamp(ts, 0))
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true));
    let currency = meta
        .get("currency")
        .and_then(Value::as_str)
        .filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_alphabetic()))
        .map(|c| c.to_ascii_uppercase());
    let name = meta
        .get("shortName")
        .or_else(|| meta.get("longName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(120).collect::<String>());
    let _ = source_label;
    let _ = symbol;
    Some(ParsedYahooQuote {
        name,
        currency,
        price_display: format_price(price, precision),
        change_pct_display,
        direction,
        observed_at,
    })
}

fn prior_session_close_from_chart(result: &Value) -> Option<f64> {
    let timestamps = result.get("timestamp")?.as_array()?;
    let closes = result.pointer("/indicators/quote/0/close")?.as_array()?;
    if timestamps.len() != closes.len() || closes.len() < 2 {
        return None;
    }
    let meta = result.get("meta")?;
    let offset = meta.get("gmtoffset")?.as_i64()?;
    if !(-86400..=86400).contains(&offset) {
        return None;
    }
    let day = meta
        .get("regularMarketTime")?
        .as_i64()?
        .checked_add(offset)?
        .div_euclid(86400);
    for idx in (0..closes.len()).rev() {
        let Some(ts) = timestamps[idx].as_i64() else {
            continue;
        };
        let Some(bar_day) = ts.checked_add(offset).map(|t| t.div_euclid(86400)) else {
            continue;
        };
        if bar_day < day {
            if let Some(c) = closes[idx].as_f64() {
                return Some(c);
            }
        }
    }
    None
}

async fn fetch_live_quote_via_adapter(
    base_url: &str,
    principal_id: &str,
    symbol: &str,
) -> Option<CachedQuote> {
    let http = BoundedHttpClient::new(HttpClientConfig::default()).ok()?;
    let cfg =
        MarketQuotesProviderConfig::new("market_quotes", "Market Quotes", base_url.to_owned());
    let adapter = MarketQuotesAdapter::new(http, cfg, LiveRevocationBus::new()).ok()?;
    let pid = PrincipalId::parse(principal_id).ok()?;
    let now_utc: DateTime<Utc> = std::time::SystemTime::now().into();
    let ctx = AdapterRequestContext::without_binding(pid, 1, now_utc);
    let env = adapter.fetch_quote(&ctx, symbol).await.ok()?;
    let quote = env.payload?;
    let price = quote.price;
    if !price.is_finite() || price < 0.0 {
        return None;
    }
    let (change_pct_display, direction) = match quote.previous_close {
        Some(pc) if pc > 0.0 => format_change_pct(((price - pc) / pc) * 100.0),
        _ => ("—".to_owned(), TickerDirection::Flat),
    };
    let observed_at = env
        .observation_time
        .map(|ts| ts.to_rfc3339_opts(SecondsFormat::Secs, true));
    Some(CachedQuote {
        name: None,
        currency: Some(quote.currency.to_ascii_uppercase()),
        price_display: format!("{price:.2}"),
        change_pct_display,
        direction,
        observed_at,
        source_label: "Market Quotes".to_owned(),
        delayed: false,
        cached_at: Instant::now(),
    })
}

async fn fetch_live_quote_yahoo(symbol: &str) -> Option<CachedQuote> {
    let policy = BotEgressPolicy::allowlist(["query1.finance.yahoo.com"]);
    let url = market_chart_url(symbol, "5d");
    let (_, body) = fetch_market_chart(&url, &policy).await.ok()?;
    let q = parse_yahoo_ticker_quote(symbol, &body, "Yahoo Finance · delayed")?;
    Some(CachedQuote {
        name: q.name,
        currency: q.currency,
        price_display: q.price_display,
        change_pct_display: q.change_pct_display,
        direction: q.direction,
        observed_at: q.observed_at,
        source_label: "Yahoo Finance · delayed".to_owned(),
        delayed: true,
        cached_at: Instant::now(),
    })
}

async fn get_ticker(
    State(state): State<MarketTickerRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    query_result: Result<Query<TickerQuery>, QueryRejection>,
) -> Result<Response, Response> {
    if caller.session.principal.kind != "human" {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, PATH).into_response());
    }

    let Query(query) = query_result.map_err(|_| {
        validation(
            PATH,
            "query",
            "invalid_query",
            "Invalid query parameters for market ticker request.",
        )
    })?;

    if let Some(raw_symbols) = query.symbols.as_deref() {
        if raw_symbols.len() > MAX_SYMBOLS_PARAM_LEN {
            return Err(validation(
                PATH,
                "symbols",
                "too_long",
                "Symbols query parameter must be at most 512 characters.",
            ));
        }
    }

    if let Some(room_id) = query.room_id.as_deref() {
        if room_id.trim().len() > MAX_ROOM_ID_LEN {
            return Err(validation(
                PATH,
                "room_id",
                "invalid_room_id",
                "Room identifier must be at most 128 characters.",
            ));
        }
    }

    let room_aware = match query.room_aware.as_deref() {
        None => true,
        Some("true") => true,
        Some("false") => false,
        Some(_) => {
            return Err(validation(
                PATH,
                "room_aware",
                "invalid_boolean",
                "room_aware must be 'true' or 'false'.",
            ));
        }
    };

    let now_utc: DateTime<Utc> = std::time::SystemTime::now().into();
    let now_iso = now_utc.to_rfc3339_opts(SecondsFormat::Secs, true);
    let is_owner = caller.session.principal.role == "owner";

    let (default_symbols, default_origin) = resolve_default_symbols(
        state.mode,
        is_owner,
        &caller.session.principal.principal_id,
        state.live_portfolio.as_ref(),
    )
    .await;

    let mut targets: Vec<(String, TickerOrigin)> = Vec::new();
    let mut seen = HashSet::new();

    if let Some(raw_symbols) = query.symbols.as_deref().filter(|s| !s.trim().is_empty()) {
        for sym in parse_symbols_param(raw_symbols)? {
            if seen.insert(sym.clone()) {
                targets.push((sym, TickerOrigin::Custom));
            }
        }
    } else {
        for sym in &default_symbols {
            if seen.insert(sym.clone()) {
                targets.push((sym.clone(), default_origin));
            }
        }
    }

    let mut room_aware_applied = false;
    if room_aware {
        if let (Some(pool), Some(room_id)) = (state.pool.as_ref(), query.room_id.as_deref()) {
            let room_tags =
                extract_room_symbols(pool, room_id, &caller.session.principal.principal_id).await;
            if !room_tags.is_empty() {
                room_aware_applied = true;
                for sym in room_tags {
                    if targets.len() >= MAX_TICKER_SYMBOLS {
                        break;
                    }
                    if seen.insert(sym.clone()) {
                        targets.push((sym, TickerOrigin::Room));
                    }
                }
            }
        }
    }

    if state.mode == Mode::Synthetic {
        let quotes = targets
            .into_iter()
            .map(|(sym, origin)| synthetic_quote(&sym, origin, &now_iso))
            .collect();
        return Ok(json_response(
            StatusCode::OK,
            MarketTickerResponse {
                mode: "synthetic",
                source_label: "Synthetic tape".to_owned(),
                delayed: false,
                fetched_at: now_iso,
                room_aware_applied,
                default_symbols,
                quotes,
            },
        ));
    }

    let adapter_base_url = state
        .live_portfolio
        .as_ref()
        .and_then(|s| s.adapters_config().market_quotes_base_url.clone());

    let now_instant = Instant::now();
    let mut resolved: HashMap<String, (CachedQuote, TickerStatus)> = HashMap::new();
    let mut misses: Vec<String> = Vec::new();
    for (sym, _) in &targets {
        if let Some(fresh) = state.cache.get_fresh(sym, now_instant).await {
            resolved.insert(sym.clone(), (fresh, TickerStatus::Ok));
        } else {
            misses.push(sym.clone());
        }
    }

    if !misses.is_empty() {
        let semaphore = Arc::clone(&state.cache.upstream_semaphore);
        let mut set = JoinSet::new();
        for sym in misses {
            let permit_sem = Arc::clone(&semaphore);
            let cache = Arc::clone(&state.cache);
            let adapter_url = adapter_base_url.clone();
            let principal_id = caller.session.principal.principal_id.clone();
            set.spawn(async move {
                let Ok(_permit) = permit_sem.acquire_owned().await else {
                    return (sym, None);
                };
                let fetched = if let Some(ref base) = adapter_url {
                    match fetch_live_quote_via_adapter(base, &principal_id, &sym).await {
                        Some(q) => Some(q),
                        None => fetch_live_quote_yahoo(&sym).await,
                    }
                } else {
                    fetch_live_quote_yahoo(&sym).await
                };
                if let Some(ref entry) = fetched {
                    cache.put(sym.clone(), entry.clone()).await;
                }
                (sym, fetched)
            });
        }
        while let Some(joined) = set.join_next().await {
            if let Ok((sym, outcome)) = joined {
                if let Some(entry) = outcome {
                    resolved.insert(sym, (entry, TickerStatus::Ok));
                } else if let Some(stale) = state.cache.get_stale(&sym, now_instant).await {
                    resolved.insert(sym, (stale, TickerStatus::Stale));
                }
            }
        }
    }

    let mut source_label = if adapter_base_url.is_some() {
        "Market Quotes".to_owned()
    } else {
        "Yahoo Finance · delayed".to_owned()
    };
    let mut delayed = adapter_base_url.is_none();
    let mut saw_adapter = false;
    let mut saw_yahoo = false;

    let quotes: Vec<MarketTickerQuote> = targets
        .into_iter()
        .map(|(sym, origin)| match resolved.remove(&sym) {
            Some((entry, status)) => {
                if entry.source_label == "Market Quotes" {
                    saw_adapter = true;
                } else {
                    saw_yahoo = true;
                }
                if entry.delayed {
                    delayed = true;
                }
                MarketTickerQuote {
                    symbol: sym,
                    name: entry.name,
                    currency: entry.currency,
                    price_display: entry.price_display,
                    change_pct_display: entry.change_pct_display,
                    direction: entry.direction,
                    origin,
                    status,
                    observed_at: entry.observed_at,
                }
            }
            None => MarketTickerQuote {
                symbol: sym,
                name: None,
                currency: None,
                price_display: "—".to_owned(),
                change_pct_display: "—".to_owned(),
                direction: TickerDirection::Flat,
                origin,
                status: TickerStatus::Unavailable,
                observed_at: None,
            },
        })
        .collect();

    if saw_adapter && saw_yahoo {
        source_label = "Market Quotes + Yahoo · delayed".to_owned();
    } else if saw_yahoo {
        source_label = "Yahoo Finance · delayed".to_owned();
    } else if saw_adapter {
        source_label = "Market Quotes".to_owned();
    }

    Ok(json_response(
        StatusCode::OK,
        MarketTickerResponse {
            mode: "live",
            source_label,
            delayed,
            fetched_at: now_iso,
            room_aware_applied,
            default_symbols,
            quotes,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_quote(symbol: &str, age: Duration) -> CachedQuote {
        CachedQuote {
            name: Some(symbol.to_owned()),
            currency: Some("USD".to_owned()),
            price_display: "100.00".to_owned(),
            change_pct_display: "+0.00%".to_owned(),
            direction: TickerDirection::Flat,
            observed_at: None,
            source_label: "Synthetic tape".to_owned(),
            delayed: false,
            cached_at: Instant::now() - age,
        }
    }

    #[tokio::test]
    async fn cache_evicts_oldest_entries_at_capacity_even_within_stale_grace() {
        let cache = MarketTickerCache::new();
        for idx in 0..(MAX_CACHE_ENTRIES + 40) {
            let sym = format!("T{idx}");
            // Keep all entries inside STALE_CACHE_GRACE (<= 300s), newest have smaller age.
            let age = Duration::from_secs(200_u64.saturating_sub(idx.min(200) as u64));
            cache.put(sym, sample_quote("X", age)).await;
        }
        assert_eq!(cache.len().await, MAX_CACHE_ENTRIES);
        assert!(cache.get_stale("T0", Instant::now()).await.is_none());
        let last = format!("T{}", MAX_CACHE_ENTRIES + 39);
        assert!(cache.get_stale(&last, Instant::now()).await.is_some());
    }
}
