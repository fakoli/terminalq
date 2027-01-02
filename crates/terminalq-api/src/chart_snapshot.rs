//! Server-authored, dated chart snapshot pinning route:
//! - `POST /api/v1/rooms/{room_id}/chart-snapshots`
//!
//! Security and data-integrity invariants:
//! - Accepts view parameters ONLY (never client-supplied series values).
//! - Persists `room_chart_snapshots` and `room_chart_snapshot_idempotency` under
//!   Schema Version 7 (`0041_portfolio_and_chart_snapshots.sql`) — zero runtime
//!   DDL on the live store database.
//! - Runs authorization, expiry, revision, idempotency, disclosure consumption,
//!   message insertion, FTS5 room search indexing, `resources`, and `message.created`
//!   durable event writes atomically inside a single `BEGIN IMMEDIATE` transaction
//!   (fetching any Live upstream data strictly before opening the write lock).
//! - Enforces `room_member_details` (`status = 'active'` and `room_role IN
//!   ('owner', 'member')`, denying `viewer`/`invited`/`removed`) and temporary
//!   room `expires_at` (`DateTime<Utc>` comparison).
//! - Owner-private `book_vs_caps` in any shared room requires an active,
//!   unexpired, unconsumed (`published_contribution_id IS NULL`) `approve_once`
//!   disclosure matching the full card digest, and marks it consumed atomically.
//! - Synthetic mode derives deterministic IDs without `SystemTime::now()`.
//! - Always sets `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`.

#![forbid(unsafe_code)]

use std::collections::HashSet;

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Router, middleware};
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use terminalq_finance::technicals::{
    OhlcvBar, SeriesValueStatus, compute_atr, compute_bollinger_bands, compute_ema, compute_macd,
    compute_sma, compute_wilder_rsi,
};
use terminalq_store::room_lifecycle::{RoomConflictCode, is_contract_identifier};

use crate::auth::AuthState;
use crate::config::Mode;
use crate::errors::{
    CACHE_CONTROL_NO_STORE, ForbiddenCode, NotFoundCode, PROBLEM_MEDIA_TYPE, ProblemDetails,
    sanitize_problem_instance,
};
use crate::market_compare::{
    MarketCompareRoutesState, QuantSourceAttribution, compute_compare_payload,
    compute_yield_curve_payload, fetch_live_ohlcv_bars, parse_compare_range, parse_compare_symbols,
    parse_strict_iso_date,
};
use crate::policy_guard::{
    AuthenticatedCaller, PolicyGuardState, enforce_authenticated_policy_guard,
};
use crate::portfolio_positions::{CapStatusWire, load_portfolio_payload};
use crate::rooms_lifecycle::room_conflict_response;
use crate::routes::{
    extract_strict_json_bytes, internal_problem, is_application_json, json_response, validation,
};
use crate::submission::valid_idempotency_key;

pub const ROOM_CHART_SNAPSHOTS_PATH: &str = "/api/v1/rooms/{room_id}/chart-snapshots";
const MAX_SNAPSHOT_BODY_BYTES: usize = 16 * 1024;
const MAX_MESSAGE_BODY_LEN: usize = 7_600;
const DEFAULT_SINGLE_SYMBOL: &str = "NVDA";
const DEFAULT_COMPARE_SYMBOLS: &[&str] = &["NVDA", "AMD"];
const SYNTHETIC_AS_OF_RFC3339: &str = "2026-12-31T22:00:00Z";
const MAX_SYMBOLS_COUNT: usize = 5;
const MAX_INDICATORS_COUNT: usize = 8;
const SNAPSHOT_FENCE_OPEN: &str = "```tq-chart-snapshot\n";
const SNAPSHOT_FENCE_CLOSE: &str = "\n```";

#[derive(Clone)]
pub struct ChartSnapshotRoutesState {
    pub auth: AuthState,
    pub mode: Mode,
    pub pool: SqlitePool,
    pub market_chart_base_url: Option<String>,
    pub treasury_xml_base_url: Option<String>,
}

impl ChartSnapshotRoutesState {
    pub fn new(auth: AuthState, mode: Mode, pool: SqlitePool) -> Self {
        Self {
            auth,
            mode,
            pool,
            market_chart_base_url: None,
            treasury_xml_base_url: None,
        }
    }

    fn compare_state(&self) -> MarketCompareRoutesState {
        let mut s = MarketCompareRoutesState::new(self.auth.clone(), self.mode);
        s.market_chart_base_url = self.market_chart_base_url.clone();
        s.treasury_xml_base_url = self.treasury_xml_base_url.clone();
        s
    }
}

pub fn router(state: ChartSnapshotRoutesState) -> Router {
    let guard_state = PolicyGuardState::new(state.auth.clone(), state.mode);
    Router::new()
        .route(ROOM_CHART_SNAPSHOTS_PATH, post(create_chart_snapshot))
        .layer(DefaultBodyLimit::max(MAX_SNAPSHOT_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            guard_state,
            enforce_authenticated_policy_guard,
        ))
        .with_state(state)
}

// ============================================================================
// Wire types matching `contracts/openapi.yaml`
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartSnapshotView {
    PriceTechnicals,
    Compare,
    YieldCurve,
    BookVsCaps,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartSnapshotIndicator {
    Sma20,
    Sma50,
    Ema12,
    Ema26,
    Rsi14,
    Macd,
    Bollinger202,
    Atr14,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChartSnapshotRequest {
    pub view: ChartSnapshotView,
    #[serde(default)]
    pub symbols: Option<Vec<String>>,
    #[serde(default)]
    pub range: Option<String>,
    #[serde(default)]
    pub indicators: Option<Vec<ChartSnapshotIndicator>>,
    #[serde(default)]
    pub as_of: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub expected_roster_revision: Option<i64>,
    #[serde(default)]
    pub expected_policy_revision: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricTone {
    Neutral,
    Positive,
    Negative,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChartSnapshotMetricRow {
    pub label: String,
    pub value_display: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tone: Option<MetricTone>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChartSnapshotSeriesPoint {
    pub x_label: String,
    pub y_value: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChartSnapshotSeriesPreview {
    pub series_label: String,
    pub points: Vec<ChartSnapshotSeriesPoint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartSnapshotDisclosureStatus {
    NotRequired,
    Approved,
    PendingApproval,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChartSnapshotCard {
    pub snapshot_id: String,
    pub room_id: String,
    pub contribution_id: Option<String>,
    pub view: ChartSnapshotView,
    pub title: String,
    pub subtitle: String,
    pub summary_metrics: Vec<ChartSnapshotMetricRow>,
    pub series_preview: Vec<ChartSnapshotSeriesPreview>,
    pub formula_ids: Vec<String>,
    pub source_attributions: Vec<QuantSourceAttribution>,
    pub disclaimers: Vec<String>,
    pub created_at: String,
    pub disclosure_status: ChartSnapshotDisclosureStatus,
    pub disclosure_id: Option<String>,
}

struct SnapshotDraft {
    view: ChartSnapshotView,
    title: String,
    subtitle: String,
    summary_metrics: Vec<ChartSnapshotMetricRow>,
    series_preview: Vec<ChartSnapshotSeriesPreview>,
    formula_ids: Vec<String>,
    source_attributions: Vec<QuantSourceAttribution>,
    disclaimers: Vec<String>,
}

// ============================================================================
// Validation & deterministic helpers
// ============================================================================

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn is_valid_symbol(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 16 {
        return false;
    }
    matches!(bytes[0], b'A'..=b'Z' | b'0'..=b'9')
        && bytes[1..]
            .iter()
            .all(|b| matches!(b, b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-'))
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn parse_utc_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

async fn rewrite_problem_instance(resp: Response, instance: &str) -> Response {
    let (parts, body) = resp.into_parts();
    let is_problem = parts
        .headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with(PROBLEM_MEDIA_TYPE));
    if !is_problem {
        return Response::from_parts(parts, body);
    }
    let Ok(bytes) = axum::body::to_bytes(body, 64 * 1024).await else {
        return internal_problem(instance);
    };
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Response::from_parts(parts, axum::body::Body::from(bytes));
    };
    if let Some(obj) = value.as_object_mut() {
        obj.insert(
            "instance".to_owned(),
            serde_json::Value::String(sanitize_problem_instance(instance)),
        );
    }
    let updated = value.to_string();
    let mut rebuilt = Response::from_parts(parts, axum::body::Body::from(updated));
    rebuilt
        .headers_mut()
        .remove(axum::http::header::CONTENT_LENGTH);
    rebuilt
}

fn disclosure_required_response(instance: &str) -> Response {
    let body = serde_json::json!({
        "type": "https://terminalq.local/problems/forbidden",
        "title": "Forbidden",
        "status": 403,
        "code": "forbidden",
        "detail": "Owner-private Book vs. Caps snapshot cannot be pinned into a shared room without an active disclosure approval.",
        "instance": sanitize_problem_instance(instance),
    });
    let mut resp = (StatusCode::FORBIDDEN, body.to_string()).into_response();
    resp.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static(PROBLEM_MEDIA_TYPE),
    );
    resp.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static(CACHE_CONTROL_NO_STORE),
    );
    resp.headers_mut().insert(
        axum::http::header::HeaderName::from_static("x-content-type-options"),
        axum::http::HeaderValue::from_static("nosniff"),
    );
    resp
}

fn validate_request(req: &ChartSnapshotRequest, instance: &str) -> Result<(), Response> {
    if let Some(symbols) = req.symbols.as_ref() {
        if symbols.is_empty() || symbols.len() > MAX_SYMBOLS_COUNT {
            return Err(validation(
                instance,
                "symbols",
                "invalid_symbol_count",
                "Provide between 1 and 5 symbols.",
            ));
        }
        let mut seen = HashSet::new();
        for sym in symbols {
            if !is_valid_symbol(sym) {
                return Err(validation(
                    instance,
                    "symbols",
                    "invalid_symbol",
                    "Symbols must be uppercase alphanumeric with optional '.' or '-' (max 16 chars).",
                ));
            }
            if !seen.insert(sym.as_str()) {
                return Err(validation(
                    instance,
                    "symbols",
                    "duplicate_symbol",
                    "Duplicate symbols are not allowed.",
                ));
            }
        }
    }
    if let Some(indicators) = req.indicators.as_ref() {
        if indicators.len() > MAX_INDICATORS_COUNT {
            return Err(validation(
                instance,
                "indicators",
                "invalid_indicators",
                "At most 8 indicators are allowed.",
            ));
        }
        let mut seen = HashSet::new();
        for ind in indicators {
            if !seen.insert(*ind) {
                return Err(validation(
                    instance,
                    "indicators",
                    "duplicate_indicator",
                    "Duplicate indicators are not allowed.",
                ));
            }
        }
    }
    if let Some(key) = req.idempotency_key.as_deref() {
        if !valid_idempotency_key(key) {
            return Err(validation(
                instance,
                "idempotency_key",
                "invalid_idempotency_key",
                "Provide a valid idempotency_key (8-128 ASCII identifier characters).",
            ));
        }
    }
    if req.expected_roster_revision.is_some_and(|r| r < 0) {
        return Err(validation(
            instance,
            "expected_roster_revision",
            "invalid_revision",
            "expected_roster_revision must be non-negative.",
        ));
    }
    if req.expected_policy_revision.is_some_and(|r| r < 0) {
        return Err(validation(
            instance,
            "expected_policy_revision",
            "invalid_revision",
            "expected_policy_revision must be non-negative.",
        ));
    }
    Ok(())
}

fn downsample_points(
    points: Vec<ChartSnapshotSeriesPoint>,
    max_points: usize,
) -> Vec<ChartSnapshotSeriesPoint> {
    if points.len() <= max_points || max_points < 2 {
        return points;
    }
    let last_idx = points.len() - 1;
    (0..max_points)
        .map(|i| {
            let idx = (i * last_idx) / (max_points - 1);
            points[idx].clone()
        })
        .collect()
}

fn finalize_and_encode_card(
    card: &mut ChartSnapshotCard,
    instance: &str,
) -> Result<String, Response> {
    for cap in [60usize, 32, 16, 8, 4, 2] {
        let candidate_series: Vec<ChartSnapshotSeriesPreview> = card
            .series_preview
            .iter()
            .take(5)
            .map(|s| ChartSnapshotSeriesPreview {
                series_label: s.series_label.clone(),
                points: downsample_points(s.points.clone(), cap),
            })
            .collect();
        card.series_preview = candidate_series;
        let json = serde_json::to_string(card).map_err(|_| internal_problem(instance))?;
        let body = format!("{SNAPSHOT_FENCE_OPEN}{json}{SNAPSHOT_FENCE_CLOSE}");
        if body.chars().count() <= MAX_MESSAGE_BODY_LEN {
            return Ok(body);
        }
    }
    card.series_preview.clear();
    let json = serde_json::to_string(card).map_err(|_| internal_problem(instance))?;
    let body = format!("{SNAPSHOT_FENCE_OPEN}{json}{SNAPSHOT_FENCE_CLOSE}");
    if body.chars().count() <= MAX_MESSAGE_BODY_LEN {
        return Ok(body);
    }
    Err(internal_problem(instance))
}

fn compute_book_disclosure_digest(card: &ChartSnapshotCard) -> Result<String, Response> {
    let payload = serde_json::json!({
        "room_id": card.room_id,
        "view": card.view,
        "title": card.title,
        "subtitle": card.subtitle,
        "summary_metrics": card.summary_metrics,
        "series_preview": card.series_preview,
        "formula_ids": card.formula_ids,
    });
    let bytes =
        serde_json::to_vec(&payload).map_err(|_| internal_problem(ROOM_CHART_SNAPSHOTS_PATH))?;
    Ok(sha256_hex(&bytes))
}

fn synthetic_ohlc_bars(symbol: &str) -> Vec<OhlcvBar> {
    let seed: f64 = symbol.bytes().map(f64::from).sum::<f64>() % 50.0;
    let base = 100.0 + seed;
    let start = NaiveDate::from_ymd_opt(2026, 10, 22).expect("valid date");
    (0..60)
        .map(|i| {
            let date = start + chrono::Duration::days(i as i64);
            let drift = i as f64 * 0.25;
            let wave = ((i as f64) * 0.4).sin() * 2.1;
            let close = ((base + drift + wave) * 100.0).round() / 100.0;
            OhlcvBar {
                date: date.format("%Y-%m-%d").to_string(),
                open: ((close - 0.6) * 100.0).round() / 100.0,
                high: ((close + 1.2) * 100.0).round() / 100.0,
                low: ((close - 1.1) * 100.0).round() / 100.0,
                close,
                volume: Some(1_000_000.0 + i as f64 * 15_000.0),
            }
        })
        .collect()
}

fn last_value<T: Copy>(points: &[terminalq_finance::technicals::IndicatorPoint<T>]) -> Option<T> {
    match points.last()?.outcome {
        SeriesValueStatus::Available { value } => Some(value),
        _ => None,
    }
}

async fn build_price_technicals_draft(
    state: &ChartSnapshotRoutesState,
    symbol: &str,
    range: &str,
    indicators: &[ChartSnapshotIndicator],
    now: DateTime<Utc>,
    instance: &str,
) -> Result<SnapshotDraft, Response> {
    let (currency, bars, attribution) = match state.mode {
        Mode::Synthetic => (
            "USD".to_owned(),
            synthetic_ohlc_bars(symbol),
            QuantSourceAttribution {
                provider_id: "market_history".to_owned(),
                license_class: "open_reference".to_owned(),
                redistribution_allowed: true,
                attribution_text: "Synthetic fixture tape for offline reproducible snapshot."
                    .to_owned(),
                source_url: Some("https://example.test/synthetic/market-history".to_owned()),
                observed_at: SYNTHETIC_AS_OF_RFC3339.to_owned(),
            },
        ),
        Mode::Live => {
            let (ccy, live_bars) = fetch_live_ohlcv_bars(
                state.market_chart_base_url.as_deref(),
                symbol,
                range,
                now,
                instance,
            )
            .await?;
            let observed = now.to_rfc3339_opts(SecondsFormat::Secs, true);
            (
                ccy,
                live_bars,
                QuantSourceAttribution {
                    provider_id: "market_history".to_owned(),
                    license_class: "open_reference".to_owned(),
                    redistribution_allowed: false,
                    attribution_text:
                        "Live daily OHLCV bars retrieved from allowlisted market chart endpoint."
                            .to_owned(),
                    source_url: None,
                    observed_at: observed,
                },
            )
        }
    };
    let first = bars.first().map(|b| b.close).unwrap_or(0.0);
    let last = bars.last().map(|b| b.close).unwrap_or(0.0);
    let pct = if first > 0.0 {
        ((last - first) / first) * 100.0
    } else {
        0.0
    };
    let mut summary_metrics = vec![
        ChartSnapshotMetricRow {
            label: format!("{symbol} last close ({currency})"),
            value_display: format!("{last:.2}"),
            tone: Some(MetricTone::Neutral),
        },
        ChartSnapshotMetricRow {
            label: "Period change".to_owned(),
            value_display: format!("{pct:+.2}%"),
            tone: Some(if pct >= 0.0 {
                MetricTone::Positive
            } else {
                MetricTone::Negative
            }),
        },
    ];
    let mut formula_ids = vec!["tq.price.summary.v1".to_owned()];

    for ind in indicators {
        match ind {
            ChartSnapshotIndicator::Sma20 => {
                if let Ok(s) = compute_sma(&bars, 20, &currency) {
                    if let Some(v) = last_value(&s.points) {
                        summary_metrics.push(ChartSnapshotMetricRow {
                            label: "SMA 20".to_owned(),
                            value_display: format!("{v:.2}"),
                            tone: Some(MetricTone::Neutral),
                        });
                    }
                }
                formula_ids.push("tq.tech.sma20.v1".to_owned());
            }
            ChartSnapshotIndicator::Sma50 => {
                if let Ok(s) = compute_sma(&bars, 50, &currency) {
                    if let Some(v) = last_value(&s.points) {
                        summary_metrics.push(ChartSnapshotMetricRow {
                            label: "SMA 50".to_owned(),
                            value_display: format!("{v:.2}"),
                            tone: Some(MetricTone::Neutral),
                        });
                    }
                }
                formula_ids.push("tq.tech.sma50.v1".to_owned());
            }
            ChartSnapshotIndicator::Ema12 => {
                if let Ok(s) = compute_ema(&bars, 12, &currency) {
                    if let Some(v) = last_value(&s.points) {
                        summary_metrics.push(ChartSnapshotMetricRow {
                            label: "EMA 12".to_owned(),
                            value_display: format!("{v:.2}"),
                            tone: Some(MetricTone::Neutral),
                        });
                    }
                }
                formula_ids.push("tq.tech.ema12.v1".to_owned());
            }
            ChartSnapshotIndicator::Ema26 => {
                if let Ok(s) = compute_ema(&bars, 26, &currency) {
                    if let Some(v) = last_value(&s.points) {
                        summary_metrics.push(ChartSnapshotMetricRow {
                            label: "EMA 26".to_owned(),
                            value_display: format!("{v:.2}"),
                            tone: Some(MetricTone::Neutral),
                        });
                    }
                }
                formula_ids.push("tq.tech.ema26.v1".to_owned());
            }
            ChartSnapshotIndicator::Rsi14 => {
                if let Ok(s) = compute_wilder_rsi(&bars, 14, &currency) {
                    if let Some(v) = last_value(&s.points) {
                        summary_metrics.push(ChartSnapshotMetricRow {
                            label: "RSI 14".to_owned(),
                            value_display: format!("{v:.1}"),
                            tone: Some(MetricTone::Neutral),
                        });
                    }
                }
                formula_ids.push("tq.tech.rsi14.v1".to_owned());
            }
            ChartSnapshotIndicator::Macd => {
                if let Ok(s) = compute_macd(&bars, 12, 26, 9, &currency) {
                    if let Some(m) = last_value(&s.points) {
                        summary_metrics.push(ChartSnapshotMetricRow {
                            label: "MACD".to_owned(),
                            value_display: format!("{:+.2}", m.macd_line),
                            tone: Some(if m.macd_line >= 0.0 {
                                MetricTone::Positive
                            } else {
                                MetricTone::Negative
                            }),
                        });
                    }
                }
                formula_ids.push("tq.tech.macd.v1".to_owned());
            }
            ChartSnapshotIndicator::Bollinger202 => {
                if let Ok(s) = compute_bollinger_bands(&bars, 20, 2.0, &currency) {
                    if let Some(b) = last_value(&s.points) {
                        summary_metrics.push(ChartSnapshotMetricRow {
                            label: "Bollinger (20,2)".to_owned(),
                            value_display: format!("{:.2} – {:.2}", b.lower, b.upper),
                            tone: Some(MetricTone::Neutral),
                        });
                    }
                }
                formula_ids.push("tq.tech.bollinger20_2.v1".to_owned());
            }
            ChartSnapshotIndicator::Atr14 => {
                if let Ok(s) = compute_atr(&bars, 14, &currency) {
                    if let Some(v) = last_value(&s.points) {
                        summary_metrics.push(ChartSnapshotMetricRow {
                            label: "ATR 14".to_owned(),
                            value_display: format!("{v:.2}"),
                            tone: Some(MetricTone::Neutral),
                        });
                    }
                }
                formula_ids.push("tq.tech.atr14.v1".to_owned());
            }
        }
    }
    formula_ids.sort();
    formula_ids.dedup();

    let points: Vec<ChartSnapshotSeriesPoint> = bars
        .iter()
        .map(|b| ChartSnapshotSeriesPoint {
            x_label: b.date.clone(),
            y_value: b.close,
        })
        .collect();

    Ok(SnapshotDraft {
        view: ChartSnapshotView::PriceTechnicals,
        title: truncate_chars(&format!("{symbol} Price & Technicals ({range})"), 160),
        subtitle: truncate_chars(
            &format!(
                "{} sessions through {}",
                bars.len(),
                bars.last().map(|b| b.date.as_str()).unwrap_or("")
            ),
            240,
        ),
        summary_metrics,
        series_preview: vec![ChartSnapshotSeriesPreview {
            series_label: symbol.to_owned(),
            points,
        }],
        formula_ids,
        source_attributions: vec![attribution],
        disclaimers: vec![
            "Dated technical snapshot computed server-side; not investment advice.".to_owned(),
        ],
    })
}

async fn build_draft_for_request(
    state: &ChartSnapshotRoutesState,
    caller: &AuthenticatedCaller,
    req: &ChartSnapshotRequest,
    now: DateTime<Utc>,
    instance: &str,
) -> Result<SnapshotDraft, Response> {
    match req.view {
        ChartSnapshotView::PriceTechnicals => {
            let symbol = req
                .symbols
                .as_ref()
                .and_then(|s| s.first())
                .map(String::as_str)
                .unwrap_or(DEFAULT_SINGLE_SYMBOL);
            let range = match parse_compare_range(req.range.as_deref()) {
                Ok(r) => r,
                Err(e) => return Err(rewrite_problem_instance(e, instance).await),
            };
            let indicators = req.indicators.as_deref().unwrap_or(&[]);
            build_price_technicals_draft(state, symbol, &range, indicators, now, instance).await
        }
        ChartSnapshotView::Compare => {
            let joined = req
                .symbols
                .as_ref()
                .map(|v| v.join(","))
                .unwrap_or_else(|| DEFAULT_COMPARE_SYMBOLS.join(","));
            let symbols = match parse_compare_symbols(Some(&joined)) {
                Ok(s) => s,
                Err(e) => return Err(rewrite_problem_instance(e, instance).await),
            };
            let range = match parse_compare_range(req.range.as_deref()) {
                Ok(r) => r,
                Err(e) => return Err(rewrite_problem_instance(e, instance).await),
            };
            let compare =
                match compute_compare_payload(&state.compare_state(), &symbols, &range).await {
                    Ok(c) => c,
                    Err(e) => return Err(rewrite_problem_instance(e, instance).await),
                };
            let mut summary_metrics: Vec<ChartSnapshotMetricRow> = compare
                .series
                .iter()
                .map(|s| ChartSnapshotMetricRow {
                    label: truncate_chars(&format!("{} return", s.symbol), 80),
                    value_display: truncate_chars(&s.return_display, 120),
                    tone: Some(if s.return_display.starts_with('+') {
                        MetricTone::Positive
                    } else if s.return_display.starts_with('-') || s.return_display.starts_with('−')
                    {
                        MetricTone::Negative
                    } else {
                        MetricTone::Neutral
                    }),
                })
                .collect();
            summary_metrics.push(ChartSnapshotMetricRow {
                label: "Omitted sessions".to_owned(),
                value_display: compare.omitted_sessions_count.to_string(),
                tone: Some(MetricTone::Neutral),
            });
            let series_preview = compare
                .series
                .iter()
                .map(|s| ChartSnapshotSeriesPreview {
                    series_label: truncate_chars(&s.symbol, 64),
                    points: s
                        .points
                        .iter()
                        .map(|p| ChartSnapshotSeriesPoint {
                            x_label: p.date.clone(),
                            y_value: p.normalized_index,
                        })
                        .collect(),
                })
                .collect();
            Ok(SnapshotDraft {
                view: ChartSnapshotView::Compare,
                title: truncate_chars(&format!("{} ({range} Base-100)", symbols.join(" vs ")), 160),
                subtitle: truncate_chars(
                    &format!(
                        "Aligned on {} intersecting sessions; {} non-overlapping session(s) omitted.",
                        compare.aligned_sessions.len(),
                        compare.omitted_sessions_count
                    ),
                    240,
                ),
                summary_metrics,
                series_preview,
                formula_ids: vec![compare.formula_id],
                source_attributions: compare.source_attributions,
                disclaimers: vec![compare.price_return_disclaimer],
            })
        }
        ChartSnapshotView::YieldCurve => {
            let as_of = match req.as_of.as_deref() {
                Some(raw) => Some(parse_strict_iso_date(raw, instance)?),
                None => None,
            };
            let curve = match compute_yield_curve_payload(&state.compare_state(), as_of).await {
                Ok(c) => c,
                Err(e) => return Err(rewrite_problem_instance(e, instance).await),
            };
            let mut summary_metrics = Vec::new();
            for row in curve.breakeven_inflation.iter().take(6) {
                summary_metrics.push(ChartSnapshotMetricRow {
                    label: truncate_chars(&format!("{} breakeven", row.tenor_label), 80),
                    value_display: truncate_chars(&row.breakeven_display, 120),
                    tone: Some(MetricTone::Neutral),
                });
            }
            let series_preview = vec![
                ChartSnapshotSeriesPreview {
                    series_label: truncate_chars(&curve.nominal_today.label, 64),
                    points: curve
                        .nominal_today
                        .tenors
                        .iter()
                        .filter_map(|t| {
                            t.yield_pct.map(|y| ChartSnapshotSeriesPoint {
                                x_label: t.tenor_label.clone(),
                                y_value: y,
                            })
                        })
                        .collect(),
                },
                ChartSnapshotSeriesPreview {
                    series_label: truncate_chars(&curve.tips_real.label, 64),
                    points: curve
                        .tips_real
                        .tenors
                        .iter()
                        .filter_map(|t| {
                            t.yield_pct.map(|y| ChartSnapshotSeriesPoint {
                                x_label: t.tenor_label.clone(),
                                y_value: y,
                            })
                        })
                        .collect(),
                },
            ];
            let date_label = curve
                .nominal_today
                .as_of_date
                .as_deref()
                .unwrap_or("latest");
            Ok(SnapshotDraft {
                view: ChartSnapshotView::YieldCurve,
                title: truncate_chars(&format!("US Treasury Yield Curve ({date_label})"), 160),
                subtitle: "Nominal par curve, TIPS real curve, and matching-tenor breakevens."
                    .to_owned(),
                summary_metrics,
                series_preview,
                formula_ids: vec![curve.formula_id],
                source_attributions: curve.source_attributions,
                disclaimers: vec![
                    "Dated Treasury yield curve snapshot; breakevens match identical tenors only."
                        .to_owned(),
                ],
            })
        }
        ChartSnapshotView::BookVsCaps => {
            if caller.session.principal.role != "owner" || caller.session.principal.kind != "human"
            {
                return Err(
                    ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response(),
                );
            }
            let portfolio = load_portfolio_payload(
                state.mode,
                &state.pool,
                &caller.session.principal.principal_id,
                instance,
            )
            .await?;
            let mut summary_metrics = vec![
                ChartSnapshotMetricRow {
                    label: "Total value".to_owned(),
                    value_display: truncate_chars(&portfolio.total_market_value_display, 120),
                    tone: Some(MetricTone::Neutral),
                },
                ChartSnapshotMetricRow {
                    label: "Cap breaches".to_owned(),
                    value_display: portfolio.breaches.len().to_string(),
                    tone: Some(if portfolio.breaches.is_empty() {
                        MetricTone::Positive
                    } else {
                        MetricTone::Warning
                    }),
                },
            ];
            for pos in portfolio.positions.iter().take(6) {
                summary_metrics.push(ChartSnapshotMetricRow {
                    label: truncate_chars(&pos.symbol, 80),
                    value_display: truncate_chars(&pos.weight_display, 120),
                    tone: Some(if pos.cap_status == CapStatusWire::OverCap {
                        MetricTone::Warning
                    } else {
                        MetricTone::Neutral
                    }),
                });
            }
            let series_preview = vec![ChartSnapshotSeriesPreview {
                series_label: "Position weight (%)".to_owned(),
                points: portfolio
                    .positions
                    .iter()
                    .take(20)
                    .map(|p| ChartSnapshotSeriesPoint {
                        x_label: p.symbol.clone(),
                        y_value: p.weight_tenths_pct as f64 / 10.0,
                    })
                    .collect(),
            }];
            Ok(SnapshotDraft {
                view: ChartSnapshotView::BookVsCaps,
                title: "Owner Portfolio — Book vs. Caps".to_owned(),
                subtitle: truncate_chars(
                    &format!(
                        "{} position(s) in {} as of {}",
                        portfolio.positions.len(),
                        portfolio.base_currency,
                        portfolio.updated_at
                    ),
                    240,
                ),
                summary_metrics,
                series_preview,
                formula_ids: vec![
                    "tq.portfolio.valuation.v1".to_owned(),
                    "tq.portfolio.cap_policy.v1".to_owned(),
                ],
                source_attributions: vec![QuantSourceAttribution {
                    provider_id: "owner_portfolio".to_owned(),
                    license_class: "user_supplied".to_owned(),
                    redistribution_allowed: false,
                    attribution_text:
                        "Owner-private portfolio snapshot stored inside the local workspace."
                            .to_owned(),
                    source_url: None,
                    observed_at: portfolio.updated_at,
                }],
                disclaimers: vec![portfolio.disclaimer],
            })
        }
    }
}

fn build_card_from_draft(
    draft: SnapshotDraft,
    room_id: &str,
    snapshot_id: &str,
    contribution_id: &str,
    created_at: &str,
) -> ChartSnapshotCard {
    ChartSnapshotCard {
        snapshot_id: snapshot_id.to_owned(),
        room_id: room_id.to_owned(),
        contribution_id: Some(contribution_id.to_owned()),
        view: draft.view,
        title: draft.title,
        subtitle: draft.subtitle,
        summary_metrics: draft.summary_metrics,
        series_preview: draft.series_preview,
        formula_ids: draft.formula_ids,
        source_attributions: draft.source_attributions,
        disclaimers: draft.disclaimers,
        created_at: created_at.to_owned(),
        disclosure_status: ChartSnapshotDisclosureStatus::NotRequired,
        disclosure_id: None,
    }
}

// ============================================================================
// HTTP Handler (atomic BEGIN IMMEDIATE write transaction)
// ============================================================================

async fn rollback_quietly(conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>) {
    let _ = sqlx::query("ROLLBACK").execute(&mut **conn).await;
}

async fn create_chart_snapshot(
    State(state): State<ChartSnapshotRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    path_result: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, Response> {
    let Path(room_id) = path_result.map_err(|_| {
        validation(
            ROOM_CHART_SNAPSHOTS_PATH,
            "room_id",
            "invalid_identifier",
            "Provide a valid room identifier.",
        )
    })?;
    let instance = format!("/api/v1/rooms/{room_id}/chart-snapshots");
    if !room_id.starts_with("room_") || !is_contract_identifier(&room_id) {
        return Err(validation(
            &instance,
            "room_id",
            "invalid_identifier",
            "Provide a valid room identifier.",
        ));
    }
    if caller.session.principal.kind != "human" {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response());
    }
    if !is_application_json(&headers) {
        return Err(validation(
            &instance,
            "$body",
            "invalid_content_type",
            "Send a JSON request.",
        ));
    }
    let raw_bytes = extract_strict_json_bytes(&instance, body, MAX_SNAPSHOT_BODY_BYTES)?;
    let req: ChartSnapshotRequest = serde_json::from_slice(&raw_bytes).map_err(|_| {
        validation(
            &instance,
            "$body",
            "invalid_snapshot_request",
            "Invalid chart snapshot request body.",
        )
    })?;
    validate_request(&req, &instance)?;

    let request_sha = sha256_hex(&raw_bytes);
    let now_dt: DateTime<Utc> = std::time::SystemTime::now().into();
    let now_utc = match state.mode {
        Mode::Synthetic => SYNTHETIC_AS_OF_RFC3339.to_owned(),
        Mode::Live => now_dt.to_rfc3339_opts(SecondsFormat::Secs, true),
    };

    // Pre-check room existence, active write membership, status/expiry, revisions,
    // and idempotency BEFORE fetching any Live upstream market/macro data so
    // unauthorized/invalid/retry requests never make outbound HTTP calls.
    {
        let mut pre_conn = state
            .pool
            .acquire()
            .await
            .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
        if let PreflightOutcome::Replay(card) = preflight_room_and_idempotency(
            &mut pre_conn,
            &room_id,
            &caller.session.principal.principal_id,
            &req,
            &request_sha,
            now_dt,
            &instance,
        )
        .await?
        {
            return Ok(json_response(StatusCode::CREATED, *card));
        }
    }

    // Fetch upstream market/macro data BEFORE acquiring SQLite BEGIN IMMEDIATE.
    let draft = build_draft_for_request(&state, &caller, &req, now_dt, &instance).await?;

    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;

    let result = commit_snapshot_tx(
        &mut conn,
        &state,
        &caller,
        &room_id,
        &req,
        draft,
        &request_sha,
        &now_utc,
        now_dt,
        &instance,
    )
    .await;

    match result {
        Ok(card) => {
            sqlx::query("COMMIT")
                .execute(&mut *conn)
                .await
                .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
            Ok(json_response(StatusCode::CREATED, card))
        }
        Err(err) => {
            rollback_quietly(&mut conn).await;
            Err(err)
        }
    }
}

struct TxInputs<'a> {
    state: &'a ChartSnapshotRoutesState,
    caller: &'a AuthenticatedCaller,
    room_id: &'a str,
    req: &'a ChartSnapshotRequest,
    request_sha: &'a str,
    now_utc: &'a str,
    now_dt: DateTime<Utc>,
    instance: &'a str,
}

#[allow(clippy::too_many_arguments)]
async fn commit_snapshot_tx(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
    state: &ChartSnapshotRoutesState,
    caller: &AuthenticatedCaller,
    room_id: &str,
    req: &ChartSnapshotRequest,
    draft: SnapshotDraft,
    request_sha: &str,
    now_utc: &str,
    now_dt: DateTime<Utc>,
    instance: &str,
) -> Result<ChartSnapshotCard, Response> {
    let inputs = TxInputs {
        state,
        caller,
        room_id,
        req,
        request_sha,
        now_utc,
        now_dt,
        instance,
    };
    commit_snapshot_inner(conn, &inputs, draft).await
}

struct RoomPreflight {
    owner_principal_id: String,
    shared_flag: i64,
}

enum PreflightOutcome {
    Replay(Box<ChartSnapshotCard>),
    Proceed(RoomPreflight),
}

async fn preflight_room_and_idempotency(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
    room_id: &str,
    caller_id: &str,
    req: &ChartSnapshotRequest,
    request_sha: &str,
    now_dt: DateTime<Utc>,
    instance: &str,
) -> Result<PreflightOutcome, Response> {
    let room_row = sqlx::query(
        "SELECT r.owner_principal_id,
                rs.shared_human_rooms_enabled,
                rs.roster_revision,
                rs.policy_revision,
                rs.room_status,
                rs.room_kind,
                rs.expires_at
         FROM rooms r
         JOIN room_settings rs ON rs.room_id = r.id
         WHERE r.id = ?1",
    )
    .bind(room_id)
    .fetch_optional(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    let Some(room_row) = room_row else {
        return Err(ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response());
    };
    let owner_principal_id: String = room_row
        .try_get("owner_principal_id")
        .map_err(|_| internal_problem(instance))?;
    let shared_flag: i64 = room_row
        .try_get("shared_human_rooms_enabled")
        .map_err(|_| internal_problem(instance))?;
    let roster_revision: i64 = room_row
        .try_get("roster_revision")
        .map_err(|_| internal_problem(instance))?;
    let policy_revision: i64 = room_row
        .try_get("policy_revision")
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

    // Authoritative membership check via room_member_details (denies viewer/invited/removed).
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
    .fetch_optional(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    let Some(member_row) = member_row else {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    };
    let member_role: String = member_row
        .try_get("room_role")
        .map_err(|_| internal_problem(instance))?;
    let member_status: String = member_row
        .try_get("status")
        .map_err(|_| internal_problem(instance))?;
    if member_status != "active" || !matches!(member_role.as_str(), "owner" | "member") {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }

    // Room status & temporary-room expiry enforcement.
    if room_status == "expired" {
        return Err(room_conflict_response(
            RoomConflictCode::RoomExpired,
            instance,
        ));
    }
    if room_kind == "temporary" {
        if let Some(exp_raw) = expires_at.as_deref() {
            let exp_dt = parse_utc_timestamp(exp_raw).ok_or_else(|| internal_problem(instance))?;
            if now_dt >= exp_dt {
                return Err(room_conflict_response(
                    RoomConflictCode::RoomExpired,
                    instance,
                ));
            }
        }
    }
    if room_status == "archived" {
        return Err(room_conflict_response(
            RoomConflictCode::RoomReadOnly,
            instance,
        ));
    }
    if req
        .expected_roster_revision
        .is_some_and(|exp| exp != roster_revision)
    {
        return Err(room_conflict_response(
            RoomConflictCode::StaleRosterRevision,
            instance,
        ));
    }
    if req
        .expected_policy_revision
        .is_some_and(|exp| exp != policy_revision)
    {
        return Err(room_conflict_response(
            RoomConflictCode::StalePolicyRevision,
            instance,
        ));
    }

    // Idempotency check.
    if let Some(key) = req.idempotency_key.as_deref() {
        let existing = sqlx::query(
            "SELECT request_sha256, response_json
             FROM room_chart_snapshot_idempotency
             WHERE room_id = ?1 AND principal_id = ?2 AND idempotency_key = ?3",
        )
        .bind(room_id)
        .bind(caller_id)
        .bind(key)
        .fetch_optional(&mut **conn)
        .await
        .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
        if let Some(row) = existing {
            let stored_sha: String = row
                .try_get("request_sha256")
                .map_err(|_| internal_problem(instance))?;
            if stored_sha != request_sha {
                return Err(room_conflict_response(
                    RoomConflictCode::ConflictingIdempotencyKey,
                    instance,
                ));
            }
            let stored_json: String = row
                .try_get("response_json")
                .map_err(|_| internal_problem(instance))?;
            let card: ChartSnapshotCard =
                serde_json::from_str(&stored_json).map_err(|_| internal_problem(instance))?;
            return Ok(PreflightOutcome::Replay(Box::new(card)));
        }
    }

    Ok(PreflightOutcome::Proceed(RoomPreflight {
        owner_principal_id,
        shared_flag,
    }))
}

async fn commit_snapshot_inner(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
    inputs: &TxInputs<'_>,
    draft: SnapshotDraft,
) -> Result<ChartSnapshotCard, Response> {
    let instance = inputs.instance;
    let room_id = inputs.room_id;
    let caller_id = &inputs.caller.session.principal.principal_id;

    let preflight = match preflight_room_and_idempotency(
        conn,
        room_id,
        caller_id,
        inputs.req,
        inputs.request_sha,
        inputs.now_dt,
        instance,
    )
    .await?
    {
        PreflightOutcome::Replay(card) => return Ok(*card),
        PreflightOutcome::Proceed(p) => p,
    };
    let owner_principal_id = preflight.owner_principal_id;
    let shared_flag = preflight.shared_flag;

    let head: Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?1",
    )
    .bind(room_id)
    .fetch_optional(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    let (next_rev, next_seq) = match head {
        Some((r, s)) => (r + 1, s + 1),
        None => (1, 1),
    };

    // Deterministic synthetic IDs without SystemTime::now().
    let id_seed = match inputs.state.mode {
        Mode::Synthetic => format!("{room_id}|{caller_id}|{next_seq}|{}", inputs.request_sha),
        Mode::Live => format!(
            "{room_id}|{caller_id}|{next_seq}|{}|{}",
            inputs.request_sha, inputs.now_utc
        ),
    };
    let nonce_hex = &sha256_hex(id_seed.as_bytes())[..12];
    let snapshot_id = format!("snap_{nonce_hex}");
    let contribution_id = format!("ctb_snap_{nonce_hex}");

    let mut card = build_card_from_draft(
        draft,
        room_id,
        &snapshot_id,
        &contribution_id,
        inputs.now_utc,
    );
    // Downsample preview points BEFORE computing the disclosure digest so
    // the approved digest matches the exact persisted/disclosed payload.
    let _ = finalize_and_encode_card(&mut card, instance)?;
    let card_digest = compute_book_disclosure_digest(&card)?;

    // Single-use approve_once disclosure gating for owner-private Book vs. Caps in shared rooms.
    if card.view == ChartSnapshotView::BookVsCaps {
        let other_human_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_members rm
             JOIN room_member_details rmd
               ON rmd.room_id = rm.room_id AND rmd.principal_id = rm.principal_id
             JOIN principals p ON p.id = rm.principal_id
             WHERE rm.room_id = ?1
               AND p.kind = 'human'
               AND rmd.status = 'active'
               AND rm.principal_id != ?2",
        )
        .bind(room_id)
        .bind(&owner_principal_id)
        .fetch_one(&mut **conn)
        .await
        .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
        let is_shared_room = shared_flag == 1 || other_human_count > 0;
        if is_shared_room {
            let candidates = sqlx::query(
                "SELECT disclosure_id, expires_at
                 FROM disclosure_proposals
                 WHERE destination_room_id = ?1
                   AND owner_principal_id = ?2
                   AND status = 'approved'
                   AND decision = 'approve_once'
                   AND audience_scope IN ('room_members', 'room_all_participants')
                   AND published_contribution_id IS NULL
                   AND content_sha256 = ?3
                   AND NOT EXISTS (
                       SELECT 1 FROM room_chart_snapshots rcs
                       WHERE rcs.disclosure_id = disclosure_proposals.disclosure_id
                   )
                 ORDER BY decided_at DESC",
            )
            .bind(room_id)
            .bind(caller_id)
            .bind(&card_digest)
            .fetch_all(&mut **conn)
            .await
            .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

            let mut matched_id: Option<String> = None;
            for row in candidates {
                let disc_id: String = row
                    .try_get("disclosure_id")
                    .map_err(|_| internal_problem(instance))?;
                let exp_raw: String = row
                    .try_get("expires_at")
                    .map_err(|_| internal_problem(instance))?;
                if let Some(exp_dt) = parse_utc_timestamp(&exp_raw) {
                    if exp_dt > inputs.now_dt {
                        matched_id = Some(disc_id);
                        break;
                    }
                }
            }
            let Some(disclosure_id) = matched_id else {
                return Err(disclosure_required_response(instance));
            };

            // Note: disclosure_proposals rows are immutable once approved (0040 trigger).
            // Single-use consumption is enforced atomically inside BEGIN IMMEDIATE by
            // the NOT EXISTS filter above plus room_chart_snapshots_disclosure_unique_idx.
            card.disclosure_status = ChartSnapshotDisclosureStatus::Approved;
            card.disclosure_id = Some(disclosure_id);
        }
    }

    let message_body = finalize_and_encode_card(&mut card, instance)?;
    let card_json = serde_json::to_string(&card).map_err(|_| internal_problem(instance))?;

    if head.is_some() {
        sqlx::query(
            "UPDATE room_mutation_heads SET revision = ?1, last_event_sequence = ?2 WHERE room_id = ?3",
        )
        .bind(next_rev)
        .bind(next_seq)
        .bind(room_id)
        .execute(&mut **conn)
        .await
        .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    } else {
        sqlx::query(
            "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence) VALUES (?1, ?2, ?3)",
        )
        .bind(room_id)
        .bind(next_rev)
        .bind(next_seq)
        .execute(&mut **conn)
        .await
        .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    }

    let next_order: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(message_order), 0) + 1 FROM room_messages WHERE room_id = ?1",
    )
    .bind(room_id)
    .fetch_one(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    sqlx::query(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, revision,
             author_principal_id, contribution_kind, title, body, summary, status,
             stance, root_contribution_id, parent_contribution_id, addressing_mode,
             audience_json, addressed_principal_ids_json, turn_id, bot_run_id,
             handoff_id, starter_id, created_at
         ) VALUES (
             ?1, ?2, ?3, ?4, 1,
             ?5, 'message', ?6, ?7, ?8, 'filed',
             NULL, NULL, NULL, 'explicit_selection',
             '[]', '[]', NULL, NULL,
             NULL, NULL, ?9
         )",
    )
    .bind(&contribution_id)
    .bind(room_id)
    .bind(next_seq)
    .bind(next_order)
    .bind(caller_id)
    .bind(&card.title)
    .bind(&message_body)
    .bind(&card.subtitle)
    .bind(inputs.now_utc)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    let hit_id = format!("hit_snap_{nonce_hex}");
    sqlx::query(
        "INSERT INTO room_search_documents (
             hit_id, room_id, kind, entity_id, room_seq, author_principal_id,
             author_display_name, title, body, created_at
         ) VALUES (?1, ?2, 'message', ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )
    .bind(&hit_id)
    .bind(room_id)
    .bind(&contribution_id)
    .bind(next_seq)
    .bind(caller_id)
    .bind(&inputs.caller.session.principal.display_name)
    .bind(&card.title)
    .bind(&card.subtitle)
    .bind(inputs.now_utc)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at)
         VALUES (?1, NULL, ?2, ?3)",
    )
    .bind(&contribution_id)
    .bind(room_id)
    .bind(inputs.now_utc)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    let event_id = format!("evt_snap_{nonce_hex}");
    let event_payload = serde_json::json!({
        "contribution_id": &contribution_id,
        "order": next_order,
        "author_principal_id": caller_id,
        "author_kind": "human",
        "contribution_kind": "message",
        "revision": 1,
        "root_contribution_id": serde_json::Value::Null,
        "parent_contribution_id": serde_json::Value::Null,
        "turn_id": serde_json::Value::Null,
        "addressed_principal_ids": serde_json::json!([]),
    });
    let event_payload_json =
        serde_json::to_string(&event_payload).map_err(|_| internal_problem(instance))?;
    sqlx::query(
        "INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (?1, ?2, ?3, 'message.created', ?4, 1, 'submission', ?5, ?6, ?7)",
    )
    .bind(&event_id)
    .bind(room_id)
    .bind(next_seq)
    .bind(&contribution_id)
    .bind(caller_id)
    .bind(inputs.now_utc)
    .bind(&event_payload_json)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    sqlx::query(
        "INSERT INTO room_chart_snapshots (
             snapshot_id, room_id, contribution_id, author_principal_id, view,
             card_json, content_sha256, disclosure_id, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )
    .bind(&card.snapshot_id)
    .bind(room_id)
    .bind(&contribution_id)
    .bind(caller_id)
    .bind(match card.view {
        ChartSnapshotView::PriceTechnicals => "price_technicals",
        ChartSnapshotView::Compare => "compare",
        ChartSnapshotView::YieldCurve => "yield_curve",
        ChartSnapshotView::BookVsCaps => "book_vs_caps",
    })
    .bind(&card_json)
    .bind(&card_digest)
    .bind(card.disclosure_id.as_deref())
    .bind(inputs.now_utc)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    if let Some(key) = inputs.req.idempotency_key.as_deref() {
        sqlx::query(
            "INSERT INTO room_chart_snapshot_idempotency (
                 room_id, principal_id, idempotency_key, request_sha256, response_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(room_id)
        .bind(caller_id)
        .bind(key)
        .bind(inputs.request_sha)
        .bind(&card_json)
        .bind(inputs.now_utc)
        .execute(&mut **conn)
        .await
        .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    }

    Ok(card)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthState, SessionPrincipal};
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;
    use tower::ServiceExt;

    const OWNER_ID: &str = "prn_owner_human";
    const MEMBER_ID: &str = "prn_member_1";
    const VIEWER_ID: &str = "prn_viewer_1";
    const PRIVATE_ROOM_ID: &str = "room_priv1";
    const SHARED_ROOM_ID: &str = "room_shared1";
    const EXPIRED_ROOM_ID: &str = "room_expired1";

    fn owner_auth(mode: Mode) -> (AuthState, String) {
        let (auth, secret) = AuthState::generate_for_launcher(mode).unwrap();
        let established = auth.exchange(secret.expose_for_launcher()).unwrap();
        (auth, format!("tq_session={}", established.credential))
    }

    fn principal_auth(mode: Mode, id: &'static str, role: &'static str) -> (AuthState, String) {
        let principal = SessionPrincipal {
            principal_id: id,
            display_name: id,
            role,
            kind: "human",
            owner_principal_id: Some(OWNER_ID),
        };
        let auth =
            AuthState::from_bootstrap_secret_for_principal("test-secret-1234", mode, principal);
        let established = auth.exchange("test-secret-1234").unwrap();
        (auth, format!("tq_session={}", established.credential))
    }

    async fn setup_real_migrated_store() -> (tempfile::TempDir, SqlitePool) {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("store.sqlite3");
        let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", db_path.display()))
            .unwrap()
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        terminalq_store::migrations::migrate(&pool)
            .await
            .expect("migrate to v7");

        for (id, name) in [
            (OWNER_ID, "Owner"),
            (MEMBER_ID, "Member One"),
            (VIEWER_ID, "Viewer One"),
        ] {
            sqlx::query(
                "INSERT INTO principals (id, kind, display_name, created_at)
                 VALUES (?1, 'human', ?2, ?3)",
            )
            .bind(id)
            .bind(name)
            .bind(SYNTHETIC_AS_OF_RFC3339)
            .execute(&pool)
            .await
            .unwrap();
        }

        for (room_id, shared, room_kind, expires_at) in [
            (PRIVATE_ROOM_ID, 0i64, "persistent", None::<&str>),
            (SHARED_ROOM_ID, 1i64, "persistent", None::<&str>),
            (
                EXPIRED_ROOM_ID,
                0i64,
                "temporary",
                Some("2020-01-01T00:00:00Z"),
            ),
        ] {
            sqlx::query(
                "INSERT INTO rooms (id, owner_principal_id, title, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
            )
            .bind(room_id)
            .bind(OWNER_ID)
            .bind(room_id)
            .bind(SYNTHETIC_AS_OF_RFC3339)
            .execute(&pool)
            .await
            .unwrap();
            let (backup_excluded, durable_memory_enabled) = if room_kind == "temporary" {
                (1i64, 0i64)
            } else {
                (0i64, 1i64)
            };
            sqlx::query(
                "UPDATE room_settings
                 SET room_kind = ?2, room_status = 'active', shared_human_rooms_enabled = ?3,
                     expires_at = ?4, backup_excluded = ?5, durable_memory_enabled = ?6,
                     updated_at = ?7
                 WHERE room_id = ?1",
            )
            .bind(room_id)
            .bind(room_kind)
            .bind(shared)
            .bind(expires_at)
            .bind(backup_excluded)
            .bind(durable_memory_enabled)
            .bind(SYNTHETIC_AS_OF_RFC3339)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT OR IGNORE INTO room_mutation_heads (room_id, revision, last_event_sequence)
                 VALUES (?1, 0, 0)",
            )
            .bind(room_id)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT OR IGNORE INTO room_members (room_id, principal_id, role) VALUES (?1, ?2, 'owner')",
            )
            .bind(room_id)
            .bind(OWNER_ID)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT OR REPLACE INTO room_member_details (room_id, principal_id, room_role, status, handle, joined_at, history_visible_from_seq)
                 VALUES (?1, ?2, 'owner', 'active', '@owner', ?3, 1)",
            )
            .bind(room_id)
            .bind(OWNER_ID)
            .bind(SYNTHETIC_AS_OF_RFC3339)
            .execute(&pool)
            .await
            .unwrap();
        }

        // Add active member and read-only viewer to shared room.
        sqlx::query("INSERT INTO room_members (room_id, principal_id, role) VALUES (?1, ?2, 'member'), (?1, ?3, 'member')")
            .bind(SHARED_ROOM_ID)
            .bind(MEMBER_ID)
            .bind(VIEWER_ID)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT OR REPLACE INTO room_member_details (room_id, principal_id, room_role, status, handle, joined_at, history_visible_from_seq)
             VALUES (?1, ?2, 'member', 'active', '@member1', ?4, 1),
                    (?1, ?3, 'viewer', 'active', '@viewer1', ?4, 1)",
        )
        .bind(SHARED_ROOM_ID)
        .bind(MEMBER_ID)
        .bind(VIEWER_ID)
        .bind(SYNTHETIC_AS_OF_RFC3339)
        .execute(&pool)
        .await
        .unwrap();

        (dir, pool)
    }

    async fn post_json(app: &Router, path: &str, cookie: &str, body: &str) -> (StatusCode, String) {
        let req = Request::builder()
            .method("POST")
            .uri(path)
            .header("host", "127.0.0.1:7313")
            .header("origin", "http://127.0.0.1:7313")
            .header("content-type", "application/json")
            .header("cookie", cookie)
            .body(Body::from(body.to_owned()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn pins_snapshot_with_durable_event_and_passes_store_schema_inspection() {
        let (_dir, pool) = setup_real_migrated_store().await;
        let (auth, cookie) = owner_auth(Mode::Synthetic);
        let app = router(ChartSnapshotRoutesState::new(
            auth,
            Mode::Synthetic,
            pool.clone(),
        ));

        let (status, body) = post_json(
            &app,
            "/api/v1/rooms/room_priv1/chart-snapshots",
            &cookie,
            r#"{"view":"compare","symbols":["NVDA","AMD"],"range":"3mo","idempotency_key":"cmp-idem-0001"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "compare body={body}");
        let card: ChartSnapshotCard = serde_json::from_str(&body).unwrap();
        assert_eq!(card.view, ChartSnapshotView::Compare);

        // Durable event and search document exist atomically.
        let ev_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM durable_events WHERE room_id = ?1 AND event_type = 'message.created' AND entity_id = ?2",
        )
        .bind(PRIVATE_ROOM_ID)
        .bind(card.contribution_id.as_deref().unwrap())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(ev_count, 1);

        let search_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_search_documents WHERE room_id = ?1 AND entity_id = ?2",
        )
        .bind(PRIVATE_ROOM_ID)
        .bind(card.contribution_id.as_deref().unwrap())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(search_count, 1);

        // Store migration inspection MUST still succeed after snapshot writes.
        let inspection = terminalq_store::migrations::inspect(&pool)
            .await
            .expect("schema inspect must stay healthy after pinning");
        assert_eq!(inspection.version, terminalq_store::STORE_SCHEMA_VERSION);

        // Replay returns identical deterministic snapshot.
        let (replay_status, replay_body) = post_json(
            &app,
            "/api/v1/rooms/room_priv1/chart-snapshots",
            &cookie,
            r#"{"view":"compare","symbols":["NVDA","AMD"],"range":"3mo","idempotency_key":"cmp-idem-0001"}"#,
        )
        .await;
        assert_eq!(replay_status, StatusCode::CREATED);
        assert_eq!(replay_body, body);

        // Conflict returns 409 with concrete request instance path.
        let (conflict_status, conflict_body) = post_json(
            &app,
            "/api/v1/rooms/room_priv1/chart-snapshots",
            &cookie,
            r#"{"view":"yield_curve","idempotency_key":"cmp-idem-0001"}"#,
        )
        .await;
        assert_eq!(conflict_status, StatusCode::CONFLICT);
        assert!(conflict_body.contains("/api/v1/rooms/room_priv1/chart-snapshots"));
    }

    #[tokio::test]
    async fn enforces_single_use_approve_once_disclosure_for_shared_book_vs_caps() {
        let (_dir, pool) = setup_real_migrated_store().await;
        let (auth, cookie) = owner_auth(Mode::Synthetic);
        let state = ChartSnapshotRoutesState::new(auth, Mode::Synthetic, pool.clone());
        let app = router(state.clone());

        // Owner-private room succeeds without disclosure.
        let (priv_status, priv_body) = post_json(
            &app,
            "/api/v1/rooms/room_priv1/chart-snapshots",
            &cookie,
            r#"{"view":"book_vs_caps"}"#,
        )
        .await;
        assert_eq!(priv_status, StatusCode::CREATED, "priv={priv_body}");
        let mut expected_card: ChartSnapshotCard = serde_json::from_str(&priv_body).unwrap();
        expected_card.room_id = SHARED_ROOM_ID.to_owned();
        let digest = compute_book_disclosure_digest(&expected_card).unwrap();

        // Shared room refuses without approval.
        let (denied_status, _) = post_json(
            &app,
            "/api/v1/rooms/room_shared1/chart-snapshots",
            &cookie,
            r#"{"view":"book_vs_caps"}"#,
        )
        .await;
        assert_eq!(denied_status, StatusCode::FORBIDDEN);

        // Insert active approve_once proposal bound to exact digest.
        let future_exp = (DateTime::<Utc>::from(std::time::SystemTime::now())
            + chrono::Duration::hours(24))
        .to_rfc3339_opts(SecondsFormat::Secs, true);
        sqlx::query(
            "INSERT INTO disclosure_proposals (
                 disclosure_id, owner_principal_id, requester_bot_id, requester_display_name,
                 initiating_principal_id, source_binding_id, source_run_id, destination_room_id,
                 audience_scope, proposed_summary, content_sha256, non_recallable_notice,
                 processing_destination_json, policy_version, status, revision, expires_at,
                 created_at, updated_at
             ) VALUES (
                 'disc_once1', ?1, 'bot_desk', 'Desk Chief', ?1, NULL, 'run_snap1', ?2,
                 'room_members', 'Book vs Caps snapshot', ?3, 'Non-recallable once delivered.',
                 '{\"kind\":\"local_loopback\"}', 1, 'pending', 1, ?4,
                 ?5, ?5
             )",
        )
        .bind(OWNER_ID)
        .bind(SHARED_ROOM_ID)
        .bind(&digest)
        .bind(&future_exp)
        .bind(SYNTHETIC_AS_OF_RFC3339)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE disclosure_proposals
             SET status = 'approved',
                 revision = 2,
                 decider_principal_id = ?1,
                 decision = 'approve_once',
                 decision_policy_version = 1,
                 non_recallable_acknowledged = 1,
                 decided_at = ?2,
                 updated_at = ?2
             WHERE disclosure_id = 'disc_once1'",
        )
        .bind(OWNER_ID)
        .bind(SYNTHETIC_AS_OF_RFC3339)
        .execute(&pool)
        .await
        .unwrap();

        // First pin consumes the approval.
        let (ok_status, ok_body) = post_json(
            &app,
            "/api/v1/rooms/room_shared1/chart-snapshots",
            &cookie,
            r#"{"view":"book_vs_caps"}"#,
        )
        .await;
        assert_eq!(ok_status, StatusCode::CREATED, "ok={ok_body}");
        let card: ChartSnapshotCard = serde_json::from_str(&ok_body).unwrap();
        assert_eq!(
            card.disclosure_status,
            ChartSnapshotDisclosureStatus::Approved
        );
        assert_eq!(card.disclosure_id.as_deref(), Some("disc_once1"));

        // Second pin MUST be refused because approve_once is already consumed.
        let (replay_denied, _) = post_json(
            &app,
            "/api/v1/rooms/room_shared1/chart-snapshots",
            &cookie,
            r#"{"view":"book_vs_caps"}"#,
        )
        .await;
        assert_eq!(replay_denied, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn denies_viewer_expired_temporary_room_and_rewrites_validation_instance() {
        let (_dir, pool) = setup_real_migrated_store().await;

        let (viewer_auth, viewer_cookie) = principal_auth(Mode::Synthetic, VIEWER_ID, "member");
        let viewer_app = router(ChartSnapshotRoutesState::new(
            viewer_auth,
            Mode::Synthetic,
            pool.clone(),
        ));
        let (viewer_status, _) = post_json(
            &viewer_app,
            "/api/v1/rooms/room_shared1/chart-snapshots",
            &viewer_cookie,
            r#"{"view":"compare","symbols":["NVDA","AMD"]}"#,
        )
        .await;
        assert_eq!(viewer_status, StatusCode::FORBIDDEN);

        let (owner_auth, owner_cookie) = owner_auth(Mode::Synthetic);
        let owner_app = router(ChartSnapshotRoutesState::new(
            owner_auth,
            Mode::Synthetic,
            pool,
        ));
        let (exp_status, exp_body) = post_json(
            &owner_app,
            "/api/v1/rooms/room_expired1/chart-snapshots",
            &owner_cookie,
            r#"{"view":"compare","symbols":["NVDA","AMD"]}"#,
        )
        .await;
        assert_eq!(exp_status, StatusCode::CONFLICT, "exp={exp_body}");
        assert!(exp_body.contains("room_expired"));

        let (bad_status, bad_body) = post_json(
            &owner_app,
            "/api/v1/rooms/room_priv1/chart-snapshots",
            &owner_cookie,
            r#"{"view":"compare","symbols":["NVDA"]}"#,
        )
        .await;
        assert_eq!(bad_status, StatusCode::BAD_REQUEST);
        assert!(bad_body.contains("/api/v1/rooms/room_priv1/chart-snapshots"));
    }

    #[tokio::test]
    async fn live_preflight_blocks_unauthorized_and_replays_idempotency_without_upstream() {
        let (_dir, pool) = setup_real_migrated_store().await;

        // Viewer denied 403 and missing room returns 404 in Mode::Live without upstream call.
        let (viewer_auth, viewer_cookie) = principal_auth(Mode::Live, VIEWER_ID, "member");
        let viewer_app = router(ChartSnapshotRoutesState::new(
            viewer_auth,
            Mode::Live,
            pool.clone(),
        ));
        let (v_status, _) = post_json(
            &viewer_app,
            "/api/v1/rooms/room_shared1/chart-snapshots",
            &viewer_cookie,
            r#"{"view":"compare","symbols":["NVDA","AMD"]}"#,
        )
        .await;
        assert_eq!(v_status, StatusCode::FORBIDDEN);

        let (owner_auth, owner_cookie) = owner_auth(Mode::Live);
        let owner_app = router(ChartSnapshotRoutesState::new(
            owner_auth,
            Mode::Live,
            pool.clone(),
        ));
        let (nf_status, _) = post_json(
            &owner_app,
            "/api/v1/rooms/room_missing99/chart-snapshots",
            &owner_cookie,
            r#"{"view":"compare","symbols":["NVDA","AMD"]}"#,
        )
        .await;
        assert_eq!(nf_status, StatusCode::NOT_FOUND);

        // Pre-seed an idempotency record with the exact body hash and verify replay returns 201
        // in Mode::Live without making any outbound HTTP request.
        let body =
            r#"{"view":"compare","symbols":["NVDA","AMD"],"idempotency_key":"live-replay-0001"}"#;
        let req_sha = sha256_hex(body.as_bytes());
        let cached = ChartSnapshotCard {
            snapshot_id: "snap_cached01".to_owned(),
            room_id: PRIVATE_ROOM_ID.to_owned(),
            contribution_id: Some("ctb_snap_cached01".to_owned()),
            view: ChartSnapshotView::Compare,
            title: "Cached Compare".to_owned(),
            subtitle: "Replayed".to_owned(),
            summary_metrics: Vec::new(),
            series_preview: Vec::new(),
            formula_ids: Vec::new(),
            source_attributions: Vec::new(),
            disclaimers: Vec::new(),
            disclosure_status: ChartSnapshotDisclosureStatus::NotRequired,
            disclosure_id: None,
            created_at: SYNTHETIC_AS_OF_RFC3339.to_owned(),
        };
        sqlx::query(
            "INSERT INTO room_chart_snapshot_idempotency (
                 room_id, principal_id, idempotency_key, request_sha256, response_json, created_at
             ) VALUES (?1, ?2, 'live-replay-0001', ?3, ?4, ?5)",
        )
        .bind(PRIVATE_ROOM_ID)
        .bind(OWNER_ID)
        .bind(&req_sha)
        .bind(serde_json::to_string(&cached).unwrap())
        .bind(SYNTHETIC_AS_OF_RFC3339)
        .execute(&pool)
        .await
        .unwrap();

        let (replay_status, replay_body) = post_json(
            &owner_app,
            "/api/v1/rooms/room_priv1/chart-snapshots",
            &owner_cookie,
            body,
        )
        .await;
        assert_eq!(replay_status, StatusCode::CREATED, "replay={replay_body}");
        assert!(replay_body.contains("snap_cached01"));
    }
}
