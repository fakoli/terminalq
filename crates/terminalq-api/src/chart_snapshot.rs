//! Server-authored, dated chart snapshot pinning route:
//! - `POST /api/v1/rooms/{room_id}/chart-snapshots`
//!
//! Security and data-integrity invariants:
//! - Accepts view parameters ONLY (never client-supplied series values).
//! - Server computes and persists exact dated snapshot figures, formulas,
//!   source attributions, licenses, and disclaimers atomically into
//!   `room_chart_snapshots` and `room_messages` (fenced `tq-chart-snapshot` block).
//! - Always sets `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`.
//! - Enforces `cookieAuth`, loopback `Host`/`Origin`, active room membership,
//!   bot refusal (`403`), strict duplicate-key JSON rejection (`400`),
//!   route-level `DefaultBodyLimit`, and optimistic revision checks (`409`).
//! - Owner-private `book_vs_caps` requires an `owner` human caller AND—inside
//!   any shared room—fails closed with HTTP `403` unless an active, unexpired,
//!   digest-matched `disclosure_proposals` approval exists for the destination room.
//! - Pinned snapshot messages set `addressed_principal_ids_json = '[]'` so bots
//!   are never unexpectedly invoked when pinning a chart.

#![forbid(unsafe_code)]

use std::collections::HashSet;

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Router, middleware};
use chrono::{NaiveDate, SecondsFormat, Utc};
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
    compute_yield_curve_payload, parse_compare_range, parse_compare_symbols, parse_strict_iso_date,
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

// ============================================================================
// SQLite schema
// ============================================================================

async fn ensure_schema(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS room_chart_snapshots (
            snapshot_id TEXT NOT NULL PRIMARY KEY,
            room_id TEXT NOT NULL,
            contribution_id TEXT NOT NULL,
            author_principal_id TEXT NOT NULL,
            view TEXT NOT NULL,
            card_json TEXT NOT NULL,
            content_sha256 TEXT NOT NULL,
            disclosure_id TEXT,
            created_at TEXT NOT NULL
        )",
    )
    .execute(pool)
    .await?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS room_chart_snapshot_idempotency (
            room_id TEXT NOT NULL,
            principal_id TEXT NOT NULL,
            idempotency_key TEXT NOT NULL,
            request_sha256 TEXT NOT NULL,
            response_json TEXT NOT NULL,
            created_at TEXT NOT NULL,
            PRIMARY KEY (room_id, principal_id, idempotency_key)
        )",
    )
    .execute(pool)
    .await?;
    Ok(())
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
    if let Some(key) = req.idempotency_key.as_deref()
        && !valid_idempotency_key(key)
    {
        return Err(validation(
            instance,
            "idempotency_key",
            "invalid_idempotency_key",
            "Provide a valid idempotency_key (1-128 ASCII identifier characters).",
        ));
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

fn encode_card_message_body(card: &mut ChartSnapshotCard) -> Result<String, Response> {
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
        let json =
            serde_json::to_string(card).map_err(|_| internal_problem(ROOM_CHART_SNAPSHOTS_PATH))?;
        let body = format!("{SNAPSHOT_FENCE_OPEN}{json}{SNAPSHOT_FENCE_CLOSE}");
        if body.chars().count() <= MAX_MESSAGE_BODY_LEN {
            return Ok(body);
        }
    }
    // Last-resort: drop preview points while keeping all authoritative summary metrics.
    card.series_preview.clear();
    let json =
        serde_json::to_string(card).map_err(|_| internal_problem(ROOM_CHART_SNAPSHOTS_PATH))?;
    let body = format!("{SNAPSHOT_FENCE_OPEN}{json}{SNAPSHOT_FENCE_CLOSE}");
    if body.chars().count() <= MAX_MESSAGE_BODY_LEN {
        return Ok(body);
    }
    Err(internal_problem(ROOM_CHART_SNAPSHOTS_PATH))
}

fn compute_book_disclosure_digest(card: &ChartSnapshotCard) -> Result<String, Response> {
    let payload = serde_json::json!({
        "room_id": card.room_id,
        "view": card.view,
        "title": card.title,
        "summary_metrics": card.summary_metrics,
        "formula_ids": card.formula_ids,
    });
    let bytes =
        serde_json::to_vec(&payload).map_err(|_| internal_problem(ROOM_CHART_SNAPSHOTS_PATH))?;
    Ok(sha256_hex(&bytes))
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

struct SnapshotMeta<'a> {
    room_id: &'a str,
    snapshot_id: &'a str,
    contribution_id: &'a str,
    created_at: &'a str,
}

fn build_price_technicals_card(
    mode: Mode,
    meta: &SnapshotMeta<'_>,
    symbol: &str,
    range: &str,
    indicators: &[ChartSnapshotIndicator],
) -> Result<ChartSnapshotCard, Response> {
    let bars = match mode {
        Mode::Synthetic => synthetic_ohlc_bars(symbol),
        Mode::Live => {
            return Err(ProblemDetails::unavailable(ROOM_CHART_SNAPSHOTS_PATH).into_response());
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
            label: format!("{symbol} last close"),
            value_display: format!("${last:.2}"),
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
                if let Ok(s) = compute_sma(&bars, 20, "USD")
                    && let Some(v) = last_value(&s.points)
                {
                    summary_metrics.push(ChartSnapshotMetricRow {
                        label: "SMA 20".to_owned(),
                        value_display: format!("${v:.2}"),
                        tone: Some(MetricTone::Neutral),
                    });
                }
                formula_ids.push("tq.tech.sma20.v1".to_owned());
            }
            ChartSnapshotIndicator::Sma50 => {
                if let Ok(s) = compute_sma(&bars, 50, "USD")
                    && let Some(v) = last_value(&s.points)
                {
                    summary_metrics.push(ChartSnapshotMetricRow {
                        label: "SMA 50".to_owned(),
                        value_display: format!("${v:.2}"),
                        tone: Some(MetricTone::Neutral),
                    });
                }
                formula_ids.push("tq.tech.sma50.v1".to_owned());
            }
            ChartSnapshotIndicator::Ema12 => {
                if let Ok(s) = compute_ema(&bars, 12, "USD")
                    && let Some(v) = last_value(&s.points)
                {
                    summary_metrics.push(ChartSnapshotMetricRow {
                        label: "EMA 12".to_owned(),
                        value_display: format!("${v:.2}"),
                        tone: Some(MetricTone::Neutral),
                    });
                }
                formula_ids.push("tq.tech.ema12.v1".to_owned());
            }
            ChartSnapshotIndicator::Ema26 => {
                if let Ok(s) = compute_ema(&bars, 26, "USD")
                    && let Some(v) = last_value(&s.points)
                {
                    summary_metrics.push(ChartSnapshotMetricRow {
                        label: "EMA 26".to_owned(),
                        value_display: format!("${v:.2}"),
                        tone: Some(MetricTone::Neutral),
                    });
                }
                formula_ids.push("tq.tech.ema26.v1".to_owned());
            }
            ChartSnapshotIndicator::Rsi14 => {
                if let Ok(s) = compute_wilder_rsi(&bars, 14, "USD")
                    && let Some(v) = last_value(&s.points)
                {
                    summary_metrics.push(ChartSnapshotMetricRow {
                        label: "RSI 14".to_owned(),
                        value_display: format!("{v:.1}"),
                        tone: Some(MetricTone::Neutral),
                    });
                }
                formula_ids.push("tq.tech.rsi14.v1".to_owned());
            }
            ChartSnapshotIndicator::Macd => {
                if let Ok(s) = compute_macd(&bars, 12, 26, 9, "USD")
                    && let Some(m) = last_value(&s.points)
                {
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
                formula_ids.push("tq.tech.macd.v1".to_owned());
            }
            ChartSnapshotIndicator::Bollinger202 => {
                if let Ok(s) = compute_bollinger_bands(&bars, 20, 2.0, "USD")
                    && let Some(b) = last_value(&s.points)
                {
                    summary_metrics.push(ChartSnapshotMetricRow {
                        label: "Bollinger (20,2)".to_owned(),
                        value_display: format!("${:.2} – ${:.2}", b.lower, b.upper),
                        tone: Some(MetricTone::Neutral),
                    });
                }
                formula_ids.push("tq.tech.bollinger20_2.v1".to_owned());
            }
            ChartSnapshotIndicator::Atr14 => {
                if let Ok(s) = compute_atr(&bars, 14, "USD")
                    && let Some(v) = last_value(&s.points)
                {
                    summary_metrics.push(ChartSnapshotMetricRow {
                        label: "ATR 14".to_owned(),
                        value_display: format!("${v:.2}"),
                        tone: Some(MetricTone::Neutral),
                    });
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

    Ok(ChartSnapshotCard {
        snapshot_id: meta.snapshot_id.to_owned(),
        room_id: meta.room_id.to_owned(),
        contribution_id: Some(meta.contribution_id.to_owned()),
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
        source_attributions: vec![QuantSourceAttribution {
            provider_id: "market_history".to_owned(),
            license_class: "open_reference".to_owned(),
            redistribution_allowed: true,
            attribution_text: "Synthetic fixture tape for offline reproducible snapshot."
                .to_owned(),
            source_url: Some("https://example.test/synthetic/market-history".to_owned()),
            observed_at: SYNTHETIC_AS_OF_RFC3339.to_owned(),
        }],
        disclaimers: vec![
            "Dated technical snapshot computed server-side; not investment advice.".to_owned(),
        ],
        created_at: meta.created_at.to_owned(),
        disclosure_status: ChartSnapshotDisclosureStatus::NotRequired,
        disclosure_id: None,
    })
}

async fn build_card_for_request(
    state: &ChartSnapshotRoutesState,
    caller: &AuthenticatedCaller,
    meta: &SnapshotMeta<'_>,
    req: &ChartSnapshotRequest,
    instance: &str,
) -> Result<ChartSnapshotCard, Response> {
    let room_id = meta.room_id;
    let snapshot_id = meta.snapshot_id;
    let contribution_id = meta.contribution_id;
    let created_at = meta.created_at;
    match req.view {
        ChartSnapshotView::PriceTechnicals => {
            let symbol = req
                .symbols
                .as_ref()
                .and_then(|s| s.first())
                .map(String::as_str)
                .unwrap_or(DEFAULT_SINGLE_SYMBOL);
            let range = parse_compare_range(req.range.as_deref())?;
            let indicators = req.indicators.as_deref().unwrap_or(&[]);
            build_price_technicals_card(state.mode, meta, symbol, &range, indicators)
        }
        ChartSnapshotView::Compare => {
            let joined = req
                .symbols
                .as_ref()
                .map(|v| v.join(","))
                .unwrap_or_else(|| DEFAULT_COMPARE_SYMBOLS.join(","));
            let symbols = parse_compare_symbols(Some(&joined))?;
            let range = parse_compare_range(req.range.as_deref())?;
            let compare = compute_compare_payload(&state.compare_state(), &symbols, &range).await?;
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
            let title =
                truncate_chars(&format!("{} ({range} Base-100)", symbols.join(" vs ")), 160);
            let subtitle = truncate_chars(
                &format!(
                    "Aligned on {} intersecting sessions; {} non-overlapping session(s) omitted.",
                    compare.aligned_sessions.len(),
                    compare.omitted_sessions_count
                ),
                240,
            );
            Ok(ChartSnapshotCard {
                snapshot_id: snapshot_id.to_owned(),
                room_id: room_id.to_owned(),
                contribution_id: Some(contribution_id.to_owned()),
                view: ChartSnapshotView::Compare,
                title,
                subtitle,
                summary_metrics,
                series_preview,
                formula_ids: vec![compare.formula_id],
                source_attributions: compare.source_attributions,
                disclaimers: vec![compare.price_return_disclaimer],
                created_at: created_at.to_owned(),
                disclosure_status: ChartSnapshotDisclosureStatus::NotRequired,
                disclosure_id: None,
            })
        }
        ChartSnapshotView::YieldCurve => {
            let as_of = match req.as_of.as_deref() {
                Some(raw) => Some(parse_strict_iso_date(raw, instance)?),
                None => None,
            };
            let curve = compute_yield_curve_payload(&state.compare_state(), as_of).await?;
            let mut summary_metrics = Vec::new();
            for row in curve.breakeven_inflation.iter().take(6) {
                summary_metrics.push(ChartSnapshotMetricRow {
                    label: truncate_chars(&format!("{} breakeven", row.tenor_label), 80),
                    value_display: truncate_chars(&row.breakeven_display, 120),
                    tone: Some(MetricTone::Neutral),
                });
            }
            let mut series_preview = Vec::new();
            series_preview.push(ChartSnapshotSeriesPreview {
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
            });
            series_preview.push(ChartSnapshotSeriesPreview {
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
            });
            let date_label = curve
                .nominal_today
                .as_of_date
                .as_deref()
                .unwrap_or("latest");
            Ok(ChartSnapshotCard {
                snapshot_id: snapshot_id.to_owned(),
                room_id: room_id.to_owned(),
                contribution_id: Some(contribution_id.to_owned()),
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
                created_at: created_at.to_owned(),
                disclosure_status: ChartSnapshotDisclosureStatus::NotRequired,
                disclosure_id: None,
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
            Ok(ChartSnapshotCard {
                snapshot_id: snapshot_id.to_owned(),
                room_id: room_id.to_owned(),
                contribution_id: Some(contribution_id.to_owned()),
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
                created_at: created_at.to_owned(),
                disclosure_status: ChartSnapshotDisclosureStatus::NotRequired,
                disclosure_id: None,
            })
        }
    }
}

// ============================================================================
// HTTP Handler
// ============================================================================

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

    ensure_schema(&state.pool)
        .await
        .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;

    // Check room existence, active human membership, and revisions.
    let room_row = sqlx::query(
        "SELECT r.owner_principal_id,
                rs.shared_human_rooms_enabled,
                rs.roster_revision,
                rs.policy_revision,
                rs.room_status
         FROM rooms r
         JOIN room_settings rs ON rs.room_id = r.id
         WHERE r.id = ?1",
    )
    .bind(&room_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;

    let Some(room_row) = room_row else {
        return Err(ProblemDetails::not_found(NotFoundCode::NotFound, &instance).into_response());
    };
    let owner_principal_id: String = room_row
        .try_get("owner_principal_id")
        .map_err(|_| internal_problem(&instance))?;
    let shared_flag: i64 = room_row
        .try_get("shared_human_rooms_enabled")
        .map_err(|_| internal_problem(&instance))?;
    let roster_revision: i64 = room_row
        .try_get("roster_revision")
        .map_err(|_| internal_problem(&instance))?;
    let policy_revision: i64 = room_row
        .try_get("policy_revision")
        .map_err(|_| internal_problem(&instance))?;
    let room_status: String = room_row
        .try_get("room_status")
        .map_err(|_| internal_problem(&instance))?;

    let caller_id = &caller.session.principal.principal_id;
    let is_member: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM room_members WHERE room_id = ?1 AND principal_id = ?2 LIMIT 1",
    )
    .bind(&room_id)
    .bind(caller_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
    if is_member.is_none() {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response());
    }
    if room_status == "expired" {
        return Err(room_conflict_response(
            RoomConflictCode::RoomExpired,
            &instance,
        ));
    }
    if room_status == "archived" {
        return Err(room_conflict_response(
            RoomConflictCode::RoomReadOnly,
            &instance,
        ));
    }
    if req
        .expected_roster_revision
        .is_some_and(|exp| exp != roster_revision)
    {
        return Err(room_conflict_response(
            RoomConflictCode::StaleRosterRevision,
            &instance,
        ));
    }
    if req
        .expected_policy_revision
        .is_some_and(|exp| exp != policy_revision)
    {
        return Err(room_conflict_response(
            RoomConflictCode::StalePolicyRevision,
            &instance,
        ));
    }

    let request_sha = sha256_hex(&raw_bytes);
    if let Some(key) = req.idempotency_key.as_deref() {
        let existing = sqlx::query(
            "SELECT request_sha256, response_json
             FROM room_chart_snapshot_idempotency
             WHERE room_id = ?1 AND principal_id = ?2 AND idempotency_key = ?3",
        )
        .bind(&room_id)
        .bind(caller_id)
        .bind(key)
        .fetch_optional(&state.pool)
        .await
        .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
        if let Some(row) = existing {
            let stored_sha: String = row
                .try_get("request_sha256")
                .map_err(|_| internal_problem(&instance))?;
            if stored_sha != request_sha {
                return Err(room_conflict_response(
                    RoomConflictCode::ConflictingIdempotencyKey,
                    &instance,
                ));
            }
            let stored_json: String = row
                .try_get("response_json")
                .map_err(|_| internal_problem(&instance))?;
            let card: ChartSnapshotCard =
                serde_json::from_str(&stored_json).map_err(|_| internal_problem(&instance))?;
            return Ok(json_response(StatusCode::CREATED, card));
        }
    }

    let now_utc = match state.mode {
        Mode::Synthetic => SYNTHETIC_AS_OF_RFC3339.to_owned(),
        Mode::Live => {
            let now: chrono::DateTime<Utc> = std::time::SystemTime::now().into();
            now.to_rfc3339_opts(SecondsFormat::Secs, true)
        }
    };
    let nonce_hex = &sha256_hex(
        format!(
            "{room_id}|{caller_id}|{}|{}",
            request_sha,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        )
        .as_bytes(),
    )[..12];
    let snapshot_id = format!("snap_{nonce_hex}");
    let contribution_id = format!("ctb_snap_{nonce_hex}");

    let meta = SnapshotMeta {
        room_id: &room_id,
        snapshot_id: &snapshot_id,
        contribution_id: &contribution_id,
        created_at: &now_utc,
    };
    let mut card = build_card_for_request(&state, &caller, &meta, &req, &instance).await?;

    let card_digest = compute_book_disclosure_digest(&card)?;

    // Fail-closed disclosure gating for owner-private Book vs. Caps in shared rooms.
    if card.view == ChartSnapshotView::BookVsCaps {
        let other_human_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_members rm
             JOIN principals p ON p.id = rm.principal_id
             WHERE rm.room_id = ?1
               AND p.kind = 'human'
               AND rm.principal_id != ?2",
        )
        .bind(&room_id)
        .bind(&owner_principal_id)
        .fetch_one(&state.pool)
        .await
        .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
        let is_shared_room = shared_flag == 1 || other_human_count > 0;
        if is_shared_room {
            let now_cmp: chrono::DateTime<Utc> = std::time::SystemTime::now().into();
            let now_cmp_str = now_cmp.to_rfc3339_opts(SecondsFormat::Secs, true);
            let approved_id: Option<String> = sqlx::query_scalar(
                "SELECT disclosure_id FROM disclosure_proposals
                 WHERE destination_room_id = ?1
                   AND owner_principal_id = ?2
                   AND status = 'approved'
                   AND decision = 'approve_once'
                   AND audience_scope IN ('room_members', 'room_all_participants')
                   AND expires_at > ?3
                   AND content_sha256 = ?4
                 ORDER BY decided_at DESC
                 LIMIT 1",
            )
            .bind(&room_id)
            .bind(caller_id)
            .bind(&now_cmp_str)
            .bind(&card_digest)
            .fetch_optional(&state.pool)
            .await
            .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
            let Some(disclosure_id) = approved_id else {
                return Err(disclosure_required_response(&instance));
            };
            card.disclosure_status = ChartSnapshotDisclosureStatus::Approved;
            card.disclosure_id = Some(disclosure_id);
        }
    }

    let message_body = encode_card_message_body(&mut card)?;
    let card_json = serde_json::to_string(&card).map_err(|_| internal_problem(&instance))?;

    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;

    let head: Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?1",
    )
    .bind(&room_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
    let (next_rev, next_seq) = match head {
        Some((r, s)) => (r + 1, s + 1),
        None => (1, 1),
    };
    if head.is_some() {
        sqlx::query(
            "UPDATE room_mutation_heads SET revision = ?1, last_event_sequence = ?2 WHERE room_id = ?3",
        )
        .bind(next_rev)
        .bind(next_seq)
        .bind(&room_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
    } else {
        sqlx::query(
            "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence) VALUES (?1, ?2, ?3)",
        )
        .bind(&room_id)
        .bind(next_rev)
        .bind(next_seq)
        .execute(&mut *tx)
        .await
        .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
    }

    let next_order: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(message_order), 0) + 1 FROM room_messages WHERE room_id = ?1",
    )
    .bind(&room_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;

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
    .bind(&room_id)
    .bind(next_seq)
    .bind(next_order)
    .bind(caller_id)
    .bind(&card.title)
    .bind(&message_body)
    .bind(&card.subtitle)
    .bind(&now_utc)
    .execute(&mut *tx)
    .await
    .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;

    sqlx::query(
        "INSERT INTO room_chart_snapshots (
             snapshot_id, room_id, contribution_id, author_principal_id, view,
             card_json, content_sha256, disclosure_id, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )
    .bind(&card.snapshot_id)
    .bind(&room_id)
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
    .bind(&now_utc)
    .execute(&mut *tx)
    .await
    .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;

    if let Some(key) = req.idempotency_key.as_deref() {
        sqlx::query(
            "INSERT INTO room_chart_snapshot_idempotency (
                 room_id, principal_id, idempotency_key, request_sha256, response_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(&room_id)
        .bind(caller_id)
        .bind(key)
        .bind(&request_sha)
        .bind(&card_json)
        .bind(&now_utc)
        .execute(&mut *tx)
        .await
        .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
    }

    tx.commit()
        .await
        .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;

    Ok(json_response(StatusCode::CREATED, card))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthState, SessionPrincipal};
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use sqlx::sqlite::SqlitePoolOptions;
    use tower::ServiceExt;

    const OWNER_ID: &str = "prn_owner_human";
    const MEMBER_ID: &str = "prn_member_1";
    const PRIVATE_ROOM_ID: &str = "room_priv1";
    const SHARED_ROOM_ID: &str = "room_shared1";

    fn owner_auth(mode: Mode) -> (AuthState, String) {
        let (auth, secret) = AuthState::generate_for_launcher(mode).unwrap();
        let established = auth.exchange(secret.expose_for_launcher()).unwrap();
        (auth, format!("tq_session={}", established.credential))
    }

    fn member_auth(mode: Mode) -> (AuthState, String) {
        let principal = SessionPrincipal {
            principal_id: MEMBER_ID,
            display_name: "Member One",
            role: "member",
            kind: "human",
            owner_principal_id: Some(OWNER_ID),
        };
        let auth =
            AuthState::from_bootstrap_secret_for_principal("member-secret-1234", mode, principal);
        let established = auth.exchange("member-secret-1234").unwrap();
        (auth, format!("tq_session={}", established.credential))
    }

    async fn setup_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("sqlite memory");
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE principals (id TEXT PRIMARY KEY, kind TEXT NOT NULL, role TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO principals VALUES (?1, 'human', 'owner'), (?2, 'human', 'member')",
        )
        .bind(OWNER_ID)
        .bind(MEMBER_ID)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("CREATE TABLE rooms (id TEXT PRIMARY KEY, owner_principal_id TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO rooms VALUES (?1, ?3), (?2, ?3)")
            .bind(PRIVATE_ROOM_ID)
            .bind(SHARED_ROOM_ID)
            .bind(OWNER_ID)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE room_settings (
                 room_id TEXT PRIMARY KEY,
                 shared_human_rooms_enabled INTEGER NOT NULL,
                 roster_revision INTEGER NOT NULL,
                 policy_revision INTEGER NOT NULL,
                 room_status TEXT NOT NULL
             )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO room_settings VALUES (?1, 0, 1, 1, 'active'), (?2, 1, 1, 1, 'active')",
        )
        .bind(PRIVATE_ROOM_ID)
        .bind(SHARED_ROOM_ID)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("CREATE TABLE room_members (room_id TEXT NOT NULL, principal_id TEXT NOT NULL, role TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO room_members VALUES (?1, ?3, 'owner'), (?2, ?3, 'owner'), (?2, ?4, 'member')")
            .bind(PRIVATE_ROOM_ID)
            .bind(SHARED_ROOM_ID)
            .bind(OWNER_ID)
            .bind(MEMBER_ID)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE room_mutation_heads (room_id TEXT PRIMARY KEY, revision INTEGER NOT NULL, last_event_sequence INTEGER NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE room_messages (
                 contribution_id TEXT PRIMARY KEY,
                 room_id TEXT NOT NULL,
                 room_seq INTEGER NOT NULL,
                 message_order INTEGER NOT NULL,
                 revision INTEGER NOT NULL,
                 author_principal_id TEXT NOT NULL,
                 contribution_kind TEXT NOT NULL,
                 title TEXT NOT NULL,
                 body TEXT NOT NULL CHECK (length(body) BETWEEN 1 AND 8000),
                 summary TEXT NOT NULL,
                 status TEXT NOT NULL,
                 stance TEXT,
                 root_contribution_id TEXT,
                 parent_contribution_id TEXT,
                 addressing_mode TEXT NOT NULL,
                 audience_json TEXT NOT NULL,
                 addressed_principal_ids_json TEXT NOT NULL,
                 turn_id TEXT,
                 bot_run_id TEXT,
                 handoff_id TEXT,
                 starter_id TEXT,
                 created_at TEXT NOT NULL
             )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE disclosure_proposals (
                 disclosure_id TEXT PRIMARY KEY,
                 destination_room_id TEXT NOT NULL,
                 owner_principal_id TEXT NOT NULL,
                 status TEXT NOT NULL,
                 decision TEXT,
                 audience_scope TEXT NOT NULL,
                 expires_at TEXT NOT NULL,
                 content_sha256 TEXT NOT NULL,
                 decided_at TEXT
             )",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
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
    async fn pins_compare_and_yield_curve_snapshots_into_room_messages() {
        let pool = setup_pool().await;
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
        assert_eq!(
            card.disclosure_status,
            ChartSnapshotDisclosureStatus::NotRequired
        );
        assert!(
            card.contribution_id
                .as_deref()
                .unwrap()
                .starts_with("ctb_snap_")
        );

        let stored_body: String =
            sqlx::query_scalar("SELECT body FROM room_messages WHERE contribution_id = ?1")
                .bind(card.contribution_id.as_deref().unwrap())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(stored_body.starts_with(SNAPSHOT_FENCE_OPEN));
        assert!(stored_body.ends_with(SNAPSHOT_FENCE_CLOSE));

        // Idempotent replay returns identical snapshot.
        let (replay_status, replay_body) = post_json(
            &app,
            "/api/v1/rooms/room_priv1/chart-snapshots",
            &cookie,
            r#"{"view":"compare","symbols":["NVDA","AMD"],"range":"3mo","idempotency_key":"cmp-idem-0001"}"#,
        )
        .await;
        assert_eq!(replay_status, StatusCode::CREATED);
        assert_eq!(replay_body, body);

        // Conflicting idempotency key payload returns 409.
        let (conflict_status, _) = post_json(
            &app,
            "/api/v1/rooms/room_priv1/chart-snapshots",
            &cookie,
            r#"{"view":"yield_curve","idempotency_key":"cmp-idem-0001"}"#,
        )
        .await;
        assert_eq!(conflict_status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn blocks_unapproved_book_vs_caps_in_shared_room_and_allows_when_approved() {
        let pool = setup_pool().await;
        let (auth, cookie) = owner_auth(Mode::Synthetic);
        let app = router(ChartSnapshotRoutesState::new(
            auth,
            Mode::Synthetic,
            pool.clone(),
        ));

        // Owner-private room succeeds without disclosure.
        let (priv_status, priv_body) = post_json(
            &app,
            "/api/v1/rooms/room_priv1/chart-snapshots",
            &cookie,
            r#"{"view":"book_vs_caps"}"#,
        )
        .await;
        assert_eq!(priv_status, StatusCode::CREATED, "priv body={priv_body}");
        let priv_card: ChartSnapshotCard = serde_json::from_str(&priv_body).unwrap();

        // Shared room refuses without disclosure approval and persists zero rows.
        let (denied_status, denied_body) = post_json(
            &app,
            "/api/v1/rooms/room_shared1/chart-snapshots",
            &cookie,
            r#"{"view":"book_vs_caps"}"#,
        )
        .await;
        assert_eq!(denied_status, StatusCode::FORBIDDEN, "denied={denied_body}");
        let shared_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM room_chart_snapshots WHERE room_id = ?1")
                .bind(SHARED_ROOM_ID)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(shared_count, 0);

        // Compute the expected digest for the shared room card and insert an approved proposal.
        let mut shared_card = priv_card;
        shared_card.room_id = SHARED_ROOM_ID.to_owned();
        let digest = compute_book_disclosure_digest(&shared_card).unwrap();
        let now: chrono::DateTime<Utc> = std::time::SystemTime::now().into();
        let future_exp =
            (now + chrono::Duration::hours(24)).to_rfc3339_opts(SecondsFormat::Secs, true);
        sqlx::query(
            "INSERT INTO disclosure_proposals VALUES ('disc_ok1', ?1, ?2, 'approved', 'approve_once', 'room_members', ?3, ?4, ?5)",
        )
        .bind(SHARED_ROOM_ID)
        .bind(OWNER_ID)
        .bind(&future_exp)
        .bind(&digest)
        .bind(SYNTHETIC_AS_OF_RFC3339)
        .execute(&pool)
        .await
        .unwrap();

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
        assert_eq!(card.disclosure_id.as_deref(), Some("disc_ok1"));
    }

    #[tokio::test]
    async fn rejects_non_owner_book_vs_caps_and_unknown_fields() {
        let pool = setup_pool().await;
        let (auth, cookie) = member_auth(Mode::Synthetic);
        let app = router(ChartSnapshotRoutesState::new(auth, Mode::Synthetic, pool));

        let (forb, _) = post_json(
            &app,
            "/api/v1/rooms/room_shared1/chart-snapshots",
            &cookie,
            r#"{"view":"book_vs_caps"}"#,
        )
        .await;
        assert_eq!(forb, StatusCode::FORBIDDEN);

        let (bad, _) = post_json(
            &app,
            "/api/v1/rooms/room_shared1/chart-snapshots",
            &cookie,
            r#"{"view":"compare","series_values":[1,2,3]}"#,
        )
        .await;
        assert_eq!(bad, StatusCode::BAD_REQUEST);
    }
}
