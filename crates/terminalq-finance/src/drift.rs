//! Portfolio asset-mix drift, megacap cluster concentration, and server-owned
//! mandate vocabulary (PRD R006 / D003).

use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::FinanceError;
use crate::cap_policy::RiskBand;
use crate::valuation::{
    ValuedPortfolio, format_approx_move_50, format_signed_pts, format_tenths_pct,
    round_move_currency_50, round_weight_tenths_pct, tenths_to_f64,
};

/// Default megacap equity cluster symbols tracked in the Night Wire demo book.
pub const DEMO_MEGACAP_SYMBOLS: &[&str] = &["AAPL", "MSFT", "NVDA"];

/// Fixed v1 Night Wire investment horizon vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Horizon {
    #[serde(rename = "5y")]
    FiveYear,
    #[serde(rename = "10y")]
    TenYear,
    #[serde(rename = "20y")]
    TwentyYear,
}

impl Horizon {
    pub const ALL: [Self; 3] = [Self::FiveYear, Self::TenYear, Self::TwentyYear];

    pub const fn value(self) -> &'static str {
        match self {
            Self::FiveYear => "5y",
            Self::TenYear => "10y",
            Self::TwentyYear => "20y",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::FiveYear => "5 years",
            Self::TenYear => "10 years",
            Self::TwentyYear => "15+ years",
        }
    }

    pub const fn short(self) -> &'static str {
        match self {
            Self::FiveYear => "5Y",
            Self::TenYear => "10Y",
            Self::TwentyYear => "15Y+",
        }
    }
}

impl FromStr for Horizon {
    type Err = FinanceError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "5y" => Ok(Self::FiveYear),
            "10y" => Ok(Self::TenYear),
            "20y" => Ok(Self::TwentyYear),
            _ => Err(FinanceError::UnknownHorizon(s.to_string())),
        }
    }
}

/// Fixed v1 Night Wire geographic coverage vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Coverage {
    Us,
    UsDm,
    Global,
}

impl Coverage {
    pub const ALL: [Self; 3] = [Self::Us, Self::UsDm, Self::Global];

    pub const fn value(self) -> &'static str {
        match self {
            Self::Us => "us",
            Self::UsDm => "usdm",
            Self::Global => "global",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Us => "US only",
            Self::UsDm => "US + developed",
            Self::Global => "Global",
        }
    }

    pub const fn short(self) -> &'static str {
        match self {
            Self::Us => "US",
            Self::UsDm => "US+DM",
            Self::Global => "GLOBAL",
        }
    }
}

impl FromStr for Coverage {
    type Err = FinanceError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "us" => Ok(Self::Us),
            "usdm" => Ok(Self::UsDm),
            "global" => Ok(Self::Global),
            _ => Err(FinanceError::UnknownCoverage(s.to_string())),
        }
    }
}

/// Server-owned select option for risk band (`MandateArtifact.options.risk_bands[]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskBandOption {
    pub value: String,
    pub label: String,
    pub short: String,
    pub cap_pct: u8,
}

/// Server-owned select option for horizon (`MandateArtifact.options.horizons[]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HorizonOption {
    pub value: String,
    pub label: String,
    pub short: String,
}

/// Server-owned select option for coverage (`MandateArtifact.options.coverages[]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageOption {
    pub value: String,
    pub label: String,
    pub short: String,
}

/// Server-owned dropdown vocabulary (`MandateArtifact.options`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MandateOptions {
    pub risk_bands: Vec<RiskBandOption>,
    pub horizons: Vec<HorizonOption>,
    pub coverages: Vec<CoverageOption>,
}

/// Active room mandate parameters and verbatim server-owned summaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MandateConfig {
    pub risk_band: RiskBand,
    pub horizon: Horizon,
    pub coverage: Coverage,
}

impl Default for MandateConfig {
    fn default() -> Self {
        Self {
            risk_band: RiskBand::Balanced,
            horizon: Horizon::TenYear,
            coverage: Coverage::UsDm,
        }
    }
}

impl MandateConfig {
    pub const fn new(risk_band: RiskBand, horizon: Horizon, coverage: Coverage) -> Self {
        Self {
            risk_band,
            horizon,
            coverage,
        }
    }

    pub const fn cap_pct(self) -> u8 {
        self.risk_band.cap_pct()
    }

    /// Verbatim `MandateArtifact.summary` (e.g. `"Balanced · 15% cap · 10Y · US+DM"`).
    pub fn summary(self) -> String {
        format!(
            "{} · {}% cap · {} · {}",
            self.risk_band.label(),
            self.risk_band.cap_pct(),
            self.horizon.short(),
            self.coverage.short()
        )
    }

    /// Verbatim header badge (e.g. `"Balanced · 15%"`).
    pub fn header_badge(self) -> String {
        format!("{} · {}%", self.risk_band.label(), self.risk_band.cap_pct())
    }

    /// Long-form mandate description used in footer/fallback copy.
    pub fn long_description(self) -> String {
        format!(
            "Mandate in force: {} · cap {}% · {} horizon · {} coverage.",
            self.risk_band.label(),
            self.risk_band.cap_pct(),
            self.horizon.label(),
            self.coverage.label()
        )
    }

    /// Builds the canonical server-owned `MandateArtifact.options` vocabulary.
    pub fn options() -> MandateOptions {
        MandateOptions {
            risk_bands: RiskBand::ALL
                .into_iter()
                .map(|band| RiskBandOption {
                    value: band.value().to_string(),
                    label: band.label().to_string(),
                    short: band.short().to_string(),
                    cap_pct: band.cap_pct(),
                })
                .collect(),
            horizons: Horizon::ALL
                .into_iter()
                .map(|horizon| HorizonOption {
                    value: horizon.value().to_string(),
                    label: horizon.label().to_string(),
                    short: horizon.short().to_string(),
                })
                .collect(),
            coverages: Coverage::ALL
                .into_iter()
                .map(|coverage| CoverageOption {
                    value: coverage.value().to_string(),
                    label: coverage.label().to_string(),
                    short: coverage.short().to_string(),
                })
                .collect(),
        }
    }
}

/// Target asset-class allocation percentages (`equity + fixed_income + cash == 100`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "TargetMixRaw")]
pub struct TargetMix {
    pub equity_pct: u8,
    pub fixed_income_pct: u8,
    pub cash_pct: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetMixRaw {
    equity_pct: u8,
    fixed_income_pct: u8,
    cash_pct: u8,
}

impl TryFrom<TargetMixRaw> for TargetMix {
    type Error = FinanceError;

    fn try_from(raw: TargetMixRaw) -> Result<Self, Self::Error> {
        Self::new(raw.equity_pct, raw.fixed_income_pct, raw.cash_pct)
    }
}

impl TargetMix {
    /// Validates and constructs a target asset-class allocation summing to 100%.
    pub const fn new(
        equity_pct: u8,
        fixed_income_pct: u8,
        cash_pct: u8,
    ) -> Result<Self, FinanceError> {
        let sum = (equity_pct as u16) + (fixed_income_pct as u16) + (cash_pct as u16);
        if sum != 100 {
            return Err(FinanceError::InvalidTargetMix {
                equity_pct,
                fixed_income_pct,
                cash_pct,
            });
        }
        Ok(Self {
            equity_pct,
            fixed_income_pct,
            cash_pct,
        })
    }

    /// Canonical demo book target mix (`84%` equity / `15%` fixed income / `1%` cash).
    pub const fn demo_default() -> Self {
        Self {
            equity_pct: 84,
            fixed_income_pct: 15,
            cash_pct: 1,
        }
    }

    /// Verbatim `BookArtifact.target_mix_display` (`"Target 84% eq · 15% FI · 1% cash"`).
    pub fn display(self) -> String {
        format!(
            "Target {}% eq · {}% FI · {}% cash",
            self.equity_pct, self.fixed_income_pct, self.cash_pct
        )
    }
}

impl Default for TargetMix {
    fn default() -> Self {
        Self::demo_default()
    }
}

/// Server-computed asset-mix drift against a `TargetMix`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioDrift {
    pub equity_value_cents: i64,
    pub fixed_income_value_cents: i64,
    pub cash_value_cents: i64,
    pub equity_tenths_pct: i64,
    pub equity_pct: f64,
    pub fixed_income_tenths_pct: i64,
    pub fixed_income_pct: f64,
    pub cash_tenths_pct: i64,
    pub cash_pct: f64,
    pub target_mix: TargetMix,
    pub target_mix_display: String,
    pub equity_drift_tenths_pct: i64,
    pub equity_drift_pts: f64,
    pub equity_drift_display: String,
    pub approx_transfer_dollars: u64,
    pub approx_transfer_display: String,
}

/// Server-computed megacap cluster concentration derived directly from authoritative book weights.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MegacapCluster {
    pub symbols: Vec<String>,
    pub component_weights_pct: Vec<(String, f64)>,
    pub total_weight_tenths_pct: i64,
    pub total_weight_pct: f64,
    pub breakdown_display: String,
}

/// Computes portfolio asset-mix drift against `target_mix` (PRD R006).
///
/// Formula:
/// - `equity_pct = equity_value / total_value * 100` rounded to 1 dp
/// - `drift_pts = equity_pct - target_mix.equity_pct`
/// - `approx_transfer = |drift_pts| / 100 * total_value` rounded to nearest `$50`
pub fn compute_portfolio_drift(
    portfolio: &ValuedPortfolio,
    target_mix: TargetMix,
) -> Result<PortfolioDrift, FinanceError> {
    TargetMix::new(
        target_mix.equity_pct,
        target_mix.fixed_income_pct,
        target_mix.cash_pct,
    )?;

    let mut equity_value_cents: i64 = 0;
    let mut fixed_income_value_cents: i64 = 0;
    let mut cash_value_cents: i64 = 0;

    for holding in &portfolio.holdings {
        if holding.asset_class.is_equity() {
            equity_value_cents = equity_value_cents
                .checked_add(holding.market_value_cents)
                .ok_or(FinanceError::ArithmeticOverflow {
                    context: "equity bucket value",
                })?;
        } else if holding.asset_class.is_fixed_income() {
            fixed_income_value_cents = fixed_income_value_cents
                .checked_add(holding.market_value_cents)
                .ok_or(FinanceError::ArithmeticOverflow {
                    context: "fixed income bucket value",
                })?;
        } else if holding.asset_class.is_cash() {
            cash_value_cents = cash_value_cents
                .checked_add(holding.market_value_cents)
                .ok_or(FinanceError::ArithmeticOverflow {
                    context: "cash bucket value",
                })?;
        }
    }

    let equity_tenths_pct =
        round_weight_tenths_pct(equity_value_cents, portfolio.total_value_cents)?;
    let fixed_income_tenths_pct =
        round_weight_tenths_pct(fixed_income_value_cents, portfolio.total_value_cents)?;
    let cash_tenths_pct = round_weight_tenths_pct(cash_value_cents, portfolio.total_value_cents)?;

    let target_equity_tenths = i64::from(target_mix.equity_pct) * 10;
    let equity_drift_tenths_pct = equity_tenths_pct - target_equity_tenths;
    let approx_transfer_dollars = round_move_currency_50(
        equity_drift_tenths_pct,
        portfolio.total_value_cents,
        &portfolio.currency,
    )?;
    let approx_transfer_display = format_approx_move_50(
        equity_drift_tenths_pct,
        portfolio.total_value_cents,
        &portfolio.currency,
    )?;

    Ok(PortfolioDrift {
        equity_value_cents,
        fixed_income_value_cents,
        cash_value_cents,
        equity_tenths_pct,
        equity_pct: tenths_to_f64(equity_tenths_pct),
        fixed_income_tenths_pct,
        fixed_income_pct: tenths_to_f64(fixed_income_tenths_pct),
        cash_tenths_pct,
        cash_pct: tenths_to_f64(cash_tenths_pct),
        target_mix,
        target_mix_display: target_mix.display(),
        equity_drift_tenths_pct,
        equity_drift_pts: tenths_to_f64(equity_drift_tenths_pct),
        equity_drift_display: format_signed_pts(equity_drift_tenths_pct),
        approx_transfer_dollars,
        approx_transfer_display,
    })
}

/// Computes megacap cluster weight directly from authoritative valued book weights (PRD D003).
pub fn compute_megacap_cluster(portfolio: &ValuedPortfolio, symbols: &[&str]) -> MegacapCluster {
    let mut matched_symbols = Vec::new();
    let mut component_weights_pct = Vec::new();
    let mut parts = Vec::new();
    let mut total_weight_tenths_pct: i64 = 0;

    for &symbol in symbols {
        if let Some(holding) = portfolio.holding(symbol) {
            if matched_symbols.iter().any(|s| s == &holding.symbol) {
                continue;
            }
            matched_symbols.push(holding.symbol.clone());
            component_weights_pct.push((holding.symbol.clone(), holding.weight_pct));
            parts.push(format!(
                "{} {}",
                holding.symbol,
                format_tenths_pct(holding.weight_tenths_pct)
            ));
            total_weight_tenths_pct =
                total_weight_tenths_pct.saturating_add(holding.weight_tenths_pct);
        }
    }

    let breakdown_display = if parts.is_empty() {
        "0.0%".to_string()
    } else {
        format!(
            "{} = {}",
            parts.join(" + "),
            format_tenths_pct(total_weight_tenths_pct)
        )
    };

    MegacapCluster {
        symbols: matched_symbols,
        component_weights_pct,
        total_weight_tenths_pct,
        total_weight_pct: tenths_to_f64(total_weight_tenths_pct),
        breakdown_display,
    }
}

/// Computes the canonical Night Wire megacap cluster (`AAPL + MSFT + NVDA`).
pub fn compute_demo_megacap_cluster(portfolio: &ValuedPortfolio) -> MegacapCluster {
    compute_megacap_cluster(portfolio, DEMO_MEGACAP_SYMBOLS)
}
