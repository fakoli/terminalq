//! Pure, deterministic technical indicators over daily OHLCV bars.
//!
//! All indicators:
//! - Require strictly finite, non-negative prices with valid OHLC bounds and
//!   strictly ascending `YYYY-MM-DD` dates.
//! - Emit explicit [`SeriesValueStatus::InsufficientData`] entries during
//!   lookback warm-up instead of zero-padding or fabricating values.
//! - Guard every computed output against `NaN`/`Infinity` before returning.
//! - Carry formula identifiers, parameters, window dates, currency, and an
//!   explicit price-return disclaimer verbatim.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default MACD fast EMA period.
pub const DEFAULT_MACD_FAST: usize = 12;

/// Default MACD slow EMA period.
pub const DEFAULT_MACD_SLOW: usize = 26;

/// Default MACD signal EMA period.
pub const DEFAULT_MACD_SIGNAL: usize = 9;

/// Default Bollinger Bands rolling window period.
pub const DEFAULT_BOLLINGER_PERIOD: usize = 20;

/// Default Bollinger Bands standard-deviation multiplier.
pub const DEFAULT_BOLLINGER_STD_DEV: f64 = 2.0;

/// Explicit price-return disclaimer attached to every indicator and risk output.
pub const PRICE_RETURN_DISCLAIMER: &str = "Price-return basis only; excludes dividends, splits not adjusted beyond source series, fees, taxes, and slippage.";

/// Deterministic validation errors for technical indicator and risk analytics.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum QuantError {
    #[error("currency must not be empty")]
    EmptyCurrency,

    #[error("label must not be empty")]
    EmptyLabel,

    #[error("duplicate series label: {label}")]
    DuplicateLabel { label: String },

    #[error("invalid period parameter '{parameter}': {reason}")]
    InvalidParameter {
        parameter: &'static str,
        reason: &'static str,
    },

    #[error("invalid ISO date '{date}': expected YYYY-MM-DD")]
    InvalidDate { date: String },

    #[error("dates must be strictly ascending: '{prev}' followed by '{next}'")]
    NonAscendingDate { prev: String, next: String },

    #[error("non-finite numeric value at {context}")]
    NonFiniteValue { context: String },

    #[error("negative value {value} at {context}")]
    NegativeValue { context: String, value: f64 },

    #[error("price must be strictly positive at {context}, got {value}")]
    NonPositivePrice { context: String, value: f64 },

    #[error("OHLC bounds violated on {date}: {reason}")]
    InvalidOhlcBounds { date: String, reason: &'static str },
}

/// Explicit availability status for a computed indicator point or risk metric.
///
/// Zero-padding and silent fallbacks are prohibited: missing warm-up periods
/// emit `InsufficientData`, and mathematically undefined results (such as zero
/// variance or zero downside deviation) emit `Unavailable`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SeriesValueStatus<T> {
    Available { value: T },
    InsufficientData { required: usize, actual: usize },
    Unavailable { reason: String },
}

impl<T> SeriesValueStatus<T> {
    /// Returns `true` when the entry holds a computed value.
    #[must_use]
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }

    /// Returns a reference to the computed value when available.
    #[must_use]
    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Available { value } => Some(value),
            Self::InsufficientData { .. } | Self::Unavailable { .. } => None,
        }
    }

    /// Consumes the status and returns the computed value when available.
    #[must_use]
    pub fn into_value(self) -> Option<T> {
        match self {
            Self::Available { value } => Some(value),
            Self::InsufficientData { .. } | Self::Unavailable { .. } => None,
        }
    }

    /// Returns the canonical snake-case status label.
    #[must_use]
    pub fn status_name(&self) -> &'static str {
        match self {
            Self::Available { .. } => "available",
            Self::InsufficientData { .. } => "insufficient_data",
            Self::Unavailable { .. } => "unavailable",
        }
    }
}

/// Summary availability status across a computed indicator series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SeriesSummaryStatus {
    Available {
        available_points: usize,
        warmup_points: usize,
    },
    InsufficientData {
        required: usize,
        actual: usize,
    },
    Unavailable {
        reason: String,
    },
}

/// Single daily OHLCV bar with strict validation rules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OhlcvBar {
    pub date: String,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
}

impl OhlcvBar {
    /// Constructs a validated OHLCV bar.
    pub fn new(
        date: impl Into<String>,
        open: f64,
        high: f64,
        low: f64,
        close: f64,
        volume: Option<f64>,
    ) -> Result<Self, QuantError> {
        let bar = Self {
            date: date.into(),
            open,
            high,
            low,
            close,
            volume,
        };
        bar.validate()?;
        Ok(bar)
    }

    /// Validates date format, finiteness, non-negativity, and OHLC ordering.
    pub fn validate(&self) -> Result<(), QuantError> {
        validate_iso_date(&self.date)?;
        validate_non_negative_finite(self.open, &format!("bar {} open", self.date))?;
        validate_non_negative_finite(self.high, &format!("bar {} high", self.date))?;
        validate_non_negative_finite(self.low, &format!("bar {} low", self.date))?;
        validate_non_negative_finite(self.close, &format!("bar {} close", self.date))?;
        if let Some(vol) = self.volume {
            validate_non_negative_finite(vol, &format!("bar {} volume", self.date))?;
        }
        if self.high < self.low {
            return Err(QuantError::InvalidOhlcBounds {
                date: self.date.clone(),
                reason: "high must be >= low",
            });
        }
        if self.high < self.open {
            return Err(QuantError::InvalidOhlcBounds {
                date: self.date.clone(),
                reason: "high must be >= open",
            });
        }
        if self.high < self.close {
            return Err(QuantError::InvalidOhlcBounds {
                date: self.date.clone(),
                reason: "high must be >= close",
            });
        }
        if self.low > self.open {
            return Err(QuantError::InvalidOhlcBounds {
                date: self.date.clone(),
                reason: "low must be <= open",
            });
        }
        if self.low > self.close {
            return Err(QuantError::InvalidOhlcBounds {
                date: self.date.clone(),
                reason: "low must be <= close",
            });
        }
        Ok(())
    }
}

/// Typed parameter record embedded in every indicator series result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IndicatorParams {
    Sma {
        period: usize,
    },
    Ema {
        period: usize,
    },
    WilderRsi {
        period: usize,
    },
    Macd {
        fast_period: usize,
        slow_period: usize,
        signal_period: usize,
    },
    BollingerBands {
        period: usize,
        num_std_dev: f64,
    },
    Atr {
        period: usize,
    },
}

/// Dated indicator point carrying an explicit availability status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndicatorPoint<T> {
    pub date: String,
    #[serde(flatten)]
    pub outcome: SeriesValueStatus<T>,
}

/// MACD output triple for a single session.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MacdValue {
    pub macd_line: f64,
    pub signal_line: f64,
    pub histogram: f64,
}

/// Bollinger Bands output triple for a single session.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BollingerBandValue {
    pub middle: f64,
    pub upper: f64,
    pub lower: f64,
}

/// Result envelope for a computed technical indicator series.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndicatorSeries<T> {
    pub formula_id: String,
    pub parameters: IndicatorParams,
    pub currency: String,
    pub window_start: Option<String>,
    pub window_end: Option<String>,
    pub observation_count: usize,
    pub required_bars: usize,
    pub summary: SeriesSummaryStatus,
    pub disclaimer: String,
    pub points: Vec<IndicatorPoint<T>>,
}

/// Ensures a computed float is finite before returning or serializing it.
pub fn ensure_finite(value: f64, context: &str) -> Result<f64, QuantError> {
    if !value.is_finite() {
        return Err(QuantError::NonFiniteValue {
            context: context.to_string(),
        });
    }
    Ok(value)
}

/// Validates that an input float is finite and `>= 0.0`.
pub(crate) fn validate_non_negative_finite(value: f64, context: &str) -> Result<f64, QuantError> {
    ensure_finite(value, context)?;
    if value < 0.0 {
        return Err(QuantError::NegativeValue {
            context: context.to_string(),
            value,
        });
    }
    Ok(value)
}

/// Validates that a currency label is non-empty after trimming.
pub(crate) fn normalize_currency(currency: &str) -> Result<String, QuantError> {
    let trimmed = currency.trim();
    if trimmed.is_empty() {
        return Err(QuantError::EmptyCurrency);
    }
    Ok(trimmed.to_string())
}

/// Validates strict `YYYY-MM-DD` calendar date syntax.
pub fn validate_iso_date(date: &str) -> Result<(), QuantError> {
    let bytes = date.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return Err(QuantError::InvalidDate {
            date: date.to_string(),
        });
    }
    let year_ok = bytes[0..4].iter().all(|b| b.is_ascii_digit());
    let month_ok = bytes[5..7].iter().all(|b| b.is_ascii_digit());
    let day_ok = bytes[8..10].iter().all(|b| b.is_ascii_digit());
    if !year_ok || !month_ok || !day_ok {
        return Err(QuantError::InvalidDate {
            date: date.to_string(),
        });
    }
    let year: u32 = date[0..4].parse().map_err(|_| QuantError::InvalidDate {
        date: date.to_string(),
    })?;
    let month: u32 = date[5..7].parse().map_err(|_| QuantError::InvalidDate {
        date: date.to_string(),
    })?;
    let day: u32 = date[8..10].parse().map_err(|_| QuantError::InvalidDate {
        date: date.to_string(),
    })?;
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => {
            return Err(QuantError::InvalidDate {
                date: date.to_string(),
            });
        }
    };
    if day < 1 || day > max_day {
        return Err(QuantError::InvalidDate {
            date: date.to_string(),
        });
    }
    Ok(())
}

/// Validates a slice of OHLCV bars and ensures strictly ascending dates.
pub fn validate_bars(bars: &[OhlcvBar]) -> Result<(), QuantError> {
    let mut prev_date: Option<&str> = None;
    for bar in bars {
        bar.validate()?;
        if let Some(prev) = prev_date {
            if bar.date.as_str() <= prev {
                return Err(QuantError::NonAscendingDate {
                    prev: prev.to_string(),
                    next: bar.date.clone(),
                });
            }
        }
        prev_date = Some(&bar.date);
    }
    Ok(())
}

fn validate_period(parameter: &'static str, period: usize) -> Result<(), QuantError> {
    if period == 0 {
        return Err(QuantError::InvalidParameter {
            parameter,
            reason: "must be >= 1",
        });
    }
    Ok(())
}

fn build_series<T>(
    formula_id: &'static str,
    parameters: IndicatorParams,
    currency: String,
    bars: &[OhlcvBar],
    required_bars: usize,
    points: Vec<IndicatorPoint<T>>,
) -> IndicatorSeries<T> {
    let observation_count = bars.len();
    let window_start = bars.first().map(|b| b.date.clone());
    let window_end = bars.last().map(|b| b.date.clone());
    let available_points = points.iter().filter(|p| p.outcome.is_available()).count();
    let summary = if available_points > 0 {
        SeriesSummaryStatus::Available {
            available_points,
            warmup_points: points.len() - available_points,
        }
    } else {
        SeriesSummaryStatus::InsufficientData {
            required: required_bars,
            actual: observation_count,
        }
    };
    IndicatorSeries {
        formula_id: formula_id.to_string(),
        parameters,
        currency,
        window_start,
        window_end,
        observation_count,
        required_bars,
        summary,
        disclaimer: PRICE_RETURN_DISCLAIMER.to_string(),
        points,
    }
}

/// Computes the Simple Moving Average (`sma.v1`) over closing prices.
pub fn compute_sma(
    bars: &[OhlcvBar],
    period: usize,
    currency: &str,
) -> Result<IndicatorSeries<f64>, QuantError> {
    validate_period("period", period)?;
    let currency = normalize_currency(currency)?;
    validate_bars(bars)?;

    let mut points = Vec::with_capacity(bars.len());
    for (i, bar) in bars.iter().enumerate() {
        let outcome = if i + 1 < period {
            SeriesValueStatus::InsufficientData {
                required: period,
                actual: i + 1,
            }
        } else {
            let start = i + 1 - period;
            let sum: f64 = bars[start..=i].iter().map(|b| b.close).sum();
            let mean = ensure_finite(sum / period as f64, &format!("sma at {}", bar.date))?;
            SeriesValueStatus::Available { value: mean }
        };
        points.push(IndicatorPoint {
            date: bar.date.clone(),
            outcome,
        });
    }

    Ok(build_series(
        "sma.v1",
        IndicatorParams::Sma { period },
        currency,
        bars,
        period,
        points,
    ))
}

/// Computes the raw SMA-seeded EMA sequence over a slice of finite floats.
fn ema_values(values: &[f64], period: usize) -> Result<Vec<Option<f64>>, QuantError> {
    let mut out = vec![None; values.len()];
    if values.len() < period {
        return Ok(out);
    }
    let seed_sum: f64 = values[..period].iter().copied().sum();
    let mut prev = ensure_finite(seed_sum / period as f64, "ema seed")?;
    out[period - 1] = Some(prev);

    let k = 2.0 / (period as f64 + 1.0);
    for (i, &v) in values.iter().enumerate().skip(period) {
        let next = ensure_finite((v - prev) * k + prev, "ema step")?;
        out[i] = Some(next);
        prev = next;
    }
    Ok(out)
}

/// Computes the Exponential Moving Average (`ema.v1`) over closing prices.
///
/// Seeds at index `period - 1` with the simple moving average of the first
/// `period` closes and uses smoothing factor `k = 2 / (period + 1)`.
pub fn compute_ema(
    bars: &[OhlcvBar],
    period: usize,
    currency: &str,
) -> Result<IndicatorSeries<f64>, QuantError> {
    validate_period("period", period)?;
    let currency = normalize_currency(currency)?;
    validate_bars(bars)?;

    let closes: Vec<f64> = bars.iter().map(|b| b.close).collect();
    let raw = ema_values(&closes, period)?;

    let points = bars
        .iter()
        .enumerate()
        .map(|(i, bar)| {
            let outcome = match raw[i] {
                Some(value) => SeriesValueStatus::Available { value },
                None => SeriesValueStatus::InsufficientData {
                    required: period,
                    actual: i + 1,
                },
            };
            IndicatorPoint {
                date: bar.date.clone(),
                outcome,
            }
        })
        .collect();

    Ok(build_series(
        "ema.v1",
        IndicatorParams::Ema { period },
        currency,
        bars,
        period,
        points,
    ))
}

/// Computes Wilder's Relative Strength Index (`wilder_rsi.v1`) over closes.
///
/// Requires `period + 1` bars for the first reading. Initial average gain and
/// loss are simple means over the first `period` price changes; subsequent
/// values apply Wilder smoothing `(prev * (period - 1) + current) / period`.
/// Edge conventions:
/// - All-flat window (`avg_gain == 0 && avg_loss == 0`) -> `50.0`
/// - All-gain window (`avg_loss == 0 && avg_gain > 0`) -> `100.0`
/// - All-loss window (`avg_gain == 0 && avg_loss > 0`) -> `0.0`
pub fn compute_wilder_rsi(
    bars: &[OhlcvBar],
    period: usize,
    currency: &str,
) -> Result<IndicatorSeries<f64>, QuantError> {
    validate_period("period", period)?;
    let currency = normalize_currency(currency)?;
    validate_bars(bars)?;

    let required_bars = period.checked_add(1).ok_or(QuantError::InvalidParameter {
        parameter: "period",
        reason: "period overflow",
    })?;

    let mut points = Vec::with_capacity(bars.len());
    let mut avg_gain = 0.0_f64;
    let mut avg_loss = 0.0_f64;

    for (i, bar) in bars.iter().enumerate() {
        let outcome = if i < period {
            SeriesValueStatus::InsufficientData {
                required: required_bars,
                actual: i + 1,
            }
        } else if i == period {
            let mut sum_gain = 0.0_f64;
            let mut sum_loss = 0.0_f64;
            for j in 1..=period {
                let delta = bars[j].close - bars[j - 1].close;
                if delta > 0.0 {
                    sum_gain += delta;
                } else {
                    sum_loss += -delta;
                }
            }
            avg_gain = ensure_finite(
                sum_gain / period as f64,
                &format!("rsi seed gain at {}", bar.date),
            )?;
            avg_loss = ensure_finite(
                sum_loss / period as f64,
                &format!("rsi seed loss at {}", bar.date),
            )?;
            SeriesValueStatus::Available {
                value: rsi_from_averages(avg_gain, avg_loss, &bar.date)?,
            }
        } else {
            let delta = bar.close - bars[i - 1].close;
            let gain = if delta > 0.0 { delta } else { 0.0 };
            let loss = if delta < 0.0 { -delta } else { 0.0 };
            let p = period as f64;
            avg_gain = ensure_finite(
                (avg_gain * (period - 1) as f64 + gain) / p,
                &format!("rsi avg_gain at {}", bar.date),
            )?;
            avg_loss = ensure_finite(
                (avg_loss * (period - 1) as f64 + loss) / p,
                &format!("rsi avg_loss at {}", bar.date),
            )?;
            SeriesValueStatus::Available {
                value: rsi_from_averages(avg_gain, avg_loss, &bar.date)?,
            }
        };

        points.push(IndicatorPoint {
            date: bar.date.clone(),
            outcome,
        });
    }

    Ok(build_series(
        "wilder_rsi.v1",
        IndicatorParams::WilderRsi { period },
        currency,
        bars,
        required_bars,
        points,
    ))
}

fn rsi_from_averages(avg_gain: f64, avg_loss: f64, date: &str) -> Result<f64, QuantError> {
    let rsi = if avg_gain == 0.0 && avg_loss == 0.0 {
        50.0
    } else if avg_loss == 0.0 {
        100.0
    } else if avg_gain == 0.0 {
        0.0
    } else {
        let rs = avg_gain / avg_loss;
        100.0 - (100.0 / (1.0 + rs))
    };
    ensure_finite(rsi, &format!("wilder_rsi at {date}"))
}

/// Computes Moving Average Convergence Divergence (`macd.v1`).
///
/// - `macd_line = EMA(close, fast) - EMA(close, slow)`
/// - `signal_line = EMA(macd_line, signal)` (SMA-seeded on first `signal` valid
///   MACD values)
/// - `histogram = macd_line - signal_line`
///
/// Requires `0 < fast < slow`, `signal >= 1`, and `slow + signal - 1` bars for
/// the first complete reading.
pub fn compute_macd(
    bars: &[OhlcvBar],
    fast: usize,
    slow: usize,
    signal: usize,
    currency: &str,
) -> Result<IndicatorSeries<MacdValue>, QuantError> {
    validate_period("fast", fast)?;
    validate_period("slow", slow)?;
    validate_period("signal", signal)?;
    if fast >= slow {
        return Err(QuantError::InvalidParameter {
            parameter: "fast",
            reason: "must be strictly less than slow",
        });
    }
    let currency = normalize_currency(currency)?;
    validate_bars(bars)?;

    let required_bars = slow
        .checked_add(signal - 1)
        .ok_or(QuantError::InvalidParameter {
            parameter: "slow+signal",
            reason: "required bar count overflow",
        })?;

    let closes: Vec<f64> = bars.iter().map(|b| b.close).collect();
    let fast_ema = ema_values(&closes, fast)?;
    let slow_ema = ema_values(&closes, slow)?;

    let mut macd_lines = Vec::new();
    let mut macd_start_idx = None;
    for i in 0..bars.len() {
        if let (Some(f), Some(s)) = (fast_ema[i], slow_ema[i]) {
            if macd_start_idx.is_none() {
                macd_start_idx = Some(i);
            }
            let diff = ensure_finite(f - s, &format!("macd_line at {}", bars[i].date))?;
            macd_lines.push(diff);
        }
    }

    let signal_ema = ema_values(&macd_lines, signal)?;

    let mut points = Vec::with_capacity(bars.len());
    for (i, bar) in bars.iter().enumerate() {
        let outcome = match macd_start_idx {
            Some(start) if i >= start => {
                let offset = i - start;
                match signal_ema[offset] {
                    Some(signal_line) => {
                        let macd_line = macd_lines[offset];
                        let histogram = ensure_finite(
                            macd_line - signal_line,
                            &format!("macd histogram at {}", bar.date),
                        )?;
                        SeriesValueStatus::Available {
                            value: MacdValue {
                                macd_line,
                                signal_line,
                                histogram,
                            },
                        }
                    }
                    None => SeriesValueStatus::InsufficientData {
                        required: required_bars,
                        actual: i + 1,
                    },
                }
            }
            _ => SeriesValueStatus::InsufficientData {
                required: required_bars,
                actual: i + 1,
            },
        };
        points.push(IndicatorPoint {
            date: bar.date.clone(),
            outcome,
        });
    }

    Ok(build_series(
        "macd.v1",
        IndicatorParams::Macd {
            fast_period: fast,
            slow_period: slow,
            signal_period: signal,
        },
        currency,
        bars,
        required_bars,
        points,
    ))
}

/// Computes Bollinger Bands (`bollinger_bands.v1`) using population standard
/// deviation over each rolling `period`-bar window.
///
/// - `middle = SMA(close, period)`
/// - `upper = middle + num_std_dev * population_std_dev`
/// - `lower = middle - num_std_dev * population_std_dev`
pub fn compute_bollinger_bands(
    bars: &[OhlcvBar],
    period: usize,
    num_std_dev: f64,
    currency: &str,
) -> Result<IndicatorSeries<BollingerBandValue>, QuantError> {
    validate_period("period", period)?;
    ensure_finite(num_std_dev, "bollinger num_std_dev")?;
    if num_std_dev < 0.0 {
        return Err(QuantError::InvalidParameter {
            parameter: "num_std_dev",
            reason: "must be >= 0",
        });
    }
    let currency = normalize_currency(currency)?;
    validate_bars(bars)?;

    let mut points = Vec::with_capacity(bars.len());
    for (i, bar) in bars.iter().enumerate() {
        let outcome = if i + 1 < period {
            SeriesValueStatus::InsufficientData {
                required: period,
                actual: i + 1,
            }
        } else {
            let window = &bars[i + 1 - period..=i];
            let p = period as f64;
            let middle = ensure_finite(
                window.iter().map(|b| b.close).sum::<f64>() / p,
                &format!("bollinger middle at {}", bar.date),
            )?;
            let variance = if window.iter().all(|b| b.close == window[0].close) {
                0.0
            } else {
                (window
                    .iter()
                    .map(|b| {
                        let d = b.close - middle;
                        d * d
                    })
                    .sum::<f64>()
                    / p)
                    .max(0.0)
            };
            let std_dev =
                ensure_finite(variance.sqrt(), &format!("bollinger std at {}", bar.date))?;
            let upper = ensure_finite(
                middle + num_std_dev * std_dev,
                &format!("bollinger upper at {}", bar.date),
            )?;
            let lower = ensure_finite(
                middle - num_std_dev * std_dev,
                &format!("bollinger lower at {}", bar.date),
            )?;
            SeriesValueStatus::Available {
                value: BollingerBandValue {
                    middle,
                    upper,
                    lower,
                },
            }
        };
        points.push(IndicatorPoint {
            date: bar.date.clone(),
            outcome,
        });
    }

    Ok(build_series(
        "bollinger_bands.v1",
        IndicatorParams::BollingerBands {
            period,
            num_std_dev,
        },
        currency,
        bars,
        period,
        points,
    ))
}

/// Computes Wilder's Average True Range (`atr.v1`).
///
/// True Range for session `i >= 1` is:
/// `TR_i = max(H_i - L_i, |H_i - C_{i-1}|, |L_i - C_{i-1}|)`.
/// Requires `period + 1` bars: the first reading at index `period` is the
/// simple mean of `TR_1..=TR_period`, and subsequent readings apply Wilder
/// smoothing `(prev * (period - 1) + TR_i) / period`.
pub fn compute_atr(
    bars: &[OhlcvBar],
    period: usize,
    currency: &str,
) -> Result<IndicatorSeries<f64>, QuantError> {
    validate_period("period", period)?;
    let currency = normalize_currency(currency)?;
    validate_bars(bars)?;

    let required_bars = period.checked_add(1).ok_or(QuantError::InvalidParameter {
        parameter: "period",
        reason: "period overflow",
    })?;

    let mut true_ranges = Vec::with_capacity(bars.len().saturating_sub(1));
    for i in 1..bars.len() {
        let cur = &bars[i];
        let prev_close = bars[i - 1].close;
        let hl = cur.high - cur.low;
        let hc = (cur.high - prev_close).abs();
        let lc = (cur.low - prev_close).abs();
        let tr = ensure_finite(hl.max(hc).max(lc), &format!("true range at {}", cur.date))?;
        true_ranges.push(tr);
    }

    let mut points = Vec::with_capacity(bars.len());
    let mut prev_atr = 0.0_f64;

    for (i, bar) in bars.iter().enumerate() {
        let outcome = if i < period {
            SeriesValueStatus::InsufficientData {
                required: required_bars,
                actual: i + 1,
            }
        } else if i == period {
            let sum: f64 = true_ranges[..period].iter().copied().sum();
            let atr = ensure_finite(sum / period as f64, &format!("atr seed at {}", bar.date))?;
            prev_atr = atr;
            SeriesValueStatus::Available { value: atr }
        } else {
            let tr = true_ranges[i - 1];
            let atr = ensure_finite(
                (prev_atr * (period - 1) as f64 + tr) / period as f64,
                &format!("atr step at {}", bar.date),
            )?;
            prev_atr = atr;
            SeriesValueStatus::Available { value: atr }
        };
        points.push(IndicatorPoint {
            date: bar.date.clone(),
            outcome,
        });
    }

    Ok(build_series(
        "atr.v1",
        IndicatorParams::Atr { period },
        currency,
        bars,
        required_bars,
        points,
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

    fn bars_from_closes(closes: &[f64]) -> Vec<OhlcvBar> {
        // Generate valid ascending YYYY-MM-DD dates across months/years.
        let mut year = 2026_u32;
        let mut month = 1_u32;
        let mut day = 1_u32;
        closes
            .iter()
            .map(|&c| {
                let date = format!("{year:04}-{month:02}-{day:02}");
                day += 1;
                if day > 28 {
                    day = 1;
                    month += 1;
                    if month > 12 {
                        month = 1;
                        year += 1;
                    }
                }
                OhlcvBar {
                    date,
                    open: c,
                    high: c,
                    low: c,
                    close: c,
                    volume: Some(1_000.0),
                }
            })
            .collect()
    }

    fn assert_no_non_finite_json<T: Serialize + serde::de::DeserializeOwned>(value: &T) {
        let json = serde_json::to_string(value).expect("serialization should succeed");
        let _round_trip: T = serde_json::from_str(&json)
            .expect("JSON round-trip failed (non-finite float serialized as null)");
    }

    #[test]
    fn sma_matches_reference_vector_and_warmup_status() {
        let bars = bars_from_closes(&[10.0, 12.0, 14.0, 16.0, 18.0]);
        let res = compute_sma(&bars, 3, "USD").unwrap();

        assert_eq!(res.formula_id, "sma.v1");
        assert_eq!(res.currency, "USD");
        assert_eq!(res.required_bars, 3);
        assert_eq!(res.observation_count, 5);
        assert_eq!(res.window_start.as_deref(), Some("2026-01-01"));
        assert_eq!(res.window_end.as_deref(), Some("2026-01-05"));
        assert_eq!(res.disclaimer, PRICE_RETURN_DISCLAIMER);
        assert_eq!(
            res.summary,
            SeriesSummaryStatus::Available {
                available_points: 3,
                warmup_points: 2
            }
        );

        assert_eq!(
            res.points[0].outcome,
            SeriesValueStatus::InsufficientData {
                required: 3,
                actual: 1
            }
        );
        assert_eq!(
            res.points[1].outcome,
            SeriesValueStatus::InsufficientData {
                required: 3,
                actual: 2
            }
        );
        assert_close(
            res.points[2].outcome.value().copied().unwrap(),
            12.0,
            "sma[2]",
        );
        assert_close(
            res.points[3].outcome.value().copied().unwrap(),
            14.0,
            "sma[3]",
        );
        assert_close(
            res.points[4].outcome.value().copied().unwrap(),
            16.0,
            "sma[4]",
        );
        assert_no_non_finite_json(&res);
    }

    #[test]
    fn ema_matches_sma_seeded_reference_vector() {
        // closes = [10, 11, 12, 14, 13], period = 3, k = 0.5
        // seed at idx 2 = (10 + 11 + 12)/3 = 11.0
        // idx 3: 11.0 + 0.5*(14.0 - 11.0) = 12.5
        // idx 4: 12.5 + 0.5*(13.0 - 12.5) = 12.75
        let bars = bars_from_closes(&[10.0, 11.0, 12.0, 14.0, 13.0]);
        let res = compute_ema(&bars, 3, "USD").unwrap();

        assert_eq!(res.formula_id, "ema.v1");
        assert!(!res.points[0].outcome.is_available());
        assert!(!res.points[1].outcome.is_available());
        assert_close(
            res.points[2].outcome.value().copied().unwrap(),
            11.0,
            "ema[2]",
        );
        assert_close(
            res.points[3].outcome.value().copied().unwrap(),
            12.5,
            "ema[3]",
        );
        assert_close(
            res.points[4].outcome.value().copied().unwrap(),
            12.75,
            "ema[4]",
        );
        assert_no_non_finite_json(&res);
    }

    #[test]
    fn wilder_rsi_matches_textbook_14_period_reference_and_extremes() {
        // Classic J. Welles Wilder Jr. / StockCharts 14-period RSI sample.
        let closes = [
            44.34, 44.09, 44.15, 43.61, 44.33, 44.83, 45.10, 45.42, 45.84, 46.08, 45.89, 46.03,
            45.61, 46.28, 46.28, 46.00, 46.03, 46.41, 46.22, 45.64,
        ];
        let bars = bars_from_closes(&closes);
        let res = compute_wilder_rsi(&bars, 14, "USD").unwrap();

        assert_eq!(res.required_bars, 15);
        for p in &res.points[..14] {
            assert_eq!(p.outcome.status_name(), "insufficient_data");
        }

        // Exact reference computed from unrounded Wilder smoothing:
        let mut gains = 0.0;
        let mut losses = 0.0;
        for i in 1..=14 {
            let d = closes[i] - closes[i - 1];
            gains += d.max(0.0);
            losses += (-d).max(0.0);
        }
        let mut ag = gains / 14.0;
        let mut al = losses / 14.0;
        let expected_14 = 100.0 - 100.0 / (1.0 + ag / al);
        assert_close(
            res.points[14].outcome.value().copied().unwrap(),
            expected_14,
            "rsi[14]",
        );
        // Sanity check against published StockCharts value ~70.4641
        assert!((expected_14 - 70.464135021).abs() < 1e-6);

        for idx in 15..closes.len() {
            let d = closes[idx] - closes[idx - 1];
            ag = (ag * 13.0 + d.max(0.0)) / 14.0;
            al = (al * 13.0 + (-d).max(0.0)) / 14.0;
            let expected = 100.0 - 100.0 / (1.0 + ag / al);
            assert_close(
                res.points[idx].outcome.value().copied().unwrap(),
                expected,
                &format!("rsi[{idx}]"),
            );
        }

        // All-gain -> 100.0
        let up = bars_from_closes(&[10.0, 11.0, 12.0, 13.0, 14.0]);
        let up_rsi = compute_wilder_rsi(&up, 3, "USD").unwrap();
        assert_close(
            up_rsi.points[3].outcome.value().copied().unwrap(),
            100.0,
            "all gain",
        );
        assert_close(
            up_rsi.points[4].outcome.value().copied().unwrap(),
            100.0,
            "all gain 2",
        );

        // All-loss -> 0.0
        let down = bars_from_closes(&[14.0, 13.0, 12.0, 11.0, 10.0]);
        let down_rsi = compute_wilder_rsi(&down, 3, "USD").unwrap();
        assert_close(
            down_rsi.points[3].outcome.value().copied().unwrap(),
            0.0,
            "all loss",
        );

        // All-flat -> 50.0 (documented neutral convention)
        let flat = bars_from_closes(&[10.0, 10.0, 10.0, 10.0, 10.0]);
        let flat_rsi = compute_wilder_rsi(&flat, 3, "USD").unwrap();
        assert_close(
            flat_rsi.points[3].outcome.value().copied().unwrap(),
            50.0,
            "all flat",
        );
        assert_no_non_finite_json(&res);
        assert_no_non_finite_json(&flat_rsi);
    }

    #[test]
    fn macd_matches_hand_computed_reference_vector() {
        // fast=2 (k=2/3), slow=3 (k=1/2), signal=2 (k=2/3)
        // required_bars = 3 + 2 - 1 = 4 (first available at index 3)
        let closes = [10.0, 12.0, 15.0, 14.0, 18.0];
        let bars = bars_from_closes(&closes);
        let res = compute_macd(&bars, 2, 3, 2, "USD").unwrap();

        assert_eq!(res.required_bars, 4);
        assert!(!res.points[0].outcome.is_available());
        assert!(!res.points[1].outcome.is_available());
        assert!(!res.points[2].outcome.is_available());

        // fast EMA(2): seed idx1 = 11.0; idx2 = 11 + (2/3)*(15-11) = 41/3
        // idx3 = 41/3 + (2/3)*(14 - 41/3) = 125/9
        // idx4 = 125/9 + (2/3)*(18 - 125/9) = 449/27
        let f2 = 41.0 / 3.0;
        let f3 = f2 + (2.0 / 3.0) * (14.0 - f2);
        let f4 = f3 + (2.0 / 3.0) * (18.0 - f3);

        // slow EMA(3): seed idx2 = (10+12+15)/3 = 37/3
        // idx3 = 37/3 + 0.5*(14 - 37/3) = 79/6
        // idx4 = 79/6 + 0.5*(18 - 79/6) = 187/12
        let s2 = 37.0 / 3.0;
        let s3 = s2 + 0.5 * (14.0 - s2);
        let s4 = s3 + 0.5 * (18.0 - s3);

        let m2 = f2 - s2;
        let m3 = f3 - s3;
        let m4 = f4 - s4;

        let sig3 = (m2 + m3) / 2.0;
        let sig4 = sig3 + (2.0 / 3.0) * (m4 - sig3);

        let v3 = res.points[3].outcome.value().copied().unwrap();
        assert_close(v3.macd_line, m3, "macd[3].line");
        assert_close(v3.signal_line, sig3, "macd[3].signal");
        assert_close(v3.histogram, m3 - sig3, "macd[3].hist");

        let v4 = res.points[4].outcome.value().copied().unwrap();
        assert_close(v4.macd_line, m4, "macd[4].line");
        assert_close(v4.signal_line, sig4, "macd[4].signal");
        assert_close(v4.histogram, m4 - sig4, "macd[4].hist");
        assert_no_non_finite_json(&res);

        // Invalid fast >= slow rejected
        assert!(matches!(
            compute_macd(&bars, 3, 3, 2, "USD"),
            Err(QuantError::InvalidParameter {
                parameter: "fast",
                ..
            })
        ));
    }

    #[test]
    fn bollinger_bands_match_population_std_dev_reference() {
        // Window [2, 4, 4, 4, 5, 5, 7, 9]: mean=5.0, pop var=4.0, pop std=2.0
        let bars = bars_from_closes(&[2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0]);
        let res = compute_bollinger_bands(&bars, 8, 2.0, "USD").unwrap();

        assert_eq!(res.formula_id, "bollinger_bands.v1");
        let v = res.points[7].outcome.value().copied().unwrap();
        assert_close(v.middle, 5.0, "bb.middle");
        assert_close(v.upper, 9.0, "bb.upper");
        assert_close(v.lower, 1.0, "bb.lower");

        // Constant series has upper == middle == lower
        let flat = bars_from_closes(&[25.0, 25.0, 25.0, 25.0]);
        let flat_bb = compute_bollinger_bands(&flat, 3, 2.0, "USD").unwrap();
        let fv = flat_bb.points[3].outcome.value().copied().unwrap();
        assert_close(fv.middle, 25.0, "flat middle");
        assert_close(fv.upper, 25.0, "flat upper");
        assert_close(fv.lower, 25.0, "flat lower");
        assert_no_non_finite_json(&res);
    }

    #[test]
    fn atr_matches_wilder_reference_vector() {
        let bars = vec![
            OhlcvBar::new("2026-01-01", 10.0, 11.0, 9.0, 10.0, None).unwrap(),
            // TR1 = max(12-10=2, |12-10|=2, |10-10|=0) = 2.0
            OhlcvBar::new("2026-01-02", 10.5, 12.0, 10.0, 11.5, None).unwrap(),
            // TR2 = max(13-9=4, |13-11.5|=1.5, |9-11.5|=2.5) = 4.0
            OhlcvBar::new("2026-01-03", 11.0, 13.0, 9.0, 10.0, None).unwrap(),
            // Gap up! TR3 = max(15-13=2, |15-10|=5, |13-10|=3) = 5.0
            OhlcvBar::new("2026-01-04", 13.5, 15.0, 13.0, 14.0, None).unwrap(),
            // Gap down! TR4 = max(11-8=3, |11-14|=3, |8-14|=6) = 6.0
            OhlcvBar::new("2026-01-05", 10.0, 11.0, 8.0, 9.0, None).unwrap(),
        ];
        let res = compute_atr(&bars, 3, "USD").unwrap();

        assert_eq!(res.required_bars, 4);
        assert!(!res.points[0].outcome.is_available());
        assert!(!res.points[1].outcome.is_available());
        assert!(!res.points[2].outcome.is_available());

        // Seed ATR(3) = (2 + 4 + 5) / 3 = 11/3
        let atr3 = 11.0 / 3.0;
        // Wilder step = (atr3 * 2 + 6) / 3 = 40/9
        let atr4 = (atr3 * 2.0 + 6.0) / 3.0;
        assert_close(
            res.points[3].outcome.value().copied().unwrap(),
            atr3,
            "atr[3]",
        );
        assert_close(
            res.points[4].outcome.value().copied().unwrap(),
            atr4,
            "atr[4]",
        );
        assert_no_non_finite_json(&res);
    }

    #[test]
    fn empty_and_short_windows_emit_insufficient_data_without_panic() {
        let empty: Vec<OhlcvBar> = vec![];
        let sma_empty = compute_sma(&empty, 20, "USD").unwrap();
        assert_eq!(
            sma_empty.summary,
            SeriesSummaryStatus::InsufficientData {
                required: 20,
                actual: 0
            }
        );
        assert!(sma_empty.points.is_empty());

        let short = bars_from_closes(&[100.0, 101.0, 102.0]);
        let rsi_short = compute_wilder_rsi(&short, 14, "USD").unwrap();
        assert_eq!(
            rsi_short.summary,
            SeriesSummaryStatus::InsufficientData {
                required: 15,
                actual: 3
            }
        );
        assert!(rsi_short.points.iter().all(|p| !p.outcome.is_available()));
        assert_no_non_finite_json(&rsi_short);
    }

    #[test]
    fn rejects_non_finite_negative_invalid_ohlc_and_unsorted_inputs() {
        assert!(matches!(
            OhlcvBar::new("2026-01-01", f64::NAN, 10.0, 9.0, 10.0, None),
            Err(QuantError::NonFiniteValue { .. })
        ));
        assert!(matches!(
            OhlcvBar::new("2026-01-01", f64::INFINITY, 10.0, 9.0, 10.0, None),
            Err(QuantError::NonFiniteValue { .. })
        ));
        assert!(matches!(
            OhlcvBar::new("2026-01-01", 10.0, 10.0, -1.0, 10.0, None),
            Err(QuantError::NegativeValue { .. })
        ));
        assert!(matches!(
            OhlcvBar::new("2026-01-01", 10.0, 9.0, 11.0, 10.0, None),
            Err(QuantError::InvalidOhlcBounds { .. })
        ));
        assert!(matches!(
            OhlcvBar::new("2026-02-29", 10.0, 10.0, 10.0, 10.0, None),
            Err(QuantError::InvalidDate { .. })
        ));

        let unsorted = vec![
            OhlcvBar::new("2026-01-02", 10.0, 10.0, 10.0, 10.0, None).unwrap(),
            OhlcvBar::new("2026-01-01", 10.0, 10.0, 10.0, 10.0, None).unwrap(),
        ];
        assert!(matches!(
            compute_sma(&unsorted, 1, "USD"),
            Err(QuantError::NonAscendingDate { .. })
        ));
    }
}
