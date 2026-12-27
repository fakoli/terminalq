//! Deterministic 3×3 Night Wire scenario matrix, horizon/coverage framing,
//! linked VIGIL dissent, structured `SourceRef` provenance, and honest unmatched-prompt
//! scope fallback (PRD R004–R007 / D001–D003 / D005 / D007–D008).

use std::collections::{BTreeMap, HashSet};
use std::str::FromStr;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::cap_policy::{CapEvaluation, RiskBand, apply_cap_policy};
use crate::drift::{
    Coverage, Horizon, MandateConfig, MegacapCluster, PortfolioDrift, TargetMix,
    compute_demo_megacap_cluster, compute_portfolio_drift,
};
use crate::ledger::{
    ProvenanceLedger, ProvenanceLedgerEntry, build_provenance_ledger, coverage_ledger_note,
};
use crate::preset::{
    NightWireAgent, ParticipantActivityStatus, ScenarioStarter, SpecialistRemit,
    night_wire_specialist_remits, night_wire_starters, validate_activity_len,
};
use crate::valuation::{
    ValuedPortfolio, format_signed_pts, format_tenths_pct, format_unsigned_pts, format_usd_cents,
    value_demo_book,
};
use crate::{FinanceError, MINUS_SIGN};

const SCENARIOS_MATRIX_JSON: &str = include_str!("fixtures/scenarios_matrix.json");

static PARSED_MATRIX: OnceLock<Result<RawScenariosMatrix, String>> = OnceLock::new();

/// Authoritative starter scenario identifiers for Night Wire synthetic mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ScenarioId {
    #[serde(rename = "str_aapl_earnings")]
    AaplEarnings,
    #[serde(rename = "str_portfolio_drift")]
    PortfolioDrift,
    #[serde(rename = "str_nvda_print")]
    NvdaPrint,
}

impl ScenarioId {
    /// All three authored Night Wire synthetic scenarios in canonical starter order.
    pub const ALL: [Self; 3] = [Self::AaplEarnings, Self::PortfolioDrift, Self::NvdaPrint];

    /// Canonical `starter_id` matching `contracts/openapi.yaml` `Identifier` pattern.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AaplEarnings => "str_aapl_earnings",
            Self::PortfolioDrift => "str_portfolio_drift",
            Self::NvdaPrint => "str_nvda_print",
        }
    }

    /// Short human label displayed on scenario chips.
    pub const fn label(self) -> &'static str {
        match self {
            Self::AaplEarnings => "AAPL · earnings",
            Self::PortfolioDrift => "Portfolio drift",
            Self::NvdaPrint => "NVDA · the print",
        }
    }

    /// Canonical starter prompt text.
    pub const fn prompt(self) -> &'static str {
        match self {
            Self::AaplEarnings => "How exposed am I to AAPL into the earnings print?",
            Self::PortfolioDrift => "Where has the book drifted from the mandate?",
            Self::NvdaPrint => "How exposed am I to NVDA into the print?",
        }
    }
}

impl FromStr for ScenarioId {
    type Err = FinanceError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "str_aapl_earnings" => Ok(Self::AaplEarnings),
            "str_portfolio_drift" => Ok(Self::PortfolioDrift),
            "str_nvda_print" => Ok(Self::NvdaPrint),
            _ => Err(FinanceError::UnknownScenario(s.to_string())),
        }
    }
}

/// Frozen `EvidenceItem.source_kind` vocabulary from `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSourceKind {
    Filing,
    MarketData,
    Portfolio,
    Calculation,
    Document,
}

/// Structured provenance reference linking claims on ledes and dispatches to verifiable evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRef {
    pub evidence_id: String,
    pub source_kind: EvidenceSourceKind,
    pub label: String,
    pub title: String,
    pub locator: String,
    pub detail: String,
    pub observation_time: String,
}

/// Frozen `Contribution.stance` vocabulary for specialist dispatches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DispatchStance {
    Supports,
    Challenges,
    Neutral,
}

/// Frozen `DissentItem.label` vocabulary from `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DissentLabel {
    Challenge,
    Objection,
}

/// Server-authored three-column Night Wire verdict strip (`VerdictArtifact` fields).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerdictStrip {
    pub verdict: String,
    pub verdict_code: String,
    pub confidence_label: String,
    pub stance_label: String,
    pub move_summary: String,
    pub window_label: String,
    pub foot_note: String,
}

/// Explicit `VIGIL` dissent linked directly to its corresponding dispatch and evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkedDissent {
    pub dissent_id: String,
    pub dispatch_id: String,
    pub agent: NightWireAgent,
    pub principal_id: String,
    pub label: DissentLabel,
    pub position: String,
    pub rationale: String,
    pub summary_line: String,
    pub evidence_ids: Vec<String>,
}

/// Synthesized `ATLAS` lede card payload with verdict strip, linked dissent, and provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedLede {
    pub author: NightWireAgent,
    pub principal_id: String,
    pub filed_at: String,
    pub headline: String,
    pub body: String,
    pub horizon_framing: String,
    pub coverage_framing: String,
    pub verdict: VerdictStrip,
    pub dissent: LinkedDissent,
    pub sources: Vec<SourceRef>,
}

/// Attributed specialist dispatch filed onto the Night Wire rail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedDispatch {
    pub dispatch_id: String,
    pub agent: NightWireAgent,
    pub principal_id: String,
    pub callsign: String,
    pub mark: String,
    pub specialty: String,
    pub filed_at: String,
    pub latency_ms: u64,
    pub latency_display: String,
    pub stance: DispatchStance,
    pub dissent: bool,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub query: Option<String>,
    pub sources: Vec<SourceRef>,
}

/// Live participant activity update produced for a resolved scenario.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParticipantActivity {
    pub agent: NightWireAgent,
    pub principal_id: String,
    pub activity: String,
    pub activity_status: ParticipantActivityStatus,
}

/// Complete deterministic resolution of one `(ScenarioId, MandateConfig)` cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedScenario {
    pub scenario_id: ScenarioId,
    pub starter_id: String,
    pub label: String,
    pub slot: String,
    pub prompt: String,
    pub filed_at: String,
    pub convened_ms: u64,
    pub mandate: MandateConfig,
    pub mandate_summary: String,
    pub portfolio: ValuedPortfolio,
    pub cap_evaluation: CapEvaluation,
    pub drift: PortfolioDrift,
    pub megacap_cluster: MegacapCluster,
    pub lede: ResolvedLede,
    pub dispatches: Vec<ResolvedDispatch>,
    pub ledger: ProvenanceLedger,
    pub participant_activities: Vec<ParticipantActivity>,
}

impl ResolvedScenario {
    /// Returns the explicit dissenting dispatch linked from `self.lede.dissent`.
    pub fn dissenting_dispatch(&self) -> Option<&ResolvedDispatch> {
        self.dispatches
            .iter()
            .find(|d| d.dispatch_id == self.lede.dissent.dispatch_id)
    }

    /// Collects deduplicated structured evidence across the lede and all five dispatches.
    pub fn all_sources(&self) -> Vec<SourceRef> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for src in self
            .lede
            .sources
            .iter()
            .chain(self.dispatches.iter().flat_map(|d| d.sources.iter()))
        {
            if seen.insert(src.evidence_id.clone()) {
                out.push(src.clone());
            }
        }
        out
    }
}

/// Honest scope-sheet fallback returned for unmatched free-form prompts in synthetic mode
/// (PRD R007 / D007).
///
/// Honors frozen `SubmissionResult` `status: "unsupported"` invariants:
/// `lede` is `None`, `dispatches` is empty (`[]`), `artifact_ids` is empty (`[]`),
/// and `scope_explanation` is non-empty without fabricated market claims.
///
/// When wrapped in `PromptResolution::Unsupported`, serde's `#[serde(tag = "status")]`
/// emits the single `"status": "unsupported"` discriminator without duplicating keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeFallback {
    pub prompt: String,
    pub lede: Option<String>,
    pub dispatches: Vec<ResolvedDispatch>,
    pub artifact_ids: Vec<String>,
    pub scope_explanation: String,
    pub available_scenarios: Vec<ScenarioStarter>,
    pub specialist_remits: Vec<SpecialistRemit>,
}

impl ScopeFallback {
    /// Frozen `SubmissionResult.status` string for unmatched synthetic prompts.
    pub const fn status(&self) -> &'static str {
        "unsupported"
    }
}

/// Outcome of routing an arbitrary user prompt or explicit `starter_id` in synthetic mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum PromptResolution {
    Filed(Box<ResolvedScenario>),
    Unsupported(Box<ScopeFallback>),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScenariosMatrix {
    schema_version: u32,
    horizon_framing: BTreeMap<String, String>,
    coverage_framing: BTreeMap<String, String>,
    scenarios: Vec<RawScenarioDefinition>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScenarioDefinition {
    scenario_id: ScenarioId,
    label: String,
    slot: String,
    prompt: String,
    filed_at: String,
    convened_ms: u64,
    source_count: u32,
    lede_sources: Vec<SourceRef>,
    base_ledger_entries: Vec<ProvenanceLedgerEntry>,
    bands: BTreeMap<String, RawBandCell>,
    activities: BTreeMap<String, String>,
    dispatches: Vec<RawDispatchTemplate>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBandCell {
    headline: String,
    body: String,
    verdict_code: String,
    stance_label: String,
    move_summary: String,
    window_label: String,
    confidence_label: String,
    foot_note: String,
    vigil_activity: String,
    dissent_position: String,
    dissent_rationale: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDispatchTemplate {
    dispatch_id: String,
    agent: NightWireAgent,
    filed_at: String,
    latency_ms: u64,
    latency_display: String,
    stance: DispatchStance,
    dissent: bool,
    title: String,
    summary: String,
    body: String,
    query: Option<String>,
    sources: Vec<SourceRef>,
}

fn load_matrix() -> Result<&'static RawScenariosMatrix, FinanceError> {
    let parsed = PARSED_MATRIX.get_or_init(|| {
        serde_json::from_str::<RawScenariosMatrix>(SCENARIOS_MATRIX_JSON)
            .map_err(|err| err.to_string())
    });
    match parsed {
        Ok(matrix) => {
            if matrix.schema_version != 1 {
                return Err(FinanceError::FixtureIntegrity {
                    detail: format!(
                        "unsupported scenarios_matrix schema_version {}",
                        matrix.schema_version
                    ),
                });
            }
            Ok(matrix)
        }
        Err(msg) => Err(FinanceError::FixtureIntegrity {
            detail: format!("failed to parse scenarios_matrix.json: {msg}"),
        }),
    }
}

/// Resolves one cell of the 3×3 Night Wire scenario matrix under the given `MandateConfig`.
///
/// All portfolio values, weights, single-name cap overages, `$50`-rounded trim/rebalance moves,
/// asset-mix drift, megacap cluster sums, and secondary cap breaches are computed live from
/// `T602` (`value_demo_book`, `apply_cap_policy`, `compute_portfolio_drift`,
/// `compute_demo_megacap_cluster`).
pub fn resolve_scenario(
    scenario_id: ScenarioId,
    mandate: MandateConfig,
) -> Result<ResolvedScenario, FinanceError> {
    let matrix = load_matrix()?;
    let raw = matrix
        .scenarios
        .iter()
        .find(|s| s.scenario_id == scenario_id)
        .ok_or_else(|| FinanceError::UnknownScenario(scenario_id.as_str().to_string()))?;

    let band_key = mandate.risk_band.value();
    let band = raw
        .bands
        .get(band_key)
        .ok_or_else(|| FinanceError::FixtureIntegrity {
            detail: format!(
                "missing risk band '{band_key}' for scenario '{}'",
                scenario_id.as_str()
            ),
        })?;

    let mut portfolio = value_demo_book();
    let cap_evaluation = apply_cap_policy(&mut portfolio, mandate.risk_band)?;
    let drift = compute_portfolio_drift(&portfolio, TargetMix::demo_default())?;
    let megacap_cluster = compute_demo_megacap_cluster(&portfolio);

    let aapl = portfolio
        .holding("AAPL")
        .ok_or_else(|| FinanceError::FixtureIntegrity {
            detail: "demo book missing AAPL".to_string(),
        })?;
    let msft = portfolio
        .holding("MSFT")
        .ok_or_else(|| FinanceError::FixtureIntegrity {
            detail: "demo book missing MSFT".to_string(),
        })?;
    let nvda = portfolio
        .holding("NVDA")
        .ok_or_else(|| FinanceError::FixtureIntegrity {
            detail: "demo book missing NVDA".to_string(),
        })?;
    let vti = portfolio
        .holding("VTI")
        .ok_or_else(|| FinanceError::FixtureIntegrity {
            detail: "demo book missing VTI".to_string(),
        })?;
    let vxus = portfolio
        .holding("VXUS")
        .ok_or_else(|| FinanceError::FixtureIntegrity {
            detail: "demo book missing VXUS".to_string(),
        })?;
    let bnd = portfolio
        .holding("BND")
        .ok_or_else(|| FinanceError::FixtureIntegrity {
            detail: "demo book missing BND".to_string(),
        })?;
    let cash = portfolio
        .holding("CASH")
        .ok_or_else(|| FinanceError::FixtureIntegrity {
            detail: "demo book missing CASH".to_string(),
        })?;

    let primary_breach =
        cap_evaluation
            .primary_breach
            .as_ref()
            .ok_or_else(|| FinanceError::FixtureIntegrity {
                detail: "demo book must report AAPL cap evaluation across all v1 bands".to_string(),
            })?;

    let secondary_breach_clause = if cap_evaluation.secondary_breaches.is_empty() {
        String::new()
    } else {
        let items: Vec<String> = cap_evaluation
            .secondary_breaches
            .iter()
            .map(|b| {
                format!(
                    "{} ({}, {} over {}% cap, {})",
                    b.symbol,
                    format_tenths_pct(b.weight_tenths_pct),
                    format_unsigned_pts(b.over_tenths_pct),
                    b.cap_pct,
                    b.approx_trim_display
                )
            })
            .collect();
        format!(
            "Secondary single-name cap breach logged in ledger: {}. ",
            items.join("; ")
        )
    };

    let neg_drift_pts = format!(
        "{MINUS_SIGN}{}",
        format_unsigned_pts(drift.equity_drift_tenths_pct)
    );
    let mandate_summary = mandate.summary();

    let mut vars: BTreeMap<&str, String> = BTreeMap::new();
    vars.insert("cap_pct", mandate.cap_pct().to_string());
    vars.insert("risk_band", mandate.risk_band.value().to_string());
    vars.insert("risk_label", mandate.risk_band.label().to_string());
    vars.insert("horizon_short", mandate.horizon.short().to_string());
    vars.insert("horizon_label", mandate.horizon.label().to_string());
    vars.insert("coverage_short", mandate.coverage.short().to_string());
    vars.insert("coverage_label", mandate.coverage.label().to_string());
    vars.insert("mandate_summary", mandate_summary.clone());
    vars.insert("total_value_display", portfolio.total_value_display.clone());
    vars.insert("aapl_weight", aapl.weight_display.clone());
    vars.insert("aapl_value", aapl.market_value_display.clone());
    vars.insert("msft_weight", msft.weight_display.clone());
    vars.insert("nvda_weight", nvda.weight_display.clone());
    vars.insert("nvda_value", nvda.market_value_display.clone());
    vars.insert("vti_weight", vti.weight_display.clone());
    vars.insert("vxus_weight", vxus.weight_display.clone());
    vars.insert("bnd_weight", bnd.weight_display.clone());
    vars.insert("bnd_value", bnd.market_value_display.clone());
    vars.insert("cash_weight", cash.weight_display.clone());
    vars.insert(
        "over_pts",
        format_unsigned_pts(primary_breach.over_tenths_pct),
    );
    vars.insert("signed_over_pts", primary_breach.over_pts_display.clone());
    vars.insert("approx_trim", primary_breach.approx_trim_display.clone());
    vars.insert(
        "trim_move_summary",
        primary_breach.trim_move_summary.clone(),
    );
    vars.insert("equity_pct", format_tenths_pct(drift.equity_tenths_pct));
    vars.insert("equity_value", format_usd_cents(drift.equity_value_cents));
    vars.insert("target_equity_pct", drift.target_mix.equity_pct.to_string());
    vars.insert(
        "drift_pts",
        format_unsigned_pts(drift.equity_drift_tenths_pct),
    );
    vars.insert("signed_drift_pts", drift.equity_drift_display.clone());
    vars.insert("neg_drift_pts", neg_drift_pts);
    vars.insert("approx_transfer", drift.approx_transfer_display.clone());
    vars.insert("target_mix_display", drift.target_mix_display.clone());
    vars.insert(
        "megacap_breakdown",
        megacap_cluster.breakdown_display.clone(),
    );
    vars.insert(
        "megacap_total_pct",
        format_tenths_pct(megacap_cluster.total_weight_tenths_pct),
    );
    vars.insert("secondary_breach_clause", secondary_breach_clause);

    let raw_horizon_note = matrix
        .horizon_framing
        .get(mandate.horizon.value())
        .ok_or_else(|| FinanceError::FixtureIntegrity {
            detail: format!("missing horizon framing '{}'", mandate.horizon.value()),
        })?;
    let raw_coverage_note = matrix
        .coverage_framing
        .get(mandate.coverage.value())
        .ok_or_else(|| FinanceError::FixtureIntegrity {
            detail: format!("missing coverage framing '{}'", mandate.coverage.value()),
        })?;

    let horizon_framing = render_template(raw_horizon_note, &vars)?;
    let coverage_framing = render_template(raw_coverage_note, &vars)?;
    vars.insert("horizon_note", horizon_framing.clone());
    vars.insert("coverage_note", coverage_framing.clone());

    // Build ledger first so `conflict_count` is exact and available to LEDGER's dispatch text/query.
    let rendered_base_ledger: Vec<ProvenanceLedgerEntry> = raw
        .base_ledger_entries
        .iter()
        .map(|entry| {
            Ok(ProvenanceLedgerEntry {
                entry_id: entry.entry_id.clone(),
                tag: entry.tag.clone(),
                text: render_template(&entry.text, &vars)?,
                status: entry.status,
                recorded_at: entry.recorded_at.clone(),
                evidence_ids: entry.evidence_ids.clone(),
            })
        })
        .collect::<Result<Vec<_>, FinanceError>>()?;

    let ledger = build_provenance_ledger(
        rendered_base_ledger,
        Some(&cap_evaluation),
        &raw.filed_at,
        raw.source_count,
        coverage_ledger_note(mandate.coverage),
    )?;
    vars.insert("conflict_count", ledger.conflict_count.to_string());
    let conflict_label = if ledger.conflict_count == 1 {
        "1 conflict".to_string()
    } else {
        format!("{} conflicts", ledger.conflict_count)
    };
    vars.insert("conflict_label", conflict_label);

    let mut dispatches = Vec::with_capacity(raw.dispatches.len());
    for raw_disp in &raw.dispatches {
        let sources = render_sources(&raw_disp.sources, &vars)?;
        if sources.is_empty() {
            return Err(FinanceError::FixtureIntegrity {
                detail: format!("dispatch '{}' has empty sources", raw_disp.dispatch_id),
            });
        }
        let query = match &raw_disp.query {
            Some(q) => Some(render_template(q, &vars)?),
            None => None,
        };
        dispatches.push(ResolvedDispatch {
            dispatch_id: raw_disp.dispatch_id.clone(),
            agent: raw_disp.agent,
            principal_id: raw_disp.agent.principal_id().to_string(),
            callsign: raw_disp.agent.callsign().to_string(),
            mark: raw_disp.agent.mark().to_string(),
            specialty: raw_disp.agent.specialty().to_string(),
            filed_at: raw_disp.filed_at.clone(),
            latency_ms: raw_disp.latency_ms,
            latency_display: raw_disp.latency_display.clone(),
            stance: raw_disp.stance,
            dissent: raw_disp.dissent,
            title: render_template(&raw_disp.title, &vars)?,
            summary: render_template(&raw_disp.summary, &vars)?,
            body: render_template(&raw_disp.body, &vars)?,
            query,
            sources,
        });
    }

    if dispatches.len() != NightWireAgent::ALL.len() {
        return Err(FinanceError::FixtureIntegrity {
            detail: format!(
                "scenario '{}' expected {} dispatches, found {}",
                scenario_id.as_str(),
                NightWireAgent::ALL.len(),
                dispatches.len()
            ),
        });
    }

    let vigil_dispatch = dispatches
        .iter()
        .find(|d| d.agent == NightWireAgent::Vigil && d.dissent)
        .ok_or_else(|| FinanceError::FixtureIntegrity {
            detail: format!(
                "scenario '{}' missing dissenting VIGIL dispatch",
                scenario_id.as_str()
            ),
        })?;

    let lede_sources = render_sources(&raw.lede_sources, &vars)?;
    if lede_sources.is_empty() {
        return Err(FinanceError::FixtureIntegrity {
            detail: format!("scenario '{}' has empty lede sources", scenario_id.as_str()),
        });
    }

    let stance_label = render_template(&band.stance_label, &vars)?;
    let move_summary = render_template(&band.move_summary, &vars)?;
    let window_label = render_template(&band.window_label, &vars)?;
    let foot_note = render_template(&band.foot_note, &vars)?;
    let verdict_line = format!("{stance_label} — {move_summary} {window_label}.");

    let dissent_position = render_template(&band.dissent_position, &vars)?;
    let dissent_rationale = render_template(&band.dissent_rationale, &vars)?;
    let dissent_evidence_ids: Vec<String> = vigil_dispatch
        .sources
        .iter()
        .map(|s| s.evidence_id.clone())
        .collect();
    let dissent_id = match scenario_id {
        ScenarioId::AaplEarnings => "dis_aapl_vigil",
        ScenarioId::PortfolioDrift => "dis_drift_vigil",
        ScenarioId::NvdaPrint => "dis_nvda_vigil",
    };

    let dissent = LinkedDissent {
        dissent_id: dissent_id.to_string(),
        dispatch_id: vigil_dispatch.dispatch_id.clone(),
        agent: NightWireAgent::Vigil,
        principal_id: NightWireAgent::Vigil.principal_id().to_string(),
        label: DissentLabel::Objection,
        position: dissent_position.clone(),
        rationale: dissent_rationale.clone(),
        summary_line: format!("VIGIL dissents — {dissent_position} {dissent_rationale}"),
        evidence_ids: dissent_evidence_ids,
    };

    let lede = ResolvedLede {
        author: NightWireAgent::Atlas,
        principal_id: NightWireAgent::Atlas.principal_id().to_string(),
        filed_at: raw.filed_at.clone(),
        headline: render_template(&band.headline, &vars)?,
        body: render_template(&band.body, &vars)?,
        horizon_framing,
        coverage_framing,
        verdict: VerdictStrip {
            verdict: verdict_line,
            verdict_code: band.verdict_code.clone(),
            confidence_label: band.confidence_label.clone(),
            stance_label,
            move_summary,
            window_label,
            foot_note,
        },
        dissent,
        sources: lede_sources,
    };

    let mut participant_activities = Vec::with_capacity(NightWireAgent::ALL.len());
    for agent in NightWireAgent::ALL {
        let (raw_act, status) = if agent == NightWireAgent::Vigil {
            (
                band.vigil_activity.as_str(),
                ParticipantActivityStatus::Dissent,
            )
        } else {
            let act = raw
                .activities
                .get(agent.callsign())
                .map(String::as_str)
                .unwrap_or_else(|| agent.default_activity());
            (act, ParticipantActivityStatus::Ready)
        };
        let activity = render_template(raw_act, &vars)?;
        validate_activity_len(agent, &activity)?;
        participant_activities.push(ParticipantActivity {
            agent,
            principal_id: agent.principal_id().to_string(),
            activity,
            activity_status: status,
        });
    }

    let resolved = ResolvedScenario {
        scenario_id,
        starter_id: scenario_id.as_str().to_string(),
        label: raw.label.clone(),
        slot: raw.slot.clone(),
        prompt: raw.prompt.clone(),
        filed_at: raw.filed_at.clone(),
        convened_ms: raw.convened_ms,
        mandate,
        mandate_summary,
        portfolio,
        cap_evaluation,
        drift,
        megacap_cluster,
        lede,
        dispatches,
        ledger,
        participant_activities,
    };

    // Enforce referential integrity & metadata consistency:
    // 1. Repeated `evidence_id` entries across lede/dispatches must share identical
    //    `source_kind` and `locator` so `all_sources()` deduplication never drops distinct provenance.
    // 2. Every `evidence_id` referenced by dissent or ledger rows must exist in the catalog.
    let mut known_evidence: BTreeMap<&str, (EvidenceSourceKind, &str)> = BTreeMap::new();
    for src in resolved
        .lede
        .sources
        .iter()
        .chain(resolved.dispatches.iter().flat_map(|d| d.sources.iter()))
    {
        if let Some((prev_kind, prev_locator)) = known_evidence.insert(
            src.evidence_id.as_str(),
            (src.source_kind, src.locator.as_str()),
        ) {
            if prev_kind != src.source_kind || prev_locator != src.locator.as_str() {
                return Err(FinanceError::FixtureIntegrity {
                    detail: format!(
                        "conflicting provenance metadata for duplicate evidence_id '{}' in scenario '{}'",
                        src.evidence_id,
                        scenario_id.as_str()
                    ),
                });
            }
        }
    }
    for ev_id in &resolved.lede.dissent.evidence_ids {
        if !known_evidence.contains_key(ev_id.as_str()) {
            return Err(FinanceError::FixtureIntegrity {
                detail: format!(
                    "dissent references unknown evidence_id '{ev_id}' in scenario '{}'",
                    scenario_id.as_str()
                ),
            });
        }
    }
    for row in &resolved.ledger.provenance_entries {
        for ev_id in &row.evidence_ids {
            if !known_evidence.contains_key(ev_id.as_str()) {
                return Err(FinanceError::FixtureIntegrity {
                    detail: format!(
                        "ledger entry '{}' references unknown evidence_id '{ev_id}' in scenario '{}'",
                        row.entry_id,
                        scenario_id.as_str()
                    ),
                });
            }
        }
    }

    Ok(resolved)
}

/// Resolves all nine `(ScenarioId × RiskBand)` cells for a given horizon and coverage.
pub fn resolve_all_nine_cells(
    horizon: Horizon,
    coverage: Coverage,
) -> Result<Vec<ResolvedScenario>, FinanceError> {
    let mut cells = Vec::with_capacity(ScenarioId::ALL.len() * RiskBand::ALL.len());
    for scenario_id in ScenarioId::ALL {
        for risk_band in RiskBand::ALL {
            let mandate = MandateConfig::new(risk_band, horizon, coverage);
            cells.push(resolve_scenario(scenario_id, mandate)?);
        }
    }
    Ok(cells)
}

/// Deterministically matches a free-form synthetic prompt to one of the three authored scenarios.
///
/// Returns `None` for unmatched or ambiguous multi-scenario prompts so the desk responds
/// with an honest `ScopeFallback` instead of fabricating analysis.
pub fn match_synthetic_prompt(prompt: &str) -> Option<ScenarioId> {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lowered = trimmed.to_ascii_lowercase();

    // Exact starter prompt match takes precedence.
    for scenario_id in ScenarioId::ALL {
        if lowered == scenario_id.prompt().to_ascii_lowercase() {
            return Some(scenario_id);
        }
    }

    let words: HashSet<&str> = lowered
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();

    const UNAUTHORED_SECURITIES: &[&str] = &[
        "msft",
        "microsoft",
        "vti",
        "vxus",
        "bnd",
        "cash",
        "tsla",
        "tesla",
        "amzn",
        "amazon",
        "goog",
        "googl",
        "google",
        "alphabet",
        "meta",
        "spy",
        "qqq",
        "amd",
        "intc",
        "intel",
        "nflx",
        "netflix",
        "btc",
        "bitcoin",
        "eth",
        "ethereum",
    ];
    let unauthored_hit = UNAUTHORED_SECURITIES.iter().any(|tok| words.contains(tok));
    let comparison_hit =
        words.contains("compare") || words.contains("versus") || words.contains("vs");

    let aapl_hit = words.contains("aapl") || words.contains("apple");
    let nvda_hit = words.contains("nvda") || words.contains("nvidia");
    let drift_hit = words.contains("drift")
        || words.contains("drifted")
        || words.contains("rebalance")
        || words.contains("rebalancing")
        || lowered.contains("target mix")
        || (words.contains("allocation") && words.contains("mandate"));

    if unauthored_hit || ((aapl_hit || nvda_hit) && comparison_hit) {
        return None;
    }

    match (aapl_hit, drift_hit, nvda_hit) {
        (true, false, false) => Some(ScenarioId::AaplEarnings),
        (false, true, false) => Some(ScenarioId::PortfolioDrift),
        (false, false, true) => Some(ScenarioId::NvdaPrint),
        _ => None,
    }
}

/// Builds an honest unmatched-prompt scope explanation naming all three authored scenarios
/// and all five specialist remits without fabricating any market claims (PRD R007 / D007).
pub fn build_scope_fallback(prompt: &str, mandate: MandateConfig) -> ScopeFallback {
    let starters = night_wire_starters();
    let remits = night_wire_specialist_remits();

    let scenario_list = starters
        .iter()
        .map(|s| format!("{} ({}): \"{}\"", s.label, s.starter_id, s.prompt))
        .collect::<Vec<_>>()
        .join("; ");

    let remit_list = remits
        .iter()
        .map(|r| {
            format!(
                "{} ({}, {}): {}",
                r.callsign, r.specialty, r.handle, r.remit
            )
        })
        .collect::<Vec<_>>()
        .join("; ");

    let scope_explanation = format!(
        "Synthetic Night Wire mode does not fabricate market analysis for unmatched prompts. \
         Authored scenarios available under the active mandate ({}) are: {}. \
         Five Night Wire specialist remits: {}.",
        mandate.summary(),
        scenario_list,
        remit_list
    );

    ScopeFallback {
        prompt: prompt.trim().to_string(),
        lede: None,
        dispatches: Vec::new(),
        artifact_ids: Vec::new(),
        scope_explanation,
        available_scenarios: starters,
        specialist_remits: remits,
    }
}

/// Resolves either an explicit `starter_id` or a free-form synthetic prompt under `mandate`.
///
/// - When `starter_id` is `Some(id)`: validates `id` strictly (unknown ID fails closed with
///   `FinanceError::UnknownScenario`) and returns `PromptResolution::Filed`.
/// - When `starter_id` is `None`: routes via `match_synthetic_prompt`; unmatched prompts
///   return `PromptResolution::Unsupported(ScopeFallback)` with `lede: None`, `dispatches: []`,
///   and `artifact_ids: []`.
pub fn resolve_prompt(
    starter_id: Option<&str>,
    prompt: &str,
    mandate: MandateConfig,
) -> Result<PromptResolution, FinanceError> {
    if let Some(id) = starter_id {
        let scenario_id = ScenarioId::from_str(id)?;
        return Ok(PromptResolution::Filed(Box::new(resolve_scenario(
            scenario_id,
            mandate,
        )?)));
    }

    match match_synthetic_prompt(prompt) {
        Some(scenario_id) => Ok(PromptResolution::Filed(Box::new(resolve_scenario(
            scenario_id,
            mandate,
        )?))),
        None => Ok(PromptResolution::Unsupported(Box::new(
            build_scope_fallback(prompt, mandate),
        ))),
    }
}

fn render_sources(
    sources: &[SourceRef],
    vars: &BTreeMap<&str, String>,
) -> Result<Vec<SourceRef>, FinanceError> {
    sources
        .iter()
        .map(|src| {
            Ok(SourceRef {
                evidence_id: src.evidence_id.clone(),
                source_kind: src.source_kind,
                label: render_template(&src.label, vars)?,
                title: render_template(&src.title, vars)?,
                locator: src.locator.clone(),
                detail: render_template(&src.detail, vars)?,
                observation_time: src.observation_time.clone(),
            })
        })
        .collect()
}

fn render_template(template: &str, vars: &BTreeMap<&str, String>) -> Result<String, FinanceError> {
    let mut rendered = template.to_string();
    for (key, value) in vars {
        let needle = format!("{{{{{key}}}}}");
        if rendered.contains(&needle) {
            rendered = rendered.replace(&needle, value);
        }
    }
    if rendered.contains("{{") || rendered.contains("}}") {
        return Err(FinanceError::FixtureIntegrity {
            detail: format!("unrendered template placeholder in '{rendered}'"),
        });
    }
    Ok(rendered)
}

// ============================================================================
// Row-aligned mandate re-brief comparison (`RebriefComparisonSummary`, R006)
// ============================================================================

/// Maximum character length for `RebriefDeltaRow.field_label` (`contracts/openapi.yaml`).
pub const MAX_REBRIEF_DELTA_LABEL_CHARS: usize = 64;

/// Maximum character length for `RebriefDeltaRow.previous_value` and `current_value`.
pub const MAX_REBRIEF_DELTA_VALUE_CHARS: usize = 400;

/// Maximum character length for `RebriefDeltaRow.delta_badge`.
pub const MAX_REBRIEF_DELTA_BADGE_CHARS: usize = 32;

const MAX_CONTRACT_IDENTIFIER_BYTES: usize = 128;

/// Closed `RebriefDeltaRow.field_key` vocabulary from `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RebriefDeltaFieldKey {
    Mandate,
    Stance,
    Move,
    Window,
    CapBreach,
    Dissent,
}

impl RebriefDeltaFieldKey {
    /// Canonical row order rendered in inline re-brief comparison tables.
    pub const ALL: [Self; 6] = [
        Self::Mandate,
        Self::Stance,
        Self::Move,
        Self::Window,
        Self::CapBreach,
        Self::Dissent,
    ];

    /// Wire string matching `components.schemas.RebriefDeltaRow.properties.field_key`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mandate => "mandate",
            Self::Stance => "stance",
            Self::Move => "move",
            Self::Window => "window",
            Self::CapBreach => "cap_breach",
            Self::Dissent => "dissent",
        }
    }

    /// Human-readable row label bounded well within `MAX_REBRIEF_DELTA_LABEL_CHARS`.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Mandate => "Mandate",
            Self::Stance => "Stance",
            Self::Move => "Move",
            Self::Window => "Window",
            Self::CapBreach => "Cap breach",
            Self::Dissent => "Dissent",
        }
    }
}

/// One row in a side-by-side mandate re-brief comparison table matching
/// `components.schemas.RebriefDeltaRow` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebriefDeltaRow {
    pub field_key: RebriefDeltaFieldKey,
    pub field_label: String,
    pub previous_value: String,
    pub current_value: String,
    pub changed: bool,
    pub delta_badge: Option<String>,
}

/// Server-computed non-destructive `v(N-1) -> vN` mandate re-brief delta matching
/// `components.schemas.RebriefComparisonSummary` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebriefComparisonSummary {
    pub comparison_id: String,
    pub room_id: String,
    pub previous_briefing_artifact_id: String,
    pub current_briefing_artifact_id: String,
    pub previous_version: u64,
    pub current_version: u64,
    pub mandate_artifact_id: String,
    pub rows: Vec<RebriefDeltaRow>,
    pub created_at: String,
}

impl RebriefComparisonSummary {
    /// Looks up a delta row by its closed `field_key`.
    pub fn row(&self, field_key: RebriefDeltaFieldKey) -> Option<&RebriefDeltaRow> {
        self.rows.iter().find(|row| row.field_key == field_key)
    }

    /// Returns all `field_key` entries whose value changed between `v(N-1)` and `vN`.
    pub fn changed_field_keys(&self) -> Vec<RebriefDeltaFieldKey> {
        self.rows
            .iter()
            .filter(|row| row.changed)
            .map(|row| row.field_key)
            .collect()
    }

    /// True when at least one row changed between `v(N-1)` and `vN`.
    pub fn has_changes(&self) -> bool {
        self.rows.iter().any(|row| row.changed)
    }
}

/// Normalized per-briefing fields compared across `v(N-1) -> vN` re-briefings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebriefBriefingFields {
    pub mandate_summary: String,
    pub risk_band: Option<RiskBand>,
    pub stance_label: String,
    pub move_summary: String,
    pub window_label: String,
    pub cap_breach_summary: String,
    pub cap_over_tenths_pct: Option<i64>,
    pub dissent_summary: String,
}

impl RebriefBriefingFields {
    /// Extracts normalized comparison fields from a deterministic [`ResolvedScenario`].
    pub fn from_resolved_scenario(scenario: &ResolvedScenario) -> Self {
        let cap_breach_summary = scenario
            .cap_evaluation
            .book_cap_status
            .as_ref()
            .map(|status| status.text.clone())
            .unwrap_or_else(|| "Within cap".to_string());
        let cap_over_tenths_pct = scenario
            .cap_evaluation
            .primary_breach
            .as_ref()
            .map(|breach| breach.over_tenths_pct);
        Self {
            mandate_summary: scenario.mandate_summary.clone(),
            risk_band: Some(scenario.mandate.risk_band),
            stance_label: scenario.lede.verdict.stance_label.clone(),
            move_summary: scenario.lede.verdict.move_summary.clone(),
            window_label: scenario.lede.verdict.window_label.clone(),
            cap_breach_summary,
            cap_over_tenths_pct,
            dissent_summary: scenario.lede.dissent.summary_line.clone(),
        }
    }
}

/// Identifying metadata for computing a [`RebriefComparisonSummary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RebriefComparisonMetadata<'a> {
    pub comparison_id: Option<&'a str>,
    pub room_id: &'a str,
    pub previous_briefing_artifact_id: &'a str,
    pub current_briefing_artifact_id: &'a str,
    pub previous_version: u64,
    pub current_version: u64,
    pub mandate_artifact_id: &'a str,
    pub created_at: &'a str,
}

/// Computes a deterministic, row-aligned [`RebriefComparisonSummary`] (`v(N-1) -> vN`)
/// conforming to `contracts/openapi.yaml` without mutating either input briefing.
pub fn compute_rebrief_comparison_summary(
    meta: &RebriefComparisonMetadata<'_>,
    previous: &RebriefBriefingFields,
    current: &RebriefBriefingFields,
) -> Result<RebriefComparisonSummary, FinanceError> {
    validate_contract_identifier("room_id", meta.room_id)?;
    validate_contract_identifier(
        "previous_briefing_artifact_id",
        meta.previous_briefing_artifact_id,
    )?;
    validate_contract_identifier(
        "current_briefing_artifact_id",
        meta.current_briefing_artifact_id,
    )?;
    validate_contract_identifier("mandate_artifact_id", meta.mandate_artifact_id)?;
    if meta.previous_briefing_artifact_id == meta.current_briefing_artifact_id {
        return Err(FinanceError::FixtureIntegrity {
            detail: "previous_briefing_artifact_id and current_briefing_artifact_id must differ"
                .to_string(),
        });
    }
    if meta.previous_version < 1 {
        return Err(FinanceError::FixtureIntegrity {
            detail: "previous_version must be at least 1".to_string(),
        });
    }
    if meta.current_version < 2 || meta.current_version <= meta.previous_version {
        return Err(FinanceError::FixtureIntegrity {
            detail: format!(
                "current_version ({}) must be >= 2 and greater than previous_version ({})",
                meta.current_version, meta.previous_version
            ),
        });
    }
    if !is_utc_timestamp(meta.created_at) {
        return Err(FinanceError::FixtureIntegrity {
            detail: "created_at must be a canonical UTC RFC 3339 timestamp ending in Z".to_string(),
        });
    }

    let comparison_id = match meta.comparison_id {
        Some(explicit) => {
            validate_contract_identifier("comparison_id", explicit)?;
            explicit.to_string()
        }
        None => derive_comparison_id(
            meta.room_id,
            meta.previous_briefing_artifact_id,
            meta.current_briefing_artifact_id,
            meta.mandate_artifact_id,
            meta.previous_version,
            meta.current_version,
        ),
    };

    let rows = vec![
        build_delta_row(
            RebriefDeltaFieldKey::Mandate,
            &previous.mandate_summary,
            &current.mandate_summary,
            mandate_delta_badge(previous.risk_band, current.risk_band),
        ),
        build_delta_row(
            RebriefDeltaFieldKey::Stance,
            &previous.stance_label,
            &current.stance_label,
            Some("stance shifted".to_string()),
        ),
        build_delta_row(
            RebriefDeltaFieldKey::Move,
            &previous.move_summary,
            &current.move_summary,
            Some("sizing updated".to_string()),
        ),
        build_delta_row(
            RebriefDeltaFieldKey::Window,
            &previous.window_label,
            &current.window_label,
            Some("timing shifted".to_string()),
        ),
        build_delta_row(
            RebriefDeltaFieldKey::CapBreach,
            &previous.cap_breach_summary,
            &current.cap_breach_summary,
            cap_breach_delta_badge(previous.cap_over_tenths_pct, current.cap_over_tenths_pct),
        ),
        build_delta_row(
            RebriefDeltaFieldKey::Dissent,
            &previous.dissent_summary,
            &current.dissent_summary,
            Some("dissent updated".to_string()),
        ),
    ];

    Ok(RebriefComparisonSummary {
        comparison_id,
        room_id: meta.room_id.to_string(),
        previous_briefing_artifact_id: meta.previous_briefing_artifact_id.to_string(),
        current_briefing_artifact_id: meta.current_briefing_artifact_id.to_string(),
        previous_version: meta.previous_version,
        current_version: meta.current_version,
        mandate_artifact_id: meta.mandate_artifact_id.to_string(),
        rows,
        created_at: meta.created_at.to_string(),
    })
}

/// Computes a deterministic [`RebriefComparisonSummary`] directly from two resolved
/// Night Wire scenarios (`v(N-1)` and `vN`).
pub fn compute_scenario_rebrief_comparison(
    meta: &RebriefComparisonMetadata<'_>,
    previous: &ResolvedScenario,
    current: &ResolvedScenario,
) -> Result<RebriefComparisonSummary, FinanceError> {
    let prev_fields = RebriefBriefingFields::from_resolved_scenario(previous);
    let curr_fields = RebriefBriefingFields::from_resolved_scenario(current);
    compute_rebrief_comparison_summary(meta, &prev_fields, &curr_fields)
}

fn build_delta_row(
    field_key: RebriefDeltaFieldKey,
    previous_raw: &str,
    current_raw: &str,
    changed_badge: Option<String>,
) -> RebriefDeltaRow {
    let previous_value = bound_chars(previous_raw.trim(), MAX_REBRIEF_DELTA_VALUE_CHARS);
    let current_value = bound_chars(current_raw.trim(), MAX_REBRIEF_DELTA_VALUE_CHARS);
    let changed = previous_value != current_value;
    let delta_badge = if changed {
        changed_badge.map(|badge| bound_chars(badge.trim(), MAX_REBRIEF_DELTA_BADGE_CHARS))
    } else {
        None
    };
    RebriefDeltaRow {
        field_key,
        field_label: field_key.label().to_string(),
        previous_value,
        current_value,
        changed,
        delta_badge,
    }
}

fn mandate_delta_badge(prev: Option<RiskBand>, curr: Option<RiskBand>) -> Option<String> {
    match (prev, curr) {
        (Some(p), Some(c)) if c.cap_pct() < p.cap_pct() => Some("tighter cap".to_string()),
        (Some(p), Some(c)) if c.cap_pct() > p.cap_pct() => Some("wider cap".to_string()),
        _ => Some("mandate updated".to_string()),
    }
}

fn cap_breach_delta_badge(prev: Option<i64>, curr: Option<i64>) -> Option<String> {
    match (prev, curr) {
        (Some(p), Some(c)) if c != p => Some(format_signed_pts(c.saturating_sub(p))),
        _ => Some("cap status shifted".to_string()),
    }
}

fn bound_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    if max_chars == 0 {
        return String::new();
    }
    let mut truncated: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

fn validate_contract_identifier(field: &'static str, value: &str) -> Result<(), FinanceError> {
    if value.is_empty() {
        return Err(FinanceError::EmptyField { field });
    }
    if value.len() > MAX_CONTRACT_IDENTIFIER_BYTES {
        return Err(FinanceError::FixtureIntegrity {
            detail: format!("{field} exceeds maximum identifier length"),
        });
    }
    let Some((prefix, suffix)) = value.split_once('_') else {
        return Err(FinanceError::FixtureIntegrity {
            detail: format!("{field} must match contract identifier pattern"),
        });
    };
    let valid_prefix = prefix
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase())
        && prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let valid_suffix = suffix
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && suffix.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        });
    if !valid_prefix || !valid_suffix {
        return Err(FinanceError::FixtureIntegrity {
            detail: format!("{field} must match contract identifier pattern"),
        });
    }
    Ok(())
}

fn is_utc_timestamp(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 20
        && bytes.get(4) == Some(&b'-')
        && bytes.get(7) == Some(&b'-')
        && bytes.get(10) == Some(&b'T')
        && bytes.get(13) == Some(&b':')
        && bytes.get(16) == Some(&b':')
        && bytes.last() == Some(&b'Z')
}

fn derive_comparison_id(
    room_id: &str,
    previous_briefing_artifact_id: &str,
    current_briefing_artifact_id: &str,
    mandate_artifact_id: &str,
    previous_version: u64,
    current_version: u64,
) -> String {
    // Deterministic FNV-1a 64-bit hash keeps `terminalq-finance` dependency-free
    // while producing unique, contract-identifier-safe `cmp_*` IDs.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in [
        "terminalq:rebrief_comparison:v1",
        room_id,
        previous_briefing_artifact_id,
        current_briefing_artifact_id,
        mandate_artifact_id,
    ] {
        for byte in part.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("cmp_v{previous_version}_v{current_version}_{hash:016x}")
}

#[cfg(test)]
mod rebrief_comparison_tests {
    use super::*;

    #[test]
    fn risk_band_change_computes_row_aligned_rebrief_comparison_summary() {
        let v1 = resolve_scenario(
            ScenarioId::AaplEarnings,
            MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::UsDm),
        )
        .expect("resolve balanced v1");
        let v2 = resolve_scenario(
            ScenarioId::AaplEarnings,
            MandateConfig::new(RiskBand::Conservative, Horizon::TenYear, Coverage::UsDm),
        )
        .expect("resolve conservative v2");

        let meta = RebriefComparisonMetadata {
            comparison_id: None,
            room_id: "room_night_wire",
            previous_briefing_artifact_id: "brief_nw_0001",
            current_briefing_artifact_id: "brief_nw_0002",
            previous_version: 1,
            current_version: 2,
            mandate_artifact_id: "mandate_nw_0002",
            created_at: "2026-12-22T22:45:00Z",
        };
        let summary =
            compute_scenario_rebrief_comparison(&meta, &v1, &v2).expect("compute comparison");

        assert!(summary.comparison_id.starts_with("cmp_v1_v2_"));
        assert_eq!(summary.room_id, "room_night_wire");
        assert_eq!(summary.previous_briefing_artifact_id, "brief_nw_0001");
        assert_eq!(summary.current_briefing_artifact_id, "brief_nw_0002");
        assert_eq!(summary.previous_version, 1);
        assert_eq!(summary.current_version, 2);
        assert_eq!(summary.mandate_artifact_id, "mandate_nw_0002");
        assert_eq!(summary.rows.len(), 6);
        assert!(summary.has_changes());

        let mandate_row = summary
            .row(RebriefDeltaFieldKey::Mandate)
            .expect("mandate row");
        assert!(mandate_row.changed);
        assert_eq!(mandate_row.previous_value, v1.mandate_summary);
        assert_eq!(mandate_row.current_value, v2.mandate_summary);
        assert_eq!(mandate_row.delta_badge.as_deref(), Some("tighter cap"));

        let stance_row = summary
            .row(RebriefDeltaFieldKey::Stance)
            .expect("stance row");
        assert!(stance_row.changed);
        assert_eq!(stance_row.previous_value, v1.lede.verdict.stance_label);
        assert_eq!(stance_row.current_value, v2.lede.verdict.stance_label);

        let cap_row = summary
            .row(RebriefDeltaFieldKey::CapBreach)
            .expect("cap_breach row");
        assert!(cap_row.changed);
        assert_eq!(cap_row.delta_badge.as_deref(), Some("+5.0 pts"));

        // Verify deterministic repeat and exact OpenAPI JSON keys.
        let summary_repeat =
            compute_scenario_rebrief_comparison(&meta, &v1, &v2).expect("repeat comparison");
        assert_eq!(summary, summary_repeat);
        let serialized = serde_json::to_value(&summary).expect("serialize summary");
        assert_eq!(serialized["rows"][0]["field_key"], "mandate");
        assert_eq!(serialized["rows"][4]["field_key"], "cap_breach");
    }

    #[test]
    fn horizon_only_change_marks_only_changed_rows_and_preserves_unchanged_badges_null() {
        let v1 = resolve_scenario(
            ScenarioId::AaplEarnings,
            MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::UsDm),
        )
        .expect("resolve 10y");
        let v2 = resolve_scenario(
            ScenarioId::AaplEarnings,
            MandateConfig::new(RiskBand::Balanced, Horizon::FiveYear, Coverage::UsDm),
        )
        .expect("resolve 5y");

        let meta = RebriefComparisonMetadata {
            comparison_id: Some("cmp_nw_horizon_v1_v2"),
            room_id: "room_night_wire",
            previous_briefing_artifact_id: "brief_nw_0001",
            current_briefing_artifact_id: "brief_nw_0002",
            previous_version: 1,
            current_version: 2,
            mandate_artifact_id: "mandate_nw_0002",
            created_at: "2026-12-22T22:46:00Z",
        };
        let summary = compute_scenario_rebrief_comparison(&meta, &v1, &v2).expect("comparison");
        assert_eq!(summary.comparison_id, "cmp_nw_horizon_v1_v2");

        let mandate_row = summary
            .row(RebriefDeltaFieldKey::Mandate)
            .expect("mandate row");
        assert!(mandate_row.changed);
        assert_eq!(mandate_row.delta_badge.as_deref(), Some("mandate updated"));

        let stance_row = summary
            .row(RebriefDeltaFieldKey::Stance)
            .expect("stance row");
        assert!(!stance_row.changed);
        assert_eq!(stance_row.delta_badge, None);
    }

    #[test]
    fn invalid_versions_or_duplicate_briefing_ids_fail_closed() {
        let v1 = resolve_scenario(ScenarioId::AaplEarnings, MandateConfig::default())
            .expect("resolve v1");
        let bad_version = RebriefComparisonMetadata {
            comparison_id: None,
            room_id: "room_night_wire",
            previous_briefing_artifact_id: "brief_nw_0001",
            current_briefing_artifact_id: "brief_nw_0002",
            previous_version: 2,
            current_version: 2,
            mandate_artifact_id: "mandate_nw_0002",
            created_at: "2026-12-22T22:46:00Z",
        };
        assert!(compute_scenario_rebrief_comparison(&bad_version, &v1, &v1).is_err());

        let same_artifact = RebriefComparisonMetadata {
            comparison_id: None,
            room_id: "room_night_wire",
            previous_briefing_artifact_id: "brief_nw_0001",
            current_briefing_artifact_id: "brief_nw_0001",
            previous_version: 1,
            current_version: 2,
            mandate_artifact_id: "mandate_nw_0002",
            created_at: "2026-12-22T22:46:00Z",
        };
        assert!(compute_scenario_rebrief_comparison(&same_artifact, &v1, &v1).is_err());
    }
}
