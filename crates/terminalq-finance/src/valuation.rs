//! Exact integer-backed portfolio valuation and server-owned display formatting.
//!
//! All monetary amounts are computed in integer cents (`i64`) and all weights
//! are computed in integer tenths of a percent (`i64`, e.g. `221` = `22.1%`)
//! using `i128`/`u128` intermediates to eliminate floating-point drift.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::{EM_DASH, FinanceError, MINUS_SIGN, NBSP};

/// Server-owned security classification determining cap eligibility and asset-mix bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetClass {
    /// Single-issuer common equity (e.g. `AAPL`, `MSFT`, `NVDA`).
    SingleNameEquity,
    /// Diversified broad-market equity ETF (e.g. `VTI`, `VXUS`).
    BroadMarketEtf,
    /// Diversified fixed-income ETF (e.g. `BND`).
    FixedIncomeEtf,
    /// Cash and cash equivalents (`CASH`).
    Cash,
}

impl AssetClass {
    /// Explicit single-name concentration cap eligibility (PRD D002 / R005).
    ///
    /// Only single-issuer equities are eligible for single-name cap checks;
    /// broad-market ETFs, fixed-income ETFs, and cash are explicitly excluded.
    pub const fn cap_eligible(self) -> bool {
        matches!(self, Self::SingleNameEquity)
    }

    /// Returns `true` if this asset class belongs to the equity allocation bucket.
    pub const fn is_equity(self) -> bool {
        matches!(self, Self::SingleNameEquity | Self::BroadMarketEtf)
    }

    /// Returns `true` if this asset class belongs to the fixed-income allocation bucket.
    pub const fn is_fixed_income(self) -> bool {
        matches!(self, Self::FixedIncomeEtf)
    }

    /// Returns `true` if this asset class belongs to the cash allocation bucket.
    pub const fn is_cash(self) -> bool {
        matches!(self, Self::Cash)
    }
}

/// Scale factor (`10^8`) used for exact integer rounding when valuing fractional
/// share quantities against integer minor-unit prices.
const FRACTIONAL_SHARE_SCALE: i128 = 100_000_000;

/// Raw holding input provided to the valuation engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HoldingInput {
    pub symbol: String,
    pub name: String,
    pub asset_class: AssetClass,
    /// Exact non-negative share quantity (supports fractional shares such as `12.3456`).
    pub shares: Option<f64>,
    pub market_value_cents: i64,
    pub last_price_cents: Option<i64>,
    /// Daily price change in basis points (1 bp = 0.01%, e.g. `84` => `+0.84%`).
    pub change_bps: Option<i64>,
    /// Optional cost basis in the portfolio base currency's minor units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_basis_cents: Option<i64>,
    /// Optional industry/sector label for the holding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sector: Option<String>,
    /// Original holding ISO 4217 currency code prior to FX normalization (`None` when matching portfolio base).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_currency: Option<String>,
    /// Original holding market value in `source_currency` prior to FX normalization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_market_value: Option<f64>,
    /// Deterministic FX multiplier applied to normalize `source_market_value` into the portfolio base currency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_rate_applied: Option<f64>,
    /// Observation date (`YYYY-MM-DD`) of the FX rate applied during normalization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_as_of: Option<String>,
}

impl HoldingInput {
    /// Constructs a priced equity or ETF holding from whole share count and quote minor units.
    pub fn from_shares_and_price(
        symbol: impl Into<String>,
        name: impl Into<String>,
        asset_class: AssetClass,
        shares: u64,
        last_price_cents: i64,
        change_bps: Option<i64>,
    ) -> Result<Self, FinanceError> {
        let symbol = symbol.into();
        if last_price_cents < 0 {
            return Err(FinanceError::NegativePrice {
                symbol,
                price_cents: last_price_cents,
            });
        }
        let shares_i64 = i64::try_from(shares).map_err(|_| FinanceError::ArithmeticOverflow {
            context: "share count conversion",
        })?;
        let market_value_cents =
            shares_i64
                .checked_mul(last_price_cents)
                .ok_or(FinanceError::ArithmeticOverflow {
                    context: "position market value",
                })?;
        Ok(Self {
            symbol,
            name: name.into(),
            asset_class,
            shares: Some(shares as f64),
            market_value_cents,
            last_price_cents: Some(last_price_cents),
            change_bps,
            cost_basis_cents: None,
            sector: None,
            source_currency: None,
            source_market_value: None,
            fx_rate_applied: None,
            fx_as_of: None,
        })
    }

    /// Constructs a priced equity or ETF holding from a fractional share quantity
    /// (such as `12.3456`) and quote minor units without truncating shares.
    pub fn from_fractional_shares_and_price(
        symbol: impl Into<String>,
        name: impl Into<String>,
        asset_class: AssetClass,
        shares: f64,
        last_price_cents: i64,
        change_bps: Option<i64>,
    ) -> Result<Self, FinanceError> {
        let symbol = symbol.into();
        if !shares.is_finite() || shares < 0.0 {
            return Err(FinanceError::InvalidShares {
                symbol,
                shares: shares.to_string(),
            });
        }
        if last_price_cents < 0 {
            return Err(FinanceError::NegativePrice {
                symbol,
                price_cents: last_price_cents,
            });
        }
        let canonical_shares = if shares == 0.0 { 0.0 } else { shares };
        let scaled_shares_f64 = (canonical_shares * (FRACTIONAL_SHARE_SCALE as f64)).round();
        if !scaled_shares_f64.is_finite() || scaled_shares_f64 >= (i128::MAX as f64) {
            return Err(FinanceError::ArithmeticOverflow {
                context: "fractional share scaling",
            });
        }
        let scaled_shares = scaled_shares_f64 as i128;
        let numerator = scaled_shares
            .checked_mul(i128::from(last_price_cents))
            .ok_or(FinanceError::ArithmeticOverflow {
                context: "fractional position market value",
            })?;
        let rounded = div_round_half_away_from_zero(numerator, FRACTIONAL_SHARE_SCALE)?;
        let market_value_cents =
            i64::try_from(rounded).map_err(|_| FinanceError::ArithmeticOverflow {
                context: "fractional position market value i64",
            })?;
        Ok(Self {
            symbol,
            name: name.into(),
            asset_class,
            shares: Some(canonical_shares),
            market_value_cents,
            last_price_cents: Some(last_price_cents),
            change_bps,
            cost_basis_cents: None,
            sector: None,
            source_currency: None,
            source_market_value: None,
            fx_rate_applied: None,
            fx_as_of: None,
        })
    }

    /// Constructs a holding with a known market value but missing quote/change (`null` -> `—`).
    pub fn with_missing_quote(
        symbol: impl Into<String>,
        name: impl Into<String>,
        asset_class: AssetClass,
        market_value_cents: i64,
    ) -> Self {
        Self {
            symbol: symbol.into(),
            name: name.into(),
            asset_class,
            shares: None,
            market_value_cents,
            last_price_cents: None,
            change_bps: None,
            cost_basis_cents: None,
            sector: None,
            source_currency: None,
            source_market_value: None,
            fx_rate_applied: None,
            fx_as_of: None,
        }
    }

    /// Constructs the portfolio `CASH` position (`last_price: None`, `change_bps: None`).
    pub fn cash(market_value_cents: i64) -> Self {
        Self {
            symbol: "CASH".to_string(),
            name: "Cash".to_string(),
            asset_class: AssetClass::Cash,
            shares: None,
            market_value_cents,
            last_price_cents: None,
            change_bps: None,
            cost_basis_cents: None,
            sector: None,
            source_currency: None,
            source_market_value: None,
            fx_rate_applied: None,
            fx_as_of: None,
        }
    }
}

/// Server-valued holding with exact weights, cap eligibility, and verbatim display strings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValuedHolding {
    pub symbol: String,
    pub name: String,
    pub asset_class: AssetClass,
    pub cap_eligible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shares: Option<f64>,
    pub market_value_cents: i64,
    pub market_value: f64,
    pub market_value_display: String,
    pub weight_tenths_pct: i64,
    pub weight_pct: f64,
    pub weight_display: String,
    pub last_price_cents: Option<i64>,
    pub last_price: Option<f64>,
    pub last_display: String,
    pub change_bps: Option<i64>,
    pub change_pct: Option<f64>,
    pub change_display: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_basis_cents: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_basis: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_market_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_rate_applied: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_as_of: Option<String>,
    pub flags: Vec<String>,
}

/// Server-valued portfolio snapshot with exact totals and weight-sum metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValuedPortfolio {
    pub as_of: String,
    pub currency: String,
    pub total_value_cents: i64,
    pub total_value: f64,
    pub total_value_display: String,
    pub weight_sum_tenths_pct: i64,
    pub weight_sum_pct: f64,
    pub holdings: Vec<ValuedHolding>,
}

impl ValuedPortfolio {
    /// Returns `true` when rounded 1-dp position weights sum to `100.0 ± 0.1`.
    pub const fn is_weight_sum_within_tolerance(&self) -> bool {
        (self.weight_sum_tenths_pct - 1000).abs() <= 1
    }

    /// Looks up a valued holding by exact symbol.
    pub fn holding(&self, symbol: &str) -> Option<&ValuedHolding> {
        self.holdings.iter().find(|h| h.symbol == symbol)
    }
}

/// Rounds `value_cents / total_cents * 100` to nearest tenth of a percent (half away from zero).
pub fn round_weight_tenths_pct(value_cents: i64, total_cents: i64) -> Result<i64, FinanceError> {
    if total_cents <= 0 {
        return Err(FinanceError::NonPositiveTotalValue { total_cents });
    }
    let numerator = i128::from(value_cents) * 1000;
    let denom = i128::from(total_cents);
    let rounded = div_round_half_away_from_zero(numerator, denom)?;
    i64::try_from(rounded).map_err(|_| FinanceError::ArithmeticOverflow {
        context: "weight tenths percentage",
    })
}

/// Computes `|pts_tenths| / 1000 * total_minor_units` in whole major currency units,
/// rounded to the nearest `50` major units using exact `u128` arithmetic
/// scaled by [`currency_minor_unit_scale`] (`1` for `JPY`/`KRW`, `100` for
/// two-decimal currencies such as `USD`/`EUR`/`GBP`).
pub fn round_move_currency_50(
    pts_tenths: i64,
    total_minor_units: i64,
    currency: &str,
) -> Result<u64, FinanceError> {
    if total_minor_units <= 0 {
        return Err(FinanceError::NonPositiveTotalValue {
            total_cents: total_minor_units,
        });
    }
    let abs_pts = u128::from(pts_tenths.unsigned_abs());
    let total = u128::from(total_minor_units.unsigned_abs());
    let minor_scale = u128::from(currency_minor_unit_scale(currency));
    // 50 major units expressed in milli-minor-units = 50 * minor_scale * 1000.
    let fifty_major_milli_minor = 50u128
        .checked_mul(minor_scale)
        .and_then(|v| v.checked_mul(1_000))
        .ok_or(FinanceError::ArithmeticOverflow {
            context: "move approximation currency scale",
        })?;
    let numerator = abs_pts
        .checked_mul(total)
        .ok_or(FinanceError::ArithmeticOverflow {
            context: "move approximation numerator",
        })?;
    let q = numerator / fifty_major_milli_minor;
    let r = numerator % fifty_major_milli_minor;
    let units_of_50 = if r >= fifty_major_milli_minor - r {
        q.checked_add(1).ok_or(FinanceError::ArithmeticOverflow {
            context: "move approximation rounding",
        })?
    } else {
        q
    };
    let major_units = units_of_50
        .checked_mul(50)
        .ok_or(FinanceError::ArithmeticOverflow {
            context: "move approximation major units",
        })?;
    u64::try_from(major_units).map_err(|_| FinanceError::ArithmeticOverflow {
        context: "move approximation u64",
    })
}

/// Computes `|pts_tenths| / 1000 * total_cents` rounded to the nearest `$50` in whole dollars.
///
/// Uses integer `u128` arithmetic (half away from zero) so results like:
/// - `7.1 pts` of `$121,890.05` -> `$8,650`
/// - `12.1 pts` of `$121,890.05` -> `$14,750`
/// - `9.2 pts` of `$121,890.05` -> `$11,200`
///
/// All results are 100% deterministic across platforms.
pub fn round_move_dollars_50(pts_tenths: i64, total_cents: i64) -> Result<u64, FinanceError> {
    round_move_currency_50(pts_tenths, total_cents, "USD")
}

/// Formats whole major currency units with thousands separators and the
/// currency's symbol or ISO code (`USD` -> `"$8,650"`, `EUR` -> `"€8,650"`,
/// `JPY` -> `"¥127,600"`).
pub fn format_currency_whole(major_units: u64, currency: &str) -> String {
    let code = currency.trim().to_ascii_uppercase();
    let formatted = format_with_commas(major_units);
    let prefix = currency_symbol_prefix(&code);
    if prefix.is_empty() {
        format!("{code} {formatted}")
    } else {
        format!("{prefix}{formatted}")
    }
}

/// Formats a `50`-unit-rounded move approximation verbatim with non-breaking
/// space `\u{00A0}` and currency-aware symbol (`"≈\u{00A0}$8,650"`,
/// `"≈\u{00A0}€8,650"`, `"≈\u{00A0}¥127,600"`).
pub fn format_approx_move_50(
    pts_tenths: i64,
    total_minor_units: i64,
    currency: &str,
) -> Result<String, FinanceError> {
    let major_units = round_move_currency_50(pts_tenths, total_minor_units, currency)?;
    Ok(format!(
        "≈{NBSP}{}",
        format_currency_whole(major_units, currency)
    ))
}

/// Formats a `$50`-rounded move approximation verbatim with non-breaking space `\u{00A0}`:
/// e.g. `"≈\u{00A0}$8,650"`.
pub fn format_approx_usd_50(pts_tenths: i64, total_cents: i64) -> Result<String, FinanceError> {
    format_approx_move_50(pts_tenths, total_cents, "USD")
}

/// Returns the ISO 4217 minor-unit decimal exponent (`0` for zero-decimal
/// currencies such as `JPY` and `KRW`; `2` for standard two-decimal currencies).
pub fn currency_minor_unit_exponent(currency: &str) -> u32 {
    match currency.trim().to_ascii_uppercase().as_str() {
        "JPY" | "KRW" => 0,
        _ => 2,
    }
}

/// Returns the minor-unit scale factor (`1` for zero-decimal currencies such as
/// `JPY`, `100` for two-decimal currencies such as `USD`/`EUR`/`GBP`).
pub fn currency_minor_unit_scale(currency: &str) -> u64 {
    match currency_minor_unit_exponent(currency) {
        0 => 1,
        2 => 100,
        exp => 10u64.pow(exp),
    }
}

/// Converts integer minor units into a floating-point major currency value
/// using the currency's ISO 4217 minor-unit exponent (`0` for `JPY`, `2` for `USD`).
#[inline]
pub fn minor_units_to_f64(minor_units: i64, currency: &str) -> f64 {
    let scale = currency_minor_unit_scale(currency) as f64;
    (minor_units as f64) / scale
}

/// Formats integer minor units with the appropriate currency symbol and decimal
/// precision (`USD` -> `"$121,890.05"`, `EUR` -> `"€1,000.00"`, `GBP` -> `"£1,000.00"`,
/// `JPY` -> `"¥150,000"` without 100× scaling distortion).
pub fn format_currency_minor_units(minor_units: i64, currency: &str) -> String {
    let code = currency.trim().to_ascii_uppercase();
    let exponent = currency_minor_unit_exponent(&code);
    let negative = minor_units < 0;
    let abs = minor_units.unsigned_abs();
    let formatted_amount = if exponent == 0 {
        format_with_commas(abs)
    } else {
        let scale = 10u64.pow(exponent);
        let whole = abs / scale;
        let frac = abs % scale;
        let width = exponent as usize;
        format!("{}.{frac:0width$}", format_with_commas(whole))
    };

    let prefix = currency_symbol_prefix(&code);

    if prefix.is_empty() {
        if negative {
            format!("{MINUS_SIGN}{code} {formatted_amount}")
        } else {
            format!("{code} {formatted_amount}")
        }
    } else if negative {
        format!("{MINUS_SIGN}{prefix}{formatted_amount}")
    } else {
        format!("{prefix}{formatted_amount}")
    }
}

/// Formats an optional quote price in currency minor units (`None` -> `"—"`,
/// `Some(22418)` in `USD` -> `"224.18"`, `Some(15000)` in `JPY` -> `"15,000"`).
pub fn format_price_minor_units(price_minor_units: Option<i64>, currency: &str) -> String {
    match price_minor_units {
        None => EM_DASH.to_string(),
        Some(units) => {
            let exponent = currency_minor_unit_exponent(currency);
            let negative = units < 0;
            let abs = units.unsigned_abs();
            let formatted = if exponent == 0 {
                format_with_commas(abs)
            } else {
                let scale = 10u64.pow(exponent);
                let whole = abs / scale;
                let frac = abs % scale;
                let width = exponent as usize;
                format!("{}.{frac:0width$}", format_with_commas(whole))
            };
            if negative {
                format!("{MINUS_SIGN}{formatted}")
            } else {
                formatted
            }
        }
    }
}

/// Formats integer cents as USD with thousands separators and 2 decimal places (`"$121,890.05"`).
pub fn format_usd_cents(cents: i64) -> String {
    let negative = cents < 0;
    let abs = cents.unsigned_abs();
    let whole = abs / 100;
    let frac = abs % 100;
    let formatted_whole = format_with_commas(whole);
    if negative {
        format!("{MINUS_SIGN}${formatted_whole}.{frac:02}")
    } else {
        format!("${formatted_whole}.{frac:02}")
    }
}

/// Formats whole USD dollars with thousands separators (`"$8,650"`).
pub fn format_usd_whole(dollars: u64) -> String {
    format!("${}", format_with_commas(dollars))
}

/// Formats an optional quote price in cents (`Some(22418)` -> `"224.18"`, `None` -> `"—"`).
pub fn format_price_cents(price_cents: Option<i64>) -> String {
    match price_cents {
        None => EM_DASH.to_string(),
        Some(cents) => {
            let negative = cents < 0;
            let abs = cents.unsigned_abs();
            let whole = abs / 100;
            let frac = abs % 100;
            let formatted_whole = format_with_commas(whole);
            if negative {
                format!("{MINUS_SIGN}{formatted_whole}.{frac:02}")
            } else {
                format!("{formatted_whole}.{frac:02}")
            }
        }
    }
}

/// Formats an optional percentage change in basis points:
/// `Some(84)` -> `"+0.84%"`, `Some(-42)` -> `"−0.42%"`, `Some(0)` -> `"0.00%"`, `None` -> `"—"`.
pub fn format_change_bps(change_bps: Option<i64>) -> String {
    match change_bps {
        None => EM_DASH.to_string(),
        Some(0) => "0.00%".to_string(),
        Some(bps) => {
            let abs = bps.unsigned_abs();
            let whole = abs / 100;
            let frac = abs % 100;
            if bps > 0 {
                format!("+{whole}.{frac:02}%")
            } else {
                format!("{MINUS_SIGN}{whole}.{frac:02}%")
            }
        }
    }
}

/// Formats tenths of a percent to 1 decimal place (`221` -> `"22.1%"`).
pub fn format_tenths_pct(tenths: i64) -> String {
    let abs = tenths.unsigned_abs();
    let whole = abs / 10;
    let frac = abs % 10;
    if tenths < 0 {
        format!("{MINUS_SIGN}{whole}.{frac}%")
    } else {
        format!("{whole}.{frac}%")
    }
}

/// Formats a signed percentage-point delta (`92` -> `"+9.2 pts"`, `-121` -> `"−12.1 pts"`).
pub fn format_signed_pts(tenths: i64) -> String {
    let abs = tenths.unsigned_abs();
    let whole = abs / 10;
    let frac = abs % 10;
    if tenths > 0 {
        format!("+{whole}.{frac} pts")
    } else if tenths < 0 {
        format!("{MINUS_SIGN}{whole}.{frac} pts")
    } else {
        "0.0 pts".to_string()
    }
}

/// Formats an unsigned percentage-point magnitude (`71` -> `"7.1 pts"`).
pub fn format_unsigned_pts(tenths: i64) -> String {
    let abs = tenths.unsigned_abs();
    let whole = abs / 10;
    let frac = abs % 10;
    format!("{whole}.{frac} pts")
}

/// Values a portfolio from raw holdings using exact integer arithmetic.
pub fn value_portfolio(
    as_of: impl Into<String>,
    currency: impl Into<String>,
    inputs: &[HoldingInput],
) -> Result<ValuedPortfolio, FinanceError> {
    if inputs.is_empty() {
        return Err(FinanceError::EmptyBook);
    }

    let currency = currency.into();
    let mut total_cents: i64 = 0;
    let mut seen_symbols: HashSet<&str> = HashSet::with_capacity(inputs.len());
    for item in inputs {
        if !seen_symbols.insert(item.symbol.as_str()) {
            return Err(FinanceError::DuplicateSymbol {
                symbol: item.symbol.clone(),
            });
        }
        if let Some(shares) = item.shares {
            if !shares.is_finite() || shares < 0.0 {
                return Err(FinanceError::InvalidShares {
                    symbol: item.symbol.clone(),
                    shares: shares.to_string(),
                });
            }
        }
        if item.market_value_cents < 0 {
            return Err(FinanceError::NegativePositionValue {
                symbol: item.symbol.clone(),
                market_value_cents: item.market_value_cents,
            });
        }
        if let Some(price) = item.last_price_cents {
            if price < 0 {
                return Err(FinanceError::NegativePrice {
                    symbol: item.symbol.clone(),
                    price_cents: price,
                });
            }
        }
        if let Some(cost_basis) = item.cost_basis_cents {
            if cost_basis < 0 {
                return Err(FinanceError::NegativeCostBasis {
                    symbol: item.symbol.clone(),
                    cost_basis_cents: cost_basis,
                });
            }
        }
        let fx_present_count = usize::from(item.source_currency.is_some())
            + usize::from(item.source_market_value.is_some())
            + usize::from(item.fx_rate_applied.is_some())
            + usize::from(item.fx_as_of.is_some());
        if fx_present_count != 0 && fx_present_count != 4 {
            return Err(FinanceError::InvalidFxProvenance {
                symbol: item.symbol.clone(),
                reason: "FX provenance fields (source_currency, source_market_value, fx_rate_applied, fx_as_of) must be either all present or all absent",
            });
        }
        if let Some(ref src_ccy) = item.source_currency {
            let valid_iso = src_ccy.len() == 3 && src_ccy.chars().all(|c| c.is_ascii_uppercase());
            if !valid_iso {
                return Err(FinanceError::InvalidFxProvenance {
                    symbol: item.symbol.clone(),
                    reason: "source_currency must be a 3-letter uppercase ISO 4217 code",
                });
            }
        }
        if let Some(source_mv) = item.source_market_value {
            if !source_mv.is_finite() || source_mv < 0.0 {
                return Err(FinanceError::InvalidFxProvenance {
                    symbol: item.symbol.clone(),
                    reason: "source_market_value must be finite and non-negative",
                });
            }
        }
        if let Some(fx_rate) = item.fx_rate_applied {
            if !fx_rate.is_finite() || fx_rate <= 0.0 {
                return Err(FinanceError::InvalidFxProvenance {
                    symbol: item.symbol.clone(),
                    reason: "fx_rate_applied must be finite and strictly positive",
                });
            }
        }
        if let Some(ref fx_date) = item.fx_as_of {
            if !is_valid_iso_date_yyyy_mm_dd(fx_date) {
                return Err(FinanceError::InvalidFxProvenance {
                    symbol: item.symbol.clone(),
                    reason: "fx_as_of must be a valid YYYY-MM-DD date",
                });
            }
        }
        total_cents = total_cents.checked_add(item.market_value_cents).ok_or(
            FinanceError::ArithmeticOverflow {
                context: "portfolio total market value",
            },
        )?;
    }

    if total_cents <= 0 {
        return Err(FinanceError::NonPositiveTotalValue { total_cents });
    }

    let mut holdings = Vec::with_capacity(inputs.len());
    let mut weight_sum_tenths_pct: i64 = 0;

    for item in inputs {
        let weight_tenths_pct = round_weight_tenths_pct(item.market_value_cents, total_cents)?;
        weight_sum_tenths_pct = weight_sum_tenths_pct.checked_add(weight_tenths_pct).ok_or(
            FinanceError::ArithmeticOverflow {
                context: "portfolio weight sum",
            },
        )?;

        let canonical_shares = item.shares.map(|s| if s == 0.0 { 0.0 } else { s });
        let canonical_source_mv = item
            .source_market_value
            .map(|v| if v == 0.0 { 0.0 } else { v });

        holdings.push(ValuedHolding {
            symbol: item.symbol.clone(),
            name: item.name.clone(),
            asset_class: item.asset_class,
            cap_eligible: item.asset_class.cap_eligible(),
            shares: canonical_shares,
            market_value_cents: item.market_value_cents,
            market_value: minor_units_to_f64(item.market_value_cents, &currency),
            market_value_display: format_currency_minor_units(item.market_value_cents, &currency),
            weight_tenths_pct,
            weight_pct: tenths_to_f64(weight_tenths_pct),
            weight_display: format_tenths_pct(weight_tenths_pct),
            last_price_cents: item.last_price_cents,
            last_price: item
                .last_price_cents
                .map(|p| minor_units_to_f64(p, &currency)),
            last_display: format_price_minor_units(item.last_price_cents, &currency),
            change_bps: item.change_bps,
            change_pct: item.change_bps.map(bps_to_f64),
            change_display: format_change_bps(item.change_bps),
            cost_basis_cents: item.cost_basis_cents,
            cost_basis: item
                .cost_basis_cents
                .map(|cb| minor_units_to_f64(cb, &currency)),
            sector: item.sector.clone(),
            source_currency: item.source_currency.clone(),
            source_market_value: canonical_source_mv,
            fx_rate_applied: item.fx_rate_applied,
            fx_as_of: item.fx_as_of.clone(),
            flags: Vec::new(),
        });
    }

    let total_value = minor_units_to_f64(total_cents, &currency);
    let total_value_display = format_currency_minor_units(total_cents, &currency);
    Ok(ValuedPortfolio {
        as_of: as_of.into(),
        currency,
        total_value_cents: total_cents,
        total_value,
        total_value_display,
        weight_sum_tenths_pct,
        weight_sum_pct: tenths_to_f64(weight_sum_tenths_pct),
        holdings,
    })
}

/// Returns the canonical Night Wire synthetic demo book holdings totaling `$121,890.05`.
pub fn demo_holdings() -> Vec<HoldingInput> {
    vec![
        HoldingInput {
            symbol: "AAPL".to_string(),
            name: "Apple Inc.".to_string(),
            asset_class: AssetClass::SingleNameEquity,
            shares: Some(120.0),
            market_value_cents: 2_690_160,
            last_price_cents: Some(22_418),
            change_bps: Some(84),
            cost_basis_cents: None,
            sector: None,
            source_currency: None,
            source_market_value: None,
            fx_rate_applied: None,
            fx_as_of: None,
        },
        HoldingInput {
            symbol: "MSFT".to_string(),
            name: "Microsoft Corp.".to_string(),
            asset_class: AssetClass::SingleNameEquity,
            shares: Some(44.0),
            market_value_cents: 1_815_220,
            last_price_cents: Some(41_255),
            change_bps: Some(-42),
            cost_basis_cents: None,
            sector: None,
            source_currency: None,
            source_market_value: None,
            fx_rate_applied: None,
            fx_as_of: None,
        },
        HoldingInput {
            symbol: "VTI".to_string(),
            name: "Vanguard Total Stock Market ETF".to_string(),
            asset_class: AssetClass::BroadMarketEtf,
            shares: Some(180.0),
            market_value_cents: 5_169_600,
            last_price_cents: Some(28_720),
            change_bps: Some(31),
            cost_basis_cents: None,
            sector: None,
            source_currency: None,
            source_market_value: None,
            fx_rate_applied: None,
            fx_as_of: None,
        },
        HoldingInput {
            symbol: "NVDA".to_string(),
            name: "NVIDIA Corp.".to_string(),
            asset_class: AssetClass::SingleNameEquity,
            shares: Some(55.0),
            market_value_cents: 981_200,
            last_price_cents: Some(17_840),
            change_bps: Some(192),
            cost_basis_cents: None,
            sector: None,
            source_currency: None,
            source_market_value: None,
            fx_rate_applied: None,
            fx_as_of: None,
        },
        HoldingInput {
            symbol: "VXUS".to_string(),
            name: "Vanguard Total International Stock ETF".to_string(),
            asset_class: AssetClass::BroadMarketEtf,
            shares: Some(110.0),
            market_value_cents: 705_100,
            last_price_cents: Some(6_410),
            change_bps: Some(-18),
            cost_basis_cents: None,
            sector: None,
            source_currency: None,
            source_market_value: None,
            fx_rate_applied: None,
            fx_as_of: None,
        },
        HoldingInput {
            symbol: "BND".to_string(),
            name: "Vanguard Total Bond Market ETF".to_string(),
            asset_class: AssetClass::FixedIncomeEtf,
            shares: Some(85.0),
            market_value_cents: 627_725,
            last_price_cents: Some(7_385),
            change_bps: Some(6),
            cost_basis_cents: None,
            sector: None,
            source_currency: None,
            source_market_value: None,
            fx_rate_applied: None,
            fx_as_of: None,
        },
        HoldingInput::cash(200_000),
    ]
}

/// Values the canonical Night Wire demo book (`2026-12-22T21:00:00Z`, `USD`, `$121,890.05`).
pub fn value_demo_book() -> ValuedPortfolio {
    value_portfolio("2026-12-22T21:00:00Z", "USD", &demo_holdings())
        .expect("canonical demo book must always be valid")
}

#[inline]
pub(crate) fn tenths_to_f64(tenths: i64) -> f64 {
    (tenths as f64) / 10.0
}

#[inline]
pub(crate) fn bps_to_f64(bps: i64) -> f64 {
    (bps as f64) / 100.0
}

#[inline]
fn div_round_half_away_from_zero(numerator: i128, denom: i128) -> Result<i128, FinanceError> {
    if denom <= 0 {
        return Err(FinanceError::ArithmeticOverflow {
            context: "division by non-positive denominator",
        });
    }
    let q = numerator / denom;
    let r = numerator % denom;
    let abs_r = r.unsigned_abs();
    let abs_d = denom.unsigned_abs();
    // 2 * |r| >= denom expressed without overflow even when denom == i128::MAX.
    if abs_r >= abs_d - abs_r {
        let step = if numerator >= 0 { 1 } else { -1 };
        q.checked_add(step).ok_or(FinanceError::ArithmeticOverflow {
            context: "half-away-from-zero rounding",
        })
    } else {
        Ok(q)
    }
}

fn currency_symbol_prefix(code: &str) -> &'static str {
    match code {
        "USD" => "$",
        "EUR" => "€",
        "GBP" => "£",
        "JPY" => "¥",
        "KRW" => "₩",
        "CAD" => "CA$",
        "AUD" => "A$",
        _ => "",
    }
}

fn is_valid_iso_date_yyyy_mm_dd(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let year = match parse_ascii_u32(&bytes[0..4]) {
        Some(y) if (1900..=9999).contains(&y) => y,
        _ => return false,
    };
    let month = match parse_ascii_u32(&bytes[5..7]) {
        Some(m) if (1..=12).contains(&m) => m,
        _ => return false,
    };
    let day = match parse_ascii_u32(&bytes[8..10]) {
        Some(d) => d,
        None => return false,
    };
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if is_leap { 29 } else { 28 }
        }
        _ => return false,
    };
    (1..=max_day).contains(&day)
}

fn parse_ascii_u32(bytes: &[u8]) -> Option<u32> {
    let mut acc: u32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc * 10 + u32::from(b - b'0');
    }
    Some(acc)
}

/// Group integer digits for display without converting large counts to floats.
pub fn format_with_commas(value: u64) -> String {
    let digits = value.to_string();
    let len = digits.len();
    if len <= 3 {
        return digits;
    }
    let mut out = String::with_capacity(len + (len - 1) / 3);
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (len - idx) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
