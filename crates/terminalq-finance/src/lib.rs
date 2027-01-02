//! Pure server-owned financial analytics crate for TerminalQ Night Wire.
//!
//! Owns portfolio valuation, exact integer-based weight and `$50`-rounded move
//! approximations, explicit single-name concentration cap eligibility,
//! asset-mix drift, megacap cluster concentration, and server-owned mandate
//! vocabulary without HTTP, SQLite, Tokio, or browser dependencies.

#![forbid(unsafe_code)]

pub mod cap_policy;
pub mod compare;
pub mod drift;
pub mod ledger;
pub mod preset;
pub mod risk;
pub mod scenarios;
pub mod technicals;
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

    #[error("holding {symbol} has negative cost basis ({cost_basis_cents} minor units)")]
    NegativeCostBasis {
        symbol: String,
        cost_basis_cents: i64,
    },

    #[error("holding {symbol} has invalid share quantity ({shares})")]
    InvalidShares { symbol: String, shares: String },

    #[error("holding {symbol} has invalid FX provenance: {reason}")]
    InvalidFxProvenance {
        symbol: String,
        reason: &'static str,
    },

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

    #[error("required field must not be empty: {field}")]
    EmptyField { field: &'static str },

    #[error("participant activity for {agent} is {len} chars (max {max})")]
    ActivityTooLong {
        agent: String,
        len: usize,
        max: usize,
    },

    #[error("unknown synthetic scenario: {0}")]
    UnknownScenario(String),

    #[error("unknown Night Wire specialist agent: {0}")]
    UnknownAgent(String),

    #[error(
        "provenance ledger has {count} flagged conflict rows, exceeding top-{max} visibility cap"
    )]
    TooManyFlaggedLedgerEntries { count: usize, max: usize },

    #[error("invalid provenance ledger entry '{entry_id}': {reason}")]
    InvalidLedgerEntry {
        entry_id: String,
        reason: &'static str,
    },

    #[error("fixture integrity violation: {detail}")]
    FixtureIntegrity { detail: String },
}

pub use cap_policy::{
    BookCapStatus, CapBreach, CapEvaluation, CapStatusKind, FORCED_TRIM_TOLERANCE_TENTHS_PCT,
    RiskBand, apply_cap_policy, evaluate_cap_policy,
};
pub use compare::{
    BASE_INDEX_VALUE, BREAKEVEN_FORMULA_ID, BreakevenCurve, BreakevenPoint, COMPARE_FORMULA_ID,
    CompareSymbolInput, ComparisonRiskSummary, MAX_COMPARE_SYMBOLS, MIN_COMPARE_SYMBOLS,
    NormalizedComparison, NormalizedPoint, NormalizedSeries, YieldPoint,
    compare_normalized_base_100, compute_treasury_breakevens,
};
pub use drift::{
    Coverage, CoverageOption, DEMO_MEGACAP_SYMBOLS, Horizon, HorizonOption, MandateConfig,
    MandateOptions, MegacapCluster, PortfolioDrift, RiskBandOption, TargetMix,
    compute_demo_megacap_cluster, compute_megacap_cluster, compute_portfolio_drift,
};
pub use ledger::{
    DegradedBookFixture, DegradedFailureFixture, LedgerEntry, ProvenanceLedger,
    ProvenanceLedgerEntry, ProvenanceStatus, TOP_LEDGER_VISIBLE_ROWS, build_missing_quote_fixture,
    build_provenance_ledger, coverage_ledger_note, missing_quote_demo_holdings,
    provider_timeout_failure_fixture, secondary_cap_breach_entries,
};
pub use preset::{
    MAX_ACTIVITY_CHARS, NIGHT_WIRE_PROFILE_ID, NightWireAgent, ParticipantActivityStatus,
    RoomPresetParticipant, RoomProfilePreset, ScenarioStarter, SpecialistRemit, StarterActionMode,
    instantiate_night_wire_preset, night_wire_specialist_remits, night_wire_starters,
    night_wire_starters_for_room, validate_activity_len,
};
pub use risk::{
    ClosePoint, CorrelationMatrix, LabeledReturnSeries, MaxDrawdownSummary, ReturnPoint,
    RiskMetricParams, RiskMetricResult, TRADING_DAYS_PER_YEAR, compute_annualized_volatility,
    compute_beta, compute_correlation_matrix, compute_max_drawdown, compute_sharpe_ratio,
    compute_simple_returns, compute_simple_returns_from_bars, compute_sortino_ratio,
};
pub use scenarios::{
    DispatchStance, DissentLabel, EvidenceSourceKind, LinkedDissent, MAX_REBRIEF_DELTA_BADGE_CHARS,
    MAX_REBRIEF_DELTA_LABEL_CHARS, MAX_REBRIEF_DELTA_VALUE_CHARS, ParticipantActivity,
    PromptResolution, RebriefBriefingFields, RebriefComparisonMetadata, RebriefComparisonSummary,
    RebriefDeltaFieldKey, RebriefDeltaRow, ResolvedDispatch, ResolvedLede, ResolvedScenario,
    ScenarioId, ScopeFallback, SourceRef, VerdictStrip, build_scope_fallback,
    compute_rebrief_comparison_summary, compute_scenario_rebrief_comparison,
    match_synthetic_prompt, resolve_all_nine_cells, resolve_prompt, resolve_scenario,
};
pub use technicals::{
    BollingerBandValue, DEFAULT_BOLLINGER_PERIOD, DEFAULT_BOLLINGER_STD_DEV, DEFAULT_MACD_FAST,
    DEFAULT_MACD_SIGNAL, DEFAULT_MACD_SLOW, IndicatorParams, IndicatorPoint, IndicatorSeries,
    MacdValue, OhlcvBar, PRICE_RETURN_DISCLAIMER, QuantError, SeriesSummaryStatus,
    SeriesValueStatus, compute_atr, compute_bollinger_bands, compute_ema, compute_macd,
    compute_sma, compute_wilder_rsi, ensure_finite, validate_bars, validate_iso_date,
};
pub use valuation::{
    AssetClass, HoldingInput, ValuedHolding, ValuedPortfolio, currency_minor_unit_exponent,
    currency_minor_unit_scale, demo_holdings, format_approx_move_50, format_approx_usd_50,
    format_change_bps, format_currency_minor_units, format_currency_whole, format_price_cents,
    format_price_minor_units, format_signed_pts, format_tenths_pct, format_unsigned_pts,
    format_usd_cents, format_usd_whole, minor_units_to_f64, round_move_currency_50,
    round_move_dollars_50, round_weight_tenths_pct, value_demo_book, value_portfolio,
};
