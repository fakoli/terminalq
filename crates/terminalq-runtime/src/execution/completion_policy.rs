//! `CompletionPolicy` enforcing strict completion on Night Wire / synthesis
//! rooms versus clearly marked partial answers elsewhere, and guaranteeing
//! that synthetic, stale, or unavailable data is never represented as current
//! live evidence (R016, D003).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use terminalq_finance::NIGHT_WIRE_PROFILE_ID;
use terminalq_store::bot_runs::CompletionOutcome;

use crate::execution::output_validator::ValidatedContribution;
use crate::tools::evidence::{
    CacheStatus, EvidenceEnvelope, EvidenceId, EvidenceVisibility, ExecutionMode,
};

/// Room completion profile determining strict vs. permissive partial completion (D003).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomCompletionProfile {
    /// Strict completion required: any missing/failed/stale/revoked required source
    /// or missing synthesis fails the run explicitly.
    NightWire,
    /// Strict completion required for synthesis rooms.
    Synthesis,
    /// Permissive research desk: may publish clearly marked partial answers when
    /// useful validated contributions remain.
    ResearchDesk,
    /// Permissive general room: may publish clearly marked partial answers when
    /// useful validated contributions remain.
    General,
}

impl RoomCompletionProfile {
    /// Parses a room profile slug into its completion policy classification.
    ///
    /// Unknown profile names containing `"night_wire"` or `"synthesis"` fail
    /// closed to strict completion; other profiles map to `General`.
    pub fn from_profile_id(profile_id: &str) -> Self {
        let normalized = profile_id.trim().to_ascii_lowercase();
        if normalized == NIGHT_WIRE_PROFILE_ID || normalized.contains("night_wire") {
            Self::NightWire
        } else if normalized == "synthesis" || normalized.contains("synthesis") {
            Self::Synthesis
        } else if normalized == "research_desk" || normalized == "research" {
            Self::ResearchDesk
        } else {
            Self::General
        }
    }

    /// True for Night Wire and synthesis rooms where partial completion is forbidden (D003).
    pub const fn requires_strict_completion(self) -> bool {
        matches!(self, Self::NightWire | Self::Synthesis)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NightWire => "night_wire",
            Self::Synthesis => "synthesis",
            Self::ResearchDesk => "research_desk",
            Self::General => "general",
        }
    }
}

impl fmt::Display for RoomCompletionProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Truthful freshness / provenance classification for every evidence source.
///
/// Synthetic, stale, and unavailable sources must NEVER be downgraded or
/// promoted into [`EvidenceFreshnessLabel::CurrentLive`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceFreshnessLabel {
    CurrentLive,
    SyntheticFixture,
    StaleCached,
    Unavailable,
}

impl EvidenceFreshnessLabel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CurrentLive => "current_live",
            Self::SyntheticFixture => "synthetic_fixture",
            Self::StaleCached => "stale_cached",
            Self::Unavailable => "unavailable",
        }
    }

    pub const fn is_current_live(self) -> bool {
        matches!(self, Self::CurrentLive)
    }
}

impl fmt::Display for EvidenceFreshnessLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One planned evidence source recorded in the turn's [`ExecutionPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedSource {
    pub source_id: String,
    pub label: String,
    pub required: bool,
    /// Optional maximum age in seconds between `observation_time` and `now`
    /// before live evidence is classified as stale.
    pub max_age_secs: Option<u64>,
}

impl PlannedSource {
    pub fn required(source_id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            source_id: source_id.into(),
            label: label.into(),
            required: true,
            max_age_secs: None,
        }
    }

    pub fn optional(source_id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            source_id: source_id.into(),
            label: label.into(),
            required: false,
            max_age_secs: None,
        }
    }

    pub const fn with_max_age_secs(mut self, max_age_secs: u64) -> Self {
        self.max_age_secs = Some(max_age_secs);
        self
    }
}

/// Recorded execution plan evaluated by [`CompletionPolicy`] (R016).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionPlan {
    pub plan_id: String,
    pub room_profile: RoomCompletionProfile,
    pub expected_execution_mode: ExecutionMode,
    pub sources: Vec<PlannedSource>,
    pub requires_synthesis: bool,
    pub minimum_validated_contributions: usize,
    pub default_max_evidence_age_secs: Option<u64>,
}

impl ExecutionPlan {
    pub fn new(
        plan_id: impl Into<String>,
        room_profile: RoomCompletionProfile,
        expected_execution_mode: ExecutionMode,
    ) -> Self {
        Self {
            plan_id: plan_id.into(),
            room_profile,
            expected_execution_mode,
            sources: Vec::new(),
            requires_synthesis: room_profile.requires_strict_completion(),
            minimum_validated_contributions: 1,
            default_max_evidence_age_secs: None,
        }
    }

    pub fn with_source(mut self, source: PlannedSource) -> Self {
        self.sources.push(source);
        self
    }

    pub const fn with_requires_synthesis(mut self, requires_synthesis: bool) -> Self {
        self.requires_synthesis = requires_synthesis;
        self
    }

    pub const fn with_default_max_age_secs(mut self, secs: u64) -> Self {
        self.default_max_evidence_age_secs = Some(secs);
        self
    }
}

/// Observed runtime outcome for one planned source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceOutcome {
    AvailableLive {
        evidence_id: EvidenceId,
        observation_time: String,
        retrieved_at: String,
        cache_status: CacheStatus,
    },
    AvailableSynthetic {
        evidence_id: EvidenceId,
        observation_time: String,
        retrieved_at: String,
    },
    Stale {
        evidence_id: EvidenceId,
        observation_time: String,
        retrieved_at: String,
        age_secs: Option<u64>,
        reason: String,
    },
    Failed {
        reason_code: String,
        detail: String,
    },
    TimedOut {
        budget_ms: u64,
    },
    Unavailable {
        reason: String,
    },
    AuthorizationDenied {
        reason_code: String,
    },
    Revoked {
        evidence_id: EvidenceId,
    },
}

impl SourceOutcome {
    /// Truthful provenance label for this observed source.
    pub const fn freshness_label(&self) -> EvidenceFreshnessLabel {
        match self {
            Self::AvailableLive { .. } => EvidenceFreshnessLabel::CurrentLive,
            Self::AvailableSynthetic { .. } => EvidenceFreshnessLabel::SyntheticFixture,
            Self::Stale { .. } => EvidenceFreshnessLabel::StaleCached,
            Self::Failed { .. }
            | Self::TimedOut { .. }
            | Self::Unavailable { .. }
            | Self::AuthorizationDenied { .. }
            | Self::Revoked { .. } => EvidenceFreshnessLabel::Unavailable,
        }
    }

    /// Classifies a concrete [`EvidenceEnvelope`] against the expected execution
    /// mode and freshness ceiling so synthetic, stale, or revoked envelopes are
    /// never classified as [`SourceOutcome::AvailableLive`].
    pub fn from_envelope(
        envelope: &EvidenceEnvelope,
        now_rfc3339: &str,
        max_age_secs: Option<u64>,
    ) -> Self {
        if envelope.revoked || envelope.visibility == EvidenceVisibility::RedactedAfterRevocation {
            return Self::Revoked {
                evidence_id: envelope.evidence_id.clone(),
            };
        }

        if envelope.execution_mode == ExecutionMode::Synthetic {
            return Self::AvailableSynthetic {
                evidence_id: envelope.evidence_id.clone(),
                observation_time: envelope.observation_time.clone(),
                retrieved_at: envelope.retrieved_at.clone(),
            };
        }

        if envelope.cache_status == CacheStatus::StaleCache {
            let age_secs = compute_age_secs(&envelope.observation_time, now_rfc3339);
            return Self::Stale {
                evidence_id: envelope.evidence_id.clone(),
                observation_time: envelope.observation_time.clone(),
                retrieved_at: envelope.retrieved_at.clone(),
                age_secs,
                reason: "evidence cache_status is stale_cache".to_owned(),
            };
        }

        if let Some(limit_secs) = max_age_secs {
            match compute_age_secs(&envelope.observation_time, now_rfc3339) {
                Some(age_secs) if age_secs > limit_secs => {
                    return Self::Stale {
                        evidence_id: envelope.evidence_id.clone(),
                        observation_time: envelope.observation_time.clone(),
                        retrieved_at: envelope.retrieved_at.clone(),
                        age_secs: Some(age_secs),
                        reason: format!(
                            "observation age ({age_secs}s) exceeds freshness limit ({limit_secs}s)"
                        ),
                    };
                }
                None => {
                    return Self::Stale {
                        evidence_id: envelope.evidence_id.clone(),
                        observation_time: envelope.observation_time.clone(),
                        retrieved_at: envelope.retrieved_at.clone(),
                        age_secs: None,
                        reason: "observation timestamp could not be verified as current".to_owned(),
                    };
                }
                Some(_) => {}
            }
        }

        Self::AvailableLive {
            evidence_id: envelope.evidence_id.clone(),
            observation_time: envelope.observation_time.clone(),
            retrieved_at: envelope.retrieved_at.clone(),
            cache_status: envelope.cache_status,
        }
    }
}

/// Terminal non-source failure that terminated a run before completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunTerminalFailure {
    ProviderFailure { code: String, detail: String },
    AuthorizationDenied { code: String, detail: String },
    InvalidOutput { code: String, detail: String },
    UnavailableSelection { code: String, detail: String },
    Cancelled { reason: String },
    TimedOut { budget_ms: u64 },
    InterruptedUncertain { detail: String },
}

/// Explicit disclosure of a missing, failed, timed-out, revoked, stale, or
/// mismatched source recorded on partial or failed completion decisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceCoverageGap {
    pub source_id: String,
    pub label: String,
    pub required: bool,
    pub freshness_label: EvidenceFreshnessLabel,
    pub reason_code: String,
    pub detail: String,
}

/// Explicit disclosure attached whenever a permissive room publishes a partial answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialCoverageReport {
    pub satisfied_sources: usize,
    pub total_planned_sources: usize,
    pub gaps: Vec<SourceCoverageGap>,
    pub explicit_notice: String,
}

/// Complete server-evaluated completion decision produced by [`CompletionPolicy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionDecision {
    pub plan_id: String,
    pub room_profile: RoomCompletionProfile,
    pub expected_execution_mode: ExecutionMode,
    pub outcome: CompletionOutcome,
    pub publishable: bool,
    pub strict_mode: bool,
    pub source_labels: BTreeMap<String, EvidenceFreshnessLabel>,
    pub gaps: Vec<SourceCoverageGap>,
    pub partial_coverage: Option<PartialCoverageReport>,
    pub provenance_disclosure: String,
    pub failure_code: Option<String>,
    pub failure_detail: Option<String>,
}

impl CompletionDecision {
    /// True only when the decision represents full live evidence without any
    /// synthetic, stale, or unavailable source.
    pub fn is_current_live_complete(&self) -> bool {
        self.outcome == CompletionOutcome::Complete
            && self.expected_execution_mode == ExecutionMode::Live
            && !self.source_labels.is_empty()
            && self
                .source_labels
                .values()
                .all(|label| label.is_current_live())
    }
}

/// Configuration for [`CompletionPolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletionPolicyConfig {
    /// Whether permissive rooms (`ResearchDesk`, `General`) are allowed to publish
    /// clearly marked partial answers. Always ignored for strict rooms (`NightWire`, `Synthesis`).
    pub allow_partial_in_permissive_rooms: bool,
}

impl Default for CompletionPolicyConfig {
    fn default() -> Self {
        Self {
            allow_partial_in_permissive_rooms: true,
        }
    }
}

/// Evaluates run completion against the recorded [`ExecutionPlan`] (R016, D003).
#[derive(Debug, Clone, Copy, Default)]
pub struct CompletionPolicy {
    config: CompletionPolicyConfig,
}

impl CompletionPolicy {
    pub const fn new(config: CompletionPolicyConfig) -> Self {
        Self { config }
    }

    pub const fn config(&self) -> CompletionPolicyConfig {
        self.config
    }

    /// Evaluates observed source outcomes, validated contributions, synthesis
    /// completion, and optional terminal run errors against `plan`.
    pub fn evaluate(
        &self,
        plan: &ExecutionPlan,
        observed_sources: &BTreeMap<String, SourceOutcome>,
        validated_contributions: &[ValidatedContribution],
        synthesis_completed: bool,
        terminal_failure: Option<&RunTerminalFailure>,
    ) -> CompletionDecision {
        let strict_mode = plan.room_profile.requires_strict_completion();
        let mut source_labels = BTreeMap::new();
        let mut gaps = Vec::new();
        let mut satisfied_sources = 0usize;
        let mut required_gap_exists = false;
        let mut has_non_live_source = false;
        let mut has_mode_mismatch = false;

        for planned in &plan.sources {
            match observed_sources.get(&planned.source_id) {
                None => {
                    has_non_live_source = true;
                    source_labels.insert(
                        planned.source_id.clone(),
                        EvidenceFreshnessLabel::Unavailable,
                    );
                    if planned.required {
                        required_gap_exists = true;
                    }
                    gaps.push(SourceCoverageGap {
                        source_id: planned.source_id.clone(),
                        label: planned.label.clone(),
                        required: planned.required,
                        freshness_label: EvidenceFreshnessLabel::Unavailable,
                        reason_code: "source_missing".to_owned(),
                        detail: format!("planned source '{}' produced no evidence", planned.label),
                    });
                }
                Some(outcome) => {
                    let label = outcome.freshness_label();
                    source_labels.insert(planned.source_id.clone(), label);

                    match outcome {
                        SourceOutcome::AvailableLive { .. } => {
                            if plan.expected_execution_mode == ExecutionMode::Live {
                                satisfied_sources += 1;
                            } else {
                                // Synthetic run MUST NEVER accept live data as synthetic
                                // fixture evidence (isolates synthetic and live modes).
                                has_mode_mismatch = true;
                                if planned.required {
                                    required_gap_exists = true;
                                }
                                gaps.push(SourceCoverageGap {
                                    source_id: planned.source_id.clone(),
                                    label: planned.label.clone(),
                                    required: planned.required,
                                    freshness_label: EvidenceFreshnessLabel::CurrentLive,
                                    reason_code: "live_data_in_synthetic_run".to_owned(),
                                    detail: format!(
                                        "source '{}' returned live data during a synthetic run and violates synthetic-mode isolation",
                                        planned.label
                                    ),
                                });
                            }
                        }
                        SourceOutcome::AvailableSynthetic { .. } => {
                            has_non_live_source = true;
                            if plan.expected_execution_mode == ExecutionMode::Synthetic {
                                satisfied_sources += 1;
                            } else {
                                // Live run MUST NEVER accept synthetic data as current live evidence!
                                has_mode_mismatch = true;
                                if planned.required {
                                    required_gap_exists = true;
                                }
                                gaps.push(SourceCoverageGap {
                                    source_id: planned.source_id.clone(),
                                    label: planned.label.clone(),
                                    required: planned.required,
                                    freshness_label: EvidenceFreshnessLabel::SyntheticFixture,
                                    reason_code: "synthetic_data_in_live_run".to_owned(),
                                    detail: format!(
                                        "source '{}' returned synthetic fixture data during a live run and cannot be represented as current live evidence",
                                        planned.label
                                    ),
                                });
                            }
                        }
                        SourceOutcome::Stale { reason, .. } => {
                            has_non_live_source = true;
                            if planned.required {
                                required_gap_exists = true;
                            }
                            gaps.push(SourceCoverageGap {
                                source_id: planned.source_id.clone(),
                                label: planned.label.clone(),
                                required: planned.required,
                                freshness_label: EvidenceFreshnessLabel::StaleCached,
                                reason_code: "source_stale".to_owned(),
                                detail: format!("source '{}' is stale: {reason}", planned.label),
                            });
                        }
                        SourceOutcome::Failed {
                            reason_code,
                            detail,
                        } => {
                            has_non_live_source = true;
                            if planned.required {
                                required_gap_exists = true;
                            }
                            gaps.push(SourceCoverageGap {
                                source_id: planned.source_id.clone(),
                                label: planned.label.clone(),
                                required: planned.required,
                                freshness_label: EvidenceFreshnessLabel::Unavailable,
                                reason_code: reason_code.clone(),
                                detail: format!("source '{}' failed: {detail}", planned.label),
                            });
                        }
                        SourceOutcome::TimedOut { budget_ms } => {
                            has_non_live_source = true;
                            if planned.required {
                                required_gap_exists = true;
                            }
                            gaps.push(SourceCoverageGap {
                                source_id: planned.source_id.clone(),
                                label: planned.label.clone(),
                                required: planned.required,
                                freshness_label: EvidenceFreshnessLabel::Unavailable,
                                reason_code: "source_timed_out".to_owned(),
                                detail: format!(
                                    "source '{}' timed out after {budget_ms}ms",
                                    planned.label
                                ),
                            });
                        }
                        SourceOutcome::Unavailable { reason } => {
                            has_non_live_source = true;
                            if planned.required {
                                required_gap_exists = true;
                            }
                            gaps.push(SourceCoverageGap {
                                source_id: planned.source_id.clone(),
                                label: planned.label.clone(),
                                required: planned.required,
                                freshness_label: EvidenceFreshnessLabel::Unavailable,
                                reason_code: "source_unavailable".to_owned(),
                                detail: format!(
                                    "source '{}' is unavailable: {reason}",
                                    planned.label
                                ),
                            });
                        }
                        SourceOutcome::AuthorizationDenied { reason_code } => {
                            has_non_live_source = true;
                            if planned.required {
                                required_gap_exists = true;
                            }
                            gaps.push(SourceCoverageGap {
                                source_id: planned.source_id.clone(),
                                label: planned.label.clone(),
                                required: planned.required,
                                freshness_label: EvidenceFreshnessLabel::Unavailable,
                                reason_code: reason_code.clone(),
                                detail: format!(
                                    "source '{}' denied authorization ({reason_code})",
                                    planned.label
                                ),
                            });
                        }
                        SourceOutcome::Revoked { evidence_id } => {
                            has_non_live_source = true;
                            if planned.required {
                                required_gap_exists = true;
                            }
                            gaps.push(SourceCoverageGap {
                                source_id: planned.source_id.clone(),
                                label: planned.label.clone(),
                                required: planned.required,
                                freshness_label: EvidenceFreshnessLabel::Unavailable,
                                reason_code: "source_revoked".to_owned(),
                                detail: format!(
                                    "source '{}' evidence '{evidence_id}' was revoked",
                                    planned.label
                                ),
                            });
                        }
                    }
                }
            }
        }

        // 1. Explicit terminal run failures always take precedence and withhold publication.
        if let Some(failure) = terminal_failure {
            let (outcome, failure_code, failure_detail) = match failure {
                RunTerminalFailure::ProviderFailure { code, detail } => (
                    CompletionOutcome::FailedProvider,
                    code.clone(),
                    detail.clone(),
                ),
                RunTerminalFailure::AuthorizationDenied { code, detail } => (
                    CompletionOutcome::FailedAuthorization,
                    code.clone(),
                    detail.clone(),
                ),
                RunTerminalFailure::InvalidOutput { code, detail } => (
                    CompletionOutcome::FailedInvalidOutput,
                    code.clone(),
                    detail.clone(),
                ),
                RunTerminalFailure::UnavailableSelection { code, detail } => (
                    CompletionOutcome::FailedUnavailableSelection,
                    code.clone(),
                    detail.clone(),
                ),
                RunTerminalFailure::Cancelled { reason } => (
                    CompletionOutcome::Cancelled,
                    "run_cancelled".to_owned(),
                    reason.clone(),
                ),
                RunTerminalFailure::TimedOut { budget_ms } => (
                    CompletionOutcome::TimedOut,
                    "run_timed_out".to_owned(),
                    format!("run exceeded time budget ({budget_ms}ms)"),
                ),
                RunTerminalFailure::InterruptedUncertain { detail } => (
                    CompletionOutcome::InterruptedUncertain,
                    "interrupted_uncertain".to_owned(),
                    detail.clone(),
                ),
            };
            return CompletionDecision {
                plan_id: plan.plan_id.clone(),
                room_profile: plan.room_profile,
                expected_execution_mode: plan.expected_execution_mode,
                outcome,
                publishable: false,
                strict_mode,
                source_labels,
                gaps,
                partial_coverage: None,
                provenance_disclosure: build_provenance_disclosure(
                    plan.expected_execution_mode,
                    has_non_live_source,
                    has_mode_mismatch,
                    !plan.sources.is_empty(),
                    false,
                ),
                failure_code: Some(failure_code),
                failure_detail: Some(failure_detail),
            };
        }

        // 2. Anti-misrepresentation check: NEVER allow a contribution asserting
        //    current live evidence when execution mode is Synthetic or any source
        //    is synthetic, stale, or unavailable.
        let misrepresents_live = validated_contributions
            .iter()
            .any(|c| c.claims_current_live_evidence)
            && (plan.expected_execution_mode == ExecutionMode::Synthetic || has_non_live_source);
        if misrepresents_live {
            return CompletionDecision {
                plan_id: plan.plan_id.clone(),
                room_profile: plan.room_profile,
                expected_execution_mode: plan.expected_execution_mode,
                outcome: CompletionOutcome::FailedInvalidOutput,
                publishable: false,
                strict_mode,
                source_labels,
                gaps,
                partial_coverage: None,
                provenance_disclosure:
                    "Withheld: synthetic, stale or unavailable data cannot be represented as current live evidence."
                        .to_owned(),
                failure_code: Some("misrepresented_live_evidence".to_owned()),
                failure_detail: Some(
                    "contribution attempted to present synthetic, stale or unavailable evidence as current live data"
                        .to_owned(),
                ),
            };
        }

        // 3. Required synthesis check (R016: fail when required synthesis is missing).
        if plan.requires_synthesis && !synthesis_completed {
            return CompletionDecision {
                plan_id: plan.plan_id.clone(),
                room_profile: plan.room_profile,
                expected_execution_mode: plan.expected_execution_mode,
                outcome: CompletionOutcome::FailedMissingSynthesis,
                publishable: false,
                strict_mode,
                source_labels,
                gaps,
                partial_coverage: None,
                provenance_disclosure: build_provenance_disclosure(
                    plan.expected_execution_mode,
                    has_non_live_source,
                    has_mode_mismatch,
                    !plan.sources.is_empty(),
                    false,
                ),
                failure_code: Some("missing_required_synthesis".to_owned()),
                failure_detail: Some(
                    "required synthesis step did not complete for this room plan".to_owned(),
                ),
            };
        }

        let has_useful_validated_contributions =
            validated_contributions.len() >= plan.minimum_validated_contributions;

        // 4. Evaluate required and optional source gaps under strict vs. permissive room profile.
        if required_gap_exists || !gaps.is_empty() {
            if strict_mode {
                // Night Wire and synthesis rooms strictly fail closed on ANY planned
                // source gap (required or optional) so strict rooms never publish
                // Complete with unresolved gaps or contradictory provenance.
                return CompletionDecision {
                    plan_id: plan.plan_id.clone(),
                    room_profile: plan.room_profile,
                    expected_execution_mode: plan.expected_execution_mode,
                    outcome: CompletionOutcome::FailedMissingEvidence,
                    publishable: false,
                    strict_mode,
                    source_labels,
                    gaps: gaps.clone(),
                    partial_coverage: None,
                    provenance_disclosure: build_provenance_disclosure(
                        plan.expected_execution_mode,
                        has_non_live_source,
                        has_mode_mismatch,
                        !plan.sources.is_empty(),
                        false,
                    ),
                    failure_code: Some("strict_missing_required_evidence".to_owned()),
                    failure_detail: Some(format!(
                        "{} room requires strict completion; {} planned source gap(s) prevented publication",
                        plan.room_profile.as_str(),
                        gaps.len().max(1)
                    )),
                };
            } else {
                // Permissive rooms may publish clearly marked partial coverage ONLY when
                // policy permits AND useful validated contributions remain.
                if self.config.allow_partial_in_permissive_rooms
                    && has_useful_validated_contributions
                {
                    let gap_labels: Vec<&str> = gaps.iter().map(|g| g.label.as_str()).collect();
                    let notice = format!(
                        "Partial coverage ({satisfied_sources}/{} planned sources): excluded or stale sources [{}] are not represented as current live evidence.",
                        plan.sources.len(),
                        gap_labels.join(", ")
                    );
                    return CompletionDecision {
                        plan_id: plan.plan_id.clone(),
                        room_profile: plan.room_profile,
                        expected_execution_mode: plan.expected_execution_mode,
                        outcome: CompletionOutcome::Partial,
                        publishable: true,
                        strict_mode,
                        source_labels,
                        gaps: gaps.clone(),
                        partial_coverage: Some(PartialCoverageReport {
                            satisfied_sources,
                            total_planned_sources: plan.sources.len(),
                            gaps,
                            explicit_notice: notice.clone(),
                        }),
                        provenance_disclosure: notice,
                        failure_code: None,
                        failure_detail: None,
                    };
                }

                return CompletionDecision {
                    plan_id: plan.plan_id.clone(),
                    room_profile: plan.room_profile,
                    expected_execution_mode: plan.expected_execution_mode,
                    outcome: CompletionOutcome::FailedMissingEvidence,
                    publishable: false,
                    strict_mode,
                    source_labels,
                    gaps,
                    partial_coverage: None,
                    provenance_disclosure: build_provenance_disclosure(
                        plan.expected_execution_mode,
                        has_non_live_source,
                        has_mode_mismatch,
                        !plan.sources.is_empty(),
                        false,
                    ),
                    failure_code: Some("missing_required_evidence".to_owned()),
                    failure_detail: Some(
                        "no useful validated contributions remained after source failures"
                            .to_owned(),
                    ),
                };
            }
        }

        // 5. Require minimum validated contributions even when no source gaps occurred.
        if !has_useful_validated_contributions {
            return CompletionDecision {
                plan_id: plan.plan_id.clone(),
                room_profile: plan.room_profile,
                expected_execution_mode: plan.expected_execution_mode,
                outcome: CompletionOutcome::FailedMissingEvidence,
                publishable: false,
                strict_mode,
                source_labels,
                gaps,
                partial_coverage: None,
                provenance_disclosure: build_provenance_disclosure(
                    plan.expected_execution_mode,
                    has_non_live_source,
                    has_mode_mismatch,
                    !plan.sources.is_empty(),
                    false,
                ),
                failure_code: Some("no_validated_contributions".to_owned()),
                failure_detail: Some(format!(
                    "expected at least {} validated contribution(s), got {}",
                    plan.minimum_validated_contributions,
                    validated_contributions.len()
                )),
            };
        }

        // 6. Full completion.
        CompletionDecision {
            plan_id: plan.plan_id.clone(),
            room_profile: plan.room_profile,
            expected_execution_mode: plan.expected_execution_mode,
            outcome: CompletionOutcome::Complete,
            publishable: true,
            strict_mode,
            source_labels,
            gaps,
            partial_coverage: None,
            provenance_disclosure: build_provenance_disclosure(
                plan.expected_execution_mode,
                has_non_live_source,
                has_mode_mismatch,
                !plan.sources.is_empty(),
                true,
            ),
            failure_code: None,
            failure_detail: None,
        }
    }
}

fn build_provenance_disclosure(
    expected_mode: ExecutionMode,
    has_non_live_source: bool,
    has_mode_mismatch: bool,
    has_planned_sources: bool,
    complete: bool,
) -> String {
    match (
        expected_mode,
        has_mode_mismatch,
        has_non_live_source,
        has_planned_sources,
        complete,
    ) {
        (ExecutionMode::Synthetic, true, _, _, _) => {
            "Synthetic execution mode: live source data violates synthetic-mode isolation and was withheld."
                .to_owned()
        }
        (ExecutionMode::Synthetic, false, _, _, _) => {
            "Synthetic execution mode: outputs are backed by deterministic synthetic fixtures, not current live evidence."
                .to_owned()
        }
        (ExecutionMode::Live, false, false, true, true) => {
            "Live execution mode: all planned evidence sources verified current and authorized."
                .to_owned()
        }
        (ExecutionMode::Live, false, false, false, true) => {
            "Live execution mode: completed with zero planned evidence sources."
                .to_owned()
        }
        (ExecutionMode::Live, _, _, _, _) => {
            "Live execution mode: incomplete, stale, revoked or non-live sources are withheld from current live claims."
                .to_owned()
        }
    }
}

fn compute_age_secs(observation_time: &str, now_rfc3339: &str) -> Option<u64> {
    let observed = DateTime::parse_from_rfc3339(observation_time)
        .ok()?
        .with_timezone(&Utc);
    let now = DateTime::parse_from_rfc3339(now_rfc3339)
        .ok()?
        .with_timezone(&Utc);
    let delta = now.signed_duration_since(observed);
    if delta.num_seconds() < 0 {
        // Observation timestamp in the future cannot be verified as current.
        return None;
    }
    u64::try_from(delta.num_seconds()).ok()
}
