//! Pure, deterministic portfolio and return risk statistics.
//!
//! Conventions are explicit and documented on every function:
//! - Annualized volatility, beta, Sharpe ratio, and Pearson correlation use
//!   sample variance/covariance (`n - 1` denominator).
//! - Sortino downside deviation uses the standard target-shortfall root-mean-square
//!   over the full sample (`n` denominator) below the per-period risk-free rate
//!   (`risk_free_annual_rate / periods_per_year`).
//! - `risk_free_annual_rate` is always an explicit parameter and is never
//!   assumed silently.
//! - Zero variance returns explicit [`SeriesValueStatus::Unavailable`] values
//!   for ratio and correlation metrics (beta, Sharpe, and correlation cells),
//!   while annualized volatility returns `0.0`. Zero downside deviation and
//!   mismatched beta series return [`SeriesValueStatus::Unavailable`]; short
//!   windows return [`SeriesValueStatus::InsufficientData`].

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::technicals::{
    OhlcvBar, PRICE_RETURN_DISCLAIMER, QuantError, SeriesValueStatus, ensure_finite, validate_bars,
    validate_iso_date, validate_non_negative_finite,
};

/// Default trading sessions per calendar year for daily equity series.
pub const TRADING_DAYS_PER_YEAR: usize = 252;

/// Dated closing price point for drawdown and return calculations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClosePoint {
    pub date: String,
    pub close: f64,
}

impl ClosePoint {
    /// Creates a validated closing price point (`close` finite and `> 0`).
    pub fn new(date: impl Into<String>, close: f64) -> Result<Self, QuantError> {
        let point = Self {
            date: date.into(),
            close,
        };
        point.validate()?;
        Ok(point)
    }

    /// Validates date syntax and that `close` is finite and strictly positive.
    pub fn validate(&self) -> Result<(), QuantError> {
        validate_iso_date(&self.date)?;
        ensure_finite(self.close, &format!("close at {}", self.date))?;
        if self.close <= 0.0 {
            return Err(QuantError::NonPositivePrice {
                context: format!("close at {}", self.date),
                value: self.close,
            });
        }
        Ok(())
    }
}

/// Dated simple return observation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReturnPoint {
    pub date: String,
    pub value: f64,
}

/// Labeled return series for pairwise correlation matrix computation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LabeledReturnSeries {
    pub label: String,
    pub returns: Vec<f64>,
}

/// Typed parameter record embedded in every risk statistic result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RiskMetricParams {
    AnnualizedVolatility {
        periods_per_year: usize,
    },
    Beta,
    SharpeRatio {
        risk_free_annual_rate: f64,
        periods_per_year: usize,
    },
    SortinoRatio {
        risk_free_annual_rate: f64,
        periods_per_year: usize,
    },
    MaxDrawdown,
    CorrelationMatrix,
}

/// Result envelope for a single server-computed risk statistic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiskMetricResult<T> {
    pub formula_id: String,
    pub parameters: RiskMetricParams,
    pub window_start: Option<String>,
    pub window_end: Option<String>,
    pub observation_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    pub disclaimer: String,
    #[serde(flatten)]
    pub outcome: SeriesValueStatus<T>,
}

impl<T> RiskMetricResult<T> {
    /// Attaches explicit window start/end dates to the result metadata.
    #[must_use]
    pub fn with_window(mut self, start: impl Into<String>, end: impl Into<String>) -> Self {
        self.window_start = Some(start.into());
        self.window_end = Some(end.into());
        self
    }

    /// Attaches an explicit currency label to the result metadata.
    #[must_use]
    pub fn with_currency(mut self, currency: impl Into<String>) -> Self {
        self.currency = Some(currency.into());
        self
    }
}

/// Maximum peak-to-trough drawdown summary.
///
/// Both `max_drawdown_fraction` (e.g. `0.20`) and `max_drawdown_pct` (`20.0`)
/// are reported as non-negative magnitudes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaxDrawdownSummary {
    pub max_drawdown_fraction: f64,
    pub max_drawdown_pct: f64,
    pub peak_index: usize,
    pub peak_date: String,
    pub peak_close: f64,
    pub trough_index: usize,
    pub trough_date: String,
    pub trough_close: f64,
    pub recovery_index: Option<usize>,
    pub recovery_date: Option<String>,
}

/// Symmetric pairwise Pearson correlation matrix across labeled series.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CorrelationMatrix {
    pub labels: Vec<String>,
    pub matrix: Vec<Vec<SeriesValueStatus<f64>>>,
}

fn validate_periods_per_year(periods_per_year: usize) -> Result<(), QuantError> {
    if periods_per_year == 0 {
        return Err(QuantError::InvalidParameter {
            parameter: "periods_per_year",
            reason: "must be >= 1",
        });
    }
    Ok(())
}

fn validate_finite_slice(values: &[f64], context: &str) -> Result<(), QuantError> {
    for (i, &v) in values.iter().enumerate() {
        ensure_finite(v, &format!("{context}[{i}]"))?;
    }
    Ok(())
}

fn sample_mean(values: &[f64], context: &str) -> Result<f64, QuantError> {
    let sum: f64 = values.iter().copied().sum();
    ensure_finite(sum / values.len() as f64, context)
}

fn sample_variance(values: &[f64], mean: f64, context: &str) -> Result<f64, QuantError> {
    if values.iter().all(|&v| v == values[0]) {
        return Ok(0.0);
    }
    let denom = (values.len() - 1) as f64;
    let sum_sq: f64 = values
        .iter()
        .map(|&v| {
            let d = v - mean;
            d * d
        })
        .sum();
    ensure_finite((sum_sq / denom).max(0.0), context)
}

fn sample_covariance(
    xs: &[f64],
    mean_x: f64,
    ys: &[f64],
    mean_y: f64,
    context: &str,
) -> Result<f64, QuantError> {
    if xs.iter().all(|&v| v == xs[0]) || ys.iter().all(|&v| v == ys[0]) {
        return Ok(0.0);
    }
    let denom = (xs.len() - 1) as f64;
    let sum: f64 = xs
        .iter()
        .zip(ys.iter())
        .map(|(&x, &y)| (x - mean_x) * (y - mean_y))
        .sum();
    ensure_finite(sum / denom, context)
}

fn risk_result<T>(
    formula_id: &'static str,
    parameters: RiskMetricParams,
    observation_count: usize,
    window_start: Option<String>,
    window_end: Option<String>,
    outcome: SeriesValueStatus<T>,
) -> RiskMetricResult<T> {
    RiskMetricResult {
        formula_id: formula_id.to_string(),
        parameters,
        window_start,
        window_end,
        observation_count,
        currency: None,
        disclaimer: PRICE_RETURN_DISCLAIMER.to_string(),
        outcome,
    }
}

/// Computes simple period returns `r_t = (close_t - close_{t-1}) / close_{t-1}`.
///
/// All closes must be finite and non-negative, and every prior close used as a
/// denominator must be strictly positive.
pub fn compute_simple_returns(closes: &[f64]) -> Result<Vec<f64>, QuantError> {
    for (i, &close) in closes.iter().enumerate() {
        validate_non_negative_finite(close, &format!("close[{i}]"))?;
    }
    if closes.len() < 2 {
        return Ok(Vec::new());
    }
    let mut returns = Vec::with_capacity(closes.len() - 1);
    for i in 1..closes.len() {
        let prev = closes[i - 1];
        if prev <= 0.0 {
            return Err(QuantError::NonPositivePrice {
                context: format!("prior close[{}]", i - 1),
                value: prev,
            });
        }
        let r = ensure_finite((closes[i] - prev) / prev, &format!("simple return[{i}]"))?;
        returns.push(r);
    }
    Ok(returns)
}

/// Computes dated simple returns from validated ascending OHLCV bars.
pub fn compute_simple_returns_from_bars(bars: &[OhlcvBar]) -> Result<Vec<ReturnPoint>, QuantError> {
    validate_bars(bars)?;
    let closes: Vec<f64> = bars.iter().map(|b| b.close).collect();
    let returns = compute_simple_returns(&closes)?;
    Ok(bars
        .iter()
        .skip(1)
        .zip(returns)
        .map(|(bar, value)| ReturnPoint {
            date: bar.date.clone(),
            value,
        })
        .collect())
}

/// Computes annualized realized volatility (`annualized_volatility.v1`) using
/// sample variance (`n - 1` denominator): `sqrt(var_sample) * sqrt(periods_per_year)`.
pub fn compute_annualized_volatility(
    returns: &[f64],
    periods_per_year: usize,
) -> Result<RiskMetricResult<f64>, QuantError> {
    validate_periods_per_year(periods_per_year)?;
    validate_finite_slice(returns, "returns")?;

    let outcome = if returns.len() < 2 {
        SeriesValueStatus::InsufficientData {
            required: 2,
            actual: returns.len(),
        }
    } else {
        let mean = sample_mean(returns, "volatility mean")?;
        let var = sample_variance(returns, mean, "volatility variance")?;
        let vol = ensure_finite(
            var.sqrt() * (periods_per_year as f64).sqrt(),
            "annualized volatility",
        )?;
        SeriesValueStatus::Available { value: vol }
    };

    Ok(risk_result(
        "annualized_volatility.v1",
        RiskMetricParams::AnnualizedVolatility { periods_per_year },
        returns.len(),
        None,
        None,
        outcome,
    ))
}

/// Computes sample beta (`beta.v1`) = `Cov_sample(asset, benchmark) / Var_sample(benchmark)`.
///
/// Returns `InsufficientData` when fewer than 2 aligned observations exist, and
/// `Unavailable` when series lengths differ or benchmark variance is zero.
pub fn compute_beta(
    asset_returns: &[f64],
    benchmark_returns: &[f64],
) -> Result<RiskMetricResult<f64>, QuantError> {
    validate_finite_slice(asset_returns, "asset_returns")?;
    validate_finite_slice(benchmark_returns, "benchmark_returns")?;

    let outcome = if asset_returns.len() != benchmark_returns.len() {
        SeriesValueStatus::Unavailable {
            reason: format!(
                "asset and benchmark return series have mismatched lengths ({} vs {})",
                asset_returns.len(),
                benchmark_returns.len()
            ),
        }
    } else if asset_returns.len() < 2 {
        SeriesValueStatus::InsufficientData {
            required: 2,
            actual: asset_returns.len(),
        }
    } else {
        let mean_a = sample_mean(asset_returns, "beta asset mean")?;
        let mean_b = sample_mean(benchmark_returns, "beta benchmark mean")?;
        let var_b = sample_variance(benchmark_returns, mean_b, "beta benchmark variance")?;
        if var_b <= 0.0 {
            SeriesValueStatus::Unavailable {
                reason: "benchmark return series has zero variance".to_string(),
            }
        } else {
            let cov =
                sample_covariance(asset_returns, mean_a, benchmark_returns, mean_b, "beta cov")?;
            let beta = ensure_finite(cov / var_b, "beta")?;
            SeriesValueStatus::Available { value: beta }
        }
    };

    Ok(risk_result(
        "beta.v1",
        RiskMetricParams::Beta,
        asset_returns.len().min(benchmark_returns.len()),
        None,
        None,
        outcome,
    ))
}

/// Computes annualized Sharpe ratio (`sharpe_ratio.v1`) with an explicit annual
/// risk-free rate input:
///
/// `((mean(r - rf_period)) / std_sample(r)) * sqrt(periods_per_year)`
/// where `rf_period = risk_free_annual_rate / periods_per_year`.
pub fn compute_sharpe_ratio(
    returns: &[f64],
    risk_free_annual_rate: f64,
    periods_per_year: usize,
) -> Result<RiskMetricResult<f64>, QuantError> {
    validate_periods_per_year(periods_per_year)?;
    ensure_finite(risk_free_annual_rate, "risk_free_annual_rate")?;
    validate_finite_slice(returns, "returns")?;

    let outcome = if returns.len() < 2 {
        SeriesValueStatus::InsufficientData {
            required: 2,
            actual: returns.len(),
        }
    } else {
        let rf_period = risk_free_annual_rate / periods_per_year as f64;
        let mean = sample_mean(returns, "sharpe mean")?;
        let var = sample_variance(returns, mean, "sharpe variance")?;
        if var <= 0.0 {
            SeriesValueStatus::Unavailable {
                reason: "return series has zero variance".to_string(),
            }
        } else {
            let excess = mean - rf_period;
            let sharpe = ensure_finite(
                (excess / var.sqrt()) * (periods_per_year as f64).sqrt(),
                "sharpe ratio",
            )?;
            SeriesValueStatus::Available { value: sharpe }
        }
    };

    Ok(risk_result(
        "sharpe_ratio.v1",
        RiskMetricParams::SharpeRatio {
            risk_free_annual_rate,
            periods_per_year,
        },
        returns.len(),
        None,
        None,
        outcome,
    ))
}

/// Computes annualized Sortino ratio (`sortino_ratio.v1`) using an explicit
/// annual risk-free / MAR input:
///
/// `rf_period = risk_free_annual_rate / periods_per_year`
/// `downside_dev = sqrt(sum(min(r_i - rf_period, 0)^2) / n)`
/// `sortino = (mean(r - rf_period) / downside_dev) * sqrt(periods_per_year)`
///
/// Returns `Unavailable` when downside deviation is zero.
pub fn compute_sortino_ratio(
    returns: &[f64],
    risk_free_annual_rate: f64,
    periods_per_year: usize,
) -> Result<RiskMetricResult<f64>, QuantError> {
    validate_periods_per_year(periods_per_year)?;
    ensure_finite(risk_free_annual_rate, "risk_free_annual_rate")?;
    validate_finite_slice(returns, "returns")?;

    let outcome = if returns.len() < 2 {
        SeriesValueStatus::InsufficientData {
            required: 2,
            actual: returns.len(),
        }
    } else {
        let rf_period = risk_free_annual_rate / periods_per_year as f64;
        let mean = sample_mean(returns, "sortino mean")?;
        let sum_downside_sq: f64 = returns
            .iter()
            .map(|&r| {
                let diff = r - rf_period;
                if diff < 0.0 { diff * diff } else { 0.0 }
            })
            .sum();
        let downside_var = ensure_finite(
            sum_downside_sq / returns.len() as f64,
            "sortino downside variance",
        )?;
        if downside_var <= 0.0 {
            SeriesValueStatus::Unavailable {
                reason: "return series has zero downside deviation below target".to_string(),
            }
        } else {
            let excess = mean - rf_period;
            let sortino = ensure_finite(
                (excess / downside_var.sqrt()) * (periods_per_year as f64).sqrt(),
                "sortino ratio",
            )?;
            SeriesValueStatus::Available { value: sortino }
        }
    };

    Ok(risk_result(
        "sortino_ratio.v1",
        RiskMetricParams::SortinoRatio {
            risk_free_annual_rate,
            periods_per_year,
        },
        returns.len(),
        None,
        None,
        outcome,
    ))
}

/// Computes maximum peak-to-trough drawdown (`max_drawdown.v1`) over dated
/// closing prices with strictly positive finite values and ascending dates.
pub fn compute_max_drawdown(
    closes: &[ClosePoint],
) -> Result<RiskMetricResult<MaxDrawdownSummary>, QuantError> {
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

    let window_start = closes.first().map(|p| p.date.clone());
    let window_end = closes.last().map(|p| p.date.clone());

    let outcome = if closes.len() < 2 {
        SeriesValueStatus::InsufficientData {
            required: 2,
            actual: closes.len(),
        }
    } else {
        let mut running_peak_idx = 0_usize;
        let mut running_peak_val = closes[0].close;

        let mut best_peak_idx = 0_usize;
        let mut best_trough_idx = 0_usize;
        let mut max_dd = 0.0_f64;

        for (i, pt) in closes.iter().enumerate().skip(1) {
            if pt.close > running_peak_val {
                running_peak_idx = i;
                running_peak_val = pt.close;
            }
            let dd = ensure_finite(
                (running_peak_val - pt.close) / running_peak_val,
                &format!("drawdown at {}", pt.date),
            )?;
            if dd > max_dd {
                max_dd = dd;
                best_peak_idx = running_peak_idx;
                best_trough_idx = i;
            }
        }

        let (recovery_index, recovery_date) = if max_dd > 0.0 {
            let peak_level = closes[best_peak_idx].close;
            match closes
                .iter()
                .enumerate()
                .skip(best_trough_idx + 1)
                .find(|(_, pt)| pt.close >= peak_level)
            {
                Some((idx, pt)) => (Some(idx), Some(pt.date.clone())),
                None => (None, None),
            }
        } else {
            (None, None)
        };

        let max_drawdown_pct = ensure_finite(max_dd * 100.0, "max_drawdown_pct")?;
        SeriesValueStatus::Available {
            value: MaxDrawdownSummary {
                max_drawdown_fraction: max_dd,
                max_drawdown_pct,
                peak_index: best_peak_idx,
                peak_date: closes[best_peak_idx].date.clone(),
                peak_close: closes[best_peak_idx].close,
                trough_index: best_trough_idx,
                trough_date: closes[best_trough_idx].date.clone(),
                trough_close: closes[best_trough_idx].close,
                recovery_index,
                recovery_date,
            },
        }
    };

    Ok(risk_result(
        "max_drawdown.v1",
        RiskMetricParams::MaxDrawdown,
        closes.len(),
        window_start,
        window_end,
        outcome,
    ))
}

/// Computes the symmetric pairwise Pearson correlation matrix (`correlation_matrix.v1`).
///
/// - Rejects empty/duplicate labels and non-finite observations.
/// - Returns `InsufficientData` when fewer than 1 series or fewer than 2
///   aligned observations are supplied.
/// - Returns `Unavailable` when series lengths do not match.
/// - Individual entries are `Unavailable` when either series has zero variance,
///   `1.0` on the diagonal when variance is positive, clamped to `[-1.0, 1.0]`,
///   and written symmetrically (`matrix[i][j] == matrix[j][i]`).
pub fn compute_correlation_matrix(
    labeled_series: &[LabeledReturnSeries],
) -> Result<RiskMetricResult<CorrelationMatrix>, QuantError> {
    let mut seen_labels = BTreeSet::new();
    for series in labeled_series {
        if series.label.trim().is_empty() {
            return Err(QuantError::EmptyLabel);
        }
        if !seen_labels.insert(series.label.as_str()) {
            return Err(QuantError::DuplicateLabel {
                label: series.label.clone(),
            });
        }
        validate_finite_slice(&series.returns, &format!("series '{}'", series.label))?;
    }

    if labeled_series.is_empty() {
        return Ok(risk_result(
            "correlation_matrix.v1",
            RiskMetricParams::CorrelationMatrix,
            0,
            None,
            None,
            SeriesValueStatus::InsufficientData {
                required: 1,
                actual: 0,
            },
        ));
    }

    let expected_len = labeled_series[0].returns.len();
    for series in labeled_series.iter().skip(1) {
        if series.returns.len() != expected_len {
            return Ok(risk_result(
                "correlation_matrix.v1",
                RiskMetricParams::CorrelationMatrix,
                0,
                None,
                None,
                SeriesValueStatus::Unavailable {
                    reason: format!(
                        "series lengths must match: '{}' has {} observations, '{}' has {}",
                        labeled_series[0].label,
                        expected_len,
                        series.label,
                        series.returns.len()
                    ),
                },
            ));
        }
    }

    if expected_len < 2 {
        return Ok(risk_result(
            "correlation_matrix.v1",
            RiskMetricParams::CorrelationMatrix,
            expected_len,
            None,
            None,
            SeriesValueStatus::InsufficientData {
                required: 2,
                actual: expected_len,
            },
        ));
    }

    let n_series = labeled_series.len();
    let labels: Vec<String> = labeled_series.iter().map(|s| s.label.clone()).collect();
    let mut means = Vec::with_capacity(n_series);
    let mut vars = Vec::with_capacity(n_series);

    for series in labeled_series {
        let mean = sample_mean(&series.returns, "correlation mean")?;
        let var = sample_variance(&series.returns, mean, "correlation variance")?;
        means.push(mean);
        vars.push(var);
    }

    let placeholder = SeriesValueStatus::Unavailable {
        reason: "uninitialized".to_string(),
    };
    let mut matrix = vec![vec![placeholder; n_series]; n_series];

    for i in 0..n_series {
        if vars[i] <= 0.0 {
            matrix[i][i] = SeriesValueStatus::Unavailable {
                reason: format!("series '{}' has zero variance", labels[i]),
            };
        } else {
            matrix[i][i] = SeriesValueStatus::Available { value: 1.0 };
        }

        for j in (i + 1)..n_series {
            let entry = if vars[i] <= 0.0 || vars[j] <= 0.0 {
                SeriesValueStatus::Unavailable {
                    reason: format!("zero variance in '{}' or '{}'", labels[i], labels[j]),
                }
            } else {
                let cov = sample_covariance(
                    &labeled_series[i].returns,
                    means[i],
                    &labeled_series[j].returns,
                    means[j],
                    "correlation covariance",
                )?;
                let denom =
                    ensure_finite(vars[i].sqrt() * vars[j].sqrt(), "correlation denominator")?;
                if denom <= 0.0 {
                    SeriesValueStatus::Unavailable {
                        reason: format!(
                            "underflowed correlation denominator for '{}' and '{}'",
                            labels[i], labels[j]
                        ),
                    }
                } else {
                    let raw_corr = ensure_finite(cov / denom, "pearson correlation")?;
                    SeriesValueStatus::Available {
                        value: raw_corr.clamp(-1.0, 1.0),
                    }
                }
            };
            matrix[i][j] = entry.clone();
            matrix[j][i] = entry;
        }
    }

    Ok(risk_result(
        "correlation_matrix.v1",
        RiskMetricParams::CorrelationMatrix,
        expected_len,
        None,
        None,
        SeriesValueStatus::Available {
            value: CorrelationMatrix { labels, matrix },
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f64 = 1e-9;

    fn assert_close(actual: f64, expected: f64, label: &str) {
        let scale = expected.abs().max(1.0);
        let diff = (actual - expected).abs();
        assert!(
            diff <= EPS * scale,
            "{label}: expected {expected:.12}, got {actual:.12} (diff {diff:.3e})"
        );
    }

    fn assert_no_non_finite_json<T: Serialize + serde::de::DeserializeOwned>(value: &T) {
        let json = serde_json::to_string(value).expect("serialization should succeed");
        let _round_trip: T = serde_json::from_str(&json)
            .expect("JSON round-trip failed (non-finite float serialized as null)");
    }

    #[test]
    fn constant_nonzero_series_returns_exact_zero_variance_and_unavailable_ratios() {
        let c = [0.1_f64, 0.1, 0.1];
        let varied = [0.01_f64, 0.02, 0.03];

        let vol = compute_annualized_volatility(&c, TRADING_DAYS_PER_YEAR).unwrap();
        assert_eq!(vol.outcome, SeriesValueStatus::Available { value: 0.0 });

        let sharpe = compute_sharpe_ratio(&c, 0.04, TRADING_DAYS_PER_YEAR).unwrap();
        assert!(matches!(
            sharpe.outcome,
            SeriesValueStatus::Unavailable { .. }
        ));

        let beta = compute_beta(&varied, &c).unwrap();
        assert!(matches!(
            beta.outcome,
            SeriesValueStatus::Unavailable { .. }
        ));

        let corr = compute_correlation_matrix(&[
            LabeledReturnSeries {
                label: "CONST".to_string(),
                returns: c.to_vec(),
            },
            LabeledReturnSeries {
                label: "VAR".to_string(),
                returns: varied.to_vec(),
            },
        ])
        .unwrap();
        if let SeriesValueStatus::Available { value: mat } = corr.outcome {
            assert!(matches!(
                mat.matrix[0][0],
                SeriesValueStatus::Unavailable { .. }
            ));
            assert!(matches!(
                mat.matrix[0][1],
                SeriesValueStatus::Unavailable { .. }
            ));
            assert!(matches!(
                mat.matrix[1][0],
                SeriesValueStatus::Unavailable { .. }
            ));
            assert_eq!(
                mat.matrix[1][1],
                SeriesValueStatus::Available { value: 1.0 }
            );
        } else {
            panic!("expected correlation matrix");
        }
    }

    #[test]
    fn correlation_matrix_avoids_variance_product_underflow_and_overflow() {
        let tiny_a = [1e-90_f64, -1e-90, 2e-90, -2e-90];
        let tiny_b = [2e-90_f64, -2e-90, 4e-90, -4e-90];
        let tiny = compute_correlation_matrix(&[
            LabeledReturnSeries {
                label: "TA".to_string(),
                returns: tiny_a.to_vec(),
            },
            LabeledReturnSeries {
                label: "TB".to_string(),
                returns: tiny_b.to_vec(),
            },
        ])
        .unwrap();
        assert_no_non_finite_json(&tiny);
        if let SeriesValueStatus::Available { value: mat } = tiny.outcome {
            if let SeriesValueStatus::Available { value: r } = mat.matrix[0][1] {
                assert_close(r, 1.0, "tiny variance perfect correlation");
            } else {
                panic!("expected available correlation for tiny variances");
            }
        } else {
            panic!("expected correlation matrix");
        }

        let huge_a = [1e100_f64, -1e100, 2e100, -2e100];
        let huge_b = [-1e100_f64, 1e100, -2e100, 2e100];
        let huge = compute_correlation_matrix(&[
            LabeledReturnSeries {
                label: "HA".to_string(),
                returns: huge_a.to_vec(),
            },
            LabeledReturnSeries {
                label: "HB".to_string(),
                returns: huge_b.to_vec(),
            },
        ])
        .unwrap();
        assert_no_non_finite_json(&huge);
        if let SeriesValueStatus::Available { value: mat } = huge.outcome {
            if let SeriesValueStatus::Available { value: r } = mat.matrix[0][1] {
                assert_close(r, -1.0, "huge variance inverse correlation");
            } else {
                panic!("expected available correlation for huge variances");
            }
        } else {
            panic!("expected correlation matrix");
        }
    }

    #[test]
    fn simple_returns_validate_prior_close_and_compute_exact_values() {
        let r = compute_simple_returns(&[100.0, 110.0, 99.0, 99.0]).unwrap();
        assert_eq!(r.len(), 3);
        assert_close(r[0], 0.10, "r[0]");
        assert_close(r[1], -0.10, "r[1]");
        assert_close(r[2], 0.0, "r[2]");

        assert!(compute_simple_returns(&[]).unwrap().is_empty());
        assert!(compute_simple_returns(&[100.0]).unwrap().is_empty());

        assert!(matches!(
            compute_simple_returns(&[0.0, 10.0]),
            Err(QuantError::NonPositivePrice { .. })
        ));
        assert!(matches!(
            compute_simple_returns(&[100.0, -5.0]),
            Err(QuantError::NegativeValue { .. })
        ));
        assert!(matches!(
            compute_simple_returns(&[100.0, f64::NAN]),
            Err(QuantError::NonFiniteValue { .. })
        ));
        assert!(matches!(
            compute_simple_returns(&[100.0, f64::INFINITY]),
            Err(QuantError::NonFiniteValue { .. })
        ));
    }

    #[test]
    fn annualized_volatility_matches_sample_variance_formula() {
        // returns = [0.01, -0.01, 0.02, -0.02]
        // mean = 0.0, sum_sq = 0.001, sample var = 0.001 / 3
        let returns = [0.01, -0.01, 0.02, -0.02];
        let res = compute_annualized_volatility(&returns, TRADING_DAYS_PER_YEAR)
            .unwrap()
            .with_window("2026-01-02", "2026-01-05")
            .with_currency("USD");

        let expected = (0.001_f64 / 3.0).sqrt() * 252.0_f64.sqrt();
        assert_eq!(res.formula_id, "annualized_volatility.v1");
        assert_eq!(res.window_start.as_deref(), Some("2026-01-02"));
        assert_eq!(res.currency.as_deref(), Some("USD"));
        assert_eq!(res.disclaimer, PRICE_RETURN_DISCLAIMER);
        assert_close(res.outcome.value().copied().unwrap(), expected, "ann_vol");

        // Constant series -> 0.0
        let flat = compute_annualized_volatility(&[0.0, 0.0, 0.0], 252).unwrap();
        assert_close(flat.outcome.value().copied().unwrap(), 0.0, "flat_vol");

        // Short window -> insufficient_data
        let short = compute_annualized_volatility(&[0.01], 252).unwrap();
        assert_eq!(
            short.outcome,
            SeriesValueStatus::InsufficientData {
                required: 2,
                actual: 1
            }
        );
        assert_no_non_finite_json(&res);
        assert_no_non_finite_json(&short);
    }

    #[test]
    fn beta_matches_reference_and_handles_zero_variance_and_mismatched_lengths() {
        let bench = [0.01, -0.02, 0.03, -0.01, 0.02];
        let asset_2x: Vec<f64> = bench.iter().map(|&x| x * 2.0 + 0.001).collect();
        let beta = compute_beta(&asset_2x, &bench).unwrap();
        assert_close(beta.outcome.value().copied().unwrap(), 2.0, "beta 2x");

        let asset_neg: Vec<f64> = bench.iter().map(|&x| -0.5 * x).collect();
        let beta_neg = compute_beta(&asset_neg, &bench).unwrap();
        assert_close(
            beta_neg.outcome.value().copied().unwrap(),
            -0.5,
            "beta -0.5x",
        );

        // Zero benchmark variance -> unavailable
        let flat_bench = [0.01, 0.01, 0.01];
        let asset_3 = [0.02, -0.01, 0.03];
        let zero_var = compute_beta(&asset_3, &flat_bench).unwrap();
        assert_eq!(zero_var.outcome.status_name(), "unavailable");

        // Mismatched lengths -> unavailable
        let mismatched = compute_beta(&[0.01, 0.02], &[0.01, 0.02, 0.03]).unwrap();
        assert_eq!(mismatched.outcome.status_name(), "unavailable");

        // Short window -> insufficient_data
        let short = compute_beta(&[0.01], &[0.01]).unwrap();
        assert_eq!(short.outcome.status_name(), "insufficient_data");
        assert_no_non_finite_json(&zero_var);
    }

    #[test]
    fn sharpe_and_sortino_match_textbook_reference_vectors() {
        // Explicit annual rf = 0.04, periods = 4 (quarterly), rf_period = 0.01
        // returns = [0.03, 0.05, -0.01, 0.01]
        // excess  = [0.02, 0.04, -0.02, 0.00], mean_excess = 0.01
        // sample var = (0.01^2 + 0.03^2 + (-0.03)^2 + (-0.01)^2) / 3 = 0.002 / 3
        // sharpe = (0.01 / sqrt(0.002 / 3)) * sqrt(4)
        let returns = [0.03, 0.05, -0.01, 0.01];
        let sharpe = compute_sharpe_ratio(&returns, 0.04, 4).unwrap();
        let expected_sharpe = (0.01 / (0.002_f64 / 3.0).sqrt()) * 2.0;
        assert_close(
            sharpe.outcome.value().copied().unwrap(),
            expected_sharpe,
            "sharpe",
        );

        // Sortino downside shortfalls below rf_period (0.01): only -0.02
        // downside_var = ((-0.02)^2) / 4 = 0.0001, downside_dev = 0.01
        // sortino = (0.01 / 0.01) * sqrt(4) = 2.0
        let sortino = compute_sortino_ratio(&returns, 0.04, 4).unwrap();
        assert_close(sortino.outcome.value().copied().unwrap(), 2.0, "sortino");

        // Zero variance -> sharpe unavailable
        let flat_sharpe = compute_sharpe_ratio(&[0.02, 0.02, 0.02], 0.01, 252).unwrap();
        assert_eq!(flat_sharpe.outcome.status_name(), "unavailable");

        // Zero downside below target -> sortino unavailable
        let no_downside = compute_sortino_ratio(&[0.02, 0.03, 0.05], 0.0, 252).unwrap();
        assert_eq!(no_downside.outcome.status_name(), "unavailable");

        // Short window -> insufficient_data
        let short_sharpe = compute_sharpe_ratio(&[0.01], 0.02, 252).unwrap();
        assert_eq!(short_sharpe.outcome.status_name(), "insufficient_data");
        let short_sortino = compute_sortino_ratio(&[], 0.02, 252).unwrap();
        assert_eq!(short_sortino.outcome.status_name(), "insufficient_data");

        assert_no_non_finite_json(&sharpe);
        assert_no_non_finite_json(&sortino);
    }

    #[test]
    fn max_drawdown_tracks_peak_trough_and_recovery_accurately() {
        let closes = vec![
            ClosePoint::new("2026-01-01", 100.0).unwrap(),
            ClosePoint::new("2026-01-02", 120.0).unwrap(), // peak
            ClosePoint::new("2026-01-03", 90.0).unwrap(),  // trough (-25%)
            ClosePoint::new("2026-01-04", 110.0).unwrap(),
            ClosePoint::new("2026-01-05", 125.0).unwrap(), // recovery
            ClosePoint::new("2026-01-06", 115.0).unwrap(), // smaller -8% dd
        ];
        let res = compute_max_drawdown(&closes).unwrap();
        let dd = res.outcome.value().unwrap();
        assert_close(dd.max_drawdown_fraction, 0.25, "dd fraction");
        assert_close(dd.max_drawdown_pct, 25.0, "dd pct");
        assert_eq!(dd.peak_index, 1);
        assert_eq!(dd.peak_date, "2026-01-02");
        assert_eq!(dd.trough_index, 2);
        assert_eq!(dd.trough_date, "2026-01-03");
        assert_eq!(dd.recovery_index, Some(4));
        assert_eq!(dd.recovery_date.as_deref(), Some("2026-01-05"));

        // Unrecovered drawdown
        let unrec = &closes[..4];
        let dd_unrec = compute_max_drawdown(unrec).unwrap();
        assert_eq!(dd_unrec.outcome.value().unwrap().recovery_index, None);
        assert_eq!(dd_unrec.outcome.value().unwrap().recovery_date, None);

        // Monotonic rise -> 0 drawdown, no recovery date
        let rising = vec![
            ClosePoint::new("2026-01-01", 100.0).unwrap(),
            ClosePoint::new("2026-01-02", 105.0).unwrap(),
            ClosePoint::new("2026-01-03", 110.0).unwrap(),
        ];
        let dd_zero = compute_max_drawdown(&rising).unwrap();
        assert_close(
            dd_zero.outcome.value().unwrap().max_drawdown_fraction,
            0.0,
            "zero dd",
        );
        assert_eq!(dd_zero.outcome.value().unwrap().recovery_index, None);

        // Short window -> insufficient_data
        let dd_short = compute_max_drawdown(&closes[..1]).unwrap();
        assert_eq!(dd_short.outcome.status_name(), "insufficient_data");
        assert_no_non_finite_json(&res);
    }

    #[test]
    fn correlation_matrix_is_symmetric_clamped_and_handles_zero_variance() {
        let series = vec![
            LabeledReturnSeries {
                label: "NVDA".to_string(),
                returns: vec![0.01, -0.02, 0.03, 0.04],
            },
            LabeledReturnSeries {
                label: "NEG".to_string(),
                returns: vec![-0.01, 0.02, -0.03, -0.04],
            },
            LabeledReturnSeries {
                label: "FLAT".to_string(),
                returns: vec![0.0, 0.0, 0.0, 0.0],
            },
        ];
        let res = compute_correlation_matrix(&series).unwrap();
        let mat = res.outcome.value().unwrap();

        assert_eq!(mat.labels, vec!["NVDA", "NEG", "FLAT"]);
        assert_close(mat.matrix[0][0].value().copied().unwrap(), 1.0, "diag NVDA");
        assert_close(mat.matrix[1][1].value().copied().unwrap(), 1.0, "diag NEG");
        assert_eq!(mat.matrix[2][2].status_name(), "unavailable");

        let r01 = mat.matrix[0][1].value().copied().unwrap();
        let r10 = mat.matrix[1][0].value().copied().unwrap();
        assert_eq!(r01, r10, "matrix must be bit-exact symmetric");
        assert_close(r01, -1.0, "perfect negative correlation");

        assert_eq!(mat.matrix[0][2].status_name(), "unavailable");
        assert_eq!(mat.matrix[2][0].status_name(), "unavailable");
        assert_no_non_finite_json(&res);

        // Duplicate label rejected
        let dup = vec![series[0].clone(), series[0].clone()];
        assert!(matches!(
            compute_correlation_matrix(&dup),
            Err(QuantError::DuplicateLabel { .. })
        ));

        // Empty input -> insufficient_data
        let empty = compute_correlation_matrix(&[]).unwrap();
        assert_eq!(empty.outcome.status_name(), "insufficient_data");

        // Mismatched lengths -> unavailable
        let mismatch = vec![
            LabeledReturnSeries {
                label: "A".to_string(),
                returns: vec![0.01, 0.02],
            },
            LabeledReturnSeries {
                label: "B".to_string(),
                returns: vec![0.01, 0.02, 0.03],
            },
        ];
        assert_eq!(
            compute_correlation_matrix(&mismatch)
                .unwrap()
                .outcome
                .status_name(),
            "unavailable"
        );
    }
}
