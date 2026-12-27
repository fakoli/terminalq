//! Explicit single-name concentration cap policy evaluation (PRD R005 / D002 / D008).
//!
//! Only holdings with `cap_eligible == true` (`AssetClass::SingleNameEquity`) are
//! evaluated for single-name concentration breaches. Diversified broad-market ETFs,
//! fixed-income ETFs, and cash are explicitly excluded so `VTI` (42.4%) is never
//! misclassified as a single-name breach.

use std::cmp::Ordering;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::FinanceError;
use crate::MINUS_SIGN;
use crate::valuation::{
    ValuedHolding, ValuedPortfolio, format_approx_move_50, format_signed_pts, format_tenths_pct,
    format_unsigned_pts, round_move_currency_50, tenths_to_f64,
};

/// Forced-trim tolerance band in tenths of a percent (`5` = `0.5 pts`, PRD D008).
///
/// Under `Active` (22% cap), `AAPL` at `22.1%` (`+0.1 pts`) still sets
/// `BookArtifact.cap_status.status = "over"`, while `within_tolerance == true`
/// indicates no forced trim is required.
pub const FORCED_TRIM_TOLERANCE_TENTHS_PCT: i64 = 5;

/// Fixed v1 Night Wire risk bands and their single-name concentration caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiskBand {
    Conservative,
    Balanced,
    Active,
}

impl RiskBand {
    /// Ordered list of all v1 risk bands for server-owned dropdown vocabulary.
    pub const ALL: [Self; 3] = [Self::Conservative, Self::Balanced, Self::Active];

    /// Single-name concentration cap as a whole percentage (`10`, `15`, or `22`).
    pub const fn cap_pct(self) -> u8 {
        match self {
            Self::Conservative => 10,
            Self::Balanced => 15,
            Self::Active => 22,
        }
    }

    /// Single-name concentration cap in integer tenths of a percent (`100`, `150`, `220`).
    pub const fn cap_tenths_pct(self) -> i64 {
        (self.cap_pct() as i64) * 10
    }

    /// Canonical lowercase wire value.
    pub const fn value(self) -> &'static str {
        match self {
            Self::Conservative => "conservative",
            Self::Balanced => "balanced",
            Self::Active => "active",
        }
    }

    /// Display label rendered in the Mandate select and summary.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Conservative => "Conservative",
            Self::Balanced => "Balanced",
            Self::Active => "Active",
        }
    }

    /// Single-letter shorthand badge (`C`, `B`, `A`).
    pub const fn short(self) -> &'static str {
        match self {
            Self::Conservative => "C",
            Self::Balanced => "B",
            Self::Active => "A",
        }
    }
}

impl FromStr for RiskBand {
    type Err = FinanceError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "conservative" => Ok(Self::Conservative),
            "balanced" => Ok(Self::Balanced),
            "active" => Ok(Self::Active),
            _ => Err(FinanceError::UnknownRiskBand(s.to_string())),
        }
    }
}

/// Cap status classification for `BookArtifact.cap_status.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CapStatusKind {
    Over,
    Inside,
}

impl CapStatusKind {
    /// Maps to the frozen baseline `MandateCap.cap_status` enum value.
    pub const fn mandate_cap_status(self) -> &'static str {
        match self {
            Self::Over => "above_cap",
            Self::Inside => "within_cap",
        }
    }
}

/// Detailed single-name cap breach for a `cap_eligible: true` holding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapBreach {
    pub symbol: String,
    pub weight_tenths_pct: i64,
    pub weight_pct: f64,
    pub cap_pct: u8,
    pub over_tenths_pct: i64,
    pub over_pts: f64,
    pub over_pts_display: String,
    pub approx_trim_dollars: u64,
    pub approx_trim_display: String,
    pub trim_move_summary: String,
    pub within_tolerance: bool,
}

/// Server-formatted `BookArtifact.cap_status` summary derived from the active mandate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookCapStatus {
    pub status: CapStatusKind,
    pub symbol: String,
    pub weight_tenths_pct: i64,
    pub weight_pct: f64,
    pub cap_pct: u8,
    pub over_tenths_pct: i64,
    pub over_pts: f64,
    pub within_tolerance: bool,
    pub text: String,
}

/// Complete single-name cap policy evaluation across a valued portfolio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapEvaluation {
    pub risk_band: RiskBand,
    pub cap_pct: u8,
    pub book_cap_status: Option<BookCapStatus>,
    pub primary_breach: Option<CapBreach>,
    pub secondary_breaches: Vec<CapBreach>,
    pub breaching_symbols: Vec<String>,
}

/// Evaluates single-name concentration cap compliance strictly over `cap_eligible == true` holdings.
pub fn evaluate_cap_policy(
    portfolio: &ValuedPortfolio,
    risk_band: RiskBand,
) -> Result<CapEvaluation, FinanceError> {
    let cap_pct = risk_band.cap_pct();
    let cap_tenths = risk_band.cap_tenths_pct();

    let mut eligible: Vec<&ValuedHolding> = portfolio
        .holdings
        .iter()
        .filter(|h| h.cap_eligible)
        .collect();

    // Sort descending by weight, breaking ties deterministically by symbol ascending.
    eligible.sort_by(|a, b| {
        b.weight_tenths_pct
            .cmp(&a.weight_tenths_pct)
            .then_with(|| a.symbol.cmp(&b.symbol))
    });

    let Some(largest) = eligible.first().copied() else {
        return Ok(CapEvaluation {
            risk_band,
            cap_pct,
            book_cap_status: None,
            primary_breach: None,
            secondary_breaches: Vec::new(),
            breaching_symbols: Vec::new(),
        });
    };

    let mut breaches = Vec::new();
    for holding in &eligible {
        let over_tenths = holding.weight_tenths_pct - cap_tenths;
        if over_tenths > 0 {
            let approx_trim_dollars = round_move_currency_50(
                over_tenths,
                portfolio.total_value_cents,
                &portfolio.currency,
            )?;
            let approx_trim_display = format_approx_move_50(
                over_tenths,
                portfolio.total_value_cents,
                &portfolio.currency,
            )?;
            let within_tolerance = over_tenths <= FORCED_TRIM_TOLERANCE_TENTHS_PCT;
            let trim_move_summary = if within_tolerance {
                format!("no forced trim · cap {cap_pct}%")
            } else {
                format!(
                    "{MINUS_SIGN}{} to {cap_pct}% · {approx_trim_display}",
                    format_unsigned_pts(over_tenths)
                )
            };

            breaches.push(CapBreach {
                symbol: holding.symbol.clone(),
                weight_tenths_pct: holding.weight_tenths_pct,
                weight_pct: holding.weight_pct,
                cap_pct,
                over_tenths_pct: over_tenths,
                over_pts: tenths_to_f64(over_tenths),
                over_pts_display: format_signed_pts(over_tenths),
                approx_trim_dollars,
                approx_trim_display,
                trim_move_summary,
                within_tolerance,
            });
        }
    }

    // Ensure deterministic ordering: largest overage first, then symbol ascending.
    breaches.sort_by(|a, b| match b.over_tenths_pct.cmp(&a.over_tenths_pct) {
        Ordering::Equal => a.symbol.cmp(&b.symbol),
        other => other,
    });

    let breaching_symbols: Vec<String> = breaches.iter().map(|b| b.symbol.clone()).collect();

    let (primary_breach, secondary_breaches) = if breaches.is_empty() {
        (None, Vec::new())
    } else {
        let mut iter = breaches.into_iter();
        let primary = iter.next();
        let secondary: Vec<CapBreach> = iter.collect();
        (primary, secondary)
    };

    let largest_over_tenths = largest.weight_tenths_pct - cap_tenths;
    let book_cap_status = if let Some(ref primary) = primary_breach {
        BookCapStatus {
            status: CapStatusKind::Over,
            symbol: primary.symbol.clone(),
            weight_tenths_pct: primary.weight_tenths_pct,
            weight_pct: primary.weight_pct,
            cap_pct,
            over_tenths_pct: primary.over_tenths_pct,
            over_pts: primary.over_pts,
            within_tolerance: primary.within_tolerance,
            text: format!(
                "{} {} — {} over the {}% single-name cap",
                primary.symbol,
                format_tenths_pct(primary.weight_tenths_pct),
                format_unsigned_pts(primary.over_tenths_pct),
                cap_pct
            ),
        }
    } else {
        BookCapStatus {
            status: CapStatusKind::Inside,
            symbol: largest.symbol.clone(),
            weight_tenths_pct: largest.weight_tenths_pct,
            weight_pct: largest.weight_pct,
            cap_pct,
            over_tenths_pct: largest_over_tenths,
            over_pts: tenths_to_f64(largest_over_tenths),
            within_tolerance: true,
            text: format!(
                "{} {} — inside the {}% single-name cap",
                largest.symbol,
                format_tenths_pct(largest.weight_tenths_pct),
                cap_pct
            ),
        }
    };

    Ok(CapEvaluation {
        risk_band,
        cap_pct,
        book_cap_status: Some(book_cap_status),
        primary_breach,
        secondary_breaches,
        breaching_symbols,
    })
}

/// Evaluates cap policy and updates `flags` on every holding in `portfolio` in place.
///
/// Clears any existing `"cap"` flags and tags every `cap_eligible == true` holding
/// whose weight exceeds `risk_band.cap_pct()` with `"cap"`.
pub fn apply_cap_policy(
    portfolio: &mut ValuedPortfolio,
    risk_band: RiskBand,
) -> Result<CapEvaluation, FinanceError> {
    let evaluation = evaluate_cap_policy(portfolio, risk_band)?;
    for holding in &mut portfolio.holdings {
        holding.flags.retain(|flag| flag != "cap");
        if holding.cap_eligible
            && evaluation
                .breaching_symbols
                .iter()
                .any(|sym| sym == &holding.symbol)
        {
            holding.flags.push("cap".to_string());
        }
    }
    Ok(evaluation)
}
