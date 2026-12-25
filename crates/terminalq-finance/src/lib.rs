//! Pure server-owned financial analytics crate for TerminalQ Night Wire.
//!
//! Owns portfolio valuation, exact integer-based weight and `$50`-rounded move
//! approximations, explicit single-name concentration cap eligibility,
//! asset-mix drift, megacap cluster concentration, and server-owned mandate
//! vocabulary without HTTP, SQLite, Tokio, or browser dependencies.

#![forbid(unsafe_code)]

pub mod cap_policy;
pub mod drift;
pub mod valuation;

use thiserror::Error;

/// Short identifier of the finance crate used in diagnostics and purity checks.
pub const CRATE_NAME: &str = "terminalq-finance";

/// Non-breaking space (`\u{00A0}`) required between `≈` and `$` in move strings.
pub const NBSP: char = '\u{00A0}';

/// Typographic em-dash rendered verbatim when quotes or changes are absent.
pub const EM_DASH: &str = "—";

/// Typographic minus sign (`\u{2212}`) used in negative percentages and move deltas.
pub const MINUS_SIGN: char = '−';

/// Deterministic validation and arithmetic errors for financial analytics.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FinanceError {
    #[error("portfolio book must contain at least one holding")]
    EmptyBook,

    #[error("portfolio total market value must be positive, got {total_cents} cents")]
    NonPositiveTotalValue { total_cents: i64 },

    #[error("holding {symbol} has negative market value ({market_value_cents} cents)")]
    NegativePositionValue {
        symbol: String,
        market_value_cents: i64,
    },

    #[error("holding {symbol} has negative last price ({price_cents} cents)")]
    NegativePrice { symbol: String, price_cents: i64 },

    #[error("duplicate holding symbol in portfolio book: {symbol}")]
    DuplicateSymbol { symbol: String },

    #[error("arithmetic overflow while computing {context}")]
    ArithmeticOverflow { context: &'static str },

    #[error(
        "target mix percentages must sum to 100, got equity={equity_pct}% + fixed_income={fixed_income_pct}% + cash={cash_pct}%"
    )]
    InvalidTargetMix {
        equity_pct: u8,
        fixed_income_pct: u8,
        cash_pct: u8,
    },

    #[error("unknown risk band: {0}")]
    UnknownRiskBand(String),

    #[error("unknown mandate horizon: {0}")]
    UnknownHorizon(String),

    #[error("unknown mandate coverage: {0}")]
    UnknownCoverage(String),
}

pub use cap_policy::{
    BookCapStatus, CapBreach, CapEvaluation, CapStatusKind, FORCED_TRIM_TOLERANCE_TENTHS_PCT,
    RiskBand, apply_cap_policy, evaluate_cap_policy,
};
pub use drift::{
    Coverage, CoverageOption, DEMO_MEGACAP_SYMBOLS, Horizon, HorizonOption, MandateConfig,
    MandateOptions, MegacapCluster, PortfolioDrift, RiskBandOption, TargetMix,
    compute_demo_megacap_cluster, compute_megacap_cluster, compute_portfolio_drift,
};
pub use valuation::{
    AssetClass, HoldingInput, ValuedHolding, ValuedPortfolio, demo_holdings, format_approx_usd_50,
    format_change_bps, format_price_cents, format_signed_pts, format_tenths_pct,
    format_unsigned_pts, format_usd_cents, format_usd_whole, round_move_dollars_50,
    round_weight_tenths_pct, value_demo_book, value_portfolio,
};
