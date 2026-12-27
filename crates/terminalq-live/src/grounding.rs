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
    /// Optional uppercase ticker or macro series identifier binding this fact
    /// to a specific entity (preventing cross-ticker price/weight swaps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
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
    /// Optional uppercase ticker/series subject inferred from the local clause.
    pub subject: Option<String>,
    /// True when the token carried a partial, ambiguous, or conflicting suffix
    /// (e.g., `50usdx`, `250pcts`, `$200pct`) that must fail closed as ungrounded.
    pub unrecognized_suffix: bool,
}

/// Server-computed grounding authority containing every authorized citation and
/// every authorized numerical fact for a live Night Wire agent.
#[derive(Debug, Clone)]
pub struct GroundingAuthority {
    pub authorized_evidence_ids: BTreeSet<String>,
    pub private_evidence_ids: BTreeSet<String>,
    pub numeric_facts: Vec<AuthorizedNumericFact>,
    pub known_subjects: BTreeSet<String>,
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
                push_subject_fact(
                    &mut numeric_facts,
                    q.price,
                    NumericUnit::Currency,
                    format!("{} quote price (${:.2})", q.symbol, q.price),
                    &env.evidence_id,
                    &q.symbol,
                );
                if let Some(prev) = q.previous_close {
                    push_subject_fact(
                        &mut numeric_facts,
                        prev,
                        NumericUnit::Currency,
                        format!("{} previous close (${:.2})", q.symbol, prev),
                        &env.evidence_id,
                        &q.symbol,
                    );
                    let delta = q.price - prev;
                    push_subject_fact(
                        &mut numeric_facts,
                        delta,
                        NumericUnit::Currency,
                        format!("{} price delta (${:.2})", q.symbol, delta),
                        &env.evidence_id,
                        &q.symbol,
                    );
                    if prev.abs() > f64::EPSILON {
                        let pct = (delta / prev) * 100.0;
                        push_subject_fact(
                            &mut numeric_facts,
                            pct,
                            NumericUnit::Percent,
                            format!("{} daily change ({:.2}%)", q.symbol, pct),
                            &env.evidence_id,
                            &q.symbol,
                        );
                        push_subject_fact(
                            &mut numeric_facts,
                            pct * 100.0,
                            NumericUnit::BasisPoints,
                            format!("{} daily change ({:.0} bps)", q.symbol, pct * 100.0),
                            &env.evidence_id,
                            &q.symbol,
                        );
                    }
                }
                if let Some(open) = q.day_open {
                    push_subject_fact(
                        &mut numeric_facts,
                        open,
                        NumericUnit::Currency,
                        format!("{} day open (${:.2})", q.symbol, open),
                        &env.evidence_id,
                        &q.symbol,
                    );
                }
                if let Some(high) = q.day_high {
                    push_subject_fact(
                        &mut numeric_facts,
                        high,
                        NumericUnit::Currency,
                        format!("{} day high (${:.2})", q.symbol, high),
                        &env.evidence_id,
                        &q.symbol,
                    );
                }
                if let Some(low) = q.day_low {
                    push_subject_fact(
                        &mut numeric_facts,
                        low,
                        NumericUnit::Currency,
                        format!("{} day low (${:.2})", q.symbol, low),
                        &env.evidence_id,
                        &q.symbol,
                    );
                }
                if let Some(vol) = q.volume {
                    push_subject_fact(
                        &mut numeric_facts,
                        vol as f64,
                        NumericUnit::Scalar,
                        format!("{} volume ({vol})", q.symbol),
                        &env.evidence_id,
                        &q.symbol,
                    );
                }
            }
        }

        // OHLCV series.
        for env in &batch.ohlcv {
            authorized_evidence_ids.insert(env.evidence_id.clone());
            register_staleness_facts(&mut numeric_facts, &env.evidence_id, env.staleness_seconds);
            if let Some(series) = &env.payload {
                push_subject_fact(
                    &mut numeric_facts,
                    series.bars.len() as f64,
                    NumericUnit::Scalar,
                    format!("{} OHLCV bar count ({})", series.symbol, series.bars.len()),
                    &env.evidence_id,
                    &series.symbol,
                );
                if let (Some(first), Some(last)) = (series.bars.first(), series.bars.last()) {
                    push_subject_fact(
                        &mut numeric_facts,
                        first.close,
                        NumericUnit::Currency,
                        format!("{} range start close (${:.2})", series.symbol, first.close),
                        &env.evidence_id,
                        &series.symbol,
                    );
                    push_subject_fact(
                        &mut numeric_facts,
                        last.close,
                        NumericUnit::Currency,
                        format!("{} latest close (${:.2})", series.symbol, last.close),
                        &env.evidence_id,
                        &series.symbol,
                    );
                    if first.close.abs() > f64::EPSILON {
                        let ret_pct = ((last.close - first.close) / first.close) * 100.0;
                        push_subject_fact(
                            &mut numeric_facts,
                            ret_pct,
                            NumericUnit::Percent,
                            format!("{} period return ({:.2}%)", series.symbol, ret_pct),
                            &env.evidence_id,
                            &series.symbol,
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
                    push_subject_fact(
                        &mut numeric_facts,
                        hi,
                        NumericUnit::Currency,
                        format!("{} period high (${:.2})", series.symbol, hi),
                        &env.evidence_id,
                        &series.symbol,
                    );
                }
                if let Some(lo) = period_low {
                    push_subject_fact(
                        &mut numeric_facts,
                        lo,
                        NumericUnit::Currency,
                        format!("{} period low (${:.2})", series.symbol, lo),
                        &env.evidence_id,
                        &series.symbol,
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
                    push_subject_fact(
                        &mut numeric_facts,
                        macro_s.latest_value,
                        NumericUnit::Percent,
                        format!(
                            "{} latest ({:.2}%)",
                            macro_s.series_id, macro_s.latest_value
                        ),
                        &env.evidence_id,
                        &macro_s.series_id,
                    );
                }
                push_subject_fact(
                    &mut numeric_facts,
                    macro_s.latest_value,
                    NumericUnit::Scalar,
                    format!("{} latest ({:.2})", macro_s.series_id, macro_s.latest_value),
                    &env.evidence_id,
                    &macro_s.series_id,
                );
                for obs in &macro_s.observations {
                    if is_pct_series {
                        push_subject_fact(
                            &mut numeric_facts,
                            obs.value,
                            NumericUnit::Percent,
                            format!("{} observation ({:.2}%)", macro_s.series_id, obs.value),
                            &env.evidence_id,
                            &macro_s.series_id,
                        );
                    }
                    push_subject_fact(
                        &mut numeric_facts,
                        obs.value,
                        NumericUnit::Scalar,
                        format!("{} observation ({:.2})", macro_s.series_id, obs.value),
                        &env.evidence_id,
                        &macro_s.series_id,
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
                push_subject_fact(
                    &mut numeric_facts,
                    sec.filings.len() as f64,
                    NumericUnit::Scalar,
                    format!("{} filing count ({})", sec.symbol, sec.filings.len()),
                    &env.evidence_id,
                    &sec.symbol,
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
                push_subject_fact(
                    &mut numeric_facts,
                    est.eps_estimate,
                    NumericUnit::Currency,
                    format!("{} EPS estimate (${:.2})", est.symbol, est.eps_estimate),
                    &env.evidence_id,
                    &est.symbol,
                );
                push_subject_fact(
                    &mut numeric_facts,
                    est.eps_estimate,
                    NumericUnit::Scalar,
                    format!("{} EPS estimate ({:.2})", est.symbol, est.eps_estimate),
                    &env.evidence_id,
                    &est.symbol,
                );
                if let Some(rev) = est.revenue_estimate {
                    push_subject_fact(
                        &mut numeric_facts,
                        rev,
                        NumericUnit::Currency,
                        format!("{} revenue estimate (${:.2})", est.symbol, rev),
                        &env.evidence_id,
                        &est.symbol,
                    );
                }
                if let Some(analysts) = est.analyst_count {
                    push_subject_fact(
                        &mut numeric_facts,
                        f64::from(analysts),
                        NumericUnit::Scalar,
                        format!("{} analyst count ({analysts})", est.symbol),
                        &env.evidence_id,
                        &est.symbol,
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
            let conflict_subj = conflict
                .subject
                .split(':')
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(spread) = conflict.spread {
                push_optional_subject_fact(
                    &mut numeric_facts,
                    spread,
                    NumericUnit::Currency,
                    format!("{} conflict spread (${:.2})", conflict.subject, spread),
                    src,
                    conflict_subj,
                );
                push_optional_subject_fact(
                    &mut numeric_facts,
                    spread,
                    NumericUnit::Scalar,
                    format!("{} conflict spread ({:.2})", conflict.subject, spread),
                    src,
                    conflict_subj,
                );
                push_optional_subject_fact(
                    &mut numeric_facts,
                    spread,
                    NumericUnit::PercentagePoints,
                    format!("{} conflict spread ({:.2} pts)", conflict.subject, spread),
                    src,
                    conflict_subj,
                );
            }
            if let Some(bps) = conflict.relative_bps {
                push_optional_subject_fact(
                    &mut numeric_facts,
                    bps,
                    NumericUnit::BasisPoints,
                    format!("{} conflict spread ({:.1} bps)", conflict.subject, bps),
                    src,
                    conflict_subj,
                );
                push_optional_subject_fact(
                    &mut numeric_facts,
                    bps / 100.0,
                    NumericUnit::Percent,
                    format!("{} conflict spread ({:.2}%)", conflict.subject, bps / 100.0),
                    src,
                    conflict_subj,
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
                push_subject_fact(
                    &mut numeric_facts,
                    holding.market_value,
                    NumericUnit::Currency,
                    format!(
                        "{} market value ({})",
                        holding.symbol, holding.market_value_display
                    ),
                    portfolio_evidence_id,
                    &holding.symbol,
                );
                push_subject_fact(
                    &mut numeric_facts,
                    holding.weight_pct,
                    NumericUnit::Percent,
                    format!("{} weight ({})", holding.symbol, holding.weight_display),
                    portfolio_evidence_id,
                    &holding.symbol,
                );
                if let Some(lp) = holding.last_price {
                    push_subject_fact(
                        &mut numeric_facts,
                        lp,
                        NumericUnit::Currency,
                        format!("{} last price (${:.2})", holding.symbol, lp),
                        portfolio_evidence_id,
                        &holding.symbol,
                    );
                }
                if let Some(ch_pct) = holding.change_pct {
                    push_subject_fact(
                        &mut numeric_facts,
                        ch_pct,
                        NumericUnit::Percent,
                        format!("{} book change ({:.2}%)", holding.symbol, ch_pct),
                        portfolio_evidence_id,
                        &holding.symbol,
                    );
                }
                if let Some(ch_bps) = holding.change_bps {
                    push_subject_fact(
                        &mut numeric_facts,
                        ch_bps as f64,
                        NumericUnit::BasisPoints,
                        format!("{} book change ({ch_bps} bps)", holding.symbol),
                        portfolio_evidence_id,
                        &holding.symbol,
                    );
                }
            }

            for breach in cap_eval
                .primary_breach
                .iter()
                .chain(cap_eval.secondary_breaches.iter())
            {
                push_subject_fact(
                    &mut numeric_facts,
                    breach.weight_pct,
                    NumericUnit::Percent,
                    format!(
                        "{} breach weight ({:.1}%)",
                        breach.symbol, breach.weight_pct
                    ),
                    portfolio_evidence_id,
                    &breach.symbol,
                );
                push_subject_fact(
                    &mut numeric_facts,
                    breach.over_pts,
                    NumericUnit::PercentagePoints,
                    format!("{} over cap ({})", breach.symbol, breach.over_pts_display),
                    portfolio_evidence_id,
                    &breach.symbol,
                );
                push_subject_fact(
                    &mut numeric_facts,
                    breach.over_pts,
                    NumericUnit::Percent,
                    format!("{} over cap ({:.1}%)", breach.symbol, breach.over_pts),
                    portfolio_evidence_id,
                    &breach.symbol,
                );
                push_subject_fact(
                    &mut numeric_facts,
                    breach.approx_trim_dollars as f64,
                    NumericUnit::Currency,
                    format!(
                        "{} cap trim ({})",
                        breach.symbol, breach.approx_trim_display
                    ),
                    portfolio_evidence_id,
                    &breach.symbol,
                );
                push_subject_fact(
                    &mut numeric_facts,
                    -(breach.approx_trim_dollars as f64),
                    NumericUnit::Currency,
                    format!(
                        "{} cap trim delta (-{})",
                        breach.symbol, breach.approx_trim_display
                    ),
                    portfolio_evidence_id,
                    &breach.symbol,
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
                    push_subject_fact(
                        &mut numeric_facts,
                        *wt,
                        NumericUnit::Percent,
                        format!("{sym} megacap component ({wt:.1}%)"),
                        portfolio_evidence_id,
                        sym,
                    );
                }
            }
        }

        let known_subjects: BTreeSet<String> = numeric_facts
            .iter()
            .filter_map(|f| f.subject.clone())
            .collect();

        Self {
            authorized_evidence_ids,
            private_evidence_ids,
            numeric_facts,
            known_subjects,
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

    /// Checks whether a quantitative claim matches an authorized fact honoring
    /// both strict unit compatibility and optional entity/subject binding.
    ///
    /// When `subject` is `Some(sym)`, only facts bound to `sym` or global
    /// (subject-agnostic) facts may satisfy the claim, preventing cross-ticker
    /// swaps such as attributing `AAPL`'s price to `NVDA`.
    pub fn find_matching_fact_for_subject(
        &self,
        value: f64,
        unit: NumericUnit,
        subject: Option<&str>,
    ) -> Option<&AuthorizedNumericFact> {
        let Some(raw_subject) = subject else {
            return self.find_matching_fact(value, unit);
        };
        let normalized = raw_subject.trim().to_ascii_uppercase();
        if normalized.is_empty() {
            return self.find_matching_fact(value, unit);
        }
        if let Some(exact) = self.numeric_facts.iter().find(|fact| {
            units_compatible(unit, fact.unit)
                && (fact.value - value).abs() <= NUMERIC_MATCH_TOLERANCE + 1e-9
                && fact.subject.as_deref() == Some(normalized.as_str())
        }) {
            return Some(exact);
        }
        self.numeric_facts.iter().find(|fact| {
            units_compatible(unit, fact.unit)
                && (fact.value - value).abs() <= NUMERIC_MATCH_TOLERANCE + 1e-9
                && fact.subject.is_none()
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

    // Preserve explicit specialist dissent via strict deterministic structured
    // `DISSENT:` callsign attribution (paired with server-authoritative linked
    // dissenting `DispatchDraft` records) rather than free-form English semantic
    // contradiction parsing.
    for specialist in specialist_dispatches {
        if specialist.dissent
            && !structured_dissent_acknowledges(draft.dissent_summary.as_deref(), specialist.agent)
        {
            discrepancies.push(GroundingDiscrepancy::SuppressedDissent {
                dissenting_agent: specialist.agent,
                reason: format!(
                    "{} filed explicit dissent ({:?}) that must be explicitly attributed in ATLAS's structured DISSENT: directive",
                    specialist.agent.callsign(),
                    specialist.title
                ),
            });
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
            if token.unrecognized_suffix {
                discrepancies.push(GroundingDiscrepancy::UngroundedNumber {
                    raw_token: token.raw_token,
                    parsed_value: token.value,
                    unit: token.unit,
                    field: field.clone(),
                    nearest_authorized: authority.nearest_fact_hint(token.value, token.unit),
                });
                continue;
            }
            if let Some(matched) = authority.find_matching_fact_for_subject(
                token.value,
                token.unit,
                token.subject.as_deref(),
            ) {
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
    let orig_chars: Vec<char> = text.chars().collect();
    let subject_source = if orig_chars.len() == chars.len() {
        &orig_chars
    } else {
        &chars
    };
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
        // Underscore-prefixed quantitative values (e.g., "risk_88.8%", "target_50usd")
        // are NEVER skipped; only pure identifier integers (e.g., "room_12") are skipped.
        if !saw_currency && !saw_sign && start > 0 {
            if chars[start - 1].is_ascii_alphanumeric() {
                while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                continue;
            }
            if chars[start - 1] == '_' && !looks_like_quantitative_after_underscore(&chars, i) {
                while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                continue;
            }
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
        let mut unrecognized_suffix = false;

        if i < len && chars[i] == '%' {
            i += 1;
            if i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                unrecognized_suffix = true;
            } else if saw_currency {
                unrecognized_suffix = true;
            }
            unit = NumericUnit::Percent;
            saw_explicit_unit = true;
        } else {
            let after_ws = skip_spaces(&chars, i);
            if let Some(matched) = match_unit_suffix(&chars, i, after_ws) {
                if saw_currency
                    && (matched.unit != NumericUnit::Currency || matched.is_non_usd_currency)
                {
                    unrecognized_suffix = true;
                }
                unit = matched.unit;
                saw_explicit_unit = true;
                i = matched.consumed;
            } else if i < len && (chars[i].is_ascii_alphabetic() || chars[i] == '_') {
                let suffix_start = i;
                while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let suffix_lower: String = chars[suffix_start..i]
                    .iter()
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                let benign_non_quantitative = !saw_currency
                    && !saw_sign
                    && !saw_decimal
                    && !saw_scale
                    && matches!(
                        suffix_lower.as_str(),
                        "st" | "nd"
                            | "rd"
                            | "th"
                            | "s"
                            | "ms"
                            | "h"
                            | "d"
                            | "w"
                            | "mo"
                            | "yr"
                            | "yrs"
                    );
                if benign_non_quantitative {
                    continue;
                }
                saw_explicit_unit = true;
                unrecognized_suffix = true;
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
        let is_quantitative = unrecognized_suffix
            || saw_explicit_unit
            || saw_decimal
            || saw_comma
            || base_val >= 10.0;
        if is_quantitative {
            let raw_token: String = chars[start..i].iter().collect();
            let subject = infer_clause_subject(subject_source, start, i, authority);
            out.push(ExtractedNumericToken {
                raw_token,
                value: final_val,
                unit,
                subject,
                unrecognized_suffix,
            });
        }
    }

    out
}

fn looks_like_quantitative_after_underscore(chars: &[char], start: usize) -> bool {
    let len = chars.len();
    let mut i = start;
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
    if saw_decimal || saw_comma {
        return true;
    }
    if i < len && chars[i] == '%' {
        return true;
    }
    let after_ws = skip_spaces(chars, i);
    if match_unit_suffix(chars, i, after_ws).is_some() {
        return true;
    }
    if i < len && chars[i].is_ascii_alphabetic() {
        let mut suffix_end = i;
        while suffix_end < len
            && (chars[suffix_end].is_ascii_alphanumeric() || chars[suffix_end] == '_')
        {
            suffix_end += 1;
        }
        let suffix_lower: String = chars[i..suffix_end]
            .iter()
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if starts_with_unit_prefix(&suffix_lower) {
            return true;
        }
    }
    false
}

fn starts_with_unit_prefix(suffix_lower: &str) -> bool {
    const UNIT_PREFIXES: &[&str] = &[
        "usd", "eur", "gbp", "dollar", "pct", "percent", "bps", "bp", "pts", "pt", "basis",
    ];
    UNIT_PREFIXES.iter().any(|p| suffix_lower.starts_with(p))
}

struct MatchedUnitSuffix {
    unit: NumericUnit,
    consumed: usize,
    is_non_usd_currency: bool,
}

fn match_unit_suffix(
    chars: &[char],
    attached_start: usize,
    after_ws: usize,
) -> Option<MatchedUnitSuffix> {
    // Multi-word and single-word basis-point suffixes.
    if let Some(consumed) = match_two_words_ci(chars, after_ws, "basis", "points")
        .or_else(|| match_two_words_ci(chars, after_ws, "basis", "point"))
        .or_else(|| match_word_ci(chars, after_ws, "bps"))
        .or_else(|| match_word_ci(chars, after_ws, "bp"))
        .or_else(|| match_word_ci(chars, after_ws, "basis"))
    {
        return Some(MatchedUnitSuffix {
            unit: NumericUnit::BasisPoints,
            consumed,
            is_non_usd_currency: false,
        });
    }
    // Percentage-point suffixes.
    if let Some(consumed) = match_two_words_ci(chars, after_ws, "percentage", "points")
        .or_else(|| match_two_words_ci(chars, after_ws, "percentage", "point"))
        .or_else(|| match_word_ci(chars, after_ws, "pts"))
        .or_else(|| match_word_ci(chars, after_ws, "pt"))
    {
        return Some(MatchedUnitSuffix {
            unit: NumericUnit::PercentagePoints,
            consumed,
            is_non_usd_currency: false,
        });
    }
    // Percent suffixes (`percent`, `pct`).
    if let Some(consumed) =
        match_word_ci(chars, after_ws, "percent").or_else(|| match_word_ci(chars, after_ws, "pct"))
    {
        return Some(MatchedUnitSuffix {
            unit: NumericUnit::Percent,
            consumed,
            is_non_usd_currency: false,
        });
    }
    // USD currency suffixes (`usd`, `dollars`, `dollar`).
    if let Some(consumed) = match_word_ci(chars, after_ws, "usd")
        .or_else(|| match_word_ci(chars, after_ws, "dollars"))
        .or_else(|| match_word_ci(chars, after_ws, "dollar"))
    {
        return Some(MatchedUnitSuffix {
            unit: NumericUnit::Currency,
            consumed,
            is_non_usd_currency: false,
        });
    }
    // Non-USD currency suffixes (`eur`, `gbp` — conflict with `$` prefix).
    if let Some(consumed) =
        match_word_ci(chars, after_ws, "eur").or_else(|| match_word_ci(chars, after_ws, "gbp"))
    {
        return Some(MatchedUnitSuffix {
            unit: NumericUnit::Currency,
            consumed,
            is_non_usd_currency: true,
        });
    }
    // Valuation multiple suffix (`15x`, `25.5x` — attached only).
    if after_ws == attached_start {
        if let Some(consumed) = match_word_ci(chars, attached_start, "x") {
            return Some(MatchedUnitSuffix {
                unit: NumericUnit::Scalar,
                consumed,
                is_non_usd_currency: false,
            });
        }
    }
    None
}

fn match_two_words_ci(chars: &[char], start: usize, first: &str, second: &str) -> Option<usize> {
    let mid = match_word_ci(chars, start, first)?;
    let next_start = skip_spaces(chars, mid);
    if next_start == mid {
        return None;
    }
    match_word_ci(chars, next_start, second)
}

fn infer_clause_subject(
    chars: &[char],
    token_start: usize,
    token_end: usize,
    authority: &GroundingAuthority,
) -> Option<String> {
    // 1. Scan backwards within the current clause to find the nearest subject.
    let mut clause_start = token_start;
    while clause_start > 0 {
        if is_clause_boundary(chars, clause_start - 1, token_start, true) {
            break;
        }
        clause_start -= 1;
    }

    let before_str: String = chars[clause_start..token_start].iter().collect();
    if let Some(subj) = extract_nearest_subject_before(&before_str, authority) {
        return Some(subj);
    }

    // 2. If no subject preceded the token in this clause, check immediately
    // following tokens in the same clause (e.g., "$224.18 for NVDA").
    let mut clause_end = token_end;
    while clause_end < chars.len() {
        if is_clause_boundary(chars, clause_end, token_start, false) {
            break;
        }
        clause_end += 1;
    }

    let after_str: String = chars[token_end..clause_end].iter().collect();
    extract_first_subject_after(&after_str, authority)
}

fn is_clause_boundary(
    chars: &[char],
    idx: usize,
    token_start: usize,
    scanning_backward: bool,
) -> bool {
    let ch = chars[idx];
    if matches!(ch, ';' | '!' | '?' | '\n') {
        return true;
    }
    if matches!(ch, '—' | '–') {
        if scanning_backward {
            // An appositive dash directly bridging a subject to its numeric claim
            // (e.g. `"NVDA — $224.18."`) has only whitespace/punctuation between
            // the dash and the token; keep scanning across it. Break when words
            // intervene (e.g. `"AAPL rose — 10-year yield is 4.24%."`).
            let has_intervening_word = chars[idx + 1..token_start]
                .iter()
                .any(|c| c.is_ascii_alphanumeric());
            return has_intervening_word;
        }
        return true;
    }
    if ch == ',' {
        let is_thousands_sep = idx > 0
            && chars[idx - 1].is_ascii_digit()
            && idx + 1 < chars.len()
            && chars[idx + 1].is_ascii_digit();
        return !is_thousands_sep;
    }
    if ch == '.' {
        let is_decimal = idx > 0
            && chars[idx - 1].is_ascii_digit()
            && idx + 1 < chars.len()
            && chars[idx + 1].is_ascii_digit();
        let is_dotted_ticker = idx > 0
            && chars[idx - 1].is_ascii_uppercase()
            && idx + 1 < chars.len()
            && chars[idx + 1].is_ascii_uppercase();
        if is_decimal
            || is_dotted_ticker
            || is_interior_abbreviation_dot(chars, idx)
            || is_non_breaking_abbreviation_dot(chars, idx)
        {
            return false;
        }
        return true;
    }
    false
}

/// Returns `true` when `chars[dot_idx] == '.'` is an interior dot inside a
/// case-insensitive dotted abbreviation (such as `p.m.`, `a.m.`, `e.g.`, `i.e.`,
/// `u.s.`, `u.k.`, `e.u.`, or `u.s.a.`).
fn is_interior_abbreviation_dot(chars: &[char], dot_idx: usize) -> bool {
    if dot_idx == 0 || dot_idx + 1 >= chars.len() || chars[dot_idx] != '.' {
        return false;
    }
    if !chars[dot_idx - 1].is_ascii_alphabetic() || !chars[dot_idx + 1].is_ascii_alphabetic() {
        return false;
    }
    // Find the trailing dot of the surrounding dotted abbreviation (1..=3 dots).
    let mut end = dot_idx + 1;
    while end < chars.len() && (chars[end].is_ascii_alphabetic() || chars[end] == '.') {
        end += 1;
    }
    if end > dot_idx + 1 && chars[end - 1] == '.' {
        return is_non_breaking_abbreviation_dot(chars, end - 1);
    }
    false
}

/// Returns `true` when `chars[dot_idx] == '.'` is the trailing dot of a
/// non-sentence-ending abbreviation (`a.m.`, `p.m.`, `e.g.`, `i.e.`, `vs.`,
/// `no.`, `est.`, `approx.`, or a noun/corporate abbreviation `u.s.`, `u.k.`,
/// `e.u.`, `u.s.a.`, `inc.`, `corp.`, `co.`, `ltd.` NOT immediately followed
/// by a numeric/currency sentence start).
fn is_non_breaking_abbreviation_dot(chars: &[char], dot_idx: usize) -> bool {
    if dot_idx == 0 || chars[dot_idx] != '.' {
        return false;
    }
    let mut start = dot_idx;
    while start > 0
        && (chars[start - 1].is_ascii_alphabetic() || chars[start - 1] == '.')
        && dot_idx - start < 10
    {
        start -= 1;
    }
    if start == dot_idx {
        return false;
    }
    let abbr: String = chars[start..=dot_idx]
        .iter()
        .map(|c| c.to_ascii_lowercase())
        .collect();

    let is_time_meridiem = matches!(abbr.as_str(), "a.m." | "p.m.");
    let is_qualifier = is_time_meridiem
        || matches!(
            abbr.as_str(),
            "e.g." | "i.e." | "vs." | "no." | "est." | "approx."
        );
    let is_noun_abbr = matches!(
        abbr.as_str(),
        "u.s." | "u.k." | "e.u." | "u.s.a." | "inc." | "corp." | "co." | "ltd."
    );
    if !is_qualifier && !is_noun_abbr {
        return false;
    }

    // Left boundary check: allow a preceding digit for `a.m.`/`p.m.` (e.g. `4:00P.M.`),
    // and require a non-alphanumeric/non-underscore boundary for all others.
    let left_ok = if start == 0 {
        true
    } else if is_time_meridiem {
        !chars[start - 1].is_ascii_alphabetic() && chars[start - 1] != '_'
    } else {
        !chars[start - 1].is_ascii_alphanumeric() && chars[start - 1] != '_'
    };
    if !left_ok {
        return false;
    }

    if is_qualifier {
        return true;
    }

    // Sentence-ending noun/corporate abbreviations: if the next non-whitespace
    // character starts a numeric or currency claim (e.g. `"AAPL rose in the U.S. $224.18 for NVDA."`),
    // treat the dot as a sentence boundary to prevent cross-sentence merges.
    let mut next = dot_idx + 1;
    while next < chars.len() && chars[next].is_whitespace() {
        next += 1;
    }
    let Some(&next_ch) = chars.get(next) else {
        return false;
    };
    let starts_numeric_claim = next_ch.is_ascii_digit() || matches!(next_ch, '$' | '€' | '£' | '¥');
    !starts_numeric_claim
}

fn is_clause_conjunction(lower: &str) -> bool {
    matches!(
        lower,
        "while" | "whereas" | "although" | "but" | "versus" | "vs" | "and" | "or"
    )
}

fn scan_clause_tokens(clause: &str) -> Vec<&str> {
    let bytes = clause.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut tokens = Vec::new();

    while i < len {
        let ch = bytes[i];
        if ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'.' | b'-') {
            let start = i;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.' | b'-'))
            {
                i += 1;
            }
            let trimmed = clause[start..i].trim_matches(|c: char| matches!(c, '.' | '-'));
            if !trimmed.is_empty() {
                tokens.push(trimmed);
            }
        } else {
            i += 1;
        }
    }
    tokens
}

fn extract_nearest_subject_before(
    before_clause: &str,
    authority: &GroundingAuthority,
) -> Option<String> {
    let mut nearest_subject: Option<String> = None;

    for tok in scan_clause_tokens(before_clause) {
        let lower = tok.to_ascii_lowercase();
        if is_clause_conjunction(&lower) {
            nearest_subject = None;
            continue;
        }
        if let Some(subj) = classify_subject_token(tok, authority) {
            nearest_subject = Some(subj);
        }
    }
    nearest_subject
}

fn extract_first_subject_after(
    after_clause: &str,
    authority: &GroundingAuthority,
) -> Option<String> {
    let mut words_seen = 0_usize;
    for tok in scan_clause_tokens(after_clause) {
        let lower = tok.to_ascii_lowercase();
        if is_clause_conjunction(&lower) {
            break;
        }
        words_seen += 1;
        if words_seen > 4 {
            break;
        }
        if let Some(subj) = classify_subject_token(tok, authority) {
            return Some(subj);
        }
    }
    None
}

fn classify_subject_token(raw: &str, authority: &GroundingAuthority) -> Option<String> {
    if raw.is_empty() || raw.len() > 16 {
        return None;
    }
    // Only consider strictly uppercase ASCII tokens (tickers including 1-letter
    // symbols like `V`/`F`, dotted/hyphenated class shares like `BRK.B`/`BF-B`,
    // and FRED series IDs like `DGS10`/`DTWEXBGS`).
    if !raw
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
    {
        return None;
    }
    if !raw.bytes().next().is_some_and(|b| b.is_ascii_uppercase()) {
        return None;
    }
    // 1. Check authoritative known_subjects FIRST so 1-letter (`V`, `F`, `C`, `T`)
    //    and dotted (`BRK.B`) symbols always resolve with highest priority.
    if authority.known_subjects.contains(raw) {
        return Some(raw.to_string());
    }
    // 2. Detect unknown dotted/hyphenated equity class-share tickers (e.g. `BRK.B`, `BF-B`).
    //    Requiring a 2..=5 char root automatically excludes 1-letter dotted abbreviations (`U.S`, `P.M`, `U.S.A`).
    if let Some((prefix, suffix)) = raw.split_once('.').or_else(|| raw.split_once('-')) {
        let valid_class_share = (2..=5).contains(&prefix.len())
            && (1..=2).contains(&suffix.len())
            && prefix.bytes().all(|b| b.is_ascii_uppercase())
            && suffix.bytes().all(|b| b.is_ascii_uppercase());
        if valid_class_share {
            return Some(raw.to_string());
        }
        return None;
    }
    // 3. Detect unknown uppercase equity tickers (2..=5 pure uppercase letters)
    //    excluding unambiguous financial/domain acronyms and Night Wire callsigns
    //    (never excluding real public NYSE/NASDAQ tickers like `NET` or `SPOT`).
    if (2..=5).contains(&raw.len())
        && raw.bytes().all(|b| b.is_ascii_uppercase())
        && !is_non_ticker_acronym(raw)
    {
        return Some(raw.to_string());
    }
    None
}

fn is_non_ticker_acronym(token: &str) -> bool {
    matches!(
        token,
        "EPS"
            | "SEC"
            | "FRED"
            | "USD"
            | "EUR"
            | "GBP"
            | "JPY"
            | "CHF"
            | "CAD"
            | "AUD"
            | "OHLCV"
            | "ETF"
            | "ETFS"
            | "CAP"
            | "MARA"
            | "VIGIL"
            | "QUILL"
            | "LEDGER"
            | "ATLAS"
            | "US"
            | "DM"
            | "EM"
            | "UK"
            | "EU"
            | "YOY"
            | "QOQ"
            | "MOM"
            | "GDP"
            | "CPI"
            | "PCE"
            | "PPI"
            | "ROE"
            | "ROA"
            | "FCF"
            | "FOMC"
            | "FED"
            | "CEO"
            | "CFO"
            | "CTO"
            | "COO"
            | "IPO"
            | "OK"
            | "WARN"
            | "FLAG"
            | "NA"
            | "UTC"
            | "GMT"
            | "CIK"
            | "FY"
            | "CY"
            | "Q1"
            | "Q2"
            | "Q3"
            | "Q4"
            | "BPS"
            | "PTS"
            | "PCT"
            | "YTD"
            | "MTD"
            | "QTD"
            | "TTM"
            | "NTM"
            | "LTM"
            | "NAV"
            | "AUM"
            | "JSON"
            | "HTTP"
            | "API"
            | "VS"
            | "PRICE"
            | "YIELD"
            | "CLOSE"
            | "TRIM"
            | "DELTA"
            | "STALE"
            | "FRESH"
            | "MACRO"
            | "INDEX"
            | "RATES"
            | "BONDS"
            | "DEBT"
            | "RISK"
            | "LIMIT"
            | "RANGE"
            | "DAILY"
            | "TOTAL"
            | "VALUE"
            | "GROSS"
            | "FLOOR"
            | "BRIEF"
            | "ALERT"
            | "LEVEL"
            | "GRADE"
            | "SCORE"
            | "FEEDS"
            | "FILED"
            | "STOCK"
    )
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
    // Fiscal years and fiscal quarters: FY2025, FY26, CY2026, FY2026Q4, CY2026Q1, 2026Q4.
    if (upper.starts_with("FY") || upper.starts_with("CY")) && upper.len() >= 4 {
        let rest = &upper[2..];
        let body = rest
            .strip_suffix("Q1")
            .or_else(|| rest.strip_suffix("Q2"))
            .or_else(|| rest.strip_suffix("Q3"))
            .or_else(|| rest.strip_suffix("Q4"))
            .unwrap_or(rest);
        if body.len() >= 2 && body.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
    }
    if upper.len() == 6 {
        let bytes = upper.as_bytes();
        if bytes[..4].iter().all(u8::is_ascii_digit)
            && bytes[4] == b'Q'
            && matches!(bytes[5], b'1'..=b'4')
        {
            return true;
        }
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
    // Tenor / horizon tags: 1Y, 2Y, 5Y, 10Y, 30Y, 1D, 30D, and hyphenated tenors
    // such as 10-year, 2-year, 30-day, 10-yr, 6-month.
    if upper.len() >= 2
        && upper.len() <= 4
        && matches!(upper.as_bytes().last(), Some(b'Y' | b'D'))
        && upper[..upper.len() - 1].bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    if let Some((num_part, unit_part)) = upper.split_once('-') {
        if (1..=3).contains(&num_part.len())
            && num_part.bytes().all(|b| b.is_ascii_digit())
            && matches!(
                unit_part,
                "YEAR"
                    | "YEARS"
                    | "YR"
                    | "YRS"
                    | "MONTH"
                    | "MONTHS"
                    | "MO"
                    | "WEEK"
                    | "WEEKS"
                    | "DAY"
                    | "DAYS"
            )
        {
            return true;
        }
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
    let upper = series_id.to_ascii_uppercase();
    let known_rate_series = upper.starts_with("DGS") || upper == "DFF" || upper == "FEDFUNDS";
    match units {
        Some(raw) => {
            let lower = raw.to_ascii_lowercase();
            if lower == "lin" {
                known_rate_series
            } else {
                lower.contains("percent")
                    || lower.contains('%')
                    || lower.contains("rate")
                    || matches!(lower.as_str(), "pch" | "pc1" | "pca")
            }
        }
        None => known_rate_series,
    }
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

/// Deterministic structured dissent preservation check.
///
/// Deterministic grounding enforces structured `DISSENT:` callsign attribution
/// (paired with server-authoritative linked dissenting `DispatchDraft` records)
/// rather than free-form English semantic contradiction parsing. Each joined
/// `DISSENT:` entry (separated by `;` or `\n`) is validated independently:
/// when a specialist sets `dissent == true`, at least one entry must attribute
/// that specialist's callsign (`MARA`, `VIGIL`, `QUILL`, or `LEDGER`) at a word
/// boundary AND carry non-empty, non-punctuation, non-sentinel content beyond
/// specialist callsigns alone.
fn structured_dissent_acknowledges(dissent_summary: Option<&str>, agent: NightWireAgent) -> bool {
    let Some(raw) = dissent_summary else {
        return false;
    };
    let callsign = agent.callsign().to_ascii_lowercase();
    for entry in raw.split([';', '\n']) {
        let lower = entry.trim().to_ascii_lowercase();
        if !contains_word_token(&lower, &callsign) {
            continue;
        }
        // Use the exact same ASCII-alphanumeric word boundaries as
        // `contains_word_token` so slash-separated bare callsigns (e.g.,
        // `VIGIL/MARA`) cannot survive callsign stripping, while reusing
        // `prompts::is_absent_or_negated_dissent` as the single sentinel check.
        let non_callsign_tokens: Vec<&str> = lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|tok| {
                !tok.is_empty() && !matches!(*tok, "mara" | "vigil" | "quill" | "ledger" | "atlas")
            })
            .collect();
        if non_callsign_tokens.is_empty() {
            continue;
        }
        let content = non_callsign_tokens.join(" ");
        if crate::prompts::is_absent_or_negated_dissent(&content) {
            continue;
        }
        return true;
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
    push_optional_subject_fact(facts, value, unit, label, source_evidence_id, None);
}

fn push_subject_fact(
    facts: &mut Vec<AuthorizedNumericFact>,
    value: f64,
    unit: NumericUnit,
    label: String,
    source_evidence_id: &str,
    subject: &str,
) {
    push_optional_subject_fact(facts, value, unit, label, source_evidence_id, Some(subject));
}

fn push_optional_subject_fact(
    facts: &mut Vec<AuthorizedNumericFact>,
    value: f64,
    unit: NumericUnit,
    label: String,
    source_evidence_id: &str,
    subject: Option<&str>,
) {
    if value.is_finite() {
        let normalized_subject = subject
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_uppercase);
        facts.push(AuthorizedNumericFact {
            value,
            unit,
            label,
            source_evidence_id: source_evidence_id.to_string(),
            subject: normalized_subject,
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
