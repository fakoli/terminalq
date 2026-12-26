//! Citation and numerical grounding validator for live Night Wire drafts
//! (PRD R011 / D003).
//!
//! Guarantees:
//! - Every specialist [`DispatchDraft`] and Chief [`LedeDraft`] must cite at
//!   least one authorized `evidence_id` and zero invented citations.
//! - Every quantitative numerical claim in a draft must trace to an authorized
//!   [`EvidenceEnvelope`] observation, [`ConflictLedgerReport`] conflict value,
//!   active [`MandateConfig`], or server-owned `terminalq-finance` calculation
//!   within strict unit compatibility.
//! - Non-portfolio specialists (`MARA`, `QUILL`, `LEDGER`) cannot reference
//!   private portfolio evidence IDs.
//! - Synthetic demo fallback signatures (such as `$121,890.05`, bare
//!   `121,890.05`, or `ev_demo_*`) are explicitly rejected when absent from
//!   authorized live inputs.
//! - `ATLAS` cannot suppress or negate an explicit specialist dissent to
//!   fabricate false consensus.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use terminalq_domain::policy::contains_sensitive_marker;
use terminalq_finance::{
    CapEvaluation, DEMO_MEGACAP_SYMBOLS, FinanceError, MandateConfig, MegacapCluster,
    NightWireAgent, compute_megacap_cluster, evaluate_cap_policy,
};
use thiserror::Error;

use crate::conflict_ledger::{ConflictLedgerReport, LiveObservationBatch};
use crate::portfolio_ingest::ValidatedPortfolioBook;
use crate::prompts::{DispatchDraft, LedeDraft};

/// Hard cap on bounded repair retries permitted per agent (PRD R010 / R011).
pub const MAX_REPAIR_RETRIES: u8 = 1;

/// Half-cent / half-basis-point numeric matching tolerance (`0.005`), allowing
/// exact 2-dp rounding while strictly distinguishing `$0.01` EPS conflicts and
/// `0.1%` weight differences.
pub const NUMERIC_MATCH_TOLERANCE: f64 = 0.005;

/// Synthetic demo book total value ($121,890.05) guarded against silent fallback
/// in live mode whenever the authorized live book has a different total value.
const SYNTHETIC_DEMO_BOOK_TOTAL: f64 = 121_890.05;

/// Synthetic evidence ID prefixes forbidden in live drafts unless explicitly
/// authorized.
const FORBIDDEN_SYNTHETIC_PREFIXES: &[&str] = &["ev_demo_", "ev_synth_", "ev_nw_synth_"];

/// Unit category for unit-aware numerical grounding checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NumericUnit {
    Currency,
    Percent,
    BasisPoints,
    PercentagePoints,
    Scalar,
}

impl fmt::Display for NumericUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Currency => f.write_str("currency"),
            Self::Percent => f.write_str("percent"),
            Self::BasisPoints => f.write_str("bps"),
            Self::PercentagePoints => f.write_str("pts"),
            Self::Scalar => f.write_str("scalar"),
        }
    }
}

/// Single authoritative numeric fact traceable to an `EvidenceEnvelope`,
/// `ConflictLedgerReport`, `MandateConfig`, or `terminalq-finance` calculation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthorizedNumericFact {
    pub value: f64,
    pub unit: NumericUnit,
    pub label: String,
    pub source_evidence_id: String,
}

/// Verified numeric token matched during grounding validation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifiedNumericClaim {
    pub raw_token: String,
    pub value: f64,
    pub unit: NumericUnit,
    pub field: String,
    pub matched_source: String,
}

/// Concrete grounding failure attached to the single bounded repair retry or
/// strict-completion failure diagnostic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GroundingDiscrepancy {
    MalformedSchemaOutput {
        reason: String,
    },
    MissingCitations {
        agent: NightWireAgent,
    },
    InventedCitation {
        citation: String,
    },
    PrivateEvidenceLeak {
        agent: NightWireAgent,
        citation: String,
    },
    UngroundedNumber {
        raw_token: String,
        parsed_value: f64,
        unit: NumericUnit,
        field: String,
        nearest_authorized: Option<String>,
    },
    SyntheticFallbackLeak {
        marker: String,
        field: String,
    },
    SuppressedDissent {
        dissenting_agent: NightWireAgent,
        reason: String,
    },
    SensitiveContentMarker {
        field: String,
    },
}

impl fmt::Display for GroundingDiscrepancy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedSchemaOutput { reason } => write!(
                f,
                "malformed structured JSON draft ({reason}); output strictly valid Contribution JSON"
            ),
            Self::MissingCitations { agent } => write!(
                f,
                "{} draft omitted required citations; cite at least one authorized evidence_id",
                agent.callsign()
            ),
            Self::InventedCitation { citation } => write!(
                f,
                "invented or unauthorized citation {:?}; cite only authorized evidence_id values",
                citation
            ),
            Self::PrivateEvidenceLeak { agent, citation } => write!(
                f,
                "{} is not authorized to reference private portfolio citation {:?}",
                agent.callsign(),
                citation
            ),
            Self::UngroundedNumber {
                raw_token,
                parsed_value,
                unit,
                field,
                nearest_authorized,
            } => match nearest_authorized {
                Some(nearest) => write!(
                    f,
                    "ungrounded {unit} value {raw_token:?} ({parsed_value}) in {field}; nearest authorized fact is {nearest}"
                ),
                None => write!(
                    f,
                    "ungrounded {unit} value {raw_token:?} ({parsed_value}) in {field}; does not match any authorized EvidenceEnvelope or terminalq-finance calculation"
                ),
            },
            Self::SyntheticFallbackLeak { marker, field } => write!(
                f,
                "synthetic demo fallback marker {marker:?} detected in live draft field {field}"
            ),
            Self::SuppressedDissent {
                dissenting_agent,
                reason,
            } => write!(
                f,
                "ATLAS draft suppressed explicit {} dissent: {reason}",
                dissenting_agent.callsign()
            ),
            Self::SensitiveContentMarker { field } => write!(
                f,
                "sensitive or credential-shaped content marker rejected in field {field}"
            ),
        }
    }
}

/// Complete grounding audit report for one specialist or Chief draft.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroundingReport {
    pub agent: NightWireAgent,
    pub passed: bool,
    pub verified_citations: Vec<String>,
    pub verified_numbers: Vec<VerifiedNumericClaim>,
    pub discrepancies: Vec<GroundingDiscrepancy>,
}

/// Errors building a [`GroundingAuthority`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GroundingError {
    #[error("terminalq-finance calculation failed while building grounding authority: {0}")]
    Finance(#[from] FinanceError),
}

/// Extracted quantitative numeric claim from draft prose.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractedNumericToken {
    pub raw_token: String,
    pub value: f64,
    pub unit: NumericUnit,
}

/// Server-computed grounding authority containing every authorized citation and
/// every authorized numerical fact for a live Night Wire agent.
#[derive(Debug, Clone)]
pub struct GroundingAuthority {
    pub authorized_evidence_ids: BTreeSet<String>,
    pub private_evidence_ids: BTreeSet<String>,
    pub numeric_facts: Vec<AuthorizedNumericFact>,
    pub known_accession_numbers: BTreeSet<String>,
    pub known_ciks: BTreeSet<String>,
    pub allow_private_portfolio: bool,
    pub live_book_matches_demo_total: bool,
}

impl GroundingAuthority {
    /// Builds a deterministic [`GroundingAuthority`] from authorized live
    /// [`EvidenceEnvelope`] observations, [`ConflictLedgerReport`],
    /// [`MandateConfig`], and optional private [`ValidatedPortfolioBook`]
    /// calculations via `terminalq-finance`.
    pub fn from_live_context(
        batch: &LiveObservationBatch,
        ledger_report: &ConflictLedgerReport,
        mandate: MandateConfig,
        portfolio_book: Option<(&ValidatedPortfolioBook, &str)>,
        include_private_portfolio: bool,
    ) -> Result<Self, GroundingError> {
        let precomputed = if include_private_portfolio {
            if let Some((book, ev_id)) = portfolio_book {
                let cap = evaluate_cap_policy(&book.valued_portfolio, mandate.risk_band)?;
                let mega = compute_megacap_cluster(&book.valued_portfolio, DEMO_MEGACAP_SYMBOLS);
                Some((book, ev_id, cap, mega))
            } else {
                None
            }
        } else {
            None
        };
        let precomputed_ref = precomputed
            .as_ref()
            .map(|(book, ev_id, cap, mega)| (*book, *ev_id, cap, mega));
        Ok(Self::from_precomputed_context(
            batch,
            ledger_report,
            mandate,
            portfolio_book.map(|(_, ev_id)| ev_id),
            precomputed_ref,
        ))
    }

    /// Builds a deterministic [`GroundingAuthority`] reusing precomputed
    /// `terminalq-finance` cap evaluation and megacap cluster analytics so
    /// orchestration never recomputes portfolio analytics twice.
    pub fn from_precomputed_context(
        batch: &LiveObservationBatch,
        ledger_report: &ConflictLedgerReport,
        mandate: MandateConfig,
        private_portfolio_evidence_id: Option<&str>,
        private_portfolio_calcs: Option<(
            &ValidatedPortfolioBook,
            &str,
            &CapEvaluation,
            &MegacapCluster,
        )>,
    ) -> Self {
        let mut authorized_evidence_ids = BTreeSet::new();
        let mut private_evidence_ids = BTreeSet::new();
        let mut numeric_facts = Vec::new();
        let mut known_accession_numbers = BTreeSet::new();
        let mut known_ciks = BTreeSet::new();

        // Mandate parameters (strictly Percent so unitless scalars cannot accidentally match).
        let cap_pct = f64::from(mandate.risk_band.cap_pct());
        push_fact(
            &mut numeric_facts,
            cap_pct,
            NumericUnit::Percent,
            format!("mandate single-name cap ({}%)", mandate.risk_band.cap_pct()),
            "mandate",
        );

        // Market quotes.
        for env in &batch.quotes {
            authorized_evidence_ids.insert(env.evidence_id.clone());
            register_staleness_facts(&mut numeric_facts, &env.evidence_id, env.staleness_seconds);
            if let Some(q) = &env.payload {
                push_fact(
                    &mut numeric_facts,
                    q.price,
                    NumericUnit::Currency,
                    format!("{} quote price (${:.2})", q.symbol, q.price),
                    &env.evidence_id,
                );
                if let Some(prev) = q.previous_close {
                    push_fact(
                        &mut numeric_facts,
                        prev,
                        NumericUnit::Currency,
                        format!("{} previous close (${:.2})", q.symbol, prev),
                        &env.evidence_id,
                    );
                    let delta = q.price - prev;
                    push_fact(
                        &mut numeric_facts,
                        delta,
                        NumericUnit::Currency,
                        format!("{} price delta (${:.2})", q.symbol, delta),
                        &env.evidence_id,
                    );
                    if prev.abs() > f64::EPSILON {
                        let pct = (delta / prev) * 100.0;
                        push_fact(
                            &mut numeric_facts,
                            pct,
                            NumericUnit::Percent,
                            format!("{} daily change ({:.2}%)", q.symbol, pct),
                            &env.evidence_id,
                        );
                        push_fact(
                            &mut numeric_facts,
                            pct * 100.0,
                            NumericUnit::BasisPoints,
                            format!("{} daily change ({:.0} bps)", q.symbol, pct * 100.0),
                            &env.evidence_id,
                        );
                    }
                }
                if let Some(open) = q.day_open {
                    push_fact(
                        &mut numeric_facts,
                        open,
                        NumericUnit::Currency,
                        format!("{} day open (${:.2})", q.symbol, open),
                        &env.evidence_id,
                    );
                }
                if let Some(high) = q.day_high {
                    push_fact(
                        &mut numeric_facts,
                        high,
                        NumericUnit::Currency,
                        format!("{} day high (${:.2})", q.symbol, high),
                        &env.evidence_id,
                    );
                }
                if let Some(low) = q.day_low {
                    push_fact(
                        &mut numeric_facts,
                        low,
                        NumericUnit::Currency,
                        format!("{} day low (${:.2})", q.symbol, low),
                        &env.evidence_id,
                    );
                }
                if let Some(vol) = q.volume {
                    push_fact(
                        &mut numeric_facts,
                        vol as f64,
                        NumericUnit::Scalar,
                        format!("{} volume ({vol})", q.symbol),
                        &env.evidence_id,
                    );
                }
            }
        }

        // OHLCV series.
        for env in &batch.ohlcv {
            authorized_evidence_ids.insert(env.evidence_id.clone());
            register_staleness_facts(&mut numeric_facts, &env.evidence_id, env.staleness_seconds);
            if let Some(series) = &env.payload {
                push_fact(
                    &mut numeric_facts,
                    series.bars.len() as f64,
                    NumericUnit::Scalar,
                    format!("{} OHLCV bar count ({})", series.symbol, series.bars.len()),
                    &env.evidence_id,
                );
                if let (Some(first), Some(last)) = (series.bars.first(), series.bars.last()) {
                    push_fact(
                        &mut numeric_facts,
                        first.close,
                        NumericUnit::Currency,
                        format!("{} range start close (${:.2})", series.symbol, first.close),
                        &env.evidence_id,
                    );
                    push_fact(
                        &mut numeric_facts,
                        last.close,
                        NumericUnit::Currency,
                        format!("{} latest close (${:.2})", series.symbol, last.close),
                        &env.evidence_id,
                    );
                    if first.close.abs() > f64::EPSILON {
                        let ret_pct = ((last.close - first.close) / first.close) * 100.0;
                        push_fact(
                            &mut numeric_facts,
                            ret_pct,
                            NumericUnit::Percent,
                            format!("{} period return ({:.2}%)", series.symbol, ret_pct),
                            &env.evidence_id,
                        );
                    }
                }
                let mut period_high: Option<f64> = None;
                let mut period_low: Option<f64> = None;
                for bar in &series.bars {
                    period_high = Some(period_high.map_or(bar.high, |cur| cur.max(bar.high)));
                    period_low = Some(period_low.map_or(bar.low, |cur| cur.min(bar.low)));
                }
                if let Some(hi) = period_high {
                    push_fact(
                        &mut numeric_facts,
                        hi,
                        NumericUnit::Currency,
                        format!("{} period high (${:.2})", series.symbol, hi),
                        &env.evidence_id,
                    );
                }
                if let Some(lo) = period_low {
                    push_fact(
                        &mut numeric_facts,
                        lo,
                        NumericUnit::Currency,
                        format!("{} period low (${:.2})", series.symbol, lo),
                        &env.evidence_id,
                    );
                }
            }
        }

        // FRED macro series (register Percent ONLY when units/series denote a percentage/rate).
        for env in &batch.macro_series {
            authorized_evidence_ids.insert(env.evidence_id.clone());
            register_staleness_facts(&mut numeric_facts, &env.evidence_id, env.staleness_seconds);
            if let Some(macro_s) = &env.payload {
                let is_pct_series =
                    is_fred_percent_series(&macro_s.series_id, macro_s.units.as_deref());
                if is_pct_series {
                    push_fact(
                        &mut numeric_facts,
                        macro_s.latest_value,
                        NumericUnit::Percent,
                        format!(
                            "{} latest ({:.2}%)",
                            macro_s.series_id, macro_s.latest_value
                        ),
                        &env.evidence_id,
                    );
                }
                push_fact(
                    &mut numeric_facts,
                    macro_s.latest_value,
                    NumericUnit::Scalar,
                    format!("{} latest ({:.2})", macro_s.series_id, macro_s.latest_value),
                    &env.evidence_id,
                );
                for obs in &macro_s.observations {
                    if is_pct_series {
                        push_fact(
                            &mut numeric_facts,
                            obs.value,
                            NumericUnit::Percent,
                            format!("{} observation ({:.2}%)", macro_s.series_id, obs.value),
                            &env.evidence_id,
                        );
                    }
                    push_fact(
                        &mut numeric_facts,
                        obs.value,
                        NumericUnit::Scalar,
                        format!("{} observation ({:.2})", macro_s.series_id, obs.value),
                        &env.evidence_id,
                    );
                }
            }
        }

        // SEC EDGAR filings.
        for env in &batch.sec_filings {
            authorized_evidence_ids.insert(env.evidence_id.clone());
            register_staleness_facts(&mut numeric_facts, &env.evidence_id, env.staleness_seconds);
            if let Some(sec) = &env.payload {
                known_ciks.insert(sec.cik.clone());
                push_fact(
                    &mut numeric_facts,
                    sec.filings.len() as f64,
                    NumericUnit::Scalar,
                    format!("{} filing count ({})", sec.symbol, sec.filings.len()),
                    &env.evidence_id,
                );
                for filing in &sec.filings {
                    known_accession_numbers.insert(filing.accession_number.clone());
                }
            }
        }

        // Consensus estimates.
        for env in &batch.consensus_estimates {
            authorized_evidence_ids.insert(env.evidence_id.clone());
            register_staleness_facts(&mut numeric_facts, &env.evidence_id, env.staleness_seconds);
            if let Some(est) = &env.payload {
                push_fact(
                    &mut numeric_facts,
                    est.eps_estimate,
                    NumericUnit::Currency,
                    format!("{} EPS estimate (${:.2})", est.symbol, est.eps_estimate),
                    &env.evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    est.eps_estimate,
                    NumericUnit::Scalar,
                    format!("{} EPS estimate ({:.2})", est.symbol, est.eps_estimate),
                    &env.evidence_id,
                );
                if let Some(rev) = est.revenue_estimate {
                    push_fact(
                        &mut numeric_facts,
                        rev,
                        NumericUnit::Currency,
                        format!("{} revenue estimate (${:.2})", est.symbol, rev),
                        &env.evidence_id,
                    );
                }
                if let Some(analysts) = est.analyst_count {
                    push_fact(
                        &mut numeric_facts,
                        f64::from(analysts),
                        NumericUnit::Scalar,
                        format!("{} analyst count ({analysts})", est.symbol),
                        &env.evidence_id,
                    );
                }
            }
        }

        // Conflict ledger report.
        for id in &ledger_report.all_evidence_ids {
            authorized_evidence_ids.insert(id.clone());
        }
        push_fact(
            &mut numeric_facts,
            f64::from(ledger_report.ledger.source_count),
            NumericUnit::Scalar,
            format!(
                "ledger source_count ({})",
                ledger_report.ledger.source_count
            ),
            "conflict_ledger",
        );
        push_fact(
            &mut numeric_facts,
            f64::from(ledger_report.ledger.conflict_count),
            NumericUnit::Scalar,
            format!(
                "ledger conflict_count ({})",
                ledger_report.ledger.conflict_count
            ),
            "conflict_ledger",
        );
        for conflict in &ledger_report.conflicts {
            let src = conflict
                .evidence_ids
                .first()
                .map(String::as_str)
                .unwrap_or("conflict_ledger");
            if let Some(spread) = conflict.spread {
                push_fact(
                    &mut numeric_facts,
                    spread,
                    NumericUnit::Currency,
                    format!("{} conflict spread (${:.2})", conflict.subject, spread),
                    src,
                );
                push_fact(
                    &mut numeric_facts,
                    spread,
                    NumericUnit::Scalar,
                    format!("{} conflict spread ({:.2})", conflict.subject, spread),
                    src,
                );
                push_fact(
                    &mut numeric_facts,
                    spread,
                    NumericUnit::PercentagePoints,
                    format!("{} conflict spread ({:.2} pts)", conflict.subject, spread),
                    src,
                );
            }
            if let Some(bps) = conflict.relative_bps {
                push_fact(
                    &mut numeric_facts,
                    bps,
                    NumericUnit::BasisPoints,
                    format!("{} conflict spread ({:.1} bps)", conflict.subject, bps),
                    src,
                );
                push_fact(
                    &mut numeric_facts,
                    bps / 100.0,
                    NumericUnit::Percent,
                    format!("{} conflict spread ({:.2}%)", conflict.subject, bps / 100.0),
                    src,
                );
            }
        }

        // Private portfolio & precomputed terminalq-finance calculations.
        if let Some(ev_id) = private_portfolio_evidence_id {
            private_evidence_ids.insert(ev_id.to_string());
        }
        let mut live_book_matches_demo_total = false;
        let allow_private_portfolio = private_portfolio_calcs.is_some();

        if let Some((book, portfolio_evidence_id, cap_eval, megacap)) = private_portfolio_calcs {
            private_evidence_ids.insert(portfolio_evidence_id.to_string());
            authorized_evidence_ids.insert(portfolio_evidence_id.to_string());
            let vp = &book.valued_portfolio;
            if (vp.total_value - SYNTHETIC_DEMO_BOOK_TOTAL).abs() <= NUMERIC_MATCH_TOLERANCE {
                live_book_matches_demo_total = true;
            }

            push_fact(
                &mut numeric_facts,
                vp.total_value,
                NumericUnit::Currency,
                format!("portfolio total value ({})", vp.total_value_display),
                portfolio_evidence_id,
            );
            push_fact(
                &mut numeric_facts,
                vp.weight_sum_pct,
                NumericUnit::Percent,
                format!("portfolio weight sum ({:.1}%)", vp.weight_sum_pct),
                portfolio_evidence_id,
            );
            push_fact(
                &mut numeric_facts,
                vp.holdings.len() as f64,
                NumericUnit::Scalar,
                format!("portfolio holding count ({})", vp.holdings.len()),
                portfolio_evidence_id,
            );

            for holding in &vp.holdings {
                push_fact(
                    &mut numeric_facts,
                    holding.market_value,
                    NumericUnit::Currency,
                    format!(
                        "{} market value ({})",
                        holding.symbol, holding.market_value_display
                    ),
                    portfolio_evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    holding.weight_pct,
                    NumericUnit::Percent,
                    format!("{} weight ({})", holding.symbol, holding.weight_display),
                    portfolio_evidence_id,
                );
                if let Some(lp) = holding.last_price {
                    push_fact(
                        &mut numeric_facts,
                        lp,
                        NumericUnit::Currency,
                        format!("{} last price (${:.2})", holding.symbol, lp),
                        portfolio_evidence_id,
                    );
                }
                if let Some(ch_pct) = holding.change_pct {
                    push_fact(
                        &mut numeric_facts,
                        ch_pct,
                        NumericUnit::Percent,
                        format!("{} book change ({:.2}%)", holding.symbol, ch_pct),
                        portfolio_evidence_id,
                    );
                }
                if let Some(ch_bps) = holding.change_bps {
                    push_fact(
                        &mut numeric_facts,
                        ch_bps as f64,
                        NumericUnit::BasisPoints,
                        format!("{} book change ({ch_bps} bps)", holding.symbol),
                        portfolio_evidence_id,
                    );
                }
            }

            for breach in cap_eval
                .primary_breach
                .iter()
                .chain(cap_eval.secondary_breaches.iter())
            {
                push_fact(
                    &mut numeric_facts,
                    breach.weight_pct,
                    NumericUnit::Percent,
                    format!(
                        "{} breach weight ({:.1}%)",
                        breach.symbol, breach.weight_pct
                    ),
                    portfolio_evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    breach.over_pts,
                    NumericUnit::PercentagePoints,
                    format!("{} over cap ({})", breach.symbol, breach.over_pts_display),
                    portfolio_evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    breach.over_pts,
                    NumericUnit::Percent,
                    format!("{} over cap ({:.1}%)", breach.symbol, breach.over_pts),
                    portfolio_evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    breach.approx_trim_dollars as f64,
                    NumericUnit::Currency,
                    format!(
                        "{} cap trim ({})",
                        breach.symbol, breach.approx_trim_display
                    ),
                    portfolio_evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    -(breach.approx_trim_dollars as f64),
                    NumericUnit::Currency,
                    format!(
                        "{} cap trim delta (-{})",
                        breach.symbol, breach.approx_trim_display
                    ),
                    portfolio_evidence_id,
                );
            }

            if let Some(drift) = &book.drift {
                push_fact(
                    &mut numeric_facts,
                    drift.equity_pct,
                    NumericUnit::Percent,
                    format!("equity weight ({:.1}%)", drift.equity_pct),
                    portfolio_evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    drift.fixed_income_pct,
                    NumericUnit::Percent,
                    format!("fixed income weight ({:.1}%)", drift.fixed_income_pct),
                    portfolio_evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    drift.cash_pct,
                    NumericUnit::Percent,
                    format!("cash weight ({:.1}%)", drift.cash_pct),
                    portfolio_evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    f64::from(drift.target_mix.equity_pct),
                    NumericUnit::Percent,
                    format!("target equity ({}%)", drift.target_mix.equity_pct),
                    portfolio_evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    f64::from(drift.target_mix.fixed_income_pct),
                    NumericUnit::Percent,
                    format!(
                        "target fixed income ({}%)",
                        drift.target_mix.fixed_income_pct
                    ),
                    portfolio_evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    f64::from(drift.target_mix.cash_pct),
                    NumericUnit::Percent,
                    format!("target cash ({}%)", drift.target_mix.cash_pct),
                    portfolio_evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    drift.equity_drift_pts,
                    NumericUnit::PercentagePoints,
                    format!("equity drift ({})", drift.equity_drift_display),
                    portfolio_evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    drift.equity_drift_pts,
                    NumericUnit::Percent,
                    format!("equity drift ({:.1}%)", drift.equity_drift_pts),
                    portfolio_evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    drift.approx_transfer_dollars as f64,
                    NumericUnit::Currency,
                    format!("drift transfer ({})", drift.approx_transfer_display),
                    portfolio_evidence_id,
                );
                push_fact(
                    &mut numeric_facts,
                    -(drift.approx_transfer_dollars as f64),
                    NumericUnit::Currency,
                    format!("drift transfer delta (-{})", drift.approx_transfer_display),
                    portfolio_evidence_id,
                );
            }

            if !megacap.symbols.is_empty() {
                push_fact(
                    &mut numeric_facts,
                    megacap.total_weight_pct,
                    NumericUnit::Percent,
                    format!("megacap cluster ({:.1}%)", megacap.total_weight_pct),
                    portfolio_evidence_id,
                );
                for (sym, wt) in &megacap.component_weights_pct {
                    push_fact(
                        &mut numeric_facts,
                        *wt,
                        NumericUnit::Percent,
                        format!("{sym} megacap component ({wt:.1}%)"),
                        portfolio_evidence_id,
                    );
                }
            }
        }

        Self {
            authorized_evidence_ids,
            private_evidence_ids,
            numeric_facts,
            known_accession_numbers,
            known_ciks,
            allow_private_portfolio,
            live_book_matches_demo_total,
        }
    }

    /// Checks whether a quantitative claim matches any authorized fact within
    /// [`NUMERIC_MATCH_TOLERANCE`] honoring strict unit compatibility.
    pub fn find_matching_fact(
        &self,
        value: f64,
        unit: NumericUnit,
    ) -> Option<&AuthorizedNumericFact> {
        self.numeric_facts.iter().find(|fact| {
            units_compatible(unit, fact.unit)
                && (fact.value - value).abs() <= NUMERIC_MATCH_TOLERANCE + 1e-9
        })
    }

    /// Returns a human-readable hint of the closest authorized fact in the same
    /// unit family (attached to repair retry discrepancies).
    pub fn nearest_fact_hint(&self, value: f64, unit: NumericUnit) -> Option<String> {
        self.numeric_facts
            .iter()
            .filter(|fact| units_compatible(unit, fact.unit))
            .min_by(|a, b| (a.value - value).abs().total_cmp(&(b.value - value).abs()))
            .map(|fact| format!("{} [{}]", fact.label, fact.source_evidence_id))
    }
}

/// Validates a specialist [`DispatchDraft`] against its scoped [`GroundingAuthority`].
pub fn validate_dispatch_draft(
    draft: &DispatchDraft,
    authority: &GroundingAuthority,
) -> GroundingReport {
    let mut discrepancies = Vec::new();
    let mut verified_citations = Vec::new();
    let mut verified_numbers = Vec::new();

    validate_citations(
        draft.agent,
        &draft.citations,
        authority,
        &mut verified_citations,
        &mut discrepancies,
    );

    let mut fields: Vec<(String, &str)> = vec![
        ("title".to_string(), draft.title.as_str()),
        ("summary".to_string(), draft.summary.as_str()),
    ];
    for (idx, obs) in draft.observations.iter().enumerate() {
        fields.push((format!("observations[{idx}]"), obs.as_str()));
    }
    for (idx, interp) in draft.interpretations.iter().enumerate() {
        fields.push((format!("interpretations[{idx}]"), interp.as_str()));
    }

    validate_text_fields(
        draft.agent,
        &fields,
        authority,
        &mut verified_numbers,
        &mut discrepancies,
    );

    GroundingReport {
        agent: draft.agent,
        passed: discrepancies.is_empty(),
        verified_citations,
        verified_numbers,
        discrepancies,
    }
}

/// Validates an `ATLAS` Chief [`LedeDraft`] against the full [`GroundingAuthority`]
/// and the four validated specialist dispatches (ensuring dissent is preserved).
pub fn validate_lede_draft(
    draft: &LedeDraft,
    authority: &GroundingAuthority,
    specialist_dispatches: &[DispatchDraft],
) -> GroundingReport {
    let mut discrepancies = Vec::new();
    let mut verified_citations = Vec::new();
    let mut verified_numbers = Vec::new();

    validate_citations(
        NightWireAgent::Atlas,
        &draft.citations,
        authority,
        &mut verified_citations,
        &mut discrepancies,
    );

    let mut fields: Vec<(String, &str)> = vec![
        ("headline".to_string(), draft.headline.as_str()),
        ("summary".to_string(), draft.summary.as_str()),
        ("verdict".to_string(), draft.verdict.as_str()),
        ("verdict_code".to_string(), draft.verdict_code.as_str()),
        (
            "confidence_label".to_string(),
            draft.confidence_label.as_str(),
        ),
    ];
    if let Some(dissent) = &draft.dissent_summary {
        fields.push(("dissent_summary".to_string(), dissent.as_str()));
    }
    for (idx, obs) in draft.observations.iter().enumerate() {
        fields.push((format!("observations[{idx}]"), obs.as_str()));
    }
    for (idx, interp) in draft.interpretations.iter().enumerate() {
        fields.push((format!("interpretations[{idx}]"), interp.as_str()));
    }

    validate_text_fields(
        NightWireAgent::Atlas,
        &fields,
        authority,
        &mut verified_numbers,
        &mut discrepancies,
    );

    // Preserve explicit specialist dissent: ATLAS must substantively acknowledge
    // EACH dissenting specialist without bare boolean placeholders or negation,
    // while allowing valid mixed-position prose (e.g., "VIGIL dissents while MARA concurs").
    let dissenting_count = specialist_dispatches.iter().filter(|s| s.dissent).count();
    for specialist in specialist_dispatches {
        if specialist.dissent {
            let single_dissenter = dissenting_count == 1;
            let summary_acknowledges = draft.dissent_summary.as_deref().is_some_and(|ds| {
                clauses_acknowledge_dissenter(ds, specialist.agent, true, single_dissenter)
            });
            let prose_acknowledges = fields.iter().any(|(field_name, text)| {
                let is_dissent_field = field_name == "dissent_summary";
                clauses_acknowledge_dissenter(
                    text,
                    specialist.agent,
                    is_dissent_field,
                    single_dissenter,
                )
            });
            if !summary_acknowledges && !prose_acknowledges {
                discrepancies.push(GroundingDiscrepancy::SuppressedDissent {
                    dissenting_agent: specialist.agent,
                    reason: format!(
                        "{} filed explicit dissent ({:?}) that must be substantively preserved in ATLAS synthesis",
                        specialist.agent.callsign(),
                        specialist.title
                    ),
                });
            }
        }
    }

    GroundingReport {
        agent: NightWireAgent::Atlas,
        passed: discrepancies.is_empty(),
        verified_citations,
        verified_numbers,
        discrepancies,
    }
}

fn validate_citations(
    agent: NightWireAgent,
    citations: &[String],
    authority: &GroundingAuthority,
    verified_citations: &mut Vec<String>,
    discrepancies: &mut Vec<GroundingDiscrepancy>,
) {
    if citations.is_empty() {
        discrepancies.push(GroundingDiscrepancy::MissingCitations { agent });
        return;
    }
    let mut seen = BTreeSet::new();
    for raw in citations {
        let citation = raw.trim();
        let lower_citation = citation.to_ascii_lowercase();
        if citation.is_empty() {
            discrepancies.push(GroundingDiscrepancy::InventedCitation {
                citation: raw.clone(),
            });
            continue;
        }
        if !authority.allow_private_portfolio
            && (authority.private_evidence_ids.contains(citation)
                || authority.private_evidence_ids.contains(&lower_citation))
        {
            discrepancies.push(GroundingDiscrepancy::PrivateEvidenceLeak {
                agent,
                citation: citation.to_string(),
            });
            continue;
        }
        if FORBIDDEN_SYNTHETIC_PREFIXES
            .iter()
            .any(|prefix| lower_citation.starts_with(prefix))
            && !authority.authorized_evidence_ids.contains(citation)
        {
            discrepancies.push(GroundingDiscrepancy::SyntheticFallbackLeak {
                marker: citation.to_string(),
                field: "citations".to_string(),
            });
            continue;
        }
        if authority.authorized_evidence_ids.contains(citation) {
            if seen.insert(citation.to_string()) {
                verified_citations.push(citation.to_string());
            }
        } else {
            discrepancies.push(GroundingDiscrepancy::InventedCitation {
                citation: citation.to_string(),
            });
        }
    }
}

fn validate_text_fields(
    agent: NightWireAgent,
    fields: &[(String, &str)],
    authority: &GroundingAuthority,
    verified_numbers: &mut Vec<VerifiedNumericClaim>,
    discrepancies: &mut Vec<GroundingDiscrepancy>,
) {
    for (field, text) in fields {
        let lower_text = text.to_ascii_lowercase();
        if contains_sensitive_marker(text) || lower_text.contains("vlt_") {
            discrepancies.push(GroundingDiscrepancy::SensitiveContentMarker {
                field: field.clone(),
            });
        }
        for prefix in FORBIDDEN_SYNTHETIC_PREFIXES {
            if lower_text.contains(prefix) {
                discrepancies.push(GroundingDiscrepancy::SyntheticFallbackLeak {
                    marker: (*prefix).to_string(),
                    field: field.clone(),
                });
            }
        }
        // Check inline evidence ID citations mentioned in prose (case-insensitive ev_<...>).
        for inline_id in extract_inline_evidence_ids(text) {
            let lower_id = inline_id.to_ascii_lowercase();
            if !authority.allow_private_portfolio
                && (authority.private_evidence_ids.contains(&inline_id)
                    || authority.private_evidence_ids.contains(&lower_id))
            {
                discrepancies.push(GroundingDiscrepancy::PrivateEvidenceLeak {
                    agent,
                    citation: inline_id,
                });
            } else if !authority.authorized_evidence_ids.contains(&inline_id) {
                discrepancies.push(GroundingDiscrepancy::InventedCitation {
                    citation: inline_id,
                });
            }
        }

        for token in extract_numeric_tokens(text, authority) {
            if !authority.live_book_matches_demo_total
                && matches!(token.unit, NumericUnit::Currency | NumericUnit::Scalar)
                && (token.value - SYNTHETIC_DEMO_BOOK_TOTAL).abs() <= NUMERIC_MATCH_TOLERANCE
            {
                discrepancies.push(GroundingDiscrepancy::SyntheticFallbackLeak {
                    marker: token.raw_token.clone(),
                    field: field.clone(),
                });
                continue;
            }
            if let Some(matched) = authority.find_matching_fact(token.value, token.unit) {
                verified_numbers.push(VerifiedNumericClaim {
                    raw_token: token.raw_token,
                    value: token.value,
                    unit: token.unit,
                    field: field.clone(),
                    matched_source: format!("{} [{}]", matched.label, matched.source_evidence_id),
                });
            } else {
                discrepancies.push(GroundingDiscrepancy::UngroundedNumber {
                    raw_token: token.raw_token,
                    parsed_value: token.value,
                    unit: token.unit,
                    field: field.clone(),
                    nearest_authorized: authority.nearest_fact_hint(token.value, token.unit),
                });
            }
        }
    }
}

/// Extracts quantitative numeric tokens from free-form draft text while masking
/// non-quantitative identifiers (dates, `evidence_id`s, SEC accession numbers,
/// CIKs, SEC form labels, fiscal quarters, and uppercase FRED series IDs).
pub fn extract_numeric_tokens(
    text: &str,
    authority: &GroundingAuthority,
) -> Vec<ExtractedNumericToken> {
    let masked = mask_non_quantitative_tokens(text, authority);
    let chars: Vec<char> = masked.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut out = Vec::new();

    while i < len {
        let start = i;
        let mut sign = 1.0_f64;
        let mut saw_sign = false;
        let mut saw_currency = false;

        if matches!(chars[i], '+' | '-' | '−') {
            let prev_ok = i == 0
                || chars[i - 1].is_whitespace()
                || matches!(chars[i - 1], '(' | '[' | ':' | ',' | '=' | '≈' | '\u{00A0}');
            let next_ok = i + 1 < len && (chars[i + 1].is_ascii_digit() || chars[i + 1] == '$');
            if prev_ok && next_ok {
                if matches!(chars[i], '-' | '−') {
                    sign = -1.0;
                }
                saw_sign = true;
                i += 1;
            }
        }

        if i < len && chars[i] == '$' {
            saw_currency = true;
            i += 1;
            if !saw_sign && i < len && matches!(chars[i], '+' | '-' | '−') {
                if matches!(chars[i], '-' | '−') {
                    sign = -1.0;
                }
                i += 1;
            }
        }

        if i >= len || !chars[i].is_ascii_digit() {
            i = start + 1;
            continue;
        }

        // Skip numbers embedded directly inside alphanumeric identifiers (e.g., "v1", "DGS10").
        // Hyphenated tokens like "cap-29.9%" are NOT skipped because '-' is not alphanumeric/'_'.
        if !saw_currency
            && !saw_sign
            && start > 0
            && (chars[start - 1].is_ascii_alphanumeric() || chars[start - 1] == '_')
        {
            while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            continue;
        }

        let num_start = i;
        let mut saw_decimal = false;
        let mut saw_comma = false;
        while i < len {
            let ch = chars[i];
            if ch.is_ascii_digit() {
                i += 1;
            } else if ch == ','
                && i + 3 < len
                && chars[i + 1].is_ascii_digit()
                && chars[i + 2].is_ascii_digit()
                && chars[i + 3].is_ascii_digit()
            {
                saw_comma = true;
                i += 1;
            } else if ch == '.' && !saw_decimal && i + 1 < len && chars[i + 1].is_ascii_digit() {
                saw_decimal = true;
                i += 1;
            } else {
                break;
            }
        }
        let num_end = i;

        let mut scale = 1.0_f64;
        let mut saw_scale = false;
        if i < len && matches!(chars[i], 'k' | 'K' | 'm' | 'M' | 'b' | 'B' | 't' | 'T') {
            let next_after = i + 1;
            let boundary = next_after >= len
                || (!chars[next_after].is_ascii_alphanumeric() && chars[next_after] != '_');
            if boundary
                && (saw_currency || saw_decimal || matches!(chars[i], 'K' | 'M' | 'B' | 'T'))
            {
                scale = match chars[i] {
                    'k' | 'K' => 1_000.0,
                    'm' | 'M' => 1_000_000.0,
                    'b' | 'B' => 1_000_000_000.0,
                    't' | 'T' => 1_000_000_000_000.0,
                    _ => 1.0,
                };
                saw_scale = true;
                i += 1;
            }
        }

        let mut unit = if saw_currency {
            NumericUnit::Currency
        } else {
            NumericUnit::Scalar
        };
        let mut saw_explicit_unit = saw_currency || saw_scale;

        if i < len && chars[i] == '%' {
            unit = NumericUnit::Percent;
            saw_explicit_unit = true;
            i += 1;
        } else {
            let after_ws = skip_spaces(&chars, i);
            if let Some(consumed) = match_word_ci(&chars, after_ws, "bps")
                .or_else(|| match_word_ci(&chars, after_ws, "bp"))
            {
                unit = NumericUnit::BasisPoints;
                saw_explicit_unit = true;
                i = consumed;
            } else if let Some(consumed) = match_word_ci(&chars, after_ws, "pts")
                .or_else(|| match_word_ci(&chars, after_ws, "pt"))
            {
                unit = NumericUnit::PercentagePoints;
                saw_explicit_unit = true;
                i = consumed;
            } else if !saw_explicit_unit
                && i < len
                && (chars[i].is_ascii_alphabetic() || chars[i] == '_')
            {
                while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                continue;
            }
        }

        let num_str: String = chars[num_start..num_end]
            .iter()
            .filter(|&&c| c != ',')
            .collect();
        let Ok(base_val) = num_str.parse::<f64>() else {
            continue;
        };
        if !base_val.is_finite() {
            continue;
        }

        let final_val = sign * base_val * scale;
        let is_quantitative = saw_explicit_unit || saw_decimal || saw_comma || base_val >= 10.0;
        if is_quantitative {
            let raw_token: String = chars[start..i].iter().collect();
            out.push(ExtractedNumericToken {
                raw_token,
                value: final_val,
                unit,
            });
        }
    }

    out
}

fn mask_non_quantitative_tokens(text: &str, authority: &GroundingAuthority) -> String {
    let mut s = text.to_string();

    // Mask authorized & inline evidence IDs (ev_...) longest-first.
    let mut inline_ids = extract_inline_evidence_ids(&s);
    inline_ids.sort_by_key(|id| std::cmp::Reverse(id.len()));
    for id in inline_ids {
        s = s.replace(&id, &spaces(id.len()));
    }
    for acc in &authority.known_accession_numbers {
        s = s.replace(acc, &spaces(acc.len()));
    }
    for cik in &authority.known_ciks {
        s = s.replace(cik, &spaces(cik.len()));
    }

    // Mask ISO dates/timestamps (YYYY-MM-DD[THH:MM:SS[Z]]).
    s = mask_iso_dates(&s);

    // Mask SEC form labels, fiscal tags, contextual years, and uppercase FRED series IDs.
    let mut masked_tokens = Vec::new();
    let mut prev_trimmed_lower = String::new();
    for raw_part in s.split_inclusive(|c: char| {
        c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | ',' | ';')
    }) {
        let trimmed = raw_part.trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | ',' | ';' | ':' | '.')
        });
        if is_non_quantitative_label(trimmed, &prev_trimmed_lower) {
            masked_tokens.push(raw_part.replace(trimmed, &spaces(trimmed.len())));
        } else {
            masked_tokens.push(raw_part.to_string());
        }
        if !trimmed.is_empty() {
            prev_trimmed_lower = trimmed.to_ascii_lowercase();
        }
    }
    masked_tokens.concat()
}

fn is_non_quantitative_label(token: &str, prev_lower: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let upper = token.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "10-K"
            | "10-Q"
            | "8-K"
            | "20-F"
            | "13F"
            | "S-1"
            | "10-K/A"
            | "10-Q/A"
            | "Q1"
            | "Q2"
            | "Q3"
            | "Q4"
    ) {
        return true;
    }
    // Fiscal years: FY2025, FY26, CY2026.
    if (upper.starts_with("FY") || upper.starts_with("CY"))
        && upper[2..].len() >= 2
        && upper[2..].bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    // Bare 4-digit calendar years ONLY when preceded by calendar/period cue words.
    if token.len() == 4
        && token.bytes().all(|b| b.is_ascii_digit())
        && token
            .parse::<u32>()
            .is_ok_and(|y| (1990..=2099).contains(&y))
        && matches!(
            prev_lower,
            "in" | "fy"
                | "cy"
                | "q1"
                | "q2"
                | "q3"
                | "q4"
                | "year"
                | "since"
                | "through"
                | "filed"
                | "jan"
                | "feb"
                | "mar"
                | "apr"
                | "may"
                | "jun"
                | "jul"
                | "aug"
                | "sep"
                | "oct"
                | "nov"
                | "dec"
        )
    {
        return true;
    }
    // Tenor / horizon tags: 1Y, 2Y, 5Y, 10Y, 30Y, 1D, 30D.
    if upper.len() >= 2
        && upper.len() <= 4
        && matches!(upper.as_bytes().last(), Some(b'Y' | b'D'))
        && upper[..upper.len() - 1].bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    // Strict uppercase FRED / series identifier codes (e.g., DGS10, DGS2, DFF, CPIAUCSL)
    // without hyphens so hyphenated numeric expressions like "cap-29.9%" or "AAPL-999" are never masked.
    if token.len() >= 3
        && token.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
        && token.bytes().any(|b| b.is_ascii_digit())
        && token
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && !token.starts_with("USD")
    {
        return true;
    }
    // Zero-padded 10-digit SEC CIK or accession number pattern NNNNNNNNNN-NN-NNNNNN.
    if token.len() == 10 && token.starts_with('0') && token.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if token.len() == 20 {
        let bytes = token.as_bytes();
        if bytes[10] == b'-'
            && bytes[13] == b'-'
            && bytes[..10].iter().all(u8::is_ascii_digit)
            && bytes[11..13].iter().all(u8::is_ascii_digit)
            && bytes[14..].iter().all(u8::is_ascii_digit)
        {
            return true;
        }
    }
    false
}

fn mask_iso_dates(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = text.as_bytes().to_vec();
    let mut i = 0;
    while i + 10 <= bytes.len() {
        let looks_like_date = bytes[i..i + 4].iter().all(u8::is_ascii_digit)
            && bytes[i + 4] == b'-'
            && bytes[i + 5..i + 7].iter().all(u8::is_ascii_digit)
            && bytes[i + 7] == b'-'
            && bytes[i + 8..i + 10].iter().all(u8::is_ascii_digit);
        if looks_like_date {
            let mut end = i + 10;
            if end < bytes.len() && matches!(bytes[end], b'T' | b't') {
                end += 1;
                while end < bytes.len()
                    && (bytes[end].is_ascii_digit()
                        || matches!(bytes[end], b':' | b'.' | b'Z' | b'z' | b'+' | b'-'))
                {
                    end += 1;
                }
            }
            for slot in &mut out[i..end] {
                *slot = b' ';
            }
            i = end;
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

fn extract_inline_evidence_ids(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        let at_boundary = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if at_boundary && bytes[i..i + 3].eq_ignore_ascii_case(b"ev_") {
            let start = i;
            i += 3;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.' | b'-'))
            {
                i += 1;
            }
            let candidate = text[start..i].trim_end_matches('.');
            if candidate.len() > 3 {
                ids.push(candidate.to_string());
            }
        } else {
            i += 1;
        }
    }
    ids
}

fn spaces(len: usize) -> String {
    " ".repeat(len)
}

fn skip_spaces(chars: &[char], mut idx: usize) -> usize {
    while idx < chars.len() && (chars[idx] == ' ' || chars[idx] == '\u{00A0}') {
        idx += 1;
    }
    idx
}

fn match_word_ci(chars: &[char], start: usize, word: &str) -> Option<usize> {
    let end = start + word.len();
    if end > chars.len() {
        return None;
    }
    for (a, b) in chars[start..end].iter().zip(word.chars()) {
        if !a.eq_ignore_ascii_case(&b) {
            return None;
        }
    }
    if end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') {
        return None;
    }
    Some(end)
}

fn units_compatible(claimed: NumericUnit, fact: NumericUnit) -> bool {
    match claimed {
        NumericUnit::Currency => fact == NumericUnit::Currency,
        NumericUnit::Percent => fact == NumericUnit::Percent,
        NumericUnit::BasisPoints => fact == NumericUnit::BasisPoints,
        NumericUnit::PercentagePoints => {
            matches!(fact, NumericUnit::PercentagePoints | NumericUnit::Percent)
        }
        NumericUnit::Scalar => fact == NumericUnit::Scalar,
    }
}

fn is_fred_percent_series(series_id: &str, units: Option<&str>) -> bool {
    match units {
        Some(raw) => {
            let lower = raw.to_ascii_lowercase();
            lower.contains("percent") || lower.contains('%') || lower.contains("rate")
        }
        None => {
            let upper = series_id.to_ascii_uppercase();
            upper.starts_with("DGS") || upper == "DFF" || upper == "FEDFUNDS"
        }
    }
}

fn split_dissent_clauses(text: &str) -> Vec<String> {
    // Lowercase first so capitalized contrastive conjunctions ("While", "WHILE",
    // "Whereas", "Although", "But", "However") split cleanly into clauses.
    let lower = text.to_ascii_lowercase();
    let mut clauses = Vec::new();
    for part in lower.split([';', '\n']) {
        let normalized = part
            .replace(". ", "\x1f")
            .replace(" while ", "\x1f")
            .replace(" whereas ", "\x1f")
            .replace(" although ", "\x1f")
            .replace(" however ", "\x1f")
            .replace(" but ", "\x1f");
        for sub in normalized.split('\x1f') {
            let trimmed = sub.trim();
            if !trimmed.is_empty() {
                clauses.push(trimmed.to_string());
            }
        }
    }
    clauses
}

fn contains_word_token(haystack_lower: &str, needle_lower: &str) -> bool {
    let bytes = haystack_lower.as_bytes();
    let needle_bytes = needle_lower.as_bytes();
    if needle_bytes.is_empty() || needle_bytes.len() > bytes.len() {
        return false;
    }
    let mut start = 0;
    while let Some(rel) = haystack_lower[start..].find(needle_lower) {
        let idx = start + rel;
        let end = idx + needle_bytes.len();
        let left_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

const DISSENT_MARKER_STEMS: &[&str] = &[
    "dissent",
    "challenge",
    "objection",
    "disagree",
    "breach",
    "warn",
    "risk",
    "trim",
];

/// Full negation word set (both nominal negators like `no`/`zero`/`without`
/// and verbal negators like `not`/`never`/`doesn't`) used to detect negated
/// dissent markers in `clause_has_affirmative_dissent_marker`.
const DISSENT_NEGATION_WORDS: &[&str] = &[
    "no", "not", "never", "without", "zero", "none", "neither", "nor", "doesn't", "doesnt",
    "didn't", "didnt", "don't", "dont", "won't", "wont", "cannot", "can't", "cant", "isn't",
    "isnt", "wasn't", "wasnt", "aren't", "arent", "weren't", "werent", "hasn't", "hasnt",
    "haven't", "havent", "hadn't", "hadnt",
];

/// Verbal negation tokens only (excluding prepositions/determiners like
/// `without`, `no`, `zero`, `none` that modify nouns such as `without hesitation`
/// rather than negating a following finite verb).
const VERBAL_NEGATION_WORDS: &[&str] = &[
    "not", "never", "neither", "nor", "doesn't", "doesnt", "didn't", "didnt", "don't", "dont",
    "won't", "wont", "cannot", "can't", "cant", "isn't", "isnt", "wasn't", "wasnt", "aren't",
    "arent", "weren't", "werent", "hasn't", "hasnt", "haven't", "havent", "hadn't", "hadnt",
];

/// Clause/coordination boundaries that prevent verbal negation from a preceding
/// predicate from leaking onto a following coordinated verb (e.g.,
/// `"did not agree and retracted it"`). Intentionally excludes `"or"` so shared
/// negation across coordinated alternatives (`"did not agree or concur"`) is
/// preserved.
const VERB_NEGATION_BOUNDARIES: &[&str] =
    &["and", "but", "then", "yet", "so", "which", "that", "who"];

/// Subject-coordination boundaries for detecting elided coordinated subjects
/// (includes `"or"` alongside `"and"`/`"but"`/`"then"`).
const SUBJECT_COORD_BOUNDARIES: &[&str] = &[
    "and", "or", "but", "then", "yet", "so", "which", "that", "who",
];

const EXPLICIT_RETRACTION_STEMS: &[&str] = &[
    "retract", "withdrew", "withdraw", "rescind", "recant", "abandon",
];

const DISSENT_OBJECT_STEMS: &[&str] = &[
    "dissent",
    "objection",
    "challenge",
    "warning",
    "concern",
    "claim",
    "risk",
    "note",
    "position",
    "stance",
    "oppos",
];

/// Prepositions that end a direct-object noun phrase and introduce a modifier
/// or reason (e.g., `"the stock due to risk"` -> object stops before `"due"`).
const OBJECT_PHRASE_STOP_WORDS: &[&str] = &[
    "due", "to", "for", "from", "by", "on", "in", "of", "over", "after", "amid", "with", "at",
    "as", "because", "since", "into", "about",
];

const NO_LONGER_DISSENT_VERB_STEMS: &[&str] = &[
    "dissent",
    "object",
    "challenge",
    "disagree",
    "warn",
    "flag",
    "oppos",
];

const CONCUR_OR_AGREE_WORDS: &[&str] = &[
    "concur",
    "concurs",
    "concurred",
    "concurring",
    "agree",
    "agrees",
    "agreed",
];

/// Adverbs, auxiliaries, and subjectless filler tokens that may intervene
/// between a subject (or elided subject boundary) and a finite verb without
/// constituting an unrelated noun subject.
const SUBJECT_MODIFIER_OR_AUX_WORDS: &[&str] = &[
    "later",
    "now",
    "also",
    "then",
    "eventually",
    "finally",
    "fully",
    "both",
    "still",
    "already",
    "subsequently",
    "promptly",
    "ultimately",
    "quickly",
    "immediately",
    "ever",
    "actually",
    "without",
    "hesitation",
    "delay",
    "doubt",
    "has",
    "have",
    "had",
    "was",
    "were",
    "is",
    "are",
    "did",
    "does",
    "do",
    "will",
    "would",
    "can",
    "could",
    "should",
    "he",
    "she",
    "they",
    "it",
];

const SPECIALIST_AGENTS: [NightWireAgent; 4] = [
    NightWireAgent::Mara,
    NightWireAgent::Vigil,
    NightWireAgent::Quill,
    NightWireAgent::Ledger,
];

fn extract_clause_words(lower_clause: &str) -> Vec<&str> {
    lower_clause
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '\'')
        .map(|w| w.trim_matches('\''))
        .filter(|w| !w.is_empty())
        .collect()
}

/// Checks whether the predicate at `idx` is directly negated by a verbal
/// negation word within `window` preceding tokens (preserving shared negation
/// across `"or"` like `"did not agree or concur"` while stopping at `"and"` /
/// `"but"` / `"then"` so `"did not agree and retracted it"` stays affirmative).
/// Also recognizes `"without"` directly governing a gerund (`"without retracting it"`)
/// without letting `"without hesitation retracted it"` mask a finite verb.
fn is_verb_negated_at(words: &[&str], idx: usize, window: usize) -> bool {
    let start = idx.saturating_sub(window);
    if words[idx].ends_with("ing") {
        for &prev in words[idx.saturating_sub(2)..idx].iter().rev() {
            if prev == "without" {
                return true;
            }
            if !matches!(prev, "ever" | "actually" | "explicitly" | "formally") {
                break;
            }
        }
    }
    for &prev in words[start..idx].iter().rev() {
        if VERB_NEGATION_BOUNDARIES.contains(&prev) {
            return false;
        }
        if VERBAL_NEGATION_WORDS.contains(&prev) {
            return true;
        }
    }
    false
}

/// Checks whether a consensus adjective/noun phrase (such as `"unanimous"` or
/// `"every specialist"`) is negated by either nominal (`no`/`without`/`zero`)
/// or verbal (`not`/`never`) negators before `idx`.
fn is_nominal_or_verbal_negated_at(words: &[&str], idx: usize, window: usize) -> bool {
    let start = idx.saturating_sub(window);
    for &prev in words[start..idx].iter().rev() {
        if VERB_NEGATION_BOUNDARIES.contains(&prev) {
            return false;
        }
        if DISSENT_NEGATION_WORDS.contains(&prev) {
            return true;
        }
    }
    false
}

fn specialist_from_word(word: &str) -> Option<NightWireAgent> {
    SPECIALIST_AGENTS
        .into_iter()
        .find(|&candidate| word.eq_ignore_ascii_case(candidate.callsign()))
}

fn specialist_mentions(lower_clause: &str, agent: NightWireAgent) -> (bool, bool) {
    let callsign = agent.callsign().to_ascii_lowercase();
    let names_agent = contains_word_token(lower_clause, &callsign);
    let names_other_specialist = SPECIALIST_AGENTS
        .into_iter()
        .filter(|&other| other != agent)
        .any(|other| contains_word_token(lower_clause, &other.callsign().to_ascii_lowercase()));
    (names_agent, names_other_specialist)
}

/// Resolves the local specialist subject(s) governing the predicate at `verb_idx`,
/// accounting for coordinated compound subjects in any order
/// (`"VIGIL and MARA agree"` / `"MARA and VIGIL agree"`), relative-pronoun
/// antecedents (`"VIGIL, who later agreed"`), intervening adverbs
/// (`"MARA later agreed"`), elided subjects (`"and later concurred"`), and
/// explicit unrelated non-specialist subjects (`"Investors abandoned the stock"`,
/// `"noting management agreed on margin pressure"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PredicateSubject {
    /// Subject explicitly includes the dissenting `agent` (solo or compound).
    IncludesAgent,
    /// Subject explicitly names only other specialist(s), excluding `agent`.
    OtherSpecialistsOnly,
    /// Subject is elided or pronominal (e.g., `"but retracted it"`, `"and later concurred"`).
    ElidedOrPronoun,
    /// Subject is an explicit non-specialist noun phrase (e.g., `"Investors"`, `"Management"`, `"the Fed"`).
    ExplicitNonSpecialist,
}

fn resolve_predicate_subject(
    words: &[&str],
    verb_idx: usize,
    agent: NightWireAgent,
) -> PredicateSubject {
    // 1. Walk backward past intervening adverbs/auxiliaries/negation immediately before verb_idx.
    let mut cursor = verb_idx;
    while cursor > 0 {
        let prev = words[cursor - 1];
        if SUBJECT_MODIFIER_OR_AUX_WORDS.contains(&prev) || VERBAL_NEGATION_WORDS.contains(&prev) {
            cursor -= 1;
        } else {
            break;
        }
    }

    if cursor == 0 {
        return PredicateSubject::ElidedOrPronoun;
    }

    // 2. Relative pronoun `"who"` resolves to its immediate antecedent (`"VIGIL, who later agreed"`).
    if words[cursor - 1] == "who" && cursor >= 2 {
        cursor -= 1;
    }

    // 3. If `words[cursor - 1]` is a coordinator ("and"/"or"/"but"/"then"/etc.), the
    //    local coordinated predicate has an elided subject (e.g., `"and later concurred"`).
    if SUBJECT_COORD_BOUNDARIES.contains(&words[cursor - 1]) {
        return PredicateSubject::ElidedOrPronoun;
    }

    // 4. Collect any coordinated specialist subject list ending at `cursor - 1`
    //    (e.g., `"VIGIL and MARA"`, `"MARA and VIGIL"`, `"MARA, QUILL, and VIGIL"`).
    if let Some(last_spec) = specialist_from_word(words[cursor - 1]) {
        let mut saw_agent = last_spec == agent;
        let mut pos = cursor - 1;
        while pos > 0 {
            if let Some(prev_spec) = specialist_from_word(words[pos - 1]) {
                if prev_spec == agent {
                    saw_agent = true;
                }
                pos -= 1;
            } else if matches!(words[pos - 1], "and" | "or")
                && pos >= 2
                && specialist_from_word(words[pos - 2]).is_some()
            {
                let prev_spec = specialist_from_word(words[pos - 2]).unwrap();
                if prev_spec == agent {
                    saw_agent = true;
                }
                pos -= 2;
            } else {
                break;
            }
        }
        return if saw_agent {
            PredicateSubject::IncludesAgent
        } else {
            PredicateSubject::OtherSpecialistsOnly
        };
    }

    // 5. Any other head noun directly before the verb (e.g., `"management"`,
    //    `"investors"`, `"fed"`, `"analysts"`) is an explicit non-specialist
    //    subject — never leak across it to an earlier specialist in an outer clause.
    PredicateSubject::ExplicitNonSpecialist
}

fn direct_object_phrase_has_dissent_noun(slice: &[&str]) -> bool {
    for &tok in slice.iter().take(3) {
        if SUBJECT_COORD_BOUNDARIES.contains(&tok) || OBJECT_PHRASE_STOP_WORDS.contains(&tok) {
            return false;
        }
        if DISSENT_OBJECT_STEMS
            .iter()
            .any(|stem| tok.starts_with(stem))
        {
            return true;
        }
    }
    false
}

fn has_dissent_scoped_object(words: &[&str], verb_idx: usize) -> bool {
    let tail = &words[verb_idx + 1..words.len().min(verb_idx + 6)];
    match tail.first().copied() {
        // Object pronoun `"it"` is never a determiner and always refers back to
        // the prior dissent, even with trailing modifiers (`"retracted it immediately"`).
        Some("it") => true,
        Some("this" | "that") => {
            tail.len() == 1
                || tail.get(1).is_some_and(|w| {
                    SUBJECT_COORD_BOUNDARIES.contains(w)
                        || OBJECT_PHRASE_STOP_WORDS.contains(w)
                        || SUBJECT_MODIFIER_OR_AUX_WORDS.contains(w)
                })
                || direct_object_phrase_has_dissent_noun(&tail[1..])
        }
        Some(next)
            if DISSENT_OBJECT_STEMS
                .iter()
                .any(|stem| next.starts_with(stem)) =>
        {
            true
        }
        Some(
            "the" | "its" | "their" | "his" | "her" | "all" | "every" | "any" | "prior" | "earlier",
        ) => direct_object_phrase_has_dissent_noun(&tail[1..]),
        _ => false,
    }
}

fn has_explicit_non_dissent_object(words: &[&str], verb_idx: usize) -> bool {
    let tail = &words[verb_idx + 1..words.len().min(verb_idx + 5)];
    let Some(&next) = tail.first() else {
        return false;
    };
    if SUBJECT_COORD_BOUNDARIES.contains(&next) || OBJECT_PHRASE_STOP_WORDS.contains(&next) {
        return false;
    }
    !has_dissent_scoped_object(words, verb_idx)
}

fn clause_has_affirmative_dissent_marker(words: &[&str]) -> bool {
    for (idx, word) in words.iter().enumerate() {
        let is_marker = DISSENT_MARKER_STEMS
            .iter()
            .any(|stem| word.starts_with(stem));
        if !is_marker {
            continue;
        }
        // Symmetric negation across all 8 dissent markers: reject any marker
        // preceded by a negation word in the same clause.
        let negated_before = words[..idx]
            .iter()
            .any(|prev| DISSENT_NEGATION_WORDS.contains(prev));
        if !negated_before {
            return true;
        }
    }
    false
}

/// Shared, negation-aware, subject-and-object-scoped dismissal/retraction
/// predicate used symmetrically for BOTH the matching clause itself and any
/// subsequent clause in the same statement.
fn clause_dismisses_or_retracts(lower_clause: &str, words: &[&str], agent: NightWireAgent) -> bool {
    // 1. Evaluate room-wide consensus FIRST (before other-specialist scoping)
    //    so clauses like `"unlike MARA, all specialists agree"` or
    //    `"every specialist agrees"` cannot bypass room-wide consensus detection,
    //    while guarding against nominal/verbal negation (`"no unanimous view"`,
    //    `"without unanimous support"`, `"not all specialists agree"`,
    //    `"not every specialist agrees"`).
    for (i, &w) in words.iter().enumerate() {
        if (w == "unanimous" || w == "unanimously") && !is_nominal_or_verbal_negated_at(words, i, 4)
        {
            return true;
        }
        let universal_subject_end = if w == "all" && !is_nominal_or_verbal_negated_at(words, i, 3) {
            if matches!(
                words.get(i + 1).copied(),
                Some("specialists" | "agents" | "desks")
            ) {
                Some(i + 2)
            } else if matches!(words.get(i + 1).copied(), Some("four" | "five" | "the"))
                && matches!(
                    words.get(i + 2).copied(),
                    Some("specialists" | "agents" | "desks")
                )
            {
                Some(i + 3)
            } else {
                None
            }
        } else if matches!(w, "every" | "each")
            && matches!(
                words.get(i + 1).copied(),
                Some("specialist" | "agent" | "desk")
            )
            && !is_nominal_or_verbal_negated_at(words, i, 3)
        {
            Some(i + 2)
        } else {
            None
        };
        if let Some(verb_start) = universal_subject_end {
            let consensus_verb = (verb_start..words.len().min(verb_start + 3)).any(|j| {
                (CONCUR_OR_AGREE_WORDS.contains(&words[j])
                    || matches!(words[j], "support" | "supports" | "supported"))
                    && !is_verb_negated_at(words, j, 3)
            });
            if consensus_verb {
                return true;
            }
        }
    }

    // 2. A clause exclusively naming another specialist (without naming `agent`,
    //    e.g., "... WHILE MARA concurs on rates") describes that other specialist
    //    rather than dismissing/retracting `agent`'s dissent.
    let (names_agent, names_other_specialist) = specialist_mentions(lower_clause, agent);
    if names_other_specialist && !names_agent {
        return false;
    }

    for (i, &w) in words.iter().enumerate() {
        // 3. Explicit un-negated retraction verbs (retract/withdraw/withdrew/
        //    rescind/recant/abandon): only `agent` or an elided/pronoun subject
        //    referring to `agent` can retract `agent`'s dissent — never an
        //    explicit unrelated financial party (`"Investors abandoned the stock due to risk"`).
        if EXPLICIT_RETRACTION_STEMS
            .iter()
            .any(|stem| w.starts_with(stem))
            && !is_verb_negated_at(words, i, 4)
        {
            let subject = resolve_predicate_subject(words, i, agent);
            let scoped_obj = has_dissent_scoped_object(words, i);
            let unrelated_obj = has_explicit_non_dissent_object(words, i);
            let targets_dissent = match subject {
                PredicateSubject::IncludesAgent => !unrelated_obj,
                PredicateSubject::ElidedOrPronoun => scoped_obj || !unrelated_obj,
                PredicateSubject::ExplicitNonSpecialist
                | PredicateSubject::OtherSpecialistsOnly => false,
            };
            if targets_dissent {
                return true;
            }
        }

        // 4. Dissent-scoped `"dropped"` (e.g., `"dropped it today"`, `"dropped its objection"`),
        //    never matching unrelated financial prose like `"revenue dropped 5%"`.
        if w == "dropped" && !is_verb_negated_at(words, i, 4) {
            let subject = resolve_predicate_subject(words, i, agent);
            if matches!(
                subject,
                PredicateSubject::IncludesAgent | PredicateSubject::ElidedOrPronoun
            ) && has_dissent_scoped_object(words, i)
            {
                return true;
            }
        }

        // 5. Dissent-scoped `"no longer"` (e.g., `"VIGIL no longer objects"`,
        //    `"but no longer flags it"`), excluding unrelated financial subjects
        //    such as `"the Fed is no longer trimming rates"` or `"inflation is no longer rising"`.
        if w == "no" && words.get(i + 1) == Some(&"longer") {
            let subject = resolve_predicate_subject(words, i, agent);
            if matches!(
                subject,
                PredicateSubject::IncludesAgent | PredicateSubject::ElidedOrPronoun
            ) {
                let scoped_verb = words[i + 2..words.len().min(i + 5)].iter().any(|verb| {
                    NO_LONGER_DISSENT_VERB_STEMS
                        .iter()
                        .any(|stem| verb.starts_with(stem))
                        || (subject == PredicateSubject::IncludesAgent && verb.starts_with("trim"))
                });
                if scoped_verb {
                    return true;
                }
            }
        }

        // 6. Whole-word agreement/concurrence verbs (excluding nouns such as
        //    `"agreement"`), resolving compound subjects symmetrically
        //    (`"VIGIL and MARA agree"` == `"MARA and VIGIL agree"`) while
        //    keeping another specialist's later agreement (`"and MARA later agreed"`)
        //    and explicit non-specialist subjects (`"noting management agreed"`) distinct.
        if CONCUR_OR_AGREE_WORDS.contains(&w) && !is_verb_negated_at(words, i, 4) {
            let subject = resolve_predicate_subject(words, i, agent);
            if matches!(
                subject,
                PredicateSubject::IncludesAgent | PredicateSubject::ElidedOrPronoun
            ) {
                return true;
            }
        }
    }

    false
}

fn clauses_acknowledge_dissenter(
    text: &str,
    agent: NightWireAgent,
    is_dissent_field: bool,
    single_dissenter: bool,
) -> bool {
    let clauses = split_dissent_clauses(text);
    let parsed_clauses: Vec<(&str, Vec<&str>)> = clauses
        .iter()
        .map(|c| (c.as_str(), extract_clause_words(c)))
        .collect();

    for (idx, (lower, words)) in parsed_clauses.iter().enumerate() {
        // Reject bare boolean or trivial single-word placeholders (e.g., "true", "yes", "ok").
        if words.len() < 2 {
            continue;
        }
        // Reject unanimous, withdrawn, retracted, or consensus assertions in this clause.
        if clause_dismisses_or_retracts(lower, words, agent) {
            continue;
        }

        let (names_agent, names_other_specialist) = specialist_mentions(lower, agent);
        let has_affirmative_marker = clause_has_affirmative_dissent_marker(words);
        let clause_matches = if is_dissent_field {
            (names_agent || (single_dissenter && !names_other_specialist)) && has_affirmative_marker
        } else {
            names_agent && has_affirmative_marker
        };

        if !clause_matches {
            continue;
        }

        // Guard against split retraction clauses ("VIGIL raised a risk note,
        // but retracted it." / "... unlike MARA, all specialists agree.") that
        // nullify the acknowledgment in a subsequent clause of the same statement.
        let retracted_later = parsed_clauses[idx + 1..]
            .iter()
            .any(|(later, later_words)| clause_dismisses_or_retracts(later, later_words, agent));
        if !retracted_later {
            return true;
        }
    }
    false
}

fn push_fact(
    facts: &mut Vec<AuthorizedNumericFact>,
    value: f64,
    unit: NumericUnit,
    label: String,
    source_evidence_id: &str,
) {
    if value.is_finite() {
        facts.push(AuthorizedNumericFact {
            value,
            unit,
            label,
            source_evidence_id: source_evidence_id.to_string(),
        });
    }
}

fn register_staleness_facts(
    facts: &mut Vec<AuthorizedNumericFact>,
    evidence_id: &str,
    staleness_seconds: Option<u64>,
) {
    if let Some(secs) = staleness_seconds {
        push_fact(
            facts,
            secs as f64,
            NumericUnit::Scalar,
            format!("observation age ({secs}s)"),
            evidence_id,
        );
        let days = secs / 86_400;
        if days > 0 {
            push_fact(
                facts,
                days as f64,
                NumericUnit::Scalar,
                format!("observation age ({days} days)"),
                evidence_id,
            );
        }
    }
}
