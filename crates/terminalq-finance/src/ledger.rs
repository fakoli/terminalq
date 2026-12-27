//! Conflict-first Provenance & Conflict Ledger construction and degraded/missing-quote fixtures
//! (PRD R005 / R007 / D002 / D005).
//!
//! Preserves baseline `LedgerArtifact.entries: []` compatibility (never fabricating
//! `amount: 0` on provenance rows) while ordering every `status: "flag"` conflict entry
//! within the first three rows of `provenance_entries` and matching `conflict_count`
//! strictly to the count of flagged entries.

use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::FinanceError;
use crate::cap_policy::{CapEvaluation, RiskBand, apply_cap_policy};
use crate::drift::Coverage;
use crate::valuation::{
    AssetClass, HoldingInput, ValuedPortfolio, demo_holdings, format_tenths_pct,
    format_unsigned_pts, value_portfolio,
};

/// Number of top rows visible in the collapsed Night Wire right-rail ledger.
///
/// Every `status: "flag"` conflict row MUST appear within indices `0..TOP_LEDGER_VISIBLE_ROWS`.
pub const TOP_LEDGER_VISIBLE_ROWS: usize = 3;

/// Baseline accounting reserve row (`contracts/openapi.yaml` `LedgerEntry`).
///
/// Kept intact for baseline schema compatibility; Night Wire provenance ledgers
/// always emit `entries: []` rather than fabricating `amount: 0` rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedgerEntry {
    pub entry_id: String,
    pub recorded_at: String,
    pub label: String,
    pub detail: String,
    pub status_label: String,
    pub amount: f64,
    pub amount_display: String,
}

/// Status badge for a Night Wire provenance ledger row (`ProvenanceLedgerEntry.status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProvenanceStatus {
    Ok,
    Flag,
    Warn,
}

/// One provenance or cross-provider conflict row (`contracts/openapi.yaml` `ProvenanceLedgerEntry`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvenanceLedgerEntry {
    pub entry_id: String,
    pub tag: String,
    pub text: String,
    pub status: ProvenanceStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_ids: Vec<String>,
}

/// Server-built conflict-first Night Wire ledger payload matching additive `LedgerArtifact`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvenanceLedger {
    /// Always `[]` for Night Wire provenance ledgers (PRD D005).
    pub entries: Vec<LedgerEntry>,
    pub source_count: u32,
    pub conflict_count: u32,
    pub provenance_entries: Vec<ProvenanceLedgerEntry>,
    pub note: String,
}

impl ProvenanceLedger {
    /// Returns `true` when every `ProvenanceLedger` contract invariant holds:
    /// - `entries` is empty (`[]`)
    /// - `note` is non-empty and `source_count >= provenance_entries.len()`
    /// - every `entry_id`, `tag`, and `text` is non-empty with unique `entry_id`s
    /// - `provenance_entries` is strictly ordered `Flag -> Warn -> Ok`
    /// - all `status == Flag` rows form a contiguous prefix within the first 3 rows
    /// - when fewer than 3 `Flag` rows exist, `conflict_count` equals `flag_count`;
    ///   when 3 `Flag` rows exist (including a rolled-up overflow row), `conflict_count >= 3`
    pub fn invariants_hold(&self) -> bool {
        if !self.entries.is_empty()
            || self.note.trim().is_empty()
            || (self.source_count as usize) < self.provenance_entries.len()
        {
            return false;
        }
        let mut seen_ids = HashSet::with_capacity(self.provenance_entries.len());
        let mut flag_count: usize = 0;
        let mut seen_non_flag = false;
        let mut seen_ok = false;

        for (idx, row) in self.provenance_entries.iter().enumerate() {
            if row.entry_id.trim().is_empty()
                || row.tag.trim().is_empty()
                || row.text.trim().is_empty()
                || !seen_ids.insert(row.entry_id.as_str())
            {
                return false;
            }
            match row.status {
                ProvenanceStatus::Flag => {
                    if seen_non_flag || idx >= TOP_LEDGER_VISIBLE_ROWS {
                        return false;
                    }
                    flag_count += 1;
                }
                ProvenanceStatus::Warn => {
                    if seen_ok {
                        return false;
                    }
                    seen_non_flag = true;
                }
                ProvenanceStatus::Ok => {
                    seen_non_flag = true;
                    seen_ok = true;
                }
            }
        }
        if flag_count < TOP_LEDGER_VISIBLE_ROWS {
            flag_count == self.conflict_count as usize
        } else {
            (self.conflict_count as usize) >= flag_count
        }
    }
}

/// Formats the verbatim coverage-aware rail-bottom ledger note.
pub fn coverage_ledger_note(coverage: Coverage) -> String {
    format!(
        "Synthetic demo · {} coverage · not advice.",
        coverage.short()
    )
}

/// Builds secondary single-name cap breach ledger rows from a `CapEvaluation` (PRD R005 / D002).
///
/// Primary breaches appear in `BookArtifact.cap_status`; every secondary breach
/// (e.g., `MSFT` at `14.9%` under Conservative `10%`) is emitted as a `status: "flag"`
/// provenance ledger entry so it surfaces in the top 3 rows.
pub fn secondary_cap_breach_entries(
    cap_eval: &CapEvaluation,
    recorded_at: &str,
) -> Vec<ProvenanceLedgerEntry> {
    cap_eval
        .secondary_breaches
        .iter()
        .map(|breach| {
            let sym_lower = breach.symbol.to_ascii_lowercase();
            ProvenanceLedgerEntry {
                entry_id: format!("prov_cap_secondary_{sym_lower}"),
                tag: "CAP".to_string(),
                text: format!(
                    "{} {} — {} over {}% cap ({})",
                    breach.symbol,
                    format_tenths_pct(breach.weight_tenths_pct),
                    format_unsigned_pts(breach.over_tenths_pct),
                    breach.cap_pct,
                    breach.approx_trim_display
                ),
                status: ProvenanceStatus::Flag,
                recorded_at: Some(recorded_at.to_string()),
                evidence_ids: vec!["evd_local_positions".to_string()],
            }
        })
        .collect()
}

/// Constructs a conflict-first `ProvenanceLedger` enforcing all R005 / R007 / D005 invariants.
///
/// Ordering rule:
/// 1. All `status: "flag"` entries first (in stable input order, including secondary cap breaches).
///    When more than `TOP_LEDGER_VISIBLE_ROWS` (3) flagged entries exist, rows `0..2` remain
///    individual conflicts and rows `2..` roll up into row 3 while preserving 100% of
///    `evidence_ids` and recording the exact pre-rollup `conflict_count`.
/// 2. All `status: "warn"` entries next (in stable input order).
/// 3. All `status: "ok"` entries last (in stable input order).
///
/// Fails closed if any entry has an empty `entry_id`, `tag`, or `text`, or duplicate `entry_id`.
pub fn build_provenance_ledger(
    base_entries: Vec<ProvenanceLedgerEntry>,
    cap_eval: Option<&CapEvaluation>,
    recorded_at: &str,
    source_count: u32,
    note: impl Into<String>,
) -> Result<ProvenanceLedger, FinanceError> {
    let note = note.into();
    if note.trim().is_empty() {
        return Err(FinanceError::EmptyField { field: "note" });
    }

    let mut all_entries = base_entries;
    if let Some(eval) = cap_eval {
        all_entries.extend(secondary_cap_breach_entries(eval, recorded_at));
    }

    let mut seen_ids = HashSet::with_capacity(all_entries.len());
    let mut flagged = Vec::new();
    let mut warned = Vec::new();
    let mut ok_rows = Vec::new();

    for entry in all_entries {
        if entry.entry_id.trim().is_empty() {
            return Err(FinanceError::InvalidLedgerEntry {
                entry_id: entry.entry_id,
                reason: "entry_id must not be empty",
            });
        }
        if !seen_ids.insert(entry.entry_id.clone()) {
            return Err(FinanceError::InvalidLedgerEntry {
                entry_id: entry.entry_id,
                reason: "duplicate entry_id",
            });
        }
        if entry.tag.trim().is_empty() {
            return Err(FinanceError::InvalidLedgerEntry {
                entry_id: entry.entry_id,
                reason: "tag must not be empty",
            });
        }
        if entry.text.trim().is_empty() {
            return Err(FinanceError::InvalidLedgerEntry {
                entry_id: entry.entry_id,
                reason: "text must not be empty",
            });
        }
        match entry.status {
            ProvenanceStatus::Flag => flagged.push(entry),
            ProvenanceStatus::Warn => warned.push(entry),
            ProvenanceStatus::Ok => ok_rows.push(entry),
        }
    }

    // Record the exact pre-rollup conflict count before compacting overflow
    // flagged rows into the 3rd visible top-rail slot.
    let conflict_count =
        u32::try_from(flagged.len()).map_err(|_| FinanceError::ArithmeticOverflow {
            context: "ledger conflict count",
        })?;

    if flagged.len() > TOP_LEDGER_VISIBLE_ROWS {
        let overflow = flagged.split_off(TOP_LEDGER_VISIBLE_ROWS - 1);
        let overflow_count = overflow.len();
        let mut merged_evidence_ids = BTreeSet::new();
        let mut summary_parts = Vec::with_capacity(overflow_count);
        let mut fallback_recorded_at: Option<String> = None;

        for row in overflow {
            for ev_id in row.evidence_ids {
                merged_evidence_ids.insert(ev_id);
            }
            if fallback_recorded_at.is_none() {
                fallback_recorded_at = row.recorded_at;
            }
            summary_parts.push(row.text);
        }

        let mut rollup_id = "prov_conflict_overflow".to_string();
        let mut suffix = 2_u32;
        while !seen_ids.insert(rollup_id.clone()) {
            rollup_id = format!("prov_conflict_overflow_{suffix}");
            suffix = suffix.saturating_add(1);
        }

        let preview = summary_parts
            .into_iter()
            .take(2)
            .collect::<Vec<_>>()
            .join("; ");
        let rollup_text: String = format!("+{overflow_count} conflicts: {preview}")
            .chars()
            .take(220)
            .collect();
        let rollup_recorded_at = if !recorded_at.trim().is_empty() {
            Some(recorded_at.to_string())
        } else {
            fallback_recorded_at
        };

        flagged.push(ProvenanceLedgerEntry {
            entry_id: rollup_id,
            tag: "CONFLICT".to_string(),
            text: rollup_text,
            status: ProvenanceStatus::Flag,
            recorded_at: rollup_recorded_at,
            evidence_ids: merged_evidence_ids.into_iter().collect(),
        });
    }

    let mut ordered = Vec::with_capacity(flagged.len() + warned.len() + ok_rows.len());
    ordered.extend(flagged);
    ordered.extend(warned);
    ordered.extend(ok_rows);

    let effective_source_count = source_count.max(u32::try_from(ordered.len()).map_err(|_| {
        FinanceError::ArithmeticOverflow {
            context: "ledger source count",
        }
    })?);

    Ok(ProvenanceLedger {
        entries: Vec::new(),
        source_count: effective_source_count,
        conflict_count,
        provenance_entries: ordered,
        note,
    })
}

/// Degraded book fixture with missing live quote(s) (`null` numeric fields + `"—"` displays).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DegradedBookFixture {
    pub portfolio: ValuedPortfolio,
    pub cap_evaluation: CapEvaluation,
    pub missing_quote_symbols: Vec<String>,
    pub warnings: Vec<String>,
    pub ledger: ProvenanceLedger,
}

/// Synthetic provider-failure / degraded thread fixture (immutable failed state, zero fabricated claims).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DegradedFailureFixture {
    pub fixture_id: String,
    pub provider: String,
    pub problem_code: String,
    pub title: String,
    pub detail: String,
    pub retryable: bool,
    pub ledger_entry: ProvenanceLedgerEntry,
}

/// Returns the demo book with `NVDA`'s live quote/change missing (`None` -> `null` / `"—"`),
/// preserving prior-close market valuation and `CASH`'s null quote fields.
pub fn missing_quote_demo_holdings() -> Vec<HoldingInput> {
    demo_holdings()
        .into_iter()
        .map(|holding| {
            if holding.symbol == "NVDA" {
                HoldingInput::with_missing_quote(
                    holding.symbol,
                    holding.name,
                    AssetClass::SingleNameEquity,
                    holding.market_value_cents,
                )
            } else {
                holding
            }
        })
        .collect()
}

/// Builds the canonical missing-quote degraded fixture for a given risk band and coverage.
///
/// Guarantees:
/// - `NVDA` and `CASH` emit `last_price: None`, `change_pct: None`, `last_display: "—"`,
///   `change_display: "—"`.
/// - Total market value (`$121,890.05`) and weight sums (`100.0 ± 0.1`) stay exact.
/// - `warnings` explicitly states which quote is missing without fabricating `0.00`.
/// - `ledger` stays conflict-first with `entries: []` and surfaces the missing-quote warning.
pub fn build_missing_quote_fixture(
    risk_band: RiskBand,
    coverage: Coverage,
) -> Result<DegradedBookFixture, FinanceError> {
    let as_of = "2026-12-22T21:59:00Z";
    let mut portfolio = value_portfolio(as_of, "USD", &missing_quote_demo_holdings())?;
    let cap_evaluation = apply_cap_policy(&mut portfolio, risk_band)?;

    let missing_quote_symbols = vec!["NVDA".to_string()];
    let warnings = vec![
        "Quote unavailable for NVDA (Finnhub returned null); rendering — while valuing at prior close."
            .to_string(),
    ];

    let base_rows = vec![
        ProvenanceLedgerEntry {
            entry_id: "prov_finnhub_missing_nvda".to_string(),
            tag: "FINNHUB".to_string(),
            text: "NVDA quote missing · showing —".to_string(),
            status: ProvenanceStatus::Warn,
            recorded_at: Some(as_of.to_string()),
            evidence_ids: vec!["evd_finnhub_quote".to_string()],
        },
        ProvenanceLedgerEntry {
            entry_id: "prov_local_positions".to_string(),
            tag: "LOCAL".to_string(),
            text: "positions · 22 Dec close".to_string(),
            status: ProvenanceStatus::Ok,
            recorded_at: Some("2026-12-22T21:00:00Z".to_string()),
            evidence_ids: vec!["evd_local_positions".to_string()],
        },
        ProvenanceLedgerEntry {
            entry_id: "prov_finnhub_quotes".to_string(),
            tag: "FINNHUB".to_string(),
            text: "5 of 6 equity/ETF quotes · 21:59 UTC".to_string(),
            status: ProvenanceStatus::Ok,
            recorded_at: Some(as_of.to_string()),
            evidence_ids: vec!["evd_finnhub_quote".to_string()],
        },
        ProvenanceLedgerEntry {
            entry_id: "prov_local_targets".to_string(),
            tag: "LOCAL".to_string(),
            text: "targets · 84 / 15 / 1".to_string(),
            status: ProvenanceStatus::Ok,
            recorded_at: Some("2026-12-22T21:00:00Z".to_string()),
            evidence_ids: vec!["evd_local_targets".to_string()],
        },
    ];

    let ledger = build_provenance_ledger(
        base_rows,
        Some(&cap_evaluation),
        as_of,
        11,
        coverage_ledger_note(coverage),
    )?;

    Ok(DegradedBookFixture {
        portfolio,
        cap_evaluation,
        missing_quote_symbols,
        warnings,
        ledger,
    })
}

/// Returns the deterministic synthetic provider-failure fixture for testing degraded error paths.
pub fn provider_timeout_failure_fixture() -> DegradedFailureFixture {
    DegradedFailureFixture {
        fixture_id: "fix_provider_timeout".to_string(),
        provider: "finnhub".to_string(),
        problem_code: "provider_unavailable".to_string(),
        title: "Synthetic market-data provider unavailable".to_string(),
        detail: "Simulated quote feed timeout; no synthetic figures were fabricated. Retry filing once the feed recovers."
            .to_string(),
        retryable: true,
        ledger_entry: ProvenanceLedgerEntry {
            entry_id: "prov_finnhub_timeout".to_string(),
            tag: "FINNHUB".to_string(),
            text: "quote feed unavailable · retry required".to_string(),
            status: ProvenanceStatus::Flag,
            recorded_at: Some("2026-12-22T21:59:00Z".to_string()),
            evidence_ids: vec!["evd_finnhub_quote".to_string()],
        },
    }
}
