//! Authenticated read-only quantitative market comparison and Treasury yield curve routes:
//! - `GET /api/v1/market/compare?symbols=NVDA,AMD&range=3mo`
//! - `GET /api/v1/macro/yield-curve[?as_of=YYYY-MM-DD]`
//!
//! Mode honesty and data-integrity invariants:
//! - `Mode::Synthetic`: zero outbound HTTP requests; deterministic local fixtures
//!   passed directly through `terminalq_finance::compare::{compare_normalized_base_100,
//!   compute_treasury_breakevens}` so repeated calls are byte-for-byte identical.
//! - `Mode::Live`: bounded read-only fetches (with `*_with_base` testability hooks)
//!   that fail closed with HTTP `503 UnavailableProblem` when upstream is unreachable
//!   or invalid. Zero fabricated live data.
//! - Always sets `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`.
//! - Accessible to authenticated human callers (`owner` and `member`); exposes zero
//!   owner-private holdings or portfolio state.

#![forbid(unsafe_code)]

use std::collections::HashSet;

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router, middleware};
use chrono::{DateTime, Datelike, Duration, NaiveDate, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use terminalq_finance::compare::{
    CompareSymbolInput, MAX_COMPARE_SYMBOLS, MIN_COMPARE_SYMBOLS, NormalizedComparison, YieldPoint,
    compare_normalized_base_100, compute_treasury_breakevens,
};
use terminalq_finance::risk::{ClosePoint, TRADING_DAYS_PER_YEAR};
use terminalq_finance::technicals::{SeriesSummaryStatus, SeriesValueStatus};
use terminalq_live::adapters::treasury::{
    NominalParCurve, TREASURY_ATTRIBUTION_TEXT, TREASURY_LICENSE_CLASS, TREASURY_XML_BASE_URL,
    TipsRealCurve, TreasuryCurveKind, parse_treasury_nominal_xml, parse_treasury_tips_xml,
};
use terminalq_live::http_client::{BoundedHttpClient, HttpClientConfig, ReadOnlyRequest};

use crate::auth::AuthState;
use crate::bot_egress::BotEgressPolicy;
use crate::bot_tools_live::{fetch_market_chart, market_chart_url};
use crate::config::Mode;
use crate::errors::{ForbiddenCode, ProblemDetails};
use crate::policy_guard::{
    AuthenticatedCaller, PolicyGuardState, enforce_authenticated_policy_guard,
};
use crate::routes::{StrictNoDuplicateKeys, json_response, validation};

pub const MARKET_COMPARE_PATH: &str = "/api/v1/market/compare";
pub const MACRO_YIELD_CURVE_PATH: &str = "/api/v1/macro/yield-curve";

const DEFAULT_COMPARE_RANGE: &str = "3mo";
const DEFAULT_RISK_FREE_RATE_ANNUAL: f64 = 0.0425;
const DEFAULT_RISK_FREE_RATE_PCT: f64 = 4.25;
const SYNTHETIC_AS_OF_RFC3339: &str = "2026-12-31T22:00:00Z";
const SYNTHETIC_AS_OF_DATE: &str = "2026-12-31";
const MAX_SYMBOLS_PARAM_LEN: usize = 90;
const PRICE_RETURN_DISCLAIMER_TEXT: &str = "Price-return comparison excludes dividends and splits not reflected in adjusted closes. Aligned strictly on intersecting sessions.";
const DEFAULT_YAHOO_CHART_BASE: &str = "https://query1.finance.yahoo.com/v8/finance/chart";

#[derive(Clone)]
pub struct MarketCompareRoutesState {
    pub auth: AuthState,
    pub mode: Mode,
    /// Optional base URL override for live daily chart fetches (loopback tests).
    pub market_chart_base_url: Option<String>,
    /// Optional base URL override for live US Treasury XML fetches (loopback tests).
    pub treasury_xml_base_url: Option<String>,
}

impl MarketCompareRoutesState {
    pub fn new(auth: AuthState, mode: Mode) -> Self {
        Self {
            auth,
            mode,
            market_chart_base_url: None,
            treasury_xml_base_url: None,
        }
    }

    pub fn with_market_chart_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.market_chart_base_url = Some(base_url.into());
        self
    }

    pub fn with_treasury_xml_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.treasury_xml_base_url = Some(base_url.into());
        self
    }
}

pub fn router(state: MarketCompareRoutesState) -> Router {
    let policy_state = PolicyGuardState::new(state.auth.clone(), state.mode);
    Router::new()
        .route(MARKET_COMPARE_PATH, get(get_market_compare))
        .route(MACRO_YIELD_CURVE_PATH, get(get_yield_curve))
        .layer(middleware::from_fn_with_state(
            policy_state,
            enforce_authenticated_policy_guard,
        ))
        .with_state(state)
}

// ============================================================================
// Wire response schemas matching contracts/openapi.yaml exactly
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuantMetricStatus {
    Ok,
    InsufficientData,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BreakevenStatus {
    Ok,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuantSourceAttribution {
    pub provider_id: String,
    pub license_class: String,
    pub redistribution_allowed: bool,
    pub attribution_text: String,
    pub source_url: Option<String>,
    pub observed_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketComparePoint {
    pub date: String,
    pub normalized_index: f64,
    pub close: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketCompareSeries {
    pub symbol: String,
    pub name: Option<String>,
    pub currency: String,
    pub points: Vec<MarketComparePoint>,
    pub return_pct: Option<f64>,
    pub return_display: String,
    pub status: QuantMetricStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketCompareRiskMetric {
    pub symbol: String,
    pub annualized_volatility_pct: Option<f64>,
    pub annualized_volatility_display: Option<String>,
    pub max_drawdown_pct: Option<f64>,
    pub max_drawdown_display: Option<String>,
    pub sharpe_ratio: Option<f64>,
    pub sortino_ratio: Option<f64>,
    pub beta_vs_benchmark: Option<f64>,
    pub observations: usize,
    pub status: QuantMetricStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketCompareCorrelationCell {
    pub row_symbol: String,
    pub col_symbol: String,
    pub correlation: Option<f64>,
    pub correlation_display: Option<String>,
    pub status: QuantMetricStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketCompareRiskSummary {
    pub status: QuantMetricStatus,
    pub benchmark_symbol: Option<String>,
    pub risk_free_rate_pct: Option<f64>,
    pub metrics: Vec<MarketCompareRiskMetric>,
    pub correlation_matrix: Vec<MarketCompareCorrelationCell>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketCompareResponse {
    pub mode: String,
    pub symbols: Vec<String>,
    pub range: String,
    pub base_index: u32,
    pub aligned_sessions: Vec<String>,
    pub omitted_sessions_count: usize,
    pub series: Vec<MarketCompareSeries>,
    pub risk_summary: MarketCompareRiskSummary,
    pub formula_id: String,
    pub currency: String,
    pub price_return_disclaimer: String,
    pub source_attributions: Vec<QuantSourceAttribution>,
    pub as_of: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct YieldCurveTenor {
    pub tenor_label: String,
    pub maturity_months: u32,
    pub yield_pct: Option<f64>,
    pub yield_display: String,
    pub status: QuantMetricStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct YieldCurveSnapshot {
    pub label: String,
    pub as_of_date: Option<String>,
    pub tenors: Vec<YieldCurveTenor>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BreakevenTenorPoint {
    pub tenor_label: String,
    pub maturity_months: u32,
    pub nominal_pct: Option<f64>,
    pub tips_real_pct: Option<f64>,
    pub breakeven_pct: Option<f64>,
    pub breakeven_display: String,
    pub status: BreakevenStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MacroPrintItem {
    pub series_id: String,
    pub label: String,
    pub value_display: String,
    pub delta_display: Option<String>,
    pub period_label: String,
    pub released_at: String,
    pub source_name: String,
    pub status: QuantMetricStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct YieldCurveResponse {
    pub mode: String,
    pub as_of: String,
    pub nominal_today: YieldCurveSnapshot,
    pub nominal_1m_ago: YieldCurveSnapshot,
    pub nominal_1y_ago: YieldCurveSnapshot,
    pub tips_real: YieldCurveSnapshot,
    pub breakeven_inflation: Vec<BreakevenTenorPoint>,
    pub recent_macro_prints: Vec<MacroPrintItem>,
    pub formula_id: String,
    pub source_attributions: Vec<QuantSourceAttribution>,
}

#[derive(Debug, Deserialize)]
pub struct MarketCompareQuery {
    pub symbols: Option<String>,
    pub range: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct YieldCurveQuery {
    pub as_of: Option<String>,
}

// ============================================================================
// Validation helpers
// ============================================================================

/// Matches OpenAPI `MarketSymbol`: `^[A-Z0-9][A-Z0-9.-]{0,15}$`.
fn is_valid_market_symbol(sym: &str) -> bool {
    let bytes = sym.as_bytes();
    if bytes.is_empty() || bytes.len() > 16 {
        return false;
    }
    (bytes[0].is_ascii_uppercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
}

pub(crate) fn parse_compare_symbols(raw: Option<&str>) -> Result<Vec<String>, Response> {
    let Some(raw) = raw else {
        return Err(validation(
            MARKET_COMPARE_PATH,
            "symbols",
            "missing_symbols",
            "Provide 2 to 5 comma-separated uppercase market symbols.",
        ));
    };
    if raw.is_empty() || raw.len() > MAX_SYMBOLS_PARAM_LEN {
        return Err(validation(
            MARKET_COMPARE_PATH,
            "symbols",
            "invalid_symbols",
            "Provide 2 to 5 comma-separated uppercase market symbols.",
        ));
    }
    let mut symbols = Vec::new();
    let mut seen = HashSet::new();
    for segment in raw.split(',') {
        if !is_valid_market_symbol(segment) {
            return Err(validation(
                MARKET_COMPARE_PATH,
                "symbols",
                "invalid_symbol",
                "Each symbol must be uppercase alphanumeric with optional '.' or '-' (max 16 chars).",
            ));
        }
        if !seen.insert(segment.to_owned()) {
            return Err(validation(
                MARKET_COMPARE_PATH,
                "symbols",
                "duplicate_symbol",
                "Duplicate symbols are not allowed in a comparison request.",
            ));
        }
        symbols.push(segment.to_owned());
    }
    if symbols.len() < MIN_COMPARE_SYMBOLS || symbols.len() > MAX_COMPARE_SYMBOLS {
        return Err(validation(
            MARKET_COMPARE_PATH,
            "symbols",
            "invalid_symbol_count",
            "Compare between 2 and 5 unique market symbols.",
        ));
    }
    Ok(symbols)
}

pub(crate) fn parse_compare_range(raw: Option<&str>) -> Result<String, Response> {
    let value = raw.unwrap_or(DEFAULT_COMPARE_RANGE);
    match value {
        "1mo" | "3mo" | "6mo" | "1y" => Ok(value.to_owned()),
        _ => Err(validation(
            MARKET_COMPARE_PATH,
            "range",
            "invalid_range",
            "Range must be one of 1mo, 3mo, 6mo, or 1y.",
        )),
    }
}

pub(crate) fn parse_strict_iso_date(raw: &str, instance: &str) -> Result<NaiveDate, Response> {
    let bytes = raw.as_bytes();
    if bytes.len() != 10
        || !bytes[..4].iter().all(u8::is_ascii_digit)
        || bytes[4] != b'-'
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
        || bytes[7] != b'-'
        || !bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return Err(validation(
            instance,
            "as_of",
            "invalid_as_of",
            "as_of must be a valid YYYY-MM-DD calendar date.",
        ));
    }
    NaiveDate::parse_from_str(raw, "%Y-%m-%d").map_err(|_| {
        validation(
            instance,
            "as_of",
            "invalid_as_of",
            "as_of must be a valid YYYY-MM-DD calendar date.",
        )
    })
}

// ============================================================================
// Formatting helpers
// ============================================================================

fn round_2(val: f64) -> f64 {
    let r = (val * 100.0).round() / 100.0;
    if r == 0.0 { 0.0 } else { r }
}

fn round_4(val: f64) -> f64 {
    let r = (val * 10_000.0).round() / 10_000.0;
    if r == 0.0 { 0.0 } else { r }
}

fn format_price_2(val: f64) -> String {
    format!("{:.2}", val.max(0.0))
}

fn map_normalized_comparison(
    comparison: NormalizedComparison,
    mode: &str,
    range: &str,
    attributions: Vec<QuantSourceAttribution>,
    as_of: &str,
) -> MarketCompareResponse {
    let symbols: Vec<String> = comparison.series.iter().map(|s| s.symbol.clone()).collect();
    let series: Vec<MarketCompareSeries> = comparison
        .series
        .iter()
        .map(|s| {
            let points: Vec<MarketComparePoint> = s
                .points
                .iter()
                .map(|p| MarketComparePoint {
                    date: p.date.clone(),
                    normalized_index: round_2(p.index),
                    close: format_price_2(p.close),
                })
                .collect();
            let status = if points.is_empty() {
                QuantMetricStatus::Unavailable
            } else if points.len() < 2 {
                QuantMetricStatus::InsufficientData
            } else {
                QuantMetricStatus::Ok
            };
            MarketCompareSeries {
                symbol: s.symbol.clone(),
                name: s.name.clone(),
                currency: s.currency.clone(),
                points,
                return_pct: s.return_pct.map(round_2),
                return_display: s.return_display.clone(),
                status,
            }
        })
        .collect();

    let mut any_metric_ok = false;
    let mut any_metric_insufficient = false;
    let metrics: Vec<MarketCompareRiskMetric> = comparison
        .series
        .iter()
        .map(|s| {
            let (vol_pct, vol_display) = match &s.risk.annualized_volatility.outcome {
                SeriesValueStatus::Available { value } if value.is_finite() && *value >= 0.0 => {
                    let pct = round_2(*value * 100.0);
                    (Some(pct), Some(format!("{pct:.2}%")))
                }
                _ => (None, None),
            };
            let (mdd_pct, mdd_display) = match &s.risk.max_drawdown.outcome {
                SeriesValueStatus::Available { value }
                    if value.max_drawdown_pct.is_finite() && value.max_drawdown_pct >= 0.0 =>
                {
                    let neg = if value.max_drawdown_pct == 0.0 {
                        0.0
                    } else {
                        -round_2(value.max_drawdown_pct)
                    };
                    let display = if neg == 0.0 {
                        "0.00%".to_owned()
                    } else {
                        format!("{neg:.2}%")
                    };
                    (Some(neg), Some(display))
                }
                _ => (None, None),
            };
            let sharpe_ratio = match &s.risk.sharpe_ratio.outcome {
                SeriesValueStatus::Available { value } if value.is_finite() => {
                    Some(round_4(*value))
                }
                _ => None,
            };
            let sortino_ratio = match &s.risk.sortino_ratio.outcome {
                SeriesValueStatus::Available { value } if value.is_finite() => {
                    Some(round_4(*value))
                }
                _ => None,
            };
            let beta_vs_benchmark = s.risk.beta.as_ref().and_then(|b| match &b.outcome {
                SeriesValueStatus::Available { value } if value.is_finite() => {
                    Some(round_4(*value))
                }
                _ => None,
            });
            let observations = s.aligned_sessions_count;
            let status = if observations == 0 {
                QuantMetricStatus::Unavailable
            } else if vol_pct.is_some()
                && mdd_pct.is_some()
                && sharpe_ratio.is_some()
                && sortino_ratio.is_some()
            {
                any_metric_ok = true;
                QuantMetricStatus::Ok
            } else if vol_pct.is_some() || mdd_pct.is_some() {
                any_metric_ok = true;
                any_metric_insufficient = true;
                QuantMetricStatus::InsufficientData
            } else {
                any_metric_insufficient = true;
                QuantMetricStatus::InsufficientData
            };
            MarketCompareRiskMetric {
                symbol: s.symbol.clone(),
                annualized_volatility_pct: vol_pct,
                annualized_volatility_display: vol_display,
                max_drawdown_pct: mdd_pct,
                max_drawdown_display: mdd_display,
                sharpe_ratio,
                sortino_ratio,
                beta_vs_benchmark,
                observations,
                status,
            }
        })
        .collect();

    let mut correlation_matrix = Vec::new();
    match &comparison.correlation_matrix.outcome {
        SeriesValueStatus::Available { value: corr } => {
            for (r, row_sym) in corr.labels.iter().enumerate() {
                for (c, col_sym) in corr.labels.iter().enumerate() {
                    let cell = &corr.matrix[r][c];
                    let (correlation, correlation_display, status) = match cell {
                        SeriesValueStatus::Available { value } if value.is_finite() => {
                            let clamped = round_2(value.clamp(-1.0, 1.0));
                            (
                                Some(clamped),
                                Some(format!("{clamped:.2}")),
                                QuantMetricStatus::Ok,
                            )
                        }
                        SeriesValueStatus::Available { .. }
                        | SeriesValueStatus::Unavailable { .. } => {
                            (None, None, QuantMetricStatus::Unavailable)
                        }
                        SeriesValueStatus::InsufficientData { .. } => {
                            (None, None, QuantMetricStatus::InsufficientData)
                        }
                    };
                    correlation_matrix.push(MarketCompareCorrelationCell {
                        row_symbol: row_sym.clone(),
                        col_symbol: col_sym.clone(),
                        correlation,
                        correlation_display,
                        status,
                    });
                }
            }
        }
        SeriesValueStatus::InsufficientData { .. } => {
            for row_sym in &symbols {
                for col_sym in &symbols {
                    correlation_matrix.push(MarketCompareCorrelationCell {
                        row_symbol: row_sym.clone(),
                        col_symbol: col_sym.clone(),
                        correlation: None,
                        correlation_display: None,
                        status: QuantMetricStatus::InsufficientData,
                    });
                }
            }
        }
        SeriesValueStatus::Unavailable { .. } => {
            for row_sym in &symbols {
                for col_sym in &symbols {
                    correlation_matrix.push(MarketCompareCorrelationCell {
                        row_symbol: row_sym.clone(),
                        col_symbol: col_sym.clone(),
                        correlation: None,
                        correlation_display: None,
                        status: QuantMetricStatus::Unavailable,
                    });
                }
            }
        }
    }

    let summary_status = match comparison.status {
        SeriesSummaryStatus::Available { .. } if any_metric_ok => QuantMetricStatus::Ok,
        SeriesSummaryStatus::Available { .. } if any_metric_insufficient => {
            QuantMetricStatus::InsufficientData
        }
        SeriesSummaryStatus::InsufficientData { .. } => QuantMetricStatus::InsufficientData,
        _ => QuantMetricStatus::Unavailable,
    };

    MarketCompareResponse {
        mode: mode.to_owned(),
        symbols,
        range: range.to_owned(),
        base_index: 100,
        aligned_sessions: comparison.aligned_dates,
        omitted_sessions_count: comparison.omitted_sessions_count,
        series,
        risk_summary: MarketCompareRiskSummary {
            status: summary_status,
            benchmark_symbol: comparison.benchmark_symbol,
            risk_free_rate_pct: Some(DEFAULT_RISK_FREE_RATE_PCT),
            metrics,
            correlation_matrix,
        },
        formula_id: comparison.formula_id,
        currency: comparison.currency,
        price_return_disclaimer: PRICE_RETURN_DISCLAIMER_TEXT.to_owned(),
        source_attributions: attributions,
        as_of: as_of.to_owned(),
    }
}

// ============================================================================
// Deterministic synthetic fixtures (zero outbound network)
// ============================================================================

fn synthetic_symbol_name(symbol: &str) -> Option<String> {
    match symbol {
        "NVDA" => Some("NVIDIA Corp.".to_owned()),
        "AMD" => Some("Advanced Micro Devices Inc.".to_owned()),
        "AAPL" => Some("Apple Inc.".to_owned()),
        "MSFT" => Some("Microsoft Corp.".to_owned()),
        "SPY" => Some("SPDR S&P 500 ETF".to_owned()),
        "QQQ" => Some("Invesco QQQ Trust".to_owned()),
        "TSM" => Some("TSMC ADR".to_owned()),
        "AMZN" => Some("Amazon.com Inc.".to_owned()),
        "GOOGL" => Some("Alphabet Inc.".to_owned()),
        "META" => Some("Meta Platforms Inc.".to_owned()),
        _ => None,
    }
}

fn synthetic_session_dates(range: &str) -> Vec<String> {
    let count = match range {
        "1mo" => 22usize,
        "3mo" => 63usize,
        "6mo" => 126usize,
        "1y" => 252usize,
        _ => 63usize,
    };
    let end = NaiveDate::from_ymd_opt(2026, 12, 31).expect("valid fixed synthetic date");
    let mut dates_rev = Vec::with_capacity(count);
    let mut cursor = end;
    while dates_rev.len() < count {
        let wd = cursor.format("%u").to_string();
        if wd != "6" && wd != "7" {
            dates_rev.push(cursor.format("%Y-%m-%d").to_string());
        }
        cursor -= Duration::days(1);
    }
    dates_rev.reverse();
    dates_rev
}

fn fnv1a_hash(input: &str) -> u64 {
    let mut hash: u64 = 14695981039346656037;
    for b in input.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(1099511628211);
    }
    hash
}

fn synthetic_compare_input(symbol: &str, dates: &[String]) -> CompareSymbolInput {
    let seed = fnv1a_hash(symbol);
    let base_price = match symbol {
        "NVDA" => 134.0,
        "AMD" => 120.0,
        "AAPL" => 225.0,
        "MSFT" => 440.0,
        "SPY" => 585.0,
        "QQQ" => 505.0,
        "TSM" => 190.0,
        "AMZN" => 208.0,
        _ => 50.0 + ((seed % 25_000) as f64) / 100.0,
    };
    let mut price = base_price;
    let mut closes = Vec::with_capacity(dates.len());
    for (idx, date) in dates.iter().enumerate() {
        let step_hash = fnv1a_hash(&format!("{symbol}:{date}"));
        let drift_bps = ((seed % 7) as i64) - 2; // slight deterministic drift
        let wave_bps = ((step_hash % 361) as i64) - 180; // -1.80%..+1.80%
        if idx > 0 {
            let ret = (drift_bps + wave_bps) as f64 / 10_000.0;
            price = (price * (1.0 + ret)).max(1.0);
        }
        let rounded = round_2(price);
        closes.push(ClosePoint::new(date, rounded).expect("valid synthetic close"));
    }
    CompareSymbolInput::new(symbol, synthetic_symbol_name(symbol), "USD", closes)
}

fn build_synthetic_compare(
    symbols: &[String],
    range: &str,
) -> Result<MarketCompareResponse, Response> {
    let dates = synthetic_session_dates(range);
    let inputs: Vec<CompareSymbolInput> = symbols
        .iter()
        .map(|s| synthetic_compare_input(s, &dates))
        .collect();
    let comparison = compare_normalized_base_100(
        &inputs,
        DEFAULT_RISK_FREE_RATE_ANNUAL,
        TRADING_DAYS_PER_YEAR,
        None,
    )
    .map_err(|_| ProblemDetails::internal(MARKET_COMPARE_PATH).into_response())?;

    Ok(map_normalized_comparison(
        comparison,
        "synthetic",
        range,
        vec![QuantSourceAttribution {
            provider_id: "market_quotes".to_owned(),
            license_class: "open_reference".to_owned(),
            redistribution_allowed: true,
            attribution_text: "Synthetic fixture tape for offline reproducible comparison."
                .to_owned(),
            source_url: Some("https://example.test/synthetic/market-compare".to_owned()),
            observed_at: SYNTHETIC_AS_OF_RFC3339.to_owned(),
        }],
        SYNTHETIC_AS_OF_RFC3339,
    ))
}

fn build_yield_snapshot(
    label: &str,
    as_of_date: Option<String>,
    points: &[YieldPoint],
) -> YieldCurveSnapshot {
    let tenors = points
        .iter()
        .map(|p| YieldCurveTenor {
            tenor_label: p.tenor.clone(),
            maturity_months: p.tenor_months,
            yield_pct: Some(round_2(p.yield_pct)),
            yield_display: format!("{:.2}%", round_2(p.yield_pct)),
            status: QuantMetricStatus::Ok,
        })
        .collect();
    YieldCurveSnapshot {
        label: label.to_owned(),
        as_of_date,
        tenors,
    }
}

fn build_breakeven_rows(
    nominal: &[YieldPoint],
    tips: &[YieldPoint],
) -> Result<(String, Vec<BreakevenTenorPoint>), Response> {
    let curve = compute_treasury_breakevens(nominal, tips)
        .map_err(|_| ProblemDetails::internal(MACRO_YIELD_CURVE_PATH).into_response())?;
    let rows = curve
        .points
        .into_iter()
        .map(|pt| match pt.breakeven_pct {
            SeriesValueStatus::Available { value } if value.is_finite() => {
                let rounded = round_2(value);
                BreakevenTenorPoint {
                    tenor_label: pt.tenor,
                    maturity_months: pt.tenor_months,
                    nominal_pct: pt.nominal_yield_pct.map(round_2),
                    tips_real_pct: pt.tips_yield_pct.map(round_2),
                    breakeven_pct: Some(rounded),
                    breakeven_display: format!("{rounded:.2}%"),
                    status: BreakevenStatus::Ok,
                }
            }
            _ => BreakevenTenorPoint {
                tenor_label: pt.tenor,
                maturity_months: pt.tenor_months,
                nominal_pct: pt.nominal_yield_pct.map(round_2),
                tips_real_pct: pt.tips_yield_pct.map(round_2),
                breakeven_pct: None,
                breakeven_display: "Unavailable".to_owned(),
                status: BreakevenStatus::Unavailable,
            },
        })
        .collect();
    Ok((curve.formula_id, rows))
}

fn build_synthetic_yield_curve(
    requested_as_of: Option<NaiveDate>,
) -> Result<YieldCurveResponse, Response> {
    let base_date = requested_as_of.unwrap_or_else(|| {
        NaiveDate::parse_from_str(SYNTHETIC_AS_OF_DATE, "%Y-%m-%d")
            .expect("valid synthetic base date")
    });
    let today_date = base_date.format("%Y-%m-%d").to_string();
    let one_m_date = (base_date - Duration::days(30))
        .format("%Y-%m-%d")
        .to_string();
    let one_y_date = (base_date - Duration::days(365))
        .format("%Y-%m-%d")
        .to_string();
    let as_of_rfc3339 = format!("{today_date}T22:00:00Z");
    let prev_month_ym = |year: i32, month: u32| -> (i32, u32) {
        if month == 1 {
            (year - 1, 12)
        } else {
            (year, month - 1)
        }
    };
    let (release_year, release_month) = if base_date.day() >= 10 {
        (base_date.year(), base_date.month())
    } else {
        prev_month_ym(base_date.year(), base_date.month())
    };
    let (period_year, period_month) = prev_month_ym(release_year, release_month);
    let prior_month_label = NaiveDate::from_ymd_opt(period_year, period_month, 1)
        .expect("valid period month date")
        .format("%b %Y")
        .to_string();
    let cpi_released_at = format!("{release_year:04}-{release_month:02}-10T13:30:00Z");
    let unrate_released_at = format!("{release_year:04}-{release_month:02}-04T13:30:00Z");

    let nominal_today = vec![
        YieldPoint::new("2Y", 24, 4.24).unwrap(),
        YieldPoint::new("5Y", 60, 4.38).unwrap(),
        YieldPoint::new("10Y", 120, 4.57).unwrap(),
        YieldPoint::new("30Y", 360, 4.78).unwrap(),
    ];
    let nominal_1m = vec![
        YieldPoint::new("2Y", 24, 4.18).unwrap(),
        YieldPoint::new("5Y", 60, 4.29).unwrap(),
        YieldPoint::new("10Y", 120, 4.42).unwrap(),
        YieldPoint::new("30Y", 360, 4.65).unwrap(),
    ];
    let nominal_1y = vec![
        YieldPoint::new("2Y", 24, 4.25).unwrap(),
        YieldPoint::new("5Y", 60, 4.02).unwrap(),
        YieldPoint::new("10Y", 120, 3.98).unwrap(),
        YieldPoint::new("30Y", 360, 4.21).unwrap(),
    ];
    // Intentionally omit 2Y so breakeven emits explicit `unavailable` with zero interpolation.
    let tips_real = vec![
        YieldPoint::new("5Y", 60, 2.04).unwrap(),
        YieldPoint::new("10Y", 120, 2.21).unwrap(),
        YieldPoint::new("30Y", 360, 2.40).unwrap(),
    ];

    let (formula_id, breakeven_inflation) = build_breakeven_rows(&nominal_today, &tips_real)?;

    Ok(YieldCurveResponse {
        mode: "synthetic".to_owned(),
        as_of: as_of_rfc3339.clone(),
        nominal_today: build_yield_snapshot("Today", Some(today_date.clone()), &nominal_today),
        nominal_1m_ago: build_yield_snapshot("1M Ago", Some(one_m_date), &nominal_1m),
        nominal_1y_ago: build_yield_snapshot("1Y Ago", Some(one_y_date), &nominal_1y),
        tips_real: build_yield_snapshot("TIPS Real", Some(today_date), &tips_real),
        breakeven_inflation,
        recent_macro_prints: vec![
            MacroPrintItem {
                series_id: "CPIAUCSL".to_owned(),
                label: "CPI All Items (YoY)".to_owned(),
                value_display: "2.7%".to_owned(),
                delta_display: Some("+0.1 pp".to_owned()),
                period_label: prior_month_label.clone(),
                released_at: cpi_released_at,
                source_name: "FRED / BLS (Synthetic fixture)".to_owned(),
                status: QuantMetricStatus::Ok,
            },
            MacroPrintItem {
                series_id: "UNRATE".to_owned(),
                label: "Unemployment Rate".to_owned(),
                value_display: "4.1%".to_owned(),
                delta_display: Some("0.0 pp".to_owned()),
                period_label: prior_month_label,
                released_at: unrate_released_at,
                source_name: "FRED / BLS (Synthetic fixture)".to_owned(),
                status: QuantMetricStatus::Ok,
            },
        ],
        formula_id,
        source_attributions: vec![QuantSourceAttribution {
            provider_id: "fred_macro".to_owned(),
            license_class: "open_government".to_owned(),
            redistribution_allowed: true,
            attribution_text: "Public-domain U.S. Treasury and FRED benchmark fixture series."
                .to_owned(),
            source_url: Some("https://fred.stlouisfed.org/".to_owned()),
            observed_at: as_of_rfc3339,
        }],
    })
}

// ============================================================================
// Live bounded fetchers (with *_with_base testability)
// ============================================================================

fn parse_yahoo_compare_input(
    symbol: &str,
    body: &str,
    fetched: DateTime<Utc>,
) -> Option<CompareSymbolInput> {
    serde_json::from_str::<StrictNoDuplicateKeys>(body).ok()?;
    let data: Value = serde_json::from_str(body).ok()?;
    let chart = &data["chart"];
    let result = chart["result"].as_array()?;
    let [series] = result.as_slice() else {
        return None;
    };
    let meta = &series["meta"];
    if !chart.get("error")?.is_null() {
        return None;
    }
    let meta_symbol = meta["symbol"].as_str()?;
    if meta_symbol != symbol {
        return None;
    }
    let currency = meta["currency"].as_str()?.to_ascii_uppercase();
    if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase()) {
        return None;
    }
    let offset = meta["gmtoffset"].as_i64().unwrap_or(0);
    if !(-43200..=50400).contains(&offset) {
        return None;
    }
    let name = meta["shortName"]
        .as_str()
        .or_else(|| meta["longName"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(120).collect::<String>());
    let times = series["timestamp"].as_array()?;
    let raw_closes = series["indicators"]["quote"][0]["close"].as_array()?;
    if times.is_empty() || times.len() > 370 || times.len() != raw_closes.len() {
        return None;
    }

    let mut closes = Vec::with_capacity(times.len());
    let mut prev_date: Option<NaiveDate> = None;
    for (idx, ts_val) in times.iter().enumerate() {
        let seconds = ts_val.as_i64()?;
        if seconds < 0 || seconds > fetched.timestamp() + 86_400 {
            return None;
        }
        let date = DateTime::from_timestamp(seconds.checked_add(offset)?, 0)?.date_naive();
        if prev_date >= Some(date) {
            return None;
        }
        prev_date = Some(date);
        let close_val = &raw_closes[idx];
        if close_val.is_null() {
            continue;
        }
        let close_num = close_val.as_f64()?;
        if !close_num.is_finite() || close_num <= 0.0 || close_num >= 1e12 {
            return None;
        }
        let date_str = date.format("%Y-%m-%d").to_string();
        closes.push(ClosePoint::new(date_str, close_num).ok()?);
    }
    if closes.is_empty() {
        return None;
    }
    Some(CompareSymbolInput::new(symbol, name, currency, closes))
}

/// Fetches daily OHLCV bars for a single symbol in Live mode for `price_technicals` snapshots.
pub(crate) async fn fetch_live_ohlcv_bars(
    base_url: Option<&str>,
    symbol: &str,
    range: &str,
    fetched: DateTime<Utc>,
    instance: &str,
) -> Result<(String, Vec<terminalq_finance::technicals::OhlcvBar>), Response> {
    let unavailable = || ProblemDetails::unavailable(instance).into_response();
    let body = if let Some(base) = base_url {
        let http =
            BoundedHttpClient::new(HttpClientConfig::default()).map_err(|_| unavailable())?;
        let url = format!(
            "{}/{symbol}?interval=1d&range={range}",
            base.trim_end_matches('/')
        );
        let req = ReadOnlyRequest::get(&url).with_header("Accept", "application/json");
        http.execute(&req).await.map_err(|_| unavailable())?.body
    } else {
        let policy = BotEgressPolicy::allowlist(["query1.finance.yahoo.com"]);
        let url = market_chart_url(symbol, range);
        let (_, body) = fetch_market_chart(&url, &policy)
            .await
            .map_err(|_| unavailable())?;
        body
    };
    parse_yahoo_ohlcv_bars(symbol, &body, fetched).ok_or_else(unavailable)
}

fn parse_yahoo_ohlcv_bars(
    symbol: &str,
    body: &str,
    fetched: DateTime<Utc>,
) -> Option<(String, Vec<terminalq_finance::technicals::OhlcvBar>)> {
    serde_json::from_str::<StrictNoDuplicateKeys>(body).ok()?;
    let data: Value = serde_json::from_str(body).ok()?;
    let chart = &data["chart"];
    let result = chart["result"].as_array()?;
    let [series] = result.as_slice() else {
        return None;
    };
    if !chart.get("error")?.is_null() {
        return None;
    }
    let meta = &series["meta"];
    if meta["symbol"].as_str()? != symbol {
        return None;
    }
    let currency = meta["currency"].as_str()?.to_ascii_uppercase();
    if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase()) {
        return None;
    }
    let offset = meta["gmtoffset"].as_i64().unwrap_or(0);
    if !(-43200..=50400).contains(&offset) {
        return None;
    }
    let times = series["timestamp"].as_array()?;
    let quote = &series["indicators"]["quote"][0];
    let opens = quote["open"].as_array()?;
    let highs = quote["high"].as_array()?;
    let lows = quote["low"].as_array()?;
    let closes = quote["close"].as_array()?;
    let volumes = quote["volume"].as_array();
    if times.is_empty()
        || times.len() > 370
        || times.len() != opens.len()
        || times.len() != highs.len()
        || times.len() != lows.len()
        || times.len() != closes.len()
    {
        return None;
    }
    let mut bars = Vec::with_capacity(times.len());
    let mut prev_date: Option<NaiveDate> = None;
    for (idx, ts_val) in times.iter().enumerate() {
        let seconds = ts_val.as_i64()?;
        if seconds < 0 || seconds > fetched.timestamp() + 86_400 {
            return None;
        }
        let date = DateTime::from_timestamp(seconds.checked_add(offset)?, 0)?.date_naive();
        if prev_date >= Some(date) {
            return None;
        }
        prev_date = Some(date);
        if closes[idx].is_null()
            || opens[idx].is_null()
            || highs[idx].is_null()
            || lows[idx].is_null()
        {
            continue;
        }
        let open = opens[idx].as_f64()?;
        let high = highs[idx].as_f64()?;
        let low = lows[idx].as_f64()?;
        let close = closes[idx].as_f64()?;
        let volume = volumes
            .and_then(|v| v.get(idx))
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite() && *v >= 0.0);
        if let Ok(bar) = terminalq_finance::technicals::OhlcvBar::new(
            date.format("%Y-%m-%d").to_string(),
            open,
            high,
            low,
            close,
            volume,
        ) {
            bars.push(bar);
        }
    }
    if bars.is_empty() {
        return None;
    }
    Some((currency, bars))
}

async fn fetch_compare_with_base(
    base_url: Option<&str>,
    symbols: &[String],
    range: &str,
    now: DateTime<Utc>,
) -> Result<MarketCompareResponse, Response> {
    let unavailable = || ProblemDetails::unavailable(MARKET_COMPARE_PATH).into_response();
    let mut inputs = Vec::with_capacity(symbols.len());

    let base_client = match base_url {
        Some(base) => Some((
            base,
            BoundedHttpClient::new(HttpClientConfig::default()).map_err(|_| unavailable())?,
        )),
        None => None,
    };

    for symbol in symbols {
        let body = if let Some((base, ref http)) = base_client {
            let url = format!(
                "{}/{symbol}?interval=1d&range={range}",
                base.trim_end_matches('/')
            );
            let req = ReadOnlyRequest::get(&url).with_header("Accept", "application/json");
            let resp = http.execute(&req).await.map_err(|_| unavailable())?;
            resp.body
        } else {
            let policy = BotEgressPolicy::allowlist(["query1.finance.yahoo.com"]);
            let url = market_chart_url(symbol, range);
            let (_, body) = fetch_market_chart(&url, &policy)
                .await
                .map_err(|_| unavailable())?;
            body
        };
        let input = parse_yahoo_compare_input(symbol, &body, now).ok_or_else(unavailable)?;
        inputs.push(input);
    }

    // Fail closed with 400 if compared symbols have mismatched currencies.
    if let Some(first_ccy) = inputs.first().map(|i| i.currency.as_str()) {
        if inputs.iter().any(|i| i.currency != first_ccy) {
            return Err(validation(
                MARKET_COMPARE_PATH,
                "symbols",
                "currency_mismatch",
                "All compared symbols must share the same trading currency.",
            ));
        }
    }

    let comparison = compare_normalized_base_100(
        &inputs,
        DEFAULT_RISK_FREE_RATE_ANNUAL,
        TRADING_DAYS_PER_YEAR,
        None,
    )
    .map_err(|_| unavailable())?;

    let observed_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let source_url = base_url.unwrap_or(DEFAULT_YAHOO_CHART_BASE).to_owned();
    Ok(map_normalized_comparison(
        comparison,
        "live",
        range,
        vec![QuantSourceAttribution {
            provider_id: "market_quotes".to_owned(),
            license_class: "open_reference".to_owned(),
            redistribution_allowed: false,
            attribution_text: "Delayed daily market close quotes aligned on shared sessions."
                .to_owned(),
            source_url: Some(source_url),
            observed_at: observed_at.clone(),
        }],
        &observed_at,
    ))
}

fn nominal_curve_to_points(curve: &NominalParCurve) -> Vec<YieldPoint> {
    let candidates = [
        ("1M", 1, curve.m1),
        ("2M", 2, curve.m2),
        ("3M", 3, curve.m3),
        ("6M", 6, curve.m6),
        ("1Y", 12, curve.y1),
        ("2Y", 24, curve.y2),
        ("3Y", 36, curve.y3),
        ("5Y", 60, curve.y5),
        ("7Y", 84, curve.y7),
        ("10Y", 120, curve.y10),
        ("20Y", 240, curve.y20),
        ("30Y", 360, curve.y30),
    ];
    candidates
        .into_iter()
        .filter_map(|(label, months, opt)| opt.and_then(|v| YieldPoint::new(label, months, v).ok()))
        .collect()
}

fn tips_curve_to_points(curve: &TipsRealCurve) -> Vec<YieldPoint> {
    let candidates = [
        ("5Y", 60, curve.y5),
        ("7Y", 84, curve.y7),
        ("10Y", 120, curve.y10),
        ("20Y", 240, curve.y20),
        ("30Y", 360, curve.y30),
    ];
    candidates
        .into_iter()
        .filter_map(|(label, months, opt)| opt.and_then(|v| YieldPoint::new(label, months, v).ok()))
        .collect()
}

fn latest_nominal_on_or_before(
    curves: &[NominalParCurve],
    target: NaiveDate,
) -> Option<&NominalParCurve> {
    let target_str = target.format("%Y-%m-%d").to_string();
    curves
        .iter()
        .filter(|c| c.has_any_rate() && c.date.as_str() <= target_str.as_str())
        .max_by(|a, b| a.date.cmp(&b.date))
}

fn latest_tips_on_or_before(curves: &[TipsRealCurve], target: NaiveDate) -> Option<&TipsRealCurve> {
    let target_str = target.format("%Y-%m-%d").to_string();
    curves
        .iter()
        .filter(|c| c.has_any_rate() && c.date.as_str() <= target_str.as_str())
        .max_by(|a, b| a.date.cmp(&b.date))
}

async fn fetch_treasury_year_xml(
    http: &BoundedHttpClient,
    base_url: &str,
    kind: TreasuryCurveKind,
    year: i32,
) -> Result<String, Response> {
    let url = format!(
        "{}?data={}&field_tdr_date_value={year}",
        base_url.trim_end_matches('/'),
        kind.feed_data_param()
    );
    let req = ReadOnlyRequest::get(&url).with_header("Accept", "application/xml, text/xml");
    let resp = http
        .execute(&req)
        .await
        .map_err(|_| ProblemDetails::unavailable(MACRO_YIELD_CURVE_PATH).into_response())?;
    Ok(resp.body)
}

async fn fetch_yield_curve_with_base(
    base_url: &str,
    requested_as_of: Option<NaiveDate>,
    now: DateTime<Utc>,
) -> Result<YieldCurveResponse, Response> {
    let unavailable = || ProblemDetails::unavailable(MACRO_YIELD_CURVE_PATH).into_response();
    let http = BoundedHttpClient::new(HttpClientConfig::default()).map_err(|_| unavailable())?;
    let target_date = requested_as_of.unwrap_or_else(|| now.date_naive());
    let year = target_date.year();
    let prev_year = year - 1;

    let nom_curr_xml =
        fetch_treasury_year_xml(&http, base_url, TreasuryCurveKind::NominalPar, year).await?;
    let mut nominal_curves =
        parse_treasury_nominal_xml(&nom_curr_xml).map_err(|_| unavailable())?;
    if let Ok(nom_prev_xml) =
        fetch_treasury_year_xml(&http, base_url, TreasuryCurveKind::NominalPar, prev_year).await
    {
        if let Ok(mut prev_curves) = parse_treasury_nominal_xml(&nom_prev_xml) {
            nominal_curves.append(&mut prev_curves);
        }
    }

    let tips_curr_xml =
        fetch_treasury_year_xml(&http, base_url, TreasuryCurveKind::TipsReal, year).await?;
    let mut tips_curves = parse_treasury_tips_xml(&tips_curr_xml).map_err(|_| unavailable())?;
    if latest_tips_on_or_before(&tips_curves, target_date).is_none() {
        if let Ok(tips_prev_xml) =
            fetch_treasury_year_xml(&http, base_url, TreasuryCurveKind::TipsReal, prev_year).await
        {
            if let Ok(mut prev_curves) = parse_treasury_tips_xml(&tips_prev_xml) {
                tips_curves.append(&mut prev_curves);
            }
        }
    }

    let today_curve =
        latest_nominal_on_or_before(&nominal_curves, target_date).ok_or_else(unavailable)?;
    let one_m_target = target_date - Duration::days(30);
    let one_y_target = target_date - Duration::days(365);

    let today_points = nominal_curve_to_points(today_curve);
    let (m1_date, m1_points) = match latest_nominal_on_or_before(&nominal_curves, one_m_target) {
        Some(c) => (Some(c.date.clone()), nominal_curve_to_points(c)),
        None => (None, Vec::new()),
    };
    let (y1_date, y1_points) = match latest_nominal_on_or_before(&nominal_curves, one_y_target) {
        Some(c) => (Some(c.date.clone()), nominal_curve_to_points(c)),
        None => (None, Vec::new()),
    };
    let (tips_date, tips_points) = match latest_tips_on_or_before(&tips_curves, target_date) {
        Some(c) => (Some(c.date.clone()), tips_curve_to_points(c)),
        None => (None, Vec::new()),
    };

    let (formula_id, breakeven_inflation) = build_breakeven_rows(&today_points, &tips_points)?;
    let observed_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);

    Ok(YieldCurveResponse {
        mode: "live".to_owned(),
        as_of: observed_at.clone(),
        nominal_today: build_yield_snapshot("Today", Some(today_curve.date.clone()), &today_points),
        nominal_1m_ago: build_yield_snapshot("1M Ago", m1_date, &m1_points),
        nominal_1y_ago: build_yield_snapshot("1Y Ago", y1_date, &y1_points),
        tips_real: build_yield_snapshot("TIPS Real", tips_date, &tips_points),
        breakeven_inflation,
        recent_macro_prints: Vec::new(),
        formula_id,
        source_attributions: vec![QuantSourceAttribution {
            provider_id: "us_treasury".to_owned(),
            license_class: TREASURY_LICENSE_CLASS.to_owned(),
            redistribution_allowed: true,
            attribution_text: TREASURY_ATTRIBUTION_TEXT.to_owned(),
            source_url: Some(base_url.to_owned()),
            observed_at,
        }],
    })
}

// ============================================================================
// HTTP Handlers
// ============================================================================

pub(crate) async fn compute_compare_payload(
    state: &MarketCompareRoutesState,
    symbols: &[String],
    range: &str,
) -> Result<MarketCompareResponse, Response> {
    match state.mode {
        Mode::Synthetic => build_synthetic_compare(symbols, range),
        Mode::Live => {
            let now: DateTime<Utc> = std::time::SystemTime::now().into();
            fetch_compare_with_base(state.market_chart_base_url.as_deref(), symbols, range, now)
                .await
        }
    }
}

pub(crate) async fn compute_yield_curve_payload(
    state: &MarketCompareRoutesState,
    as_of: Option<NaiveDate>,
) -> Result<YieldCurveResponse, Response> {
    match state.mode {
        Mode::Synthetic => build_synthetic_yield_curve(as_of),
        Mode::Live => {
            let now: DateTime<Utc> = std::time::SystemTime::now().into();
            let base = state
                .treasury_xml_base_url
                .as_deref()
                .unwrap_or(TREASURY_XML_BASE_URL);
            fetch_yield_curve_with_base(base, as_of, now).await
        }
    }
}

async fn get_market_compare(
    State(state): State<MarketCompareRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    query_result: Result<Query<MarketCompareQuery>, QueryRejection>,
) -> Result<Response, Response> {
    if caller.session.principal.kind != "human" {
        return Err(
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, MARKET_COMPARE_PATH)
                .into_response(),
        );
    }
    let Query(query) = query_result.map_err(|_| {
        validation(
            MARKET_COMPARE_PATH,
            "query",
            "invalid_query",
            "Invalid query parameters for market comparison request.",
        )
    })?;
    let symbols = parse_compare_symbols(query.symbols.as_deref())?;
    let range = parse_compare_range(query.range.as_deref())?;

    let payload = compute_compare_payload(&state, &symbols, &range).await?;
    Ok(json_response(StatusCode::OK, payload))
}

async fn get_yield_curve(
    State(state): State<MarketCompareRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    query_result: Result<Query<YieldCurveQuery>, QueryRejection>,
) -> Result<Response, Response> {
    if caller.session.principal.kind != "human" {
        return Err(
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, MACRO_YIELD_CURVE_PATH)
                .into_response(),
        );
    }
    let Query(query) = query_result.map_err(|_| {
        validation(
            MACRO_YIELD_CURVE_PATH,
            "query",
            "invalid_query",
            "Invalid query parameters for yield curve request.",
        )
    })?;
    let as_of = match query.as_of.as_deref() {
        Some(raw) => Some(parse_strict_iso_date(raw, MACRO_YIELD_CURVE_PATH)?),
        None => None,
    };

    let payload = compute_yield_curve_payload(&state, as_of).await?;
    Ok(json_response(StatusCode::OK, payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn test_auth(mode: Mode) -> (AuthState, String) {
        let (auth, secret) = AuthState::generate_for_launcher(mode).expect("auth");
        let established = auth
            .exchange(secret.expose_for_launcher())
            .expect("exchange");
        (auth, format!("tq_session={}", established.credential))
    }

    async fn send_get(
        router: Router,
        uri: &str,
        cookie: &str,
    ) -> (StatusCode, Option<String>, Vec<u8>) {
        let req = Request::builder()
            .method("GET")
            .uri(uri)
            .header("Host", "127.0.0.1:7313")
            .header("Cookie", cookie)
            .body(Body::empty())
            .unwrap();
        let resp = router.oneshot(req).await.unwrap();
        let status = resp.status();
        let cc = resp
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        let bytes = resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        (status, cc, bytes)
    }

    #[tokio::test]
    async fn synthetic_compare_is_byte_for_byte_deterministic_with_no_store() {
        let (auth, cookie) = test_auth(Mode::Synthetic);
        let app = router(MarketCompareRoutesState::new(auth, Mode::Synthetic));

        let (s1, cc1, b1) = send_get(
            app.clone(),
            "/api/v1/market/compare?symbols=NVDA,AMD&range=3mo",
            &cookie,
        )
        .await;
        let (s2, cc2, b2) = send_get(
            app,
            "/api/v1/market/compare?symbols=NVDA,AMD&range=3mo",
            &cookie,
        )
        .await;

        assert_eq!(s1, StatusCode::OK);
        assert_eq!(s2, StatusCode::OK);
        assert_eq!(cc1.as_deref(), Some("no-store"));
        assert_eq!(cc2.as_deref(), Some("no-store"));
        assert_eq!(
            b1, b2,
            "synthetic compare must be byte-for-byte deterministic"
        );

        let parsed: MarketCompareResponse = serde_json::from_slice(&b1).unwrap();
        assert_eq!(parsed.mode, "synthetic");
        assert_eq!(parsed.symbols, vec!["NVDA", "AMD"]);
        assert_eq!(parsed.base_index, 100);
        assert_eq!(parsed.series.len(), 2);
        assert_eq!(parsed.series[0].points[0].normalized_index, 100.0);
        assert_eq!(parsed.series[1].points[0].normalized_index, 100.0);
        assert_eq!(parsed.source_attributions.len(), 1);
    }

    #[tokio::test]
    async fn compare_rejects_invalid_symbols_count_duplicates_and_range() {
        let (auth, cookie) = test_auth(Mode::Synthetic);
        let app = router(MarketCompareRoutesState::new(auth, Mode::Synthetic));

        for uri in [
            "/api/v1/market/compare?range=3mo",
            "/api/v1/market/compare?symbols=NVDA&range=3mo",
            "/api/v1/market/compare?symbols=NVDA,AMD,MSFT,AAPL,SPY,QQQ&range=3mo",
            "/api/v1/market/compare?symbols=NVDA,NVDA&range=3mo",
            "/api/v1/market/compare?symbols=nvda,AMD&range=3mo",
            "/api/v1/market/compare?symbols=NVDA,BAD$SYM&range=3mo",
            "/api/v1/market/compare?symbols=NVDA,AMD&range=5y",
        ] {
            let (status, cc, body) = send_get(app.clone(), uri, &cookie).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "expected 400 for {uri}");
            assert_eq!(cc.as_deref(), Some("no-store"));
            let json: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["code"], "validation_error");
        }
    }

    #[tokio::test]
    async fn synthetic_yield_curve_reports_unmatched_tenor_unavailable_without_interpolation() {
        let (auth, cookie) = test_auth(Mode::Synthetic);
        let app = router(MarketCompareRoutesState::new(auth, Mode::Synthetic));

        let (status, cc, body) = send_get(app.clone(), "/api/v1/macro/yield-curve", &cookie).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cc.as_deref(), Some("no-store"));

        let parsed: YieldCurveResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed.mode, "synthetic");
        let two_year = parsed
            .breakeven_inflation
            .iter()
            .find(|p| p.tenor_label == "2Y")
            .expect("2Y breakeven row");
        assert_eq!(two_year.status, BreakevenStatus::Unavailable);
        assert_eq!(two_year.breakeven_pct, None);
        assert_eq!(two_year.tips_real_pct, None);
        assert_eq!(two_year.breakeven_display, "Unavailable");

        let ten_year = parsed
            .breakeven_inflation
            .iter()
            .find(|p| p.tenor_label == "10Y")
            .expect("10Y breakeven row");
        assert_eq!(ten_year.status, BreakevenStatus::Ok);
        assert_eq!(ten_year.breakeven_pct, Some(2.36));

        let (bad_status, _, _) =
            send_get(app, "/api/v1/macro/yield-curve?as_of=2026-13-45", &cookie).await;
        assert_eq!(bad_status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn live_compare_fails_closed_when_upstream_unreachable() {
        let (auth, cookie) = test_auth(Mode::Live);
        let app = router(
            MarketCompareRoutesState::new(auth, Mode::Live)
                .with_market_chart_base_url("http://127.0.0.1:1"),
        );

        let (status, cc, _) = send_get(
            app,
            "/api/v1/market/compare?symbols=NVDA,AMD&range=3mo",
            &cookie,
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(cc.as_deref(), Some("no-store"));
    }

    #[tokio::test]
    async fn live_compare_and_yield_curve_with_base_work_against_loopback_fixture() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let (ctype, body) = if req_str.contains("NVDA") {
                    (
                        "application/json",
                        r#"{"chart":{"result":[{"meta":{"symbol":"NVDA","currency":"USD","gmtoffset":0,"shortName":"NVIDIA"},"timestamp":[1766966400,1767052800,1767139200],"indicators":{"quote":[{"close":[100.0,105.0,110.0]}]}}],"error":null}}"#.to_owned(),
                    )
                } else if req_str.contains("AMD") {
                    (
                        "application/json",
                        r#"{"chart":{"result":[{"meta":{"symbol":"AMD","currency":"USD","gmtoffset":0,"shortName":"AMD"},"timestamp":[1766966400,1767052800,1767139200],"indicators":{"quote":[{"close":[200.0,198.0,210.0]}]}}],"error":null}}"#.to_owned(),
                    )
                } else if req_str.contains("daily_treasury_real_yield_curve") {
                    (
                        "application/xml",
                        r#"<feed><entry><content><properties><NEW_DATE>2026-12-30T00:00:00</NEW_DATE><TC_5YEAR>2.00</TC_5YEAR><TC_10YEAR>2.20</TC_10YEAR></properties></content></entry></feed>"#.to_owned(),
                    )
                } else {
                    (
                        "application/xml",
                        r#"<feed><entry><content><properties><NEW_DATE>2026-12-30T00:00:00</NEW_DATE><BC_2YEAR>4.10</BC_2YEAR><BC_5YEAR>4.30</BC_5YEAR><BC_10YEAR>4.55</BC_10YEAR></properties></content></entry></feed>"#.to_owned(),
                    )
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let (auth, cookie) = test_auth(Mode::Live);
        let app = router(
            MarketCompareRoutesState::new(auth, Mode::Live)
                .with_market_chart_base_url(format!("http://{addr}/chart"))
                .with_treasury_xml_base_url(format!("http://{addr}/xml")),
        );

        let (cs, ccc, cbody) = send_get(
            app.clone(),
            "/api/v1/market/compare?symbols=NVDA,AMD&range=1mo",
            &cookie,
        )
        .await;
        assert_eq!(cs, StatusCode::OK);
        assert_eq!(ccc.as_deref(), Some("no-store"));
        let cmp: MarketCompareResponse = serde_json::from_slice(&cbody).unwrap();
        assert_eq!(cmp.mode, "live");
        assert_eq!(cmp.aligned_sessions.len(), 3);
        assert_eq!(cmp.series[0].return_pct, Some(10.0));
        assert_eq!(cmp.series[1].return_pct, Some(5.0));

        let (ys, ycc, ybody) =
            send_get(app, "/api/v1/macro/yield-curve?as_of=2026-12-31", &cookie).await;
        assert_eq!(ys, StatusCode::OK);
        assert_eq!(ycc.as_deref(), Some("no-store"));
        let yc: YieldCurveResponse = serde_json::from_slice(&ybody).unwrap();
        assert_eq!(yc.mode, "live");
        let be_2y = yc
            .breakeven_inflation
            .iter()
            .find(|p| p.tenor_label == "2Y")
            .unwrap();
        assert_eq!(be_2y.status, BreakevenStatus::Unavailable);
        let be_10y = yc
            .breakeven_inflation
            .iter()
            .find(|p| p.tenor_label == "10Y")
            .unwrap();
        assert_eq!(be_10y.breakeven_pct, Some(2.35));

        server.abort();
    }

    #[tokio::test]
    async fn synthetic_yield_curve_as_of_keeps_all_snapshot_dates_consistent() {
        let (auth, cookie) = test_auth(Mode::Synthetic);
        let app = router(MarketCompareRoutesState::new(auth.clone(), Mode::Synthetic));
        let (status, cc, body) =
            send_get(app, "/api/v1/macro/yield-curve?as_of=2025-06-15", &cookie).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cc.as_deref(), Some("no-store"));
        let yc: YieldCurveResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(yc.as_of, "2025-06-15T22:00:00Z");
        assert_eq!(yc.nominal_today.as_of_date.as_deref(), Some("2025-06-15"));
        assert_eq!(yc.nominal_1m_ago.as_of_date.as_deref(), Some("2025-05-16"));
        assert_eq!(yc.nominal_1y_ago.as_of_date.as_deref(), Some("2024-06-15"));
        assert_eq!(yc.tips_real.as_of_date.as_deref(), Some("2025-06-15"));
        assert_eq!(yc.recent_macro_prints[0].period_label, "May 2025");
        assert_eq!(
            yc.recent_macro_prints[0].released_at,
            "2025-06-10T13:30:00Z"
        );
        assert_eq!(yc.recent_macro_prints[1].period_label, "May 2025");
        assert_eq!(
            yc.recent_macro_prints[1].released_at,
            "2025-06-04T13:30:00Z"
        );
        assert_eq!(
            yc.source_attributions[0].observed_at,
            "2025-06-15T22:00:00Z"
        );

        let app_early = router(MarketCompareRoutesState::new(auth.clone(), Mode::Synthetic));
        let (s_early, _, body_early) = send_get(
            app_early,
            "/api/v1/macro/yield-curve?as_of=2025-01-05",
            &cookie,
        )
        .await;
        assert_eq!(s_early, StatusCode::OK);
        let yc_early: YieldCurveResponse = serde_json::from_slice(&body_early).unwrap();
        assert_eq!(yc_early.recent_macro_prints[0].period_label, "Nov 2024");
        assert_eq!(
            yc_early.recent_macro_prints[0].released_at,
            "2024-12-10T13:30:00Z"
        );
        assert_eq!(yc_early.recent_macro_prints[1].period_label, "Nov 2024");
        assert_eq!(
            yc_early.recent_macro_prints[1].released_at,
            "2024-12-04T13:30:00Z"
        );

        let app_default = router(MarketCompareRoutesState::new(auth.clone(), Mode::Synthetic));
        let (s_def, _, body_def) =
            send_get(app_default, "/api/v1/macro/yield-curve", &cookie).await;
        let app_explicit = router(MarketCompareRoutesState::new(auth, Mode::Synthetic));
        let (s_exp, _, body_exp) = send_get(
            app_explicit,
            "/api/v1/macro/yield-curve?as_of=2026-12-31",
            &cookie,
        )
        .await;
        assert_eq!(s_def, StatusCode::OK);
        assert_eq!(s_exp, StatusCode::OK);
        assert_eq!(body_def, body_exp);
    }

    #[tokio::test]
    async fn live_tips_falls_back_to_prior_year_when_current_year_empty() {
        use axum::extract::Query as AxumQuery;
        use std::collections::HashMap;
        use tokio::net::TcpListener;

        let app = Router::new().route(
            "/xml",
            get(|AxumQuery(params): AxumQuery<HashMap<String, String>>| async move {
                let data = params.get("data").map(String::as_str).unwrap_or("");
                let year = params
                    .get("field_tdr_date_value")
                    .map(String::as_str)
                    .unwrap_or("");
                let xml = match (data, year) {
                    ("daily_treasury_yield_curve", "2026") => {
                        "<feed xmlns=\"http://www.w3.org/2005/Atom\"></feed>"
                    }
                    ("daily_treasury_yield_curve", "2025") => {
                        r#"<feed xmlns="http://www.w3.org/2005/Atom" xmlns:m="http://schemas.microsoft.com/ado/2007/08/dataservices/metadata" xmlns:d="http://schemas.microsoft.com/ado/2007/08/dataservices"><entry><content type="application/xml"><m:properties><d:NEW_DATE>2025-12-31T00:00:00</d:NEW_DATE><d:BC_10YEAR>4.50</d:BC_10YEAR></m:properties></content></entry></feed>"#
                    }
                    ("daily_treasury_real_yield_curve", "2026") => {
                        "<feed xmlns=\"http://www.w3.org/2005/Atom\"></feed>"
                    }
                    ("daily_treasury_real_yield_curve", "2025") => {
                        r#"<feed xmlns="http://www.w3.org/2005/Atom" xmlns:m="http://schemas.microsoft.com/ado/2007/08/dataservices/metadata" xmlns:d="http://schemas.microsoft.com/ado/2007/08/dataservices"><entry><content type="application/xml"><m:properties><d:NEW_DATE>2025-12-31T00:00:00</d:NEW_DATE><d:TC_10YEAR>2.10</d:TC_10YEAR></m:properties></content></entry></feed>"#
                    }
                    _ => "<feed xmlns=\"http://www.w3.org/2005/Atom\"></feed>",
                };
                ([("content-type", "application/xml")], xml)
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let (auth, cookie) = test_auth(Mode::Live);
        let router_app = router(
            MarketCompareRoutesState::new(auth, Mode::Live)
                .with_treasury_xml_base_url(format!("http://{addr}/xml")),
        );
        let (status, _, body) = send_get(
            router_app,
            "/api/v1/macro/yield-curve?as_of=2026-01-01",
            &cookie,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let yc: YieldCurveResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(yc.tips_real.as_of_date.as_deref(), Some("2025-12-31"));
        let be_10y = yc
            .breakeven_inflation
            .iter()
            .find(|p| p.tenor_label == "10Y")
            .unwrap();
        assert_eq!(be_10y.status, BreakevenStatus::Ok);
        assert_eq!(be_10y.breakeven_pct, Some(2.40));
        server.abort();
    }
}
