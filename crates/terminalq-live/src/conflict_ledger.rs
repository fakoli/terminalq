//! Multi-source conflict ledger aggregator for live Night Wire intelligence
//! (PRD R009 / D007).
//!
//! Aggregates multi-provider [`EvidenceEnvelope`] observations (market quotes,
//! 1-year OHLCV series, FRED macro series, SEC EDGAR filings, and earnings/EPS
//! consensus estimates) into conflict-first Night Wire [`ProvenanceLedger`] and
//! `/api/v1` [`LiveLedgerArtifact`] payloads:
//! - Cross-provider EPS consensus spread >= `$0.01` (configurable) or quote
//!   price discrepancy exceeding configured tolerance (or currency mismatch)
//!   emits `status: "flag"` rows guaranteed within the first 3 rows
//!   (`0..TOP_LEDGER_VISIBLE_ROWS`).
//! - `conflict_count` strictly equals the exact count of `status: "flag"` rows.
//! - Stale observations (including consensus estimates older than 30 days),
//!   single-source quotes/estimates, and unavailable provider responses emit
//!   `status: "warn"`.
//! - Corroborated fresh quotes/estimates and fresh authoritative primary
//!   registries (FRED macro series, SEC EDGAR filings, OHLCV) emit
//!   `status: "ok"`.
//! - Baseline `entries` is strictly `[]` (never fabricating `amount: 0` rows),
//!   and every input `evidence_id` is preserved across `provenance_entries`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use terminalq_finance::{
    CapEvaluation, FinanceError, LedgerEntry, ProvenanceLedger, ProvenanceLedgerEntry,
    ProvenanceStatus, TOP_LEDGER_VISIBLE_ROWS, build_provenance_ledger,
    secondary_cap_breach_entries,
};
use thiserror::Error;

use crate::adapters::{
    ConsensusEstimate, DEFAULT_CONSENSUS_STALENESS_THRESHOLD, EvidenceEnvelope,
    EvidenceFreshnessStatus, FredSeriesPayload, MarketQuote, MarketQuoteComparison, OhlcvSeries,
    SecFilingsPayload, age_seconds,
};
use crate::portfolio_ingest::hex_lower;

/// Default EPS consensus conflict threshold in currency units (`$0.01`, PRD D007).
pub const DEFAULT_EPS_CONFLICT_THRESHOLD: f64 = 0.01;

/// Default cross-provider quote discrepancy tolerance in basis points (`50 bps` = `0.50%`).
pub const DEFAULT_QUOTE_TOLERANCE_BPS: f64 = 50.0;

/// Default FRED macro cross-provider discrepancy tolerance in absolute units (`0.01`).
pub const DEFAULT_MACRO_CONFLICT_TOLERANCE: f64 = 0.01;

/// Default rail-bottom provenance note for live multi-source ledgers.
pub const DEFAULT_LIVE_LEDGER_NOTE: &str =
    "Live read-only sources · conflict-first provenance · not advice.";

/// Floating-point comparison epsilon preventing binary subtraction drift
/// (for example `2.15_f64 - 2.14_f64 == 0.009999999999999787 < 0.01`).
const FLOAT_EPSILON: f64 = 1e-9;

/// Configuration governing cross-provider conflict detection and staleness
/// thresholds for [`aggregate_conflict_ledger`].
#[derive(Debug, Clone, PartialEq)]
pub struct ConflictLedgerConfig {
    /// Minimum EPS consensus spread across providers that triggers `status: "flag"`
    /// (inclusive; defaults to `$0.01`).
    pub eps_conflict_threshold: f64,
    /// Maximum relative quote price discrepancy in basis points before triggering
    /// `status: "flag"` (strictly exceeding triggers flag; defaults to `50.0` bps).
    pub quote_tolerance_bps: f64,
    /// Optional absolute quote price tolerance; when set, exceeding either the
    /// relative bps tolerance or this absolute tolerance triggers `status: "flag"`.
    pub quote_tolerance_abs: Option<f64>,
    /// Maximum absolute discrepancy across providers for the same FRED macro series.
    pub macro_conflict_tolerance: f64,
    /// Staleness threshold for consensus estimates (defaults to 30 days, PRD D007).
    pub consensus_staleness_threshold: Duration,
    /// Verbatim rail-bottom provenance note (must be non-empty).
    pub note: String,
}

impl Default for ConflictLedgerConfig {
    fn default() -> Self {
        Self {
            eps_conflict_threshold: DEFAULT_EPS_CONFLICT_THRESHOLD,
            quote_tolerance_bps: DEFAULT_QUOTE_TOLERANCE_BPS,
            quote_tolerance_abs: None,
            macro_conflict_tolerance: DEFAULT_MACRO_CONFLICT_TOLERANCE,
            consensus_staleness_threshold: DEFAULT_CONSENSUS_STALENESS_THRESHOLD,
            note: DEFAULT_LIVE_LEDGER_NOTE.to_string(),
        }
    }
}

impl ConflictLedgerConfig {
    /// Validates all numeric thresholds and note bounds.
    pub fn validate(&self) -> Result<(), ConflictLedgerError> {
        if !self.eps_conflict_threshold.is_finite() || self.eps_conflict_threshold <= 0.0 {
            return Err(ConflictLedgerError::InvalidConfig {
                reason: "eps_conflict_threshold must be finite and > 0",
            });
        }
        if !self.quote_tolerance_bps.is_finite() || self.quote_tolerance_bps < 0.0 {
            return Err(ConflictLedgerError::InvalidConfig {
                reason: "quote_tolerance_bps must be finite and >= 0",
            });
        }
        if let Some(abs_tol) = self.quote_tolerance_abs {
            if !abs_tol.is_finite() || abs_tol < 0.0 {
                return Err(ConflictLedgerError::InvalidConfig {
                    reason: "quote_tolerance_abs when set must be finite and >= 0",
                });
            }
        }
        if !self.macro_conflict_tolerance.is_finite() || self.macro_conflict_tolerance < 0.0 {
            return Err(ConflictLedgerError::InvalidConfig {
                reason: "macro_conflict_tolerance must be finite and >= 0",
            });
        }
        if self.consensus_staleness_threshold.is_zero() {
            return Err(ConflictLedgerError::InvalidConfig {
                reason: "consensus_staleness_threshold must be non-zero",
            });
        }
        let note = self.note.trim();
        if note.is_empty() || note.len() > 240 || note.chars().any(|c| c.is_control()) {
            return Err(ConflictLedgerError::InvalidConfig {
                reason: "note must be 1..=240 printable non-blank characters",
            });
        }
        Ok(())
    }
}

/// Fail-closed errors returned by conflict ledger aggregation and artifact assembly.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ConflictLedgerError {
    #[error("invalid conflict ledger configuration: {reason}")]
    InvalidConfig { reason: &'static str },

    #[error("invalid contract identifier for {field}")]
    InvalidIdentifier { field: &'static str },

    #[error("artifact revision must be >= 1")]
    InvalidRevision,

    #[error("ledger construction failed: {message}")]
    LedgerBuild { message: String },
}

impl From<FinanceError> for ConflictLedgerError {
    fn from(err: FinanceError) -> Self {
        Self::LedgerBuild {
            message: err.to_string(),
        }
    }
}

/// Classification of a detected cross-provider conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    EpsConsensusSpread,
    QuotePriceDiscrepancy,
    CurrencyMismatch,
    MacroSeriesDiscrepancy,
}

/// Structured detail for one cross-provider conflict detected during aggregation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DetectedConflict {
    pub conflict_id: String,
    pub kind: ConflictKind,
    pub subject: String,
    pub providers: Vec<String>,
    pub evidence_ids: Vec<String>,
    pub spread: Option<f64>,
    pub relative_bps: Option<f64>,
    pub summary: String,
}

/// Batch of multi-provider live [`EvidenceEnvelope`] observations supplied to
/// [`aggregate_conflict_ledger`].
#[derive(Debug, Clone, Default)]
pub struct LiveObservationBatch {
    pub quotes: Vec<EvidenceEnvelope<MarketQuote>>,
    pub ohlcv: Vec<EvidenceEnvelope<OhlcvSeries>>,
    pub macro_series: Vec<EvidenceEnvelope<FredSeriesPayload>>,
    pub sec_filings: Vec<EvidenceEnvelope<SecFilingsPayload>>,
    pub consensus_estimates: Vec<EvidenceEnvelope<ConsensusEstimate>>,
    pub cap_evaluation: Option<CapEvaluation>,
    pub extra_entries: Vec<ProvenanceLedgerEntry>,
}

impl LiveObservationBatch {
    /// Creates an empty observation batch.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends both primary and optional secondary envelopes from a
    /// [`MarketQuoteComparison`].
    pub fn push_quote_comparison(&mut self, comparison: MarketQuoteComparison) {
        self.quotes.push(comparison.primary);
        if let Some(secondary) = comparison.secondary {
            self.quotes.push(secondary);
        }
    }

    /// Returns total observation envelope count across all adapter streams.
    pub fn total_envelopes(&self) -> usize {
        self.quotes.len()
            + self.ohlcv.len()
            + self.macro_series.len()
            + self.sec_filings.len()
            + self.consensus_estimates.len()
    }
}

/// Artifact status matching `LedgerArtifact.status` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LedgerArtifactStatus {
    Current,
    Superseded,
}

/// Closed-schema `/api/v1` `LedgerArtifact` wire payload (`contracts/openapi.yaml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveLedgerArtifact {
    pub artifact_id: String,
    pub room_id: String,
    pub kind: String,
    pub revision: u64,
    pub created_at: String,
    /// Strictly `[]` for Night Wire provenance ledgers (PRD D005).
    pub entries: Vec<LedgerEntry>,
    pub status: LedgerArtifactStatus,
    pub source_count: u32,
    pub conflict_count: u32,
    pub provenance_entries: Vec<ProvenanceLedgerEntry>,
    pub note: String,
}

impl LiveLedgerArtifact {
    /// Verifies every `/api/v1` `LedgerArtifact` and conflict-first provenance invariant.
    pub fn invariants_hold(&self) -> bool {
        if !is_valid_contract_identifier(&self.artifact_id)
            || !is_valid_contract_identifier(&self.room_id)
            || self.kind != "ledger"
            || self.revision == 0
            || self.created_at.trim().is_empty()
            || !self.entries.is_empty()
        {
            return false;
        }
        let inner = ProvenanceLedger {
            entries: self.entries.clone(),
            source_count: self.source_count,
            conflict_count: self.conflict_count,
            provenance_entries: self.provenance_entries.clone(),
            note: self.note.clone(),
        };
        inner.invariants_hold()
    }
}

/// Output of [`aggregate_conflict_ledger`], combining the validated
/// [`ProvenanceLedger`], structured conflicts, per-provider conflict counts,
/// and the full set of preserved `evidence_ids`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConflictLedgerReport {
    pub ledger: ProvenanceLedger,
    pub conflicts: Vec<DetectedConflict>,
    pub provider_conflict_counts: BTreeMap<String, u32>,
    pub all_evidence_ids: Vec<String>,
}

impl ConflictLedgerReport {
    /// Materializes a closed-schema `/api/v1` [`LiveLedgerArtifact`] from this report.
    pub fn to_ledger_artifact(
        &self,
        artifact_id: impl Into<String>,
        room_id: impl Into<String>,
        revision: u64,
        created_at: DateTime<Utc>,
        status: LedgerArtifactStatus,
    ) -> Result<LiveLedgerArtifact, ConflictLedgerError> {
        let artifact_id = artifact_id.into();
        let room_id = room_id.into();
        if !is_valid_contract_identifier(&artifact_id) {
            return Err(ConflictLedgerError::InvalidIdentifier {
                field: "artifact_id",
            });
        }
        if !is_valid_contract_identifier(&room_id) {
            return Err(ConflictLedgerError::InvalidIdentifier { field: "room_id" });
        }
        if revision == 0 {
            return Err(ConflictLedgerError::InvalidRevision);
        }

        let artifact = LiveLedgerArtifact {
            artifact_id,
            room_id,
            kind: "ledger".to_string(),
            revision,
            created_at: format_utc_z(created_at),
            entries: Vec::new(),
            status,
            source_count: self.ledger.source_count,
            conflict_count: self.ledger.conflict_count,
            provenance_entries: self.ledger.provenance_entries.clone(),
            note: self.ledger.note.clone(),
        };
        if !artifact.invariants_hold() {
            return Err(ConflictLedgerError::LedgerBuild {
                message: "constructed LedgerArtifact violated provenance invariants".to_string(),
            });
        }
        Ok(artifact)
    }
}

/// Aggregates multi-provider live [`EvidenceEnvelope`] observations into a
/// conflict-first Night Wire [`ConflictLedgerReport`].
pub fn aggregate_conflict_ledger(
    batch: &LiveObservationBatch,
    config: &ConflictLedgerConfig,
    now: DateTime<Utc>,
) -> Result<ConflictLedgerReport, ConflictLedgerError> {
    config.validate()?;

    let mut flagged_rows: Vec<ProvenanceLedgerEntry> = Vec::new();
    let mut warn_rows: Vec<ProvenanceLedgerEntry> = Vec::new();
    let mut ok_rows: Vec<ProvenanceLedgerEntry> = Vec::new();
    let mut conflicts: Vec<DetectedConflict> = Vec::new();
    let mut provider_conflict_counts: BTreeMap<String, u32> = BTreeMap::new();
    let mut all_evidence_ids: BTreeSet<String> = BTreeSet::new();
    let mut used_entry_ids: BTreeSet<String> = BTreeSet::new();

    // 1. Earnings / EPS consensus estimates (grouped by (symbol, fiscal_period)).
    process_consensus_estimates(
        &batch.consensus_estimates,
        config,
        now,
        &mut flagged_rows,
        &mut warn_rows,
        &mut ok_rows,
        &mut conflicts,
        &mut provider_conflict_counts,
        &mut all_evidence_ids,
        &mut used_entry_ids,
    );

    // 2. Market quotes (grouped by symbol).
    process_market_quotes(
        &batch.quotes,
        config,
        &mut flagged_rows,
        &mut warn_rows,
        &mut ok_rows,
        &mut conflicts,
        &mut provider_conflict_counts,
        &mut all_evidence_ids,
        &mut used_entry_ids,
    );

    // 3. FRED macro series (grouped by series_id).
    process_macro_series(
        &batch.macro_series,
        config,
        &mut flagged_rows,
        &mut warn_rows,
        &mut ok_rows,
        &mut conflicts,
        &mut provider_conflict_counts,
        &mut all_evidence_ids,
        &mut used_entry_ids,
    );

    // 4. SEC EDGAR filings (grouped by symbol).
    process_sec_filings(
        &batch.sec_filings,
        &mut warn_rows,
        &mut ok_rows,
        &mut all_evidence_ids,
        &mut used_entry_ids,
    );

    // 5. 1-year split-adjusted OHLCV series (grouped by symbol).
    process_ohlcv_series(
        &batch.ohlcv,
        &mut warn_rows,
        &mut ok_rows,
        &mut all_evidence_ids,
        &mut used_entry_ids,
    );

    // 6. Optional secondary single-name cap breaches from terminalq-finance.
    let now_rfc3339 = format_utc_z(now);
    if let Some(cap_eval) = &batch.cap_evaluation {
        for entry in secondary_cap_breach_entries(cap_eval, &now_rfc3339) {
            for ev_id in &entry.evidence_ids {
                all_evidence_ids.insert(ev_id.clone());
            }
            used_entry_ids.insert(entry.entry_id.clone());
            flagged_rows.push(entry);
        }
    }

    // 7. Optional caller-supplied extra provenance entries.
    for entry in &batch.extra_entries {
        for ev_id in &entry.evidence_ids {
            all_evidence_ids.insert(ev_id.clone());
        }
        let mut cloned = entry.clone();
        if !used_entry_ids.insert(cloned.entry_id.clone()) {
            cloned.entry_id = make_unique_entry_id(&cloned.entry_id, &mut used_entry_ids);
        }
        match cloned.status {
            ProvenanceStatus::Flag => flagged_rows.push(cloned),
            ProvenanceStatus::Warn => warn_rows.push(cloned),
            ProvenanceStatus::Ok => ok_rows.push(cloned),
        }
    }

    // Guarantee every `status: "flag"` row fits within the top 3 rows
    // (`0..TOP_LEDGER_VISIBLE_ROWS`) while preserving 100% of `evidence_ids`.
    let compacted_flags = compact_flagged_rows(flagged_rows, &mut used_entry_ids, &now_rfc3339);

    let mut combined_entries =
        Vec::with_capacity(compacted_flags.len() + warn_rows.len() + ok_rows.len());
    combined_entries.extend(compacted_flags);
    combined_entries.extend(warn_rows);
    combined_entries.extend(ok_rows);

    let raw_sources = batch
        .total_envelopes()
        .saturating_add(batch.extra_entries.len())
        .max(combined_entries.len());
    let source_count =
        u32::try_from(raw_sources).map_err(|_| ConflictLedgerError::LedgerBuild {
            message: "source count overflow".to_string(),
        })?;

    let ledger = build_provenance_ledger(
        combined_entries,
        None,
        &now_rfc3339,
        source_count,
        config.note.trim(),
    )?;

    debug_assert!(ledger.invariants_hold());

    Ok(ConflictLedgerReport {
        ledger,
        conflicts,
        provider_conflict_counts,
        all_evidence_ids: all_evidence_ids.into_iter().collect(),
    })
}

#[allow(clippy::too_many_arguments)]
fn process_consensus_estimates(
    envelopes: &[EvidenceEnvelope<ConsensusEstimate>],
    config: &ConflictLedgerConfig,
    now: DateTime<Utc>,
    flagged_rows: &mut Vec<ProvenanceLedgerEntry>,
    warn_rows: &mut Vec<ProvenanceLedgerEntry>,
    ok_rows: &mut Vec<ProvenanceLedgerEntry>,
    conflicts: &mut Vec<DetectedConflict>,
    provider_conflict_counts: &mut BTreeMap<String, u32>,
    all_evidence_ids: &mut BTreeSet<String>,
    used_entry_ids: &mut BTreeSet<String>,
) {
    let mut grouped: BTreeMap<(String, String), Vec<&EvidenceEnvelope<ConsensusEstimate>>> =
        BTreeMap::new();
    let mut unavailable_ungrouped: Vec<&EvidenceEnvelope<ConsensusEstimate>> = Vec::new();

    for env in envelopes {
        all_evidence_ids.insert(env.evidence_id.clone());
        if let Some(payload) = &env.payload {
            let key = (
                payload.symbol.to_ascii_uppercase(),
                payload.fiscal_period.to_ascii_uppercase(),
            );
            grouped.entry(key).or_default().push(env);
        } else {
            unavailable_ungrouped.push(env);
        }
    }

    for ((symbol, period), envs) in grouped {
        let evidence_ids = collect_evidence_ids(&envs);
        let providers = collect_distinct_providers(&envs);
        let latest_recorded = latest_recorded_at(&envs);

        let mut currencies: BTreeSet<&str> = BTreeSet::new();
        let mut min_eps = f64::INFINITY;
        let mut max_eps = f64::NEG_INFINITY;
        let mut any_stale = false;
        let mut exceeded_threshold = false;
        let mut max_age_secs: u64 = 0;

        for env in &envs {
            if env.freshness_status != EvidenceFreshnessStatus::Fresh {
                any_stale = true;
            }
            if let Some(est) = &env.payload {
                currencies.insert(est.currency.as_str());
                min_eps = min_eps.min(est.eps_estimate);
                max_eps = max_eps.max(est.eps_estimate);
                // Recompute age against aggregation `now` so cached/earlier-retrieved
                // estimates that have since crossed the staleness threshold are flagged.
                let age_secs =
                    age_seconds(now, est.estimate_as_of).max(env.staleness_seconds.unwrap_or(0));
                if age_secs > config.consensus_staleness_threshold.as_secs() {
                    any_stale = true;
                    exceeded_threshold = true;
                }
                max_age_secs = max_age_secs.max(age_secs);
            }
        }
        let max_age_days = max_age_secs / 86_400;

        let spread = (max_eps - min_eps).max(0.0);
        let currency_mismatch = currencies.len() > 1;
        let eps_conflict =
            providers.len() >= 2 && (spread + FLOAT_EPSILON >= config.eps_conflict_threshold);

        if providers.len() >= 2 && (currency_mismatch || eps_conflict) {
            let entry_id = make_unique_entry_id(
                &format!(
                    "prov_eps_conflict_{}_{}",
                    slugify(&symbol),
                    slugify(&period)
                ),
                used_entry_ids,
            );
            let (kind, text) = if currency_mismatch {
                let ccys: Vec<&str> = currencies.into_iter().collect();
                (
                    ConflictKind::CurrencyMismatch,
                    format!(
                        "{symbol} {period} EPS currency mismatch ({}) across {} sources",
                        ccys.join(" vs "),
                        providers.len()
                    ),
                )
            } else {
                let stale_suffix = if any_stale {
                    format!(" · stale ({max_age_days}d)")
                } else {
                    String::new()
                };
                (
                    ConflictKind::EpsConsensusSpread,
                    format!(
                        "{symbol} {period} EPS differs ${spread:.2} ({min_eps:.2} vs {max_eps:.2}){stale_suffix}"
                    ),
                )
            };

            record_provider_conflicts(provider_conflict_counts, &providers);
            conflicts.push(DetectedConflict {
                conflict_id: entry_id.clone(),
                kind,
                subject: format!("{symbol}:{period}"),
                providers,
                evidence_ids: evidence_ids.clone(),
                spread: if currency_mismatch {
                    None
                } else {
                    Some(spread)
                },
                relative_bps: None,
                summary: text.clone(),
            });
            flagged_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "CONSENSUS".to_string(),
                text,
                status: ProvenanceStatus::Flag,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        } else if providers.len() < 2 || any_stale {
            let entry_id = make_unique_entry_id(
                &format!("prov_eps_warn_{}_{}", slugify(&symbol), slugify(&period)),
                used_entry_ids,
            );
            let stale_detail = if exceeded_threshold {
                format_exceeded_window(max_age_secs, config.consensus_staleness_threshold.as_secs())
            } else {
                "stale per provider".to_string()
            };
            let text = match (providers.len() < 2, any_stale) {
                (true, true) => {
                    format!("{symbol} {period} EPS ${min_eps:.2} · {stale_detail} & single-source")
                }
                (true, false) => {
                    format!("{symbol} {period} EPS ${min_eps:.2} · single-source estimate")
                }
                (false, true) => format!("{symbol} {period} EPS ${min_eps:.2} · {stale_detail}"),
                (false, false) => unreachable!(),
            };
            warn_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "CONSENSUS".to_string(),
                text,
                status: ProvenanceStatus::Warn,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        } else {
            let entry_id = make_unique_entry_id(
                &format!("prov_eps_ok_{}_{}", slugify(&symbol), slugify(&period)),
                used_entry_ids,
            );
            let text = format!(
                "{symbol} {period} EPS ${min_eps:.2} · corroborated ({} sources)",
                providers.len()
            );
            ok_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "CONSENSUS".to_string(),
                text,
                status: ProvenanceStatus::Ok,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        }
    }

    for env in unavailable_ungrouped {
        let entry_id = make_unique_entry_id(
            &format!("prov_eps_unavail_{}", slugify(&env.provider_id)),
            used_entry_ids,
        );
        let code = env
            .diagnostic_code
            .as_deref()
            .unwrap_or("consensus_unavailable");
        warn_rows.push(ProvenanceLedgerEntry {
            entry_id,
            tag: provider_tag(&env.provider_id),
            text: format!("consensus estimate unavailable ({code})"),
            status: ProvenanceStatus::Warn,
            recorded_at: Some(format_utc_z(env.retrieved_at)),
            evidence_ids: vec![env.evidence_id.clone()],
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn process_market_quotes(
    envelopes: &[EvidenceEnvelope<MarketQuote>],
    config: &ConflictLedgerConfig,
    flagged_rows: &mut Vec<ProvenanceLedgerEntry>,
    warn_rows: &mut Vec<ProvenanceLedgerEntry>,
    ok_rows: &mut Vec<ProvenanceLedgerEntry>,
    conflicts: &mut Vec<DetectedConflict>,
    provider_conflict_counts: &mut BTreeMap<String, u32>,
    all_evidence_ids: &mut BTreeSet<String>,
    used_entry_ids: &mut BTreeSet<String>,
) {
    let mut grouped: BTreeMap<String, Vec<&EvidenceEnvelope<MarketQuote>>> = BTreeMap::new();
    let mut unavailable_ungrouped: Vec<&EvidenceEnvelope<MarketQuote>> = Vec::new();

    for env in envelopes {
        all_evidence_ids.insert(env.evidence_id.clone());
        if let Some(payload) = &env.payload {
            grouped
                .entry(payload.symbol.to_ascii_uppercase())
                .or_default()
                .push(env);
        } else if let Some(sym) = extract_query_param(&env.query, "symbol") {
            grouped
                .entry(sym.to_ascii_uppercase())
                .or_default()
                .push(env);
        } else {
            unavailable_ungrouped.push(env);
        }
    }

    for (symbol, envs) in grouped {
        let evidence_ids = collect_evidence_ids(&envs);
        let latest_recorded = latest_recorded_at(&envs);
        let valid_envs: Vec<&EvidenceEnvelope<MarketQuote>> = envs
            .iter()
            .copied()
            .filter(|e| e.payload.is_some())
            .collect();
        let unavailable_count = envs.len().saturating_sub(valid_envs.len());

        if valid_envs.is_empty() {
            let entry_id = make_unique_entry_id(
                &format!("prov_quote_unavail_{}", slugify(&symbol)),
                used_entry_ids,
            );
            warn_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "QUOTES".to_string(),
                text: format!("{symbol} quote unavailable · showing —"),
                status: ProvenanceStatus::Warn,
                recorded_at: latest_recorded,
                evidence_ids,
            });
            continue;
        }

        let valid_providers = collect_distinct_providers(&valid_envs);
        let mut currencies: BTreeSet<&str> = BTreeSet::new();
        let mut min_price = f64::INFINITY;
        let mut max_price = f64::NEG_INFINITY;
        let mut any_stale = false;

        for env in &valid_envs {
            if env.freshness_status != EvidenceFreshnessStatus::Fresh {
                any_stale = true;
            }
            if let Some(quote) = &env.payload {
                currencies.insert(quote.currency.as_str());
                min_price = min_price.min(quote.price);
                max_price = max_price.max(quote.price);
            }
        }

        let spread = (max_price - min_price).max(0.0);
        let mid = (max_price + min_price) * 0.5;
        let rel_bps = if mid > 0.0 {
            (spread / mid) * 10_000.0
        } else {
            0.0
        };
        let currency_mismatch = currencies.len() > 1;
        let exceeds_bps = rel_bps > config.quote_tolerance_bps + FLOAT_EPSILON;
        let exceeds_abs = config
            .quote_tolerance_abs
            .is_some_and(|tol| spread > tol + FLOAT_EPSILON);

        if valid_providers.len() >= 2 && (currency_mismatch || exceeds_bps || exceeds_abs) {
            let entry_id = make_unique_entry_id(
                &format!("prov_quote_conflict_{}", slugify(&symbol)),
                used_entry_ids,
            );
            let (kind, text) = if currency_mismatch {
                let ccys: Vec<&str> = currencies.into_iter().collect();
                (
                    ConflictKind::CurrencyMismatch,
                    format!(
                        "{symbol} quote currency mismatch ({}) across {} sources",
                        ccys.join(" vs "),
                        valid_providers.len()
                    ),
                )
            } else {
                let stale_suffix = if any_stale { " · stale" } else { "" };
                (
                    ConflictKind::QuotePriceDiscrepancy,
                    format!(
                        "{symbol} quote differs ${spread:.2} ({rel_bps:.0} bps: {min_price:.2} vs {max_price:.2}){stale_suffix}"
                    ),
                )
            };

            record_provider_conflicts(provider_conflict_counts, &valid_providers);
            conflicts.push(DetectedConflict {
                conflict_id: entry_id.clone(),
                kind,
                subject: symbol.clone(),
                providers: valid_providers,
                evidence_ids: evidence_ids.clone(),
                spread: if currency_mismatch {
                    None
                } else {
                    Some(spread)
                },
                relative_bps: if currency_mismatch {
                    None
                } else {
                    Some(rel_bps)
                },
                summary: text.clone(),
            });
            flagged_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "QUOTES".to_string(),
                text,
                status: ProvenanceStatus::Flag,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        } else if valid_providers.len() < 2 || any_stale || unavailable_count > 0 {
            let entry_id = make_unique_entry_id(
                &format!("prov_quote_warn_{}", slugify(&symbol)),
                used_entry_ids,
            );
            let mut qualifiers = Vec::new();
            if any_stale {
                qualifiers.push("stale");
            }
            if valid_providers.len() < 2 {
                qualifiers.push("single-source");
            }
            if unavailable_count > 0 {
                qualifiers.push("secondary unavailable");
            }
            let text = format!("{symbol} quote ${min_price:.2} · {}", qualifiers.join(", "));
            warn_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "QUOTES".to_string(),
                text,
                status: ProvenanceStatus::Warn,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        } else {
            let entry_id = make_unique_entry_id(
                &format!("prov_quote_ok_{}", slugify(&symbol)),
                used_entry_ids,
            );
            let text = format!(
                "{symbol} quote ${min_price:.2} · corroborated ({} sources)",
                valid_providers.len()
            );
            ok_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "QUOTES".to_string(),
                text,
                status: ProvenanceStatus::Ok,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        }
    }

    for env in unavailable_ungrouped {
        let entry_id = make_unique_entry_id(
            &format!("prov_quote_unavail_{}", slugify(&env.provider_id)),
            used_entry_ids,
        );
        let code = env
            .diagnostic_code
            .as_deref()
            .unwrap_or("quote_unavailable");
        warn_rows.push(ProvenanceLedgerEntry {
            entry_id,
            tag: provider_tag(&env.provider_id),
            text: format!("market quote unavailable ({code})"),
            status: ProvenanceStatus::Warn,
            recorded_at: Some(format_utc_z(env.retrieved_at)),
            evidence_ids: vec![env.evidence_id.clone()],
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn process_macro_series(
    envelopes: &[EvidenceEnvelope<FredSeriesPayload>],
    config: &ConflictLedgerConfig,
    flagged_rows: &mut Vec<ProvenanceLedgerEntry>,
    warn_rows: &mut Vec<ProvenanceLedgerEntry>,
    ok_rows: &mut Vec<ProvenanceLedgerEntry>,
    conflicts: &mut Vec<DetectedConflict>,
    provider_conflict_counts: &mut BTreeMap<String, u32>,
    all_evidence_ids: &mut BTreeSet<String>,
    used_entry_ids: &mut BTreeSet<String>,
) {
    let mut grouped: BTreeMap<String, Vec<&EvidenceEnvelope<FredSeriesPayload>>> = BTreeMap::new();
    let mut unavailable_ungrouped: Vec<&EvidenceEnvelope<FredSeriesPayload>> = Vec::new();

    for env in envelopes {
        all_evidence_ids.insert(env.evidence_id.clone());
        if let Some(payload) = &env.payload {
            grouped
                .entry(payload.series_id.to_ascii_uppercase())
                .or_default()
                .push(env);
        } else if let Some(series_id) = extract_query_param(&env.query, "series_id") {
            grouped
                .entry(series_id.to_ascii_uppercase())
                .or_default()
                .push(env);
        } else {
            unavailable_ungrouped.push(env);
        }
    }

    for (series_id, envs) in grouped {
        let evidence_ids = collect_evidence_ids(&envs);
        let latest_recorded = latest_recorded_at(&envs);
        let valid_envs: Vec<&EvidenceEnvelope<FredSeriesPayload>> = envs
            .iter()
            .copied()
            .filter(|e| e.payload.is_some())
            .collect();

        if valid_envs.is_empty() {
            let entry_id = make_unique_entry_id(
                &format!("prov_fred_unavail_{}", slugify(&series_id)),
                used_entry_ids,
            );
            warn_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "FRED".to_string(),
                text: format!("{series_id} macro series unavailable"),
                status: ProvenanceStatus::Warn,
                recorded_at: latest_recorded,
                evidence_ids,
            });
            continue;
        }

        let valid_providers = collect_distinct_providers(&valid_envs);
        let mut any_stale = false;
        let mut units_set: BTreeSet<String> = BTreeSet::new();
        let mut freq_set: BTreeSet<String> = BTreeSet::new();
        let mut by_date: BTreeMap<chrono::NaiveDate, BTreeMap<&str, f64>> = BTreeMap::new();
        let mut latest_overall: Option<(DateTime<Utc>, f64)> = None;

        for env in &valid_envs {
            if env.freshness_status != EvidenceFreshnessStatus::Fresh {
                any_stale = true;
            }
            if let Some(payload) = &env.payload {
                if let Some(u) = &payload.units {
                    let norm = u.trim().to_ascii_lowercase();
                    if !norm.is_empty() {
                        units_set.insert(norm);
                    }
                }
                if let Some(f) = &payload.frequency {
                    let norm = f.trim().to_ascii_lowercase();
                    if !norm.is_empty() {
                        freq_set.insert(norm);
                    }
                }
                if latest_overall.is_none_or(|(dt, _)| payload.observation_time >= dt) {
                    latest_overall = Some((payload.observation_time, payload.latest_value));
                }
                if payload.observations.is_empty() {
                    by_date
                        .entry(payload.observation_time.date_naive())
                        .or_default()
                        .insert(env.provider_id.as_str(), payload.latest_value);
                } else {
                    for obs in &payload.observations {
                        by_date
                            .entry(obs.date)
                            .or_default()
                            .insert(env.provider_id.as_str(), obs.value);
                    }
                }
            }
        }

        let display_val = latest_overall.map(|(_, v)| v).unwrap_or(0.0);
        let partial_outage = valid_envs.len() < envs.len();
        let metadata_mismatch =
            valid_providers.len() >= 2 && (units_set.len() > 1 || freq_set.len() > 1);

        let mut any_overlap = false;
        let mut worst_conflict: Option<(chrono::NaiveDate, f64, f64, f64)> = None;
        let mut conflicting_date_count: usize = 0;
        let mut conflicting_providers_set: BTreeSet<String> = BTreeSet::new();

        if valid_providers.len() >= 2 {
            for (date, prov_vals) in by_date.iter().rev() {
                if prov_vals.len() < 2 {
                    continue;
                }
                any_overlap = true;
                let min_val = prov_vals.values().copied().fold(f64::INFINITY, f64::min);
                let max_val = prov_vals
                    .values()
                    .copied()
                    .fold(f64::NEG_INFINITY, f64::max);
                let spread = (max_val - min_val).max(0.0);
                if spread > config.macro_conflict_tolerance + FLOAT_EPSILON {
                    conflicting_date_count += 1;
                    for prov in prov_vals.keys() {
                        conflicting_providers_set.insert((*prov).to_string());
                    }
                    if worst_conflict.is_none_or(|(_, best_spread, _, _)| spread > best_spread) {
                        worst_conflict = Some((*date, spread, min_val, max_val));
                    }
                }
            }
        }

        if metadata_mismatch {
            let entry_id = make_unique_entry_id(
                &format!("prov_fred_conflict_{}", slugify(&series_id)),
                used_entry_ids,
            );
            let text = format!(
                "{series_id} macro units/frequency mismatch across {} sources",
                valid_providers.len()
            );
            record_provider_conflicts(provider_conflict_counts, &valid_providers);
            conflicts.push(DetectedConflict {
                conflict_id: entry_id.clone(),
                kind: ConflictKind::MacroSeriesDiscrepancy,
                subject: series_id,
                providers: valid_providers,
                evidence_ids: evidence_ids.clone(),
                spread: None,
                relative_bps: None,
                summary: text.clone(),
            });
            flagged_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "FRED".to_string(),
                text,
                status: ProvenanceStatus::Flag,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        } else if let Some((conflict_date, spread, min_val, max_val)) = worst_conflict {
            let entry_id = make_unique_entry_id(
                &format!("prov_fred_conflict_{}", slugify(&series_id)),
                used_entry_ids,
            );
            let multi_suffix = if conflicting_date_count > 1 {
                format!(" ({conflicting_date_count} overlapping dates)")
            } else {
                String::new()
            };
            let text = format!(
                "{series_id} ({conflict_date}) macro differs by {spread:.3} ({min_val:.3} vs {max_val:.3}){multi_suffix}"
            );
            let conflicting_providers: Vec<String> =
                conflicting_providers_set.into_iter().collect();
            record_provider_conflicts(provider_conflict_counts, &conflicting_providers);
            conflicts.push(DetectedConflict {
                conflict_id: entry_id.clone(),
                kind: ConflictKind::MacroSeriesDiscrepancy,
                subject: series_id,
                providers: conflicting_providers,
                evidence_ids: evidence_ids.clone(),
                spread: Some(spread),
                relative_bps: None,
                summary: text.clone(),
            });
            flagged_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "FRED".to_string(),
                text,
                status: ProvenanceStatus::Flag,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        } else if valid_providers.len() >= 2 && !any_overlap {
            // Multiple providers returned observations for disjoint dates; report
            // a coverage warning instead of a false cross-provider conflict,
            // preserving any staleness or partial-availability qualifiers.
            let entry_id = make_unique_entry_id(
                &format!("prov_fred_warn_{}", slugify(&series_id)),
                used_entry_ids,
            );
            let mut qualifiers = vec!["non-overlapping observation dates"];
            if any_stale {
                qualifiers.push("stale");
            }
            if partial_outage {
                qualifiers.push("partial availability");
            }
            warn_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "FRED".to_string(),
                text: format!("{series_id} {display_val:.3} · {}", qualifiers.join(", ")),
                status: ProvenanceStatus::Warn,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        } else if any_stale || partial_outage {
            let entry_id = make_unique_entry_id(
                &format!("prov_fred_warn_{}", slugify(&series_id)),
                used_entry_ids,
            );
            let status_note = availability_status_note(any_stale, partial_outage);
            warn_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "FRED".to_string(),
                text: format!("{series_id} {display_val:.3} · {status_note}"),
                status: ProvenanceStatus::Warn,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        } else {
            let entry_id = make_unique_entry_id(
                &format!("prov_fred_ok_{}", slugify(&series_id)),
                used_entry_ids,
            );
            ok_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "FRED".to_string(),
                text: format!("{series_id} {display_val:.3} · fresh"),
                status: ProvenanceStatus::Ok,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        }
    }

    for env in unavailable_ungrouped {
        let entry_id = make_unique_entry_id(
            &format!("prov_fred_unavail_{}", slugify(&env.provider_id)),
            used_entry_ids,
        );
        let code = env
            .diagnostic_code
            .as_deref()
            .unwrap_or("macro_unavailable");
        warn_rows.push(ProvenanceLedgerEntry {
            entry_id,
            tag: "FRED".to_string(),
            text: format!("macro series unavailable ({code})"),
            status: ProvenanceStatus::Warn,
            recorded_at: Some(format_utc_z(env.retrieved_at)),
            evidence_ids: vec![env.evidence_id.clone()],
        });
    }
}

fn process_sec_filings(
    envelopes: &[EvidenceEnvelope<SecFilingsPayload>],
    warn_rows: &mut Vec<ProvenanceLedgerEntry>,
    ok_rows: &mut Vec<ProvenanceLedgerEntry>,
    all_evidence_ids: &mut BTreeSet<String>,
    used_entry_ids: &mut BTreeSet<String>,
) {
    let mut grouped: BTreeMap<String, Vec<&EvidenceEnvelope<SecFilingsPayload>>> = BTreeMap::new();
    let mut unavailable_ungrouped: Vec<&EvidenceEnvelope<SecFilingsPayload>> = Vec::new();

    for env in envelopes {
        all_evidence_ids.insert(env.evidence_id.clone());
        if let Some(payload) = &env.payload {
            grouped
                .entry(payload.symbol.to_ascii_uppercase())
                .or_default()
                .push(env);
        } else if let Some(sym) = extract_query_param(&env.query, "symbol") {
            grouped
                .entry(sym.to_ascii_uppercase())
                .or_default()
                .push(env);
        } else {
            unavailable_ungrouped.push(env);
        }
    }

    for (symbol, envs) in grouped {
        let evidence_ids = collect_evidence_ids(&envs);
        let latest_recorded = latest_recorded_at(&envs);
        let valid_envs: Vec<&EvidenceEnvelope<SecFilingsPayload>> = envs
            .iter()
            .copied()
            .filter(|e| e.payload.is_some())
            .collect();

        if valid_envs.is_empty() {
            let entry_id = make_unique_entry_id(
                &format!("prov_sec_unavail_{}", slugify(&symbol)),
                used_entry_ids,
            );
            warn_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "SEC".to_string(),
                text: format!("{symbol} SEC filings unavailable"),
                status: ProvenanceStatus::Warn,
                recorded_at: latest_recorded,
                evidence_ids,
            });
            continue;
        }

        let any_stale = valid_envs
            .iter()
            .any(|e| e.freshness_status != EvidenceFreshnessStatus::Fresh);
        let filing_count: usize = valid_envs
            .iter()
            .filter_map(|e| e.payload.as_ref())
            .map(|p| p.filings.len())
            .sum();

        if any_stale || valid_envs.len() < envs.len() {
            let entry_id = make_unique_entry_id(
                &format!("prov_sec_warn_{}", slugify(&symbol)),
                used_entry_ids,
            );
            let status_note = availability_status_note(any_stale, valid_envs.len() < envs.len());
            warn_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "SEC".to_string(),
                text: format!("{symbol} {filing_count} SEC filings · {status_note}"),
                status: ProvenanceStatus::Warn,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        } else {
            let entry_id =
                make_unique_entry_id(&format!("prov_sec_ok_{}", slugify(&symbol)), used_entry_ids);
            ok_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "SEC".to_string(),
                text: format!("{symbol} {filing_count} SEC filings · fresh"),
                status: ProvenanceStatus::Ok,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        }
    }

    for env in unavailable_ungrouped {
        let entry_id = make_unique_entry_id(
            &format!("prov_sec_unavail_{}", slugify(&env.provider_id)),
            used_entry_ids,
        );
        let code = env
            .diagnostic_code
            .as_deref()
            .unwrap_or("filings_unavailable");
        warn_rows.push(ProvenanceLedgerEntry {
            entry_id,
            tag: "SEC".to_string(),
            text: format!("SEC filings unavailable ({code})"),
            status: ProvenanceStatus::Warn,
            recorded_at: Some(format_utc_z(env.retrieved_at)),
            evidence_ids: vec![env.evidence_id.clone()],
        });
    }
}

fn process_ohlcv_series(
    envelopes: &[EvidenceEnvelope<OhlcvSeries>],
    warn_rows: &mut Vec<ProvenanceLedgerEntry>,
    ok_rows: &mut Vec<ProvenanceLedgerEntry>,
    all_evidence_ids: &mut BTreeSet<String>,
    used_entry_ids: &mut BTreeSet<String>,
) {
    let mut grouped: BTreeMap<String, Vec<&EvidenceEnvelope<OhlcvSeries>>> = BTreeMap::new();
    let mut unavailable_ungrouped: Vec<&EvidenceEnvelope<OhlcvSeries>> = Vec::new();

    for env in envelopes {
        all_evidence_ids.insert(env.evidence_id.clone());
        if let Some(payload) = &env.payload {
            grouped
                .entry(payload.symbol.to_ascii_uppercase())
                .or_default()
                .push(env);
        } else if let Some(sym) = extract_query_param(&env.query, "symbol") {
            grouped
                .entry(sym.to_ascii_uppercase())
                .or_default()
                .push(env);
        } else {
            unavailable_ungrouped.push(env);
        }
    }

    for (symbol, envs) in grouped {
        let evidence_ids = collect_evidence_ids(&envs);
        let latest_recorded = latest_recorded_at(&envs);
        let valid_envs: Vec<&EvidenceEnvelope<OhlcvSeries>> = envs
            .iter()
            .copied()
            .filter(|e| e.payload.is_some())
            .collect();

        if valid_envs.is_empty() {
            let entry_id = make_unique_entry_id(
                &format!("prov_ohlcv_unavail_{}", slugify(&symbol)),
                used_entry_ids,
            );
            warn_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "OHLCV".to_string(),
                text: format!("{symbol} 1y OHLCV unavailable"),
                status: ProvenanceStatus::Warn,
                recorded_at: latest_recorded,
                evidence_ids,
            });
            continue;
        }

        let any_stale = valid_envs
            .iter()
            .any(|e| e.freshness_status != EvidenceFreshnessStatus::Fresh);
        let bar_count: usize = valid_envs
            .iter()
            .filter_map(|e| e.payload.as_ref())
            .map(|p| p.bars.len())
            .max()
            .unwrap_or(0);

        if any_stale || valid_envs.len() < envs.len() {
            let entry_id = make_unique_entry_id(
                &format!("prov_ohlcv_warn_{}", slugify(&symbol)),
                used_entry_ids,
            );
            let status_note = availability_status_note(any_stale, valid_envs.len() < envs.len());
            warn_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "OHLCV".to_string(),
                text: format!("{symbol} 1y OHLCV ({bar_count} bars) · {status_note}"),
                status: ProvenanceStatus::Warn,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        } else {
            let entry_id = make_unique_entry_id(
                &format!("prov_ohlcv_ok_{}", slugify(&symbol)),
                used_entry_ids,
            );
            ok_rows.push(ProvenanceLedgerEntry {
                entry_id,
                tag: "OHLCV".to_string(),
                text: format!("{symbol} 1y OHLCV ({bar_count} bars) · fresh"),
                status: ProvenanceStatus::Ok,
                recorded_at: latest_recorded,
                evidence_ids,
            });
        }
    }

    for env in unavailable_ungrouped {
        let entry_id = make_unique_entry_id(
            &format!("prov_ohlcv_unavail_{}", slugify(&env.provider_id)),
            used_entry_ids,
        );
        let code = env
            .diagnostic_code
            .as_deref()
            .unwrap_or("ohlcv_unavailable");
        warn_rows.push(ProvenanceLedgerEntry {
            entry_id,
            tag: "OHLCV".to_string(),
            text: format!("1y OHLCV unavailable ({code})"),
            status: ProvenanceStatus::Warn,
            recorded_at: Some(format_utc_z(env.retrieved_at)),
            evidence_ids: vec![env.evidence_id.clone()],
        });
    }
}

/// Ensures every `status: "flag"` row fits within `0..TOP_LEDGER_VISIBLE_ROWS`
/// (3 rows). When more than 3 conflicts occur concurrently, the first 2 rows
/// remain individual conflicts and the remaining conflicts roll up into row 3
/// while preserving 100% of `evidence_ids`.
fn compact_flagged_rows(
    mut flagged: Vec<ProvenanceLedgerEntry>,
    used_entry_ids: &mut BTreeSet<String>,
    now_rfc3339: &str,
) -> Vec<ProvenanceLedgerEntry> {
    if flagged.len() <= TOP_LEDGER_VISIBLE_ROWS {
        return flagged;
    }

    let overflow = flagged.split_off(TOP_LEDGER_VISIBLE_ROWS - 1);
    let overflow_count = overflow.len();
    let mut merged_evidence_ids = BTreeSet::new();
    let mut summary_parts = Vec::with_capacity(overflow_count);

    for row in overflow {
        for ev_id in row.evidence_ids {
            merged_evidence_ids.insert(ev_id);
        }
        summary_parts.push(row.text);
    }

    let entry_id = make_unique_entry_id("prov_conflict_overflow", used_entry_ids);
    let preview = summary_parts
        .into_iter()
        .take(2)
        .collect::<Vec<_>>()
        .join("; ");
    let rollup_text = format!("+{overflow_count} conflicts: {preview}")
        .chars()
        .take(220)
        .collect();

    flagged.push(ProvenanceLedgerEntry {
        entry_id,
        tag: "CONFLICT".to_string(),
        text: rollup_text,
        status: ProvenanceStatus::Flag,
        recorded_at: Some(now_rfc3339.to_string()),
        evidence_ids: merged_evidence_ids.into_iter().collect(),
    });
    flagged
}

fn format_exceeded_window(age_secs: u64, threshold_secs: u64) -> String {
    if threshold_secs >= 86_400
        && threshold_secs % 86_400 == 0
        && age_secs / 86_400 > threshold_secs / 86_400
    {
        return format!(
            "stale ({}d > {}d window)",
            age_secs / 86_400,
            threshold_secs / 86_400
        );
    }
    if threshold_secs >= 3_600
        && threshold_secs % 3_600 == 0
        && age_secs / 3_600 > threshold_secs / 3_600
    {
        return format!(
            "stale ({}h > {}h window)",
            age_secs / 3_600,
            threshold_secs / 3_600
        );
    }
    format!("stale ({age_secs}s > {threshold_secs}s window)")
}

fn availability_status_note(any_stale: bool, partial_outage: bool) -> &'static str {
    match (any_stale, partial_outage) {
        (true, true) => "stale & partial availability",
        (true, false) => "stale",
        (false, true) => "partial availability",
        (false, false) => "fresh",
    }
}

fn record_provider_conflicts(counts: &mut BTreeMap<String, u32>, providers: &[String]) {
    for provider_id in providers {
        let entry = counts.entry(provider_id.clone()).or_insert(0);
        *entry = entry.saturating_add(1);
    }
}

fn collect_evidence_ids<T>(envs: &[&EvidenceEnvelope<T>]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for env in envs {
        set.insert(env.evidence_id.clone());
    }
    set.into_iter().collect()
}

fn collect_distinct_providers<T>(envs: &[&EvidenceEnvelope<T>]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for env in envs {
        set.insert(env.provider_id.clone());
    }
    set.into_iter().collect()
}

fn latest_recorded_at<T>(envs: &[&EvidenceEnvelope<T>]) -> Option<String> {
    envs.iter()
        .map(|env| env.observation_time.unwrap_or(env.retrieved_at))
        .max()
        .map(format_utc_z)
}

fn extract_query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k.eq_ignore_ascii_case(key) && !v.trim().is_empty() {
                return Some(v.trim());
            }
        }
    }
    None
}

fn provider_tag(provider_id: &str) -> String {
    let upper: String = provider_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(16)
        .collect::<String>()
        .to_ascii_uppercase();
    if upper.is_empty() {
        "LIVE".to_string()
    } else {
        upper
    }
}

fn slugify(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if ch == '_' || ch == '-' || ch == '.' {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "item".to_string()
    } else {
        trimmed.chars().take(40).collect()
    }
}

fn make_unique_entry_id(base: &str, used: &mut BTreeSet<String>) -> String {
    if is_valid_contract_identifier(base) && used.insert(base.to_string()) {
        return base.to_string();
    }
    let mut counter: u32 = 1;
    loop {
        let mut hasher = Sha256::new();
        hasher.update(base.as_bytes());
        hasher.update(b"|");
        hasher.update(counter.to_le_bytes());
        let digest = hex_lower(&hasher.finalize());
        let candidate = format!("prov_{}", &digest[..12]);
        if used.insert(candidate.clone()) {
            return candidate;
        }
        counter = counter.saturating_add(1);
    }
}

/// Formats a UTC timestamp in canonical RFC 3339 `Z` notation matching
/// `contracts/openapi.yaml` `Timestamp`.
pub(crate) fn format_utc_z(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Validates an identifier against `contracts/openapi.yaml` `Identifier`
/// (`^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$`).
pub(crate) fn is_valid_contract_identifier(raw: &str) -> bool {
    let Some((prefix, rest)) = raw.split_once('_') else {
        return false;
    };
    if prefix.is_empty() || rest.is_empty() {
        return false;
    }
    let mut prefix_chars = prefix.chars();
    let Some(first_p) = prefix_chars.next() else {
        return false;
    };
    if !first_p.is_ascii_lowercase()
        || !prefix_chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        return false;
    }
    let mut rest_chars = rest.chars();
    let Some(first_r) = rest_chars.next() else {
        return false;
    };
    if !(first_r.is_ascii_lowercase() || first_r.is_ascii_digit()) {
        return false;
    }
    rest_chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'))
}
