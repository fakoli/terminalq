//! Pure, deterministic multi-ticker base-100 comparison and Treasury breakeven
//! inflation calculations.
//!
//! Conventions are explicit and fail closed:
//! - Multi-ticker comparisons require `2..=5` unique symbols sharing the same
//!   strict 3-letter uppercase ISO-4217 currency code.
//! - Sessions are aligned strictly on the intersection of `YYYY-MM-DD` dates
//!   present across all input series; silent forward-filling is prohibited and
//!   omitted session counts are reported both overall and per symbol.
//! - Each series is indexed to `100.0` at aligned session zero, and risk
//!   metrics are computed over the aligned simple returns using
//!   [`crate::risk`] helpers.
//! - Treasury breakeven inflation is computed solely as
//!   `nominal_par - tips_real` at exact matching tenors (`tenor_months` and
//!   normalized tenor label); unmatched tenors emit
//!   [`SeriesValueStatus::Unavailable`] with zero interpolation.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::risk::{
    ClosePoint, CorrelationMatrix, LabeledReturnSeries, MaxDrawdownSummary, RiskMetricResult,
    compute_annualized_volatility, compute_beta, compute_correlation_matrix, compute_max_drawdown,
    compute_sharpe_ratio, compute_simple_returns, compute_sortino_ratio,
};
use crate::technicals::{
    PRICE_RETURN_DISCLAIMER, QuantError, SeriesSummaryStatus, SeriesValueStatus, ensure_finite,
};
use crate::valuation::format_change_bps;
use crate::{EM_DASH, MINUS_SIGN};

/// Formula identifier for shared-session base-100 normalized comparison.
pub const COMPARE_FORMULA_ID: &str = "tq.compare.base100.v1";

/// Base index value assigned to session zero of every aligned series.
pub const BASE_INDEX_VALUE: f64 = 100.0;

/// Minimum number of symbols allowed in a multi-ticker comparison.
pub const MIN_COMPARE_SYMBOLS: usize = 2;

/// Maximum number of symbols allowed in a multi-ticker comparison.
pub const MAX_COMPARE_SYMBOLS: usize = 5;

/// Formula identifier for matching-tenor Treasury breakeven inflation.
pub const BREAKEVEN_FORMULA_ID: &str = "tq.breakeven.nominal_minus_tips.v1";

/// Input series for a single symbol in a multi-ticker comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompareSymbolInput {
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub currency: String,
    pub closes: Vec<ClosePoint>,
}

impl CompareSymbolInput {
    /// Creates a symbol input record (validated by [`compare_normalized_base_100`]).
    #[must_use]
    pub fn new(
        symbol: impl Into<String>,
        name: Option<String>,
        currency: impl Into<String>,
        closes: Vec<ClosePoint>,
    ) -> Self {
        Self {
            symbol: symbol.into(),
            name,
            currency: currency.into(),
            closes,
        }
    }
}

/// Single aligned closing price indexed to `100.0` at session zero.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalizedPoint {
    pub date: String,
    pub close: f64,
    pub index: f64,
}

/// Risk summary computed over a symbol's aligned sessions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComparisonRiskSummary {
    pub annualized_volatility: RiskMetricResult<f64>,
    pub sharpe_ratio: RiskMetricResult<f64>,
    pub sortino_ratio: RiskMetricResult<f64>,
    pub max_drawdown: RiskMetricResult<MaxDrawdownSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beta: Option<RiskMetricResult<f64>>,
}

/// Normalized base-100 output series and aligned risk metrics for one symbol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalizedSeries {
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub currency: String,
    pub original_sessions_count: usize,
    pub aligned_sessions_count: usize,
    pub omitted_sessions_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_close: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_close: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_pct: Option<f64>,
    pub return_display: String,
    pub points: Vec<NormalizedPoint>,
    pub risk: ComparisonRiskSummary,
}

/// Result envelope for a shared-session base-100 multi-ticker comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalizedComparison {
    pub formula_id: String,
    pub base_index: f64,
    pub currency: String,
    pub window_start: Option<String>,
    pub window_end: Option<String>,
    pub aligned_sessions: usize,
    pub union_sessions: usize,
    pub omitted_sessions_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub benchmark_symbol: Option<String>,
    pub risk_free_annual_rate: f64,
    pub periods_per_year: usize,
    pub disclaimer: String,
    pub status: SeriesSummaryStatus,
    pub aligned_dates: Vec<String>,
    pub series: Vec<NormalizedSeries>,
    pub correlation_matrix: RiskMetricResult<CorrelationMatrix>,
}

/// Single Treasury curve yield point for breakeven inflation calculation.
///
/// Negative `yield_pct` values are permitted (e.g. negative TIPS real yields).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct YieldPoint {
    pub tenor: String,
    pub tenor_months: u32,
    pub yield_pct: f64,
}

impl YieldPoint {
    /// Constructs a validated Treasury yield point.
    pub fn new(
        tenor: impl Into<String>,
        tenor_months: u32,
        yield_pct: f64,
    ) -> Result<Self, QuantError> {
        let point = Self {
            tenor: tenor.into(),
            tenor_months,
            yield_pct,
        };
        let normalized_tenor = point.validate()?;
        Ok(Self {
            tenor: normalized_tenor,
            tenor_months: point.tenor_months,
            yield_pct: point.yield_pct,
        })
    }

    /// Validates canonical tenor syntax, month consistency, and yield finiteness,
    /// returning the normalized uppercase tenor label.
    pub fn validate(&self) -> Result<String, QuantError> {
        let normalized = validate_tenor(&self.tenor, self.tenor_months)?;
        ensure_finite(self.yield_pct, &format!("yield_pct at {normalized}"))?;
        Ok(normalized)
    }
}

/// Computed breakeven inflation point at a single Treasury tenor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BreakevenPoint {
    pub tenor: String,
    pub tenor_months: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nominal_yield_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tips_yield_pct: Option<f64>,
    #[serde(flatten)]
    pub breakeven_pct: SeriesValueStatus<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakeven_bps: Option<f64>,
}

/// Matching-tenor Treasury breakeven inflation curve derived without interpolation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BreakevenCurve {
    pub formula_id: String,
    pub points: Vec<BreakevenPoint>,
}

fn validate_iso_currency(currency: &str) -> Result<String, QuantError> {
    if currency.is_empty() {
        return Err(QuantError::EmptyCurrency);
    }
    if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(QuantError::InvalidParameter {
            parameter: "currency",
            reason: "must be 3 uppercase ASCII ISO-4217 letters",
        });
    }
    Ok(currency.to_string())
}

fn normalize_symbol(raw: &str, parameter: &'static str) -> Result<String, QuantError> {
    let normalized = raw.trim().to_ascii_uppercase();
    if normalized.is_empty() {
        return Err(QuantError::InvalidParameter {
            parameter,
            reason: "must not be empty",
        });
    }
    Ok(normalized)
}

fn normalize_optional_name(name: Option<&str>) -> Result<Option<String>, QuantError> {
    match name {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(QuantError::InvalidParameter {
                    parameter: "name",
                    reason: "must not be empty when provided",
                });
            }
            Ok(Some(trimmed.to_string()))
        }
    }
}

fn validate_tenor(raw: &str, tenor_months: u32) -> Result<String, QuantError> {
    if tenor_months == 0 {
        return Err(QuantError::InvalidParameter {
            parameter: "tenor_months",
            reason: "must be >= 1",
        });
    }
    let trimmed = raw.trim().to_ascii_uppercase();
    if trimmed.len() < 2 {
        return Err(QuantError::InvalidParameter {
            parameter: "tenor",
            reason: "expected canonical form like 3M, 5Y, 10Y, or 30Y",
        });
    }
    let (digits, unit) = trimmed.split_at(trimmed.len() - 1);
    if !digits.bytes().all(|b| b.is_ascii_digit()) || digits.starts_with('0') {
        return Err(QuantError::InvalidParameter {
            parameter: "tenor",
            reason: "expected positive integer without leading zeros followed by M or Y",
        });
    }
    let count: u32 = digits.parse().map_err(|_| QuantError::InvalidParameter {
        parameter: "tenor",
        reason: "tenor integer overflow",
    })?;
    let expected_months = match unit {
        "M" => Some(count),
        "Y" => count.checked_mul(12),
        _ => {
            return Err(QuantError::InvalidParameter {
                parameter: "tenor",
                reason: "unit suffix must be M or Y",
            });
        }
    };
    if expected_months != Some(tenor_months) {
        return Err(QuantError::InvalidParameter {
            parameter: "tenor_months",
            reason: "does not match tenor label",
        });
    }
    Ok(trimmed)
}

fn validate_ascending_closes(closes: &[ClosePoint]) -> Result<(), QuantError> {
    let mut prev_date: Option<&str> = None;
    for pt in closes {
        pt.validate()?;
        if let Some(prev) = prev_date {
            if pt.date.as_str() <= prev {
                return Err(QuantError::NonAscendingDate {
                    prev: prev.to_string(),
                    next: pt.date.clone(),
                });
            }
        }
        prev_date = Some(&pt.date);
    }
    Ok(())
}

/// Formats a finite percentage change with explicit sign (`+X.XX%`, `−X.XX%`,
/// or `0.00%`) using typographic minus `−` (`\u{2212}`) for negative values.
fn format_signed_pct(pct: f64) -> Result<String, QuantError> {
    let finite_pct = ensure_finite(pct, "return_display")?;
    let bps = ensure_finite(finite_pct * 100.0, "return_display bps")?;
    let rounded_bps = bps.round();
    if rounded_bps == 0.0 {
        return Ok("0.00%".to_string());
    }
    if rounded_bps.abs() <= (i64::MAX / 2) as f64 {
        return Ok(format_change_bps(Some(rounded_bps as i64)));
    }
    let abs_rounded = ensure_finite(rounded_bps.abs() / 100.0, "return_display abs")?;
    if rounded_bps > 0.0 {
        Ok(format!("+{abs_rounded:.2}%"))
    } else {
        Ok(format!("{MINUS_SIGN}{abs_rounded:.2}%"))
    }
}

fn attach_metadata<T>(
    result: RiskMetricResult<T>,
    window: Option<(&str, &str)>,
    currency: &str,
) -> RiskMetricResult<T> {
    let with_curr = result.with_currency(currency);
    match window {
        Some((start, end)) => with_curr.with_window(start, end),
        None => with_curr,
    }
}

struct ValidatedCompareInput {
    symbol: String,
    name: Option<String>,
    currency: String,
    original_len: usize,
    by_date: BTreeMap<String, f64>,
}

/// Aligns `2..=5` symbol close series strictly on intersecting `YYYY-MM-DD`
/// trading sessions, indexes each series to `100.0` at session zero, and
/// computes aligned risk metrics and the pairwise Pearson correlation matrix.
///
/// Missing sessions are never forward-filled; both overall union-minus-intersection
/// and per-symbol omitted session counts are returned verbatim.
pub fn compare_normalized_base_100(
    inputs: &[CompareSymbolInput],
    risk_free_annual_rate: f64,
    periods_per_year: usize,
    benchmark_symbol: Option<&str>,
) -> Result<NormalizedComparison, QuantError> {
    if periods_per_year == 0 {
        return Err(QuantError::InvalidParameter {
            parameter: "periods_per_year",
            reason: "must be >= 1",
        });
    }
    ensure_finite(risk_free_annual_rate, "risk_free_annual_rate")?;

    if inputs.len() < MIN_COMPARE_SYMBOLS || inputs.len() > MAX_COMPARE_SYMBOLS {
        return Err(QuantError::InvalidParameter {
            parameter: "inputs",
            reason: "must contain between 2 and 5 symbols",
        });
    }

    let mut seen_symbols = BTreeSet::new();
    let mut validated = Vec::with_capacity(inputs.len());
    let mut shared_currency: Option<String> = None;
    let mut union_dates: BTreeSet<String> = BTreeSet::new();

    for input in inputs {
        let symbol = normalize_symbol(&input.symbol, "symbol")?;
        if !seen_symbols.insert(symbol.clone()) {
            return Err(QuantError::DuplicateLabel { label: symbol });
        }
        let name = normalize_optional_name(input.name.as_deref())?;
        let currency = validate_iso_currency(&input.currency)?;
        match &shared_currency {
            None => shared_currency = Some(currency.clone()),
            Some(expected) if expected != &currency => {
                return Err(QuantError::InvalidParameter {
                    parameter: "currency",
                    reason: "all compared symbols must share the same currency",
                });
            }
            Some(_) => {}
        }

        validate_ascending_closes(&input.closes)?;
        let mut by_date = BTreeMap::new();
        for pt in &input.closes {
            union_dates.insert(pt.date.clone());
            by_date.insert(pt.date.clone(), pt.close);
        }

        validated.push(ValidatedCompareInput {
            symbol,
            name,
            currency,
            original_len: input.closes.len(),
            by_date,
        });
    }

    let currency = shared_currency.expect("inputs verified to have >= 2 items");

    let normalized_benchmark = match benchmark_symbol {
        None => None,
        Some(raw) => {
            let sym = normalize_symbol(raw, "benchmark_symbol")?;
            if !seen_symbols.contains(&sym) {
                return Err(QuantError::InvalidParameter {
                    parameter: "benchmark_symbol",
                    reason: "must match one of the compared symbols",
                });
            }
            Some(sym)
        }
    };

    let aligned_dates: Vec<String> = union_dates
        .iter()
        .filter(|date| {
            validated
                .iter()
                .all(|item| item.by_date.contains_key(*date))
        })
        .cloned()
        .collect();

    let union_sessions = union_dates.len();
    let aligned_sessions = aligned_dates.len();
    let omitted_sessions_count = union_sessions - aligned_sessions;
    let window = aligned_dates
        .first()
        .zip(aligned_dates.last())
        .map(|(s, e)| (s.as_str(), e.as_str()));

    let mut aligned_returns_by_symbol: Vec<Vec<f64>> = Vec::with_capacity(validated.len());
    let mut benchmark_returns: Option<Vec<f64>> = None;

    for item in &validated {
        let aligned_closes: Vec<f64> = aligned_dates
            .iter()
            .map(|date| item.by_date[date])
            .collect();
        let returns = compute_simple_returns(&aligned_closes)?;
        if normalized_benchmark.as_deref() == Some(item.symbol.as_str()) {
            benchmark_returns = Some(returns.clone());
        }
        aligned_returns_by_symbol.push(returns);
    }

    let mut series = Vec::with_capacity(validated.len());
    let mut labeled_returns = Vec::with_capacity(validated.len());

    for (item, returns) in validated.iter().zip(aligned_returns_by_symbol) {
        let aligned_close_points: Vec<ClosePoint> = aligned_dates
            .iter()
            .map(|date| ClosePoint {
                date: date.clone(),
                close: item.by_date[date],
            })
            .collect();

        let (start_close, end_close, return_pct, return_display, points) =
            if aligned_close_points.is_empty() {
                (None, None, None, EM_DASH.to_string(), Vec::new())
            } else {
                let c0 = aligned_close_points[0].close;
                let cl = aligned_close_points[aligned_close_points.len() - 1].close;
                let mut pts = Vec::with_capacity(aligned_close_points.len());
                for cp in &aligned_close_points {
                    let index = if cp.close == c0 {
                        BASE_INDEX_VALUE
                    } else {
                        ensure_finite(
                            (cp.close / c0) * BASE_INDEX_VALUE,
                            &format!("{} base-100 index at {}", item.symbol, cp.date),
                        )?
                    };
                    pts.push(NormalizedPoint {
                        date: cp.date.clone(),
                        close: cp.close,
                        index,
                    });
                }
                let ret_pct = if cl == c0 {
                    0.0
                } else {
                    ensure_finite(
                        (cl / c0 - 1.0) * 100.0,
                        &format!("{} total return_pct", item.symbol),
                    )?
                };
                let ret_disp = format_signed_pct(ret_pct)?;
                (Some(c0), Some(cl), Some(ret_pct), ret_disp, pts)
            };

        let annualized_volatility = attach_metadata(
            compute_annualized_volatility(&returns, periods_per_year)?,
            window,
            &currency,
        );
        let sharpe_ratio = attach_metadata(
            compute_sharpe_ratio(&returns, risk_free_annual_rate, periods_per_year)?,
            window,
            &currency,
        );
        let sortino_ratio = attach_metadata(
            compute_sortino_ratio(&returns, risk_free_annual_rate, periods_per_year)?,
            window,
            &currency,
        );
        let max_drawdown = attach_metadata(
            compute_max_drawdown(&aligned_close_points)?,
            window,
            &currency,
        );
        let beta = match &benchmark_returns {
            Some(bench) => Some(attach_metadata(
                compute_beta(&returns, bench)?,
                window,
                &currency,
            )),
            None => None,
        };

        labeled_returns.push(LabeledReturnSeries {
            label: item.symbol.clone(),
            returns,
        });

        series.push(NormalizedSeries {
            symbol: item.symbol.clone(),
            name: item.name.clone(),
            currency: item.currency.clone(),
            original_sessions_count: item.original_len,
            aligned_sessions_count: aligned_sessions,
            omitted_sessions_count: item.original_len - aligned_sessions,
            start_close,
            end_close,
            return_pct,
            return_display,
            points,
            risk: ComparisonRiskSummary {
                annualized_volatility,
                sharpe_ratio,
                sortino_ratio,
                max_drawdown,
                beta,
            },
        });
    }

    let correlation_matrix = attach_metadata(
        compute_correlation_matrix(&labeled_returns)?,
        window,
        &currency,
    );

    let status = if aligned_sessions == 0 {
        SeriesSummaryStatus::InsufficientData {
            required: 1,
            actual: 0,
        }
    } else {
        SeriesSummaryStatus::Available {
            available_points: aligned_sessions,
            warmup_points: 0,
        }
    };

    Ok(NormalizedComparison {
        formula_id: COMPARE_FORMULA_ID.to_string(),
        base_index: BASE_INDEX_VALUE,
        currency,
        window_start: aligned_dates.first().cloned(),
        window_end: aligned_dates.last().cloned(),
        aligned_sessions,
        union_sessions,
        omitted_sessions_count,
        benchmark_symbol: normalized_benchmark,
        risk_free_annual_rate,
        periods_per_year,
        disclaimer: PRICE_RETURN_DISCLAIMER.to_string(),
        status,
        aligned_dates,
        series,
        correlation_matrix,
    })
}

fn index_yield_curve(
    points: &[YieldPoint],
    curve_name: &'static str,
) -> Result<BTreeMap<(u32, String), f64>, QuantError> {
    let mut by_key = BTreeMap::new();
    let mut seen_months = BTreeSet::new();
    for pt in points {
        let tenor = pt.validate()?;
        if !seen_months.insert(pt.tenor_months) {
            return Err(QuantError::DuplicateLabel {
                label: format!("{curve_name} tenor_months {}", pt.tenor_months),
            });
        }
        let key = (pt.tenor_months, tenor.clone());
        if by_key.insert(key, pt.yield_pct).is_some() {
            return Err(QuantError::DuplicateLabel {
                label: format!("{curve_name} tenor {tenor}"),
            });
        }
    }
    Ok(by_key)
}

/// Computes Treasury breakeven inflation (`nominal_par - tips_real`) strictly
/// on exact matching tenors (`tenor_months` and normalized tenor label).
///
/// Unmatched nominal-only or TIPS-only tenors are emitted with
/// [`SeriesValueStatus::Unavailable`] and are never linearly interpolated.
pub fn compute_treasury_breakevens(
    nominal_par: &[YieldPoint],
    tips_real: &[YieldPoint],
) -> Result<BreakevenCurve, QuantError> {
    let nominal_map = index_yield_curve(nominal_par, "nominal_par")?;
    let tips_map = index_yield_curve(tips_real, "tips_real")?;

    let mut all_keys: BTreeSet<(u32, String)> = BTreeSet::new();
    all_keys.extend(nominal_map.keys().cloned());
    all_keys.extend(tips_map.keys().cloned());

    let mut points = Vec::with_capacity(all_keys.len());
    for key in all_keys {
        let nominal = nominal_map.get(&key).copied();
        let tips = tips_map.get(&key).copied();
        let (tenor_months, tenor) = key;

        let (breakeven_pct, breakeven_bps) = match (nominal, tips) {
            (Some(nom), Some(real)) => {
                let raw_diff = ensure_finite(nom - real, &format!("breakeven_pct at {tenor}"))?;
                let diff = if nom == real { 0.0 } else { raw_diff };
                let bps = ensure_finite(diff * 100.0, &format!("breakeven_bps at {tenor}"))?;
                (SeriesValueStatus::Available { value: diff }, Some(bps))
            }
            (Some(_), None) => (
                SeriesValueStatus::Unavailable {
                    reason: format!("missing matching TIPS real yield for tenor {tenor}"),
                },
                None,
            ),
            (None, Some(_)) => (
                SeriesValueStatus::Unavailable {
                    reason: format!("missing matching nominal par yield for tenor {tenor}"),
                },
                None,
            ),
            (None, None) => unreachable!("key came from nominal_map or tips_map"),
        };

        points.push(BreakevenPoint {
            tenor,
            tenor_months,
            nominal_yield_pct: nominal,
            tips_yield_pct: tips,
            breakeven_pct,
            breakeven_bps,
        });
    }

    Ok(BreakevenCurve {
        formula_id: BREAKEVEN_FORMULA_ID.to_string(),
        points,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::TRADING_DAYS_PER_YEAR;

    const EPS: f64 = 1e-9;

    fn assert_close(actual: f64, expected: f64, label: &str) {
        let scale = expected.abs().max(1.0);
        let diff = (actual - expected).abs();
        assert!(
            diff <= EPS * scale,
            "{label}: expected {expected:.12}, got {actual:.12} (diff {diff:.3e})"
        );
    }

    fn assert_json_round_trip<T: Serialize + serde::de::DeserializeOwned>(value: &T) {
        let json = serde_json::to_string(value).expect("serialization should succeed");
        let _round_trip: T = serde_json::from_str(&json)
            .expect("JSON round-trip failed (non-finite float or schema mismatch)");
    }

    fn close(date: &str, price: f64) -> ClosePoint {
        ClosePoint::new(date, price).unwrap()
    }

    #[test]
    fn compare_aligns_mismatched_sessions_and_computes_exact_base100_and_risk() {
        // Union dates (6): Jan 02, 03, 04, 05, 06, 07
        // Intersection dates (4): Jan 02, 04, 05, 07
        // Overall omitted sessions: 2 (Jan 03 missing in AMD/SPY, Jan 06 missing in NVDA)
        let inputs = vec![
            CompareSymbolInput::new(
                "nvda",
                Some("NVIDIA Corp.".to_string()),
                "USD",
                vec![
                    close("2026-01-02", 100.0),
                    close("2026-01-03", 105.0), // omitted (missing in AMD, SPY)
                    close("2026-01-04", 110.0),
                    close("2026-01-05", 99.0),
                    close("2026-01-07", 121.0),
                ],
            ),
            CompareSymbolInput::new(
                "AMD",
                Some("Advanced Micro Devices".to_string()),
                "USD",
                vec![
                    close("2026-01-02", 200.0),
                    close("2026-01-04", 210.0),
                    close("2026-01-05", 210.0),
                    close("2026-01-06", 215.0), // omitted (missing in NVDA)
                    close("2026-01-07", 180.0),
                ],
            ),
            CompareSymbolInput::new(
                "SPY",
                None,
                "USD",
                vec![
                    close("2026-01-02", 500.0),
                    close("2026-01-04", 510.0),
                    close("2026-01-05", 500.0),
                    close("2026-01-06", 505.0), // omitted (missing in NVDA)
                    close("2026-01-07", 525.0),
                ],
            ),
        ];

        let cmp =
            compare_normalized_base_100(&inputs, 0.04, TRADING_DAYS_PER_YEAR, Some("spy")).unwrap();
        assert_json_round_trip(&cmp);

        assert_eq!(cmp.formula_id, "tq.compare.base100.v1");
        assert_eq!(cmp.base_index, 100.0);
        assert_eq!(cmp.currency, "USD");
        assert_eq!(cmp.window_start.as_deref(), Some("2026-01-02"));
        assert_eq!(cmp.window_end.as_deref(), Some("2026-01-07"));
        assert_eq!(cmp.union_sessions, 6);
        assert_eq!(cmp.aligned_sessions, 4);
        assert_eq!(cmp.omitted_sessions_count, 2);
        assert_eq!(cmp.benchmark_symbol.as_deref(), Some("SPY"));
        assert_eq!(cmp.disclaimer, PRICE_RETURN_DISCLAIMER);
        assert_eq!(
            cmp.status,
            SeriesSummaryStatus::Available {
                available_points: 4,
                warmup_points: 0
            }
        );
        assert_eq!(
            cmp.aligned_dates,
            vec!["2026-01-02", "2026-01-04", "2026-01-05", "2026-01-07"]
        );

        let nvda = &cmp.series[0];
        assert_eq!(nvda.symbol, "NVDA");
        assert_eq!(nvda.original_sessions_count, 5);
        assert_eq!(nvda.aligned_sessions_count, 4);
        assert_eq!(nvda.omitted_sessions_count, 1);
        assert_close(nvda.points[0].index, 100.0, "NVDA idx[0]");
        assert_close(nvda.points[1].index, 110.0, "NVDA idx[1]");
        assert_close(nvda.points[2].index, 99.0, "NVDA idx[2]");
        assert_close(nvda.points[3].index, 121.0, "NVDA idx[3]");
        assert_close(nvda.return_pct.unwrap(), 21.0, "NVDA return_pct");
        assert_eq!(nvda.return_display, "+21.00%");

        let amd = &cmp.series[1];
        assert_eq!(amd.omitted_sessions_count, 1);
        assert_close(amd.points[0].index, 100.0, "AMD idx[0]");
        assert_close(amd.points[1].index, 105.0, "AMD idx[1]");
        assert_close(amd.points[2].index, 105.0, "AMD idx[2]");
        assert_close(amd.points[3].index, 90.0, "AMD idx[3]");
        assert_close(amd.return_pct.unwrap(), -10.0, "AMD return_pct");
        assert_eq!(amd.return_display, format!("{MINUS_SIGN}10.00%"));

        // Verify aligned risk metrics match direct terminalq-finance::risk calls
        let nvda_ret = compute_simple_returns(&[100.0, 110.0, 99.0, 121.0]).unwrap();
        let spy_ret = compute_simple_returns(&[500.0, 510.0, 500.0, 525.0]).unwrap();

        let expected_vol = compute_annualized_volatility(&nvda_ret, TRADING_DAYS_PER_YEAR)
            .unwrap()
            .outcome
            .value()
            .copied()
            .unwrap();
        assert_close(
            nvda.risk
                .annualized_volatility
                .outcome
                .value()
                .copied()
                .unwrap(),
            expected_vol,
            "NVDA aligned vol",
        );

        let expected_sharpe = compute_sharpe_ratio(&nvda_ret, 0.04, TRADING_DAYS_PER_YEAR)
            .unwrap()
            .outcome
            .value()
            .copied()
            .unwrap();
        assert_close(
            nvda.risk.sharpe_ratio.outcome.value().copied().unwrap(),
            expected_sharpe,
            "NVDA aligned sharpe",
        );

        let expected_beta = compute_beta(&nvda_ret, &spy_ret)
            .unwrap()
            .outcome
            .value()
            .copied()
            .unwrap();
        assert_close(
            nvda.risk
                .beta
                .as_ref()
                .unwrap()
                .outcome
                .value()
                .copied()
                .unwrap(),
            expected_beta,
            "NVDA beta vs SPY",
        );

        // SPY beta against itself = 1.0
        assert_close(
            cmp.series[2]
                .risk
                .beta
                .as_ref()
                .unwrap()
                .outcome
                .value()
                .copied()
                .unwrap(),
            1.0,
            "SPY self beta",
        );

        // Max drawdown for NVDA: 110 -> 99 = 10%
        assert_close(
            nvda.risk
                .max_drawdown
                .outcome
                .value()
                .unwrap()
                .max_drawdown_pct,
            10.0,
            "NVDA max drawdown",
        );

        // Correlation matrix is populated and symmetric
        let mat = cmp.correlation_matrix.outcome.value().unwrap();
        assert_eq!(mat.labels, vec!["NVDA", "AMD", "SPY"]);
        assert_eq!(
            mat.matrix[0][2].value().copied().unwrap(),
            mat.matrix[2][0].value().copied().unwrap()
        );
    }

    #[test]
    fn compare_handles_constant_nonzero_series_and_empty_intersection() {
        let flat = vec![
            CompareSymbolInput::new(
                "AAA",
                None,
                "USD",
                vec![
                    close("2026-01-02", 42.0),
                    close("2026-01-03", 42.0),
                    close("2026-01-04", 42.0),
                ],
            ),
            CompareSymbolInput::new(
                "BBB",
                None,
                "USD",
                vec![
                    close("2026-01-02", 10.0),
                    close("2026-01-03", 12.0),
                    close("2026-01-04", 11.0),
                ],
            ),
        ];

        let cmp = compare_normalized_base_100(&flat, 0.0, TRADING_DAYS_PER_YEAR, None).unwrap();
        assert_json_round_trip(&cmp);
        assert_eq!(cmp.series[0].return_pct, Some(0.0));
        assert_eq!(cmp.series[0].return_display, "0.00%");
        assert!(cmp.series[0].points.iter().all(|p| p.index == 100.0));
        assert_eq!(
            cmp.series[0].risk.annualized_volatility.outcome,
            SeriesValueStatus::Available { value: 0.0 }
        );
        assert_eq!(
            cmp.series[0].risk.sharpe_ratio.outcome.status_name(),
            "unavailable"
        );
        assert!(cmp.series[0].risk.beta.is_none());

        // Disjoint dates -> empty intersection, clean InsufficientData, zero panics
        let disjoint = vec![
            CompareSymbolInput::new("AAA", None, "USD", vec![close("2026-01-02", 100.0)]),
            CompareSymbolInput::new("BBB", None, "USD", vec![close("2026-01-05", 200.0)]),
        ];
        let empty =
            compare_normalized_base_100(&disjoint, 0.04, TRADING_DAYS_PER_YEAR, None).unwrap();
        assert_json_round_trip(&empty);
        assert_eq!(empty.aligned_sessions, 0);
        assert_eq!(empty.union_sessions, 2);
        assert_eq!(empty.omitted_sessions_count, 2);
        assert_eq!(
            empty.status,
            SeriesSummaryStatus::InsufficientData {
                required: 1,
                actual: 0
            }
        );
        assert_eq!(empty.window_start, None);
        assert_eq!(empty.window_end, None);
        assert_eq!(empty.series[0].omitted_sessions_count, 1);
        assert_eq!(empty.series[1].omitted_sessions_count, 1);
        assert_eq!(empty.series[0].return_pct, None);
        assert_eq!(empty.series[0].return_display, EM_DASH);
        assert_eq!(
            empty.correlation_matrix.outcome.status_name(),
            "insufficient_data"
        );
    }

    #[test]
    fn compare_rejects_invalid_counts_duplicates_currencies_and_dates() {
        let one = vec![CompareSymbolInput::new(
            "AAA",
            None,
            "USD",
            vec![close("2026-01-02", 100.0)],
        )];
        assert!(matches!(
            compare_normalized_base_100(&one, 0.0, 252, None),
            Err(QuantError::InvalidParameter {
                parameter: "inputs",
                ..
            })
        ));

        let six: Vec<CompareSymbolInput> = ["A", "B", "C", "D", "E", "F"]
            .iter()
            .map(|sym| CompareSymbolInput::new(*sym, None, "USD", vec![close("2026-01-02", 100.0)]))
            .collect();
        assert!(matches!(
            compare_normalized_base_100(&six, 0.0, 252, None),
            Err(QuantError::InvalidParameter {
                parameter: "inputs",
                ..
            })
        ));

        let dup_sym = vec![
            CompareSymbolInput::new("aapl", None, "USD", vec![close("2026-01-02", 100.0)]),
            CompareSymbolInput::new(" AAPL ", None, "USD", vec![close("2026-01-02", 100.0)]),
        ];
        assert!(matches!(
            compare_normalized_base_100(&dup_sym, 0.0, 252, None),
            Err(QuantError::DuplicateLabel { .. })
        ));

        let mixed_ccy = vec![
            CompareSymbolInput::new("AAA", None, "USD", vec![close("2026-01-02", 100.0)]),
            CompareSymbolInput::new("BBB", None, "EUR", vec![close("2026-01-02", 100.0)]),
        ];
        assert!(matches!(
            compare_normalized_base_100(&mixed_ccy, 0.0, 252, None),
            Err(QuantError::InvalidParameter {
                parameter: "currency",
                ..
            })
        ));

        let lowercase_ccy = vec![
            CompareSymbolInput::new("AAA", None, "usd", vec![close("2026-01-02", 100.0)]),
            CompareSymbolInput::new("BBB", None, "usd", vec![close("2026-01-02", 100.0)]),
        ];
        assert!(matches!(
            compare_normalized_base_100(&lowercase_ccy, 0.0, 252, None),
            Err(QuantError::InvalidParameter {
                parameter: "currency",
                ..
            })
        ));

        let empty_name = vec![
            CompareSymbolInput::new(
                "AAA",
                Some("   ".to_string()),
                "USD",
                vec![close("2026-01-02", 100.0)],
            ),
            CompareSymbolInput::new("BBB", None, "USD", vec![close("2026-01-02", 100.0)]),
        ];
        assert!(matches!(
            compare_normalized_base_100(&empty_name, 0.0, 252, None),
            Err(QuantError::InvalidParameter {
                parameter: "name",
                ..
            })
        ));

        let dup_date = vec![
            CompareSymbolInput::new(
                "AAA",
                None,
                "USD",
                vec![close("2026-01-02", 100.0), close("2026-01-02", 101.0)],
            ),
            CompareSymbolInput::new("BBB", None, "USD", vec![close("2026-01-02", 50.0)]),
        ];
        assert!(matches!(
            compare_normalized_base_100(&dup_date, 0.0, 252, None),
            Err(QuantError::NonAscendingDate { .. })
        ));

        let unsorted = vec![
            CompareSymbolInput::new(
                "AAA",
                None,
                "USD",
                vec![close("2026-01-03", 101.0), close("2026-01-02", 100.0)],
            ),
            CompareSymbolInput::new("BBB", None, "USD", vec![close("2026-01-02", 50.0)]),
        ];
        assert!(matches!(
            compare_normalized_base_100(&unsorted, 0.0, 252, None),
            Err(QuantError::NonAscendingDate { .. })
        ));

        let non_finite_close = vec![
            CompareSymbolInput::new(
                "AAA",
                None,
                "USD",
                vec![ClosePoint {
                    date: "2026-01-02".to_string(),
                    close: f64::NAN,
                }],
            ),
            CompareSymbolInput::new("BBB", None, "USD", vec![close("2026-01-02", 50.0)]),
        ];
        assert!(matches!(
            compare_normalized_base_100(&non_finite_close, 0.0, 252, None),
            Err(QuantError::NonFiniteValue { .. })
        ));

        let valid_pair = vec![
            CompareSymbolInput::new("AAA", None, "USD", vec![close("2026-01-02", 100.0)]),
            CompareSymbolInput::new("BBB", None, "USD", vec![close("2026-01-02", 50.0)]),
        ];
        assert!(matches!(
            compare_normalized_base_100(&valid_pair, f64::INFINITY, 252, None),
            Err(QuantError::NonFiniteValue { .. })
        ));
        assert!(matches!(
            compare_normalized_base_100(&valid_pair, 0.04, 0, None),
            Err(QuantError::InvalidParameter {
                parameter: "periods_per_year",
                ..
            })
        ));
        assert!(matches!(
            compare_normalized_base_100(&valid_pair, 0.04, 252, Some("SPY")),
            Err(QuantError::InvalidParameter {
                parameter: "benchmark_symbol",
                ..
            })
        ));
    }

    #[test]
    fn breakevens_match_exact_tenors_and_never_interpolate_unmatched() {
        let nominal = vec![
            YieldPoint::new("30Y", 360, 4.70).unwrap(),
            YieldPoint::new("2Y", 24, 4.10).unwrap(), // nominal-only -> unavailable
            YieldPoint::new("5Y", 60, 4.00).unwrap(),
            YieldPoint::new("10Y", 120, 4.35).unwrap(),
        ];
        let tips = vec![
            YieldPoint::new("5Y", 60, 1.75).unwrap(),
            YieldPoint::new("7Y", 84, 1.90).unwrap(), // TIPS-only -> unavailable
            YieldPoint::new("10Y", 120, 2.05).unwrap(),
            YieldPoint::new("30Y", 360, 2.35).unwrap(),
        ];

        let curve = compute_treasury_breakevens(&nominal, &tips).unwrap();
        assert_json_round_trip(&curve);
        assert_eq!(curve.formula_id, "tq.breakeven.nominal_minus_tips.v1");

        let tenors: Vec<&str> = curve.points.iter().map(|p| p.tenor.as_str()).collect();
        assert_eq!(tenors, vec!["2Y", "5Y", "7Y", "10Y", "30Y"]);

        // 2Y nominal-only -> unavailable
        assert_eq!(curve.points[0].nominal_yield_pct, Some(4.10));
        assert_eq!(curve.points[0].tips_yield_pct, None);
        assert_eq!(curve.points[0].breakeven_pct.status_name(), "unavailable");
        assert_eq!(curve.points[0].breakeven_bps, None);

        // 5Y matched: 4.00 - 1.75 = 2.25% (225 bps)
        assert_close(
            curve.points[1].breakeven_pct.value().copied().unwrap(),
            2.25,
            "5Y breakeven",
        );
        assert_close(curve.points[1].breakeven_bps.unwrap(), 225.0, "5Y bps");

        // 7Y TIPS-only -> unavailable (no interpolation between 5Y and 10Y)
        assert_eq!(curve.points[2].nominal_yield_pct, None);
        assert_eq!(curve.points[2].tips_yield_pct, Some(1.90));
        assert_eq!(curve.points[2].breakeven_pct.status_name(), "unavailable");
        assert_eq!(curve.points[2].breakeven_bps, None);

        // 10Y matched: 4.35 - 2.05 = 2.30% (230 bps)
        assert_close(
            curve.points[3].breakeven_pct.value().copied().unwrap(),
            2.30,
            "10Y breakeven",
        );
        assert_close(curve.points[3].breakeven_bps.unwrap(), 230.0, "10Y bps");

        // 30Y matched: 4.70 - 2.35 = 2.35% (235 bps)
        assert_close(
            curve.points[4].breakeven_pct.value().copied().unwrap(),
            2.35,
            "30Y breakeven",
        );
        assert_close(curve.points[4].breakeven_bps.unwrap(), 235.0, "30Y bps");
    }

    #[test]
    fn breakevens_allow_negative_values_and_reject_invalid_inputs() {
        // Deflation scenario: nominal < TIPS -> negative breakeven allowed
        let curve = compute_treasury_breakevens(
            &[YieldPoint::new("5y", 60, 1.20).unwrap()],
            &[YieldPoint::new("5Y", 60, 1.85).unwrap()],
        )
        .unwrap();
        assert_json_round_trip(&curve);
        assert_close(
            curve.points[0].breakeven_pct.value().copied().unwrap(),
            -0.65,
            "negative breakeven",
        );
        assert_close(
            curve.points[0].breakeven_bps.unwrap(),
            -65.0,
            "negative bps",
        );

        // Duplicate tenor rejected
        let dup_tenor = vec![
            YieldPoint::new("5Y", 60, 4.0).unwrap(),
            YieldPoint::new("5y", 60, 4.1).unwrap(),
        ];
        assert!(matches!(
            compute_treasury_breakevens(&dup_tenor, &[]),
            Err(QuantError::DuplicateLabel { .. })
        ));

        // Duplicate tenor_months with different label rejected
        let dup_months = vec![
            YieldPoint::new("12M", 12, 4.0).unwrap(),
            YieldPoint::new("1Y", 12, 4.1).unwrap(),
        ];
        assert!(matches!(
            compute_treasury_breakevens(&dup_months, &[]),
            Err(QuantError::DuplicateLabel { .. })
        ));

        // Non-canonical / empty / mismatched tenors rejected
        assert!(YieldPoint::new("", 60, 4.0).is_err());
        assert!(YieldPoint::new("05Y", 60, 4.0).is_err());
        assert!(YieldPoint::new("5D", 60, 4.0).is_err());
        assert!(YieldPoint::new("5Y", 120, 4.0).is_err());
        assert!(YieldPoint::new("5Y", 0, 4.0).is_err());

        // Non-finite yield rejected
        let bad_yield = vec![YieldPoint {
            tenor: "10Y".to_string(),
            tenor_months: 120,
            yield_pct: f64::NAN,
        }];
        assert!(matches!(
            compute_treasury_breakevens(&bad_yield, &[]),
            Err(QuantError::NonFiniteValue { .. })
        ));
    }
}
