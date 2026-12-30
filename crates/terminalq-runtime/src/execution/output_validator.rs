//! Grounded `OutputValidator` verifying every material factual claim and
//! numerical value against authorized `EvidenceEnvelope`s or traceable server
//! calculations (`terminalq-finance`), separating observations from
//! interpretation, preserving conflicting evidence and linked dissent via
//! deterministic structured `DISSENT:` callsign attribution, and enforcing
//! policy-bounded correction retries before failing explicitly (R015).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use terminalq_domain::approval::DisclosureAudience;
use terminalq_domain::bot::{BotId, BotOutputType, BotVersion};
use terminalq_domain::bot_run::{BotRunId, ExecutionGeneration};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_store::runtime_audit::contains_forbidden_runtime_content;

use crate::context::fence::{sanitize_and_escape_untrusted_text, truncate_escaped_body_safely};
use crate::tools::authority::{EvidenceRecordStatus, EvidenceStatusResolver};
use crate::tools::evidence::{
    CalculationId, CalculationLineage, EvidenceEnvelope, EvidenceId, EvidenceVisibility,
};
use crate::tools::manifest::ToolEffectClass;

/// Hard upper bound on correction retries allowed by any [`ValidationPolicy`].
pub const MAX_CORRECTION_RETRIES: u32 = 3;

/// Default policy-bounded correction retry limit (at most 1 retry).
pub const DEFAULT_MAX_CORRECTION_RETRIES: u32 = 1;

/// Maximum UTF-8 character length of a structured callsign token.
pub const MAX_CALLSIGN_CHARS: usize = 64;

/// Maximum UTF-8 character length of a single observation, interpretation, or summary.
pub const MAX_CLAIM_TEXT_CHARS: usize = 4_000;

/// Maximum UTF-8 byte length for an untrusted unknown JSON property preview.
const MAX_UNKNOWN_KEY_PREVIEW_BYTES: usize = 64;

/// Maximum UTF-8 byte length for a single sanitized field label in retry feedback.
const MAX_FEEDBACK_FIELD_BYTES: usize = 96;

/// Maximum UTF-8 byte length for a single sanitized issue message in retry feedback.
const MAX_FEEDBACK_MESSAGE_BYTES: usize = 256;

/// Maximum total UTF-8 byte length for [`ValidationFailure::to_safe_correction_feedback`].
pub const MAX_SAFE_CORRECTION_FEEDBACK_BYTES: usize = 2_048;

/// Exact structured prefix required for inline deterministic dissent attribution.
pub const DISSENT_PREFIX: &str = "DISSENT:";

/// Relative floating-point tolerance applied when matching formatted numerical
/// values against exact server calculations (e.g. 1-dp display rounding).
const NUMERIC_RELATIVE_TOLERANCE: f64 = 1e-3;

/// Absolute floating-point tolerance applied for small percentages / near-zero values.
const NUMERIC_ABSOLUTE_TOLERANCE: f64 = 1e-4;

/// Policy governing grounded output validation and bounded repair retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidationPolicy {
    pub max_correction_retries: u32,
    pub require_observation_interpretation_separation: bool,
    pub require_numerical_grounding: bool,
    pub require_conflict_preservation: bool,
    pub require_dissent_linkage: bool,
    /// When `true` and `context.evidence` is empty (plain conversational chat
    /// turns without brokered tool envelopes), validates conversational
    /// `Contribution` drafts for safety (`ForbiddenContent`, bounded non-blank
    /// `summary`, no fabricated `ev_*` citations, conflict/dissent rules)
    /// without rejecting prose numbers or un-cited observations as tool-grounding
    /// errors. Whenever any `ev_*` evidence envelope is present in `context`,
    /// full strict grounding applies unchanged.
    pub allow_conversational_without_tool_evidence: bool,
}

impl Default for ValidationPolicy {
    fn default() -> Self {
        Self {
            max_correction_retries: DEFAULT_MAX_CORRECTION_RETRIES,
            require_observation_interpretation_separation: true,
            require_numerical_grounding: true,
            require_conflict_preservation: true,
            require_dissent_linkage: true,
            allow_conversational_without_tool_evidence: false,
        }
    }
}

impl ValidationPolicy {
    /// Creates a policy with an explicit bounded retry count, clamped to
    /// [`MAX_CORRECTION_RETRIES`] so retries are never unbounded.
    pub const fn with_max_retries(mut self, max_retries: u32) -> Self {
        self.max_correction_retries = if max_retries > MAX_CORRECTION_RETRIES {
            MAX_CORRECTION_RETRIES
        } else {
            max_retries
        };
        self
    }

    /// Strict zero-retry policy failing immediately on the first grounding violation.
    pub const fn strict_no_retry() -> Self {
        Self {
            max_correction_retries: 0,
            require_observation_interpretation_separation: true,
            require_numerical_grounding: true,
            require_conflict_preservation: true,
            require_dissent_linkage: true,
            allow_conversational_without_tool_evidence: false,
        }
    }
}

/// Authorized evidence entry presented to [`OutputValidator`].
#[derive(Debug, Clone, PartialEq)]
pub struct AuthorizedEvidence {
    pub envelope: EvidenceEnvelope,
    /// True only when pre-disclosure checks authorized this envelope for the
    /// contribution's target [`DisclosureAudience`].
    pub authorized_for_audience: bool,
    pub origin_room_id: Option<RoomId>,
    pub owner_principal_id: Option<PrincipalId>,
}

impl AuthorizedEvidence {
    /// Convenience builder for a room-authorized non-revoked evidence envelope.
    pub fn room_authorized(envelope: EvidenceEnvelope, room_id: RoomId) -> Self {
        Self {
            envelope,
            authorized_for_audience: true,
            origin_room_id: Some(room_id),
            owner_principal_id: None,
        }
    }

    /// Convenience builder for a private-owner evidence envelope.
    pub fn private_owner(
        envelope: EvidenceEnvelope,
        owner_principal_id: PrincipalId,
        authorized_for_audience: bool,
    ) -> Self {
        Self {
            envelope,
            authorized_for_audience,
            origin_room_id: None,
            owner_principal_id: Some(owner_principal_id),
        }
    }
}

/// Known prior contribution in the turn/room used to verify linked dissent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownContribution {
    pub contribution_id: String,
    pub author_callsign: String,
    pub author_principal_id: PrincipalId,
    pub stance: Option<String>,
    pub evidence_ids: Vec<EvidenceId>,
    pub is_dissent: bool,
}

/// Known conflicting evidence pair that must be preserved rather than smoothed over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownConflict {
    pub conflict_id: String,
    pub left_evidence_id: EvidenceId,
    pub right_evidence_id: EvidenceId,
    pub summary: String,
}

/// Authoritative grounding context against which a bot draft is validated.
#[derive(Debug, Clone)]
pub struct GroundingContext {
    pub room_id: RoomId,
    pub run_id: BotRunId,
    pub bot_id: BotId,
    pub bot_version: BotVersion,
    pub execution_generation: ExecutionGeneration,
    pub target_audience: DisclosureAudience,
    pub evidence: BTreeMap<EvidenceId, AuthorizedEvidence>,
    pub known_contributions: BTreeMap<String, KnownContribution>,
    pub required_conflicts: Vec<KnownConflict>,
    pub required_dissent_contribution_ids: BTreeSet<String>,
}

impl GroundingContext {
    pub fn new(
        room_id: RoomId,
        run_id: BotRunId,
        bot_id: BotId,
        bot_version: BotVersion,
        execution_generation: ExecutionGeneration,
        target_audience: DisclosureAudience,
    ) -> Self {
        Self {
            room_id,
            run_id,
            bot_id,
            bot_version,
            execution_generation,
            target_audience,
            evidence: BTreeMap::new(),
            known_contributions: BTreeMap::new(),
            required_conflicts: Vec::new(),
            required_dissent_contribution_ids: BTreeSet::new(),
        }
    }

    pub fn with_evidence(mut self, entry: AuthorizedEvidence) -> Self {
        self.evidence
            .insert(entry.envelope.evidence_id.clone(), entry);
        self
    }

    pub fn add_evidence(&mut self, entry: AuthorizedEvidence) {
        self.evidence
            .insert(entry.envelope.evidence_id.clone(), entry);
    }

    pub fn with_known_contribution(mut self, contribution: KnownContribution) -> Self {
        if contribution.is_dissent {
            self.required_dissent_contribution_ids
                .insert(contribution.contribution_id.clone());
        }
        self.known_contributions
            .insert(contribution.contribution_id.clone(), contribution);
        self
    }

    pub fn with_required_conflict(mut self, conflict: KnownConflict) -> Self {
        self.required_conflicts.push(conflict);
        self
    }

    pub fn with_required_dissent(mut self, contribution_id: impl Into<String>) -> Self {
        self.required_dissent_contribution_ids
            .insert(contribution_id.into());
        self
    }
}

// ---------------------------------------------------------------------------
// Structured Draft Representation (Closed & Deterministic)
// ---------------------------------------------------------------------------

/// A single factual observation claim citing authorized evidence or server calculation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationClaim {
    pub text: String,
    #[serde(default)]
    pub evidence_ids: Vec<String>,
    #[serde(default)]
    pub calculation_id: Option<String>,
    #[serde(default)]
    pub numerical_claims: Vec<NumericalClaim>,
}

/// Analytical interpretation separated from raw grounded observations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterpretationNote {
    pub text: String,
    #[serde(default)]
    pub supporting_evidence_ids: Vec<String>,
    #[serde(default)]
    pub based_on_observations: Vec<usize>,
}

/// Explicit numerical value attributed to an authorized evidence envelope or
/// traceable `terminalq-finance` server calculation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NumericalClaim {
    pub label: String,
    pub value: String,
    #[serde(default)]
    pub unit: Option<String>,
    pub evidence_id: String,
    #[serde(default)]
    pub calculation_id: Option<String>,
}

/// Preserved conflict between two distinct authorized evidence items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConflictRecord {
    pub conflict_id: String,
    pub left_evidence_id: String,
    pub right_evidence_id: String,
    pub summary: String,
}

/// Deterministic dissent link tying a specialist callsign and position back to
/// its originating contribution and supporting evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DissentLinkDraft {
    pub callsign: String,
    pub originating_contribution_id: String,
    #[serde(default)]
    pub label: Option<String>,
    pub position: String,
    #[serde(default)]
    pub rationale: Option<String>,
    #[serde(default)]
    pub evidence_ids: Vec<String>,
}

/// Canonical structured draft parsed from a model's JSON output before grounding validation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StructuredBotDraft {
    pub summary: String,
    #[serde(default)]
    pub observations: Vec<ObservationClaim>,
    #[serde(default)]
    pub interpretations: Vec<InterpretationNote>,
    #[serde(default)]
    pub numerical_claims: Vec<NumericalClaim>,
    #[serde(default)]
    pub conflicts: Vec<ConflictRecord>,
    #[serde(default)]
    pub dissent_links: Vec<DissentLinkDraft>,
    #[serde(default)]
    pub citations: Vec<String>,
    #[serde(default)]
    pub claims_current_live_evidence: bool,
    /// Optional deterministic receipt identifier attached by `SyntheticHarnessAdapter`.
    #[serde(default)]
    pub receipt_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Validated & Committed Contribution Types
// ---------------------------------------------------------------------------

/// Verified observation claim bound to authorized, non-revoked evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedObservation {
    pub text: String,
    pub evidence_ids: Vec<EvidenceId>,
    pub calculation_id: Option<CalculationId>,
}

/// Verified analytical interpretation kept strictly separate from observations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedInterpretation {
    pub text: String,
    pub supporting_evidence_ids: Vec<EvidenceId>,
    pub based_on_observations: Vec<usize>,
}

/// Verified numerical value linked to authorized evidence or server calculation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedNumericalValue {
    pub label: String,
    pub value: String,
    pub unit: Option<String>,
    pub evidence_id: EvidenceId,
    pub calculation_id: Option<CalculationId>,
    pub server_calculated: bool,
}

/// Verified preserved conflict between two authorized evidence envelopes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedConflict {
    pub conflict_id: String,
    pub left_evidence_id: EvidenceId,
    pub right_evidence_id: EvidenceId,
    pub summary: String,
}

/// Verified dissent link attributing disagreement via deterministic `DISSENT:` callsign syntax.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedDissentLink {
    pub callsign: String,
    pub originating_contribution_id: String,
    pub originating_principal_id: PrincipalId,
    pub label: String,
    pub position: String,
    pub rationale: Option<String>,
    pub evidence_ids: Vec<EvidenceId>,
    /// Canonical deterministic attribution string (`DISSENT:<CALLSIGN>(<CONTRIBUTION_ID>): <position>`).
    pub rendered_attribution: String,
}

/// Grounded, validated contribution ready for publication into the room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedContribution {
    pub run_id: BotRunId,
    pub room_id: RoomId,
    pub bot_id: BotId,
    pub bot_version: BotVersion,
    pub execution_generation: ExecutionGeneration,
    pub output_type: BotOutputType,
    pub summary: String,
    pub observations: Vec<ValidatedObservation>,
    pub interpretations: Vec<ValidatedInterpretation>,
    pub numerical_values: Vec<ValidatedNumericalValue>,
    pub conflicts: Vec<ValidatedConflict>,
    pub dissent_links: Vec<ValidatedDissentLink>,
    pub cited_evidence_ids: Vec<EvidenceId>,
    pub calculation_lineages: Vec<CalculationLineage>,
    pub claims_current_live_evidence: bool,
}

// ---------------------------------------------------------------------------
// Validation Issues, Failure Reports, and Retry Outcomes
// ---------------------------------------------------------------------------

/// Machine-readable category of a grounding or structural validation failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationIssueCode {
    MalformedOutput,
    ForbiddenContent,
    MissingObservationSeparation,
    UngroundedClaim,
    UngroundedNumericalValue,
    InventedCitation,
    UnauthorizedCitation,
    RevokedCitation,
    InvalidCalculationLineage,
    InvalidConflictRecord,
    OmittedConflictingEvidence,
    InvalidDissentAttribution,
    UnlinkedDissentContribution,
    OmittedRequiredDissent,
}

impl ValidationIssueCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MalformedOutput => "malformed_output",
            Self::ForbiddenContent => "forbidden_content",
            Self::MissingObservationSeparation => "missing_observation_separation",
            Self::UngroundedClaim => "ungrounded_claim",
            Self::UngroundedNumericalValue => "ungrounded_numerical_value",
            Self::InventedCitation => "invented_citation",
            Self::UnauthorizedCitation => "unauthorized_citation",
            Self::RevokedCitation => "revoked_citation",
            Self::InvalidCalculationLineage => "invalid_calculation_lineage",
            Self::InvalidConflictRecord => "invalid_conflict_record",
            Self::OmittedConflictingEvidence => "omitted_conflicting_evidence",
            Self::InvalidDissentAttribution => "invalid_dissent_attribution",
            Self::UnlinkedDissentContribution => "unlinked_dissent_contribution",
            Self::OmittedRequiredDissent => "omitted_required_dissent",
        }
    }
}

impl fmt::Display for ValidationIssueCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Safe, non-leaking validation issue explaining why publication was withheld.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub code: ValidationIssueCode,
    pub field: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<String>,
}

impl ValidationIssue {
    pub fn new(
        code: ValidationIssueCode,
        field: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code,
            field: field.into(),
            message: message.into(),
            evidence_id: None,
        }
    }

    pub fn with_evidence_id(mut self, evidence_id: impl Into<String>) -> Self {
        self.evidence_id = Some(evidence_id.into());
        self
    }
}

/// Full structured failure report when output validation withholds publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationFailure {
    pub issues: Vec<ValidationIssue>,
}

impl ValidationFailure {
    pub fn has_code(&self, code: ValidationIssueCode) -> bool {
        self.issues.iter().any(|issue| issue.code == code)
    }

    /// Produces a bounded, XML-escaped, sanitized correction prompt fragment
    /// without leaking any unauthorized or revoked evidence payloads or allowing
    /// model-controlled delimiters to break out of retry fences.
    pub fn to_safe_correction_feedback(&self) -> String {
        let mut lines = vec![
            "Output withheld by OutputValidator. Revise your structured JSON response to fix all grounding issues:".to_owned(),
        ];
        for (idx, issue) in self.issues.iter().take(12).enumerate() {
            let safe_field =
                sanitize_and_cap_feedback_fragment(&issue.field, MAX_FEEDBACK_FIELD_BYTES);
            let safe_message =
                sanitize_and_cap_feedback_fragment(&issue.message, MAX_FEEDBACK_MESSAGE_BYTES);
            lines.push(format!(
                "{}. [{}] ({}): {}",
                idx + 1,
                issue.code.as_str(),
                safe_field,
                safe_message
            ));
        }
        if self.issues.len() > 12 {
            lines.push(format!(
                "... and {} additional issue(s).",
                self.issues.len() - 12
            ));
        }
        let joined = lines.join("\n");
        if joined.len() <= MAX_SAFE_CORRECTION_FEEDBACK_BYTES {
            return joined;
        }
        const SUFFIX: &str = "\n...(truncated)";
        let prefix_budget = MAX_SAFE_CORRECTION_FEEDBACK_BYTES.saturating_sub(SUFFIX.len());
        let prefix = truncate_escaped_body_safely(&joined, prefix_budget);
        format!("{prefix}{SUFFIX}")
    }
}

fn sanitize_and_cap_feedback_fragment(raw: &str, max_bytes: usize) -> String {
    let sanitized = sanitize_and_escape_untrusted_text(raw);
    let single_line = sanitized.text.replace('\n', " ");
    if single_line.len() <= max_bytes {
        return single_line;
    }
    const SUFFIX: &str = "...(truncated)";
    let prefix_budget = max_bytes.saturating_sub(SUFFIX.len());
    let prefix = truncate_escaped_body_safely(&single_line, prefix_budget);
    format!("{prefix}{SUFFIX}")
}

impl fmt::Display for ValidationFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "output validation failed with {} issue(s): {}",
            self.issues.len(),
            self.issues
                .first()
                .map_or("unknown", |issue| issue.code.as_str())
        )
    }
}

impl std::error::Error for ValidationFailure {}

/// Result of evaluating a single validation attempt under a [`ValidationPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidationAttemptOutcome {
    /// Draft passed every grounding, separation, conflict and dissent check.
    Committed(Box<ValidatedContribution>),
    /// Publication withheld; caller may perform one bounded correction retry.
    RetryRequired {
        attempt_index: u32,
        remaining_retries: u32,
        failure: ValidationFailure,
        correction_feedback: String,
    },
    /// Retry budget exhausted; publication permanently withheld with explicit failure.
    FailedExplicitly {
        attempts_made: u32,
        failure: ValidationFailure,
    },
}

// ---------------------------------------------------------------------------
// Deterministic Structured DISSENT: Callsign Parser
// ---------------------------------------------------------------------------

/// Parsed deterministic `DISSENT:` callsign line.
///
/// Supported exact structured formats (zero English-grammar NLP heuristics):
/// - `DISSENT:<CALLSIGN>(<CONTRIBUTION_ID>): <position>`
/// - `DISSENT:<CALLSIGN>(<CONTRIBUTION_ID>)[<EV_ID1>,<EV_ID2>]: <position>`
/// - `DISSENT:<CALLSIGN>: <position>` (resolved only if a unique known contribution has `<CALLSIGN>`)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDissentLine {
    pub callsign: String,
    pub originating_contribution_id: Option<String>,
    pub evidence_ids: Vec<String>,
    pub position: String,
}

/// Parses an explicit structured `DISSENT:` callsign line deterministically.
///
/// Returns `Ok(None)` when `line` does not start with `DISSENT:`.
/// Returns `Err(reason)` when `line` starts with `DISSENT:` but violates the
/// deterministic callsign attribution grammar.
pub fn parse_structured_dissent_line(line: &str) -> Result<Option<ParsedDissentLine>, String> {
    let trimmed = line.trim();
    let Some(rest) = trimmed.strip_prefix(DISSENT_PREFIX) else {
        return Ok(None);
    };
    let rest = rest.trim_start();
    let Some((header, raw_position)) = rest.split_once(':') else {
        return Err(
            "DISSENT: line must follow 'DISSENT:<CALLSIGN>(<CONTRIBUTION_ID>): <position>'"
                .to_owned(),
        );
    };
    let header = header.trim();
    let position = raw_position.trim();
    if header.is_empty() {
        return Err("DISSENT: line requires a non-empty callsign".to_owned());
    }
    if position.is_empty() {
        return Err("DISSENT: line requires a non-empty dissent position".to_owned());
    }

    let mut remaining = header;
    let mut evidence_ids = Vec::new();
    if let Some(bracket_start) = remaining.find('[') {
        let Some(bracket_end) = remaining.rfind(']') else {
            return Err("DISSENT: header has unclosed '[' evidence list".to_owned());
        };
        if bracket_end <= bracket_start || bracket_end + 1 != remaining.len() {
            return Err("DISSENT: evidence list '[...]' must terminate the header".to_owned());
        }
        let raw_ev_list = &remaining[bracket_start + 1..bracket_end];
        for item in raw_ev_list.split(',') {
            let trimmed_ev = item.trim();
            if !trimmed_ev.is_empty() {
                evidence_ids.push(trimmed_ev.to_owned());
            }
        }
        remaining = remaining[..bracket_start].trim_end();
    }

    let (callsign, originating_contribution_id) = if let Some(paren_start) = remaining.find('(') {
        let Some(paren_end) = remaining.rfind(')') else {
            return Err("DISSENT: header has unclosed '(' contribution link".to_owned());
        };
        if paren_end <= paren_start || paren_end + 1 != remaining.len() {
            return Err("DISSENT: contribution link '(id)' must follow callsign".to_owned());
        }
        let callsign = remaining[..paren_start].trim();
        let contrib_id = remaining[paren_start + 1..paren_end].trim();
        if contrib_id.is_empty() {
            return Err("DISSENT: contribution link '(...)' must not be empty".to_owned());
        }
        (callsign, Some(contrib_id.to_owned()))
    } else {
        (remaining, None)
    };

    if !is_valid_callsign(callsign) {
        return Err(format!(
            "DISSENT: invalid callsign '{callsign}'; expected 1..={MAX_CALLSIGN_CHARS} ASCII [A-Za-z0-9_.-]"
        ));
    }

    Ok(Some(ParsedDissentLine {
        callsign: callsign.to_owned(),
        originating_contribution_id,
        evidence_ids,
        position: position.to_owned(),
    }))
}

/// Validates a structured specialist callsign token.
pub fn is_valid_callsign(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CALLSIGN_CHARS
        && value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

// ---------------------------------------------------------------------------
// OutputValidator
// ---------------------------------------------------------------------------

/// Grounded structured-output validator enforcing R015 before publication.
#[derive(Debug, Clone)]
pub struct OutputValidator {
    policy: ValidationPolicy,
}

impl Default for OutputValidator {
    fn default() -> Self {
        Self::new(ValidationPolicy::default())
    }
}

impl OutputValidator {
    pub const fn new(policy: ValidationPolicy) -> Self {
        Self { policy }
    }

    pub const fn policy(&self) -> ValidationPolicy {
        self.policy
    }

    /// Evaluates a single model draft attempt against `context`, withholding
    /// publication on any violation and allowing at most
    /// `policy.max_correction_retries` bounded correction retries.
    pub fn evaluate_attempt(
        &self,
        attempt_index: u32,
        output_type: BotOutputType,
        raw_payload: &Value,
        context: &GroundingContext,
        status_resolver: Option<&dyn EvidenceStatusResolver>,
    ) -> ValidationAttemptOutcome {
        match self.validate_value(output_type, raw_payload, context, status_resolver) {
            Ok(validated) => ValidationAttemptOutcome::Committed(Box::new(validated)),
            Err(failure) => {
                if attempt_index < self.policy.max_correction_retries {
                    let remaining_retries = self
                        .policy
                        .max_correction_retries
                        .saturating_sub(attempt_index.saturating_add(1));
                    let correction_feedback = failure.to_safe_correction_feedback();
                    ValidationAttemptOutcome::RetryRequired {
                        attempt_index,
                        remaining_retries,
                        failure,
                        correction_feedback,
                    }
                } else {
                    ValidationAttemptOutcome::FailedExplicitly {
                        attempts_made: attempt_index.saturating_add(1),
                        failure,
                    }
                }
            }
        }
    }

    /// Parses and validates a raw JSON payload produced by a harness adapter.
    pub fn validate_value(
        &self,
        output_type: BotOutputType,
        raw_payload: &Value,
        context: &GroundingContext,
        status_resolver: Option<&dyn EvidenceStatusResolver>,
    ) -> Result<ValidatedContribution, ValidationFailure> {
        let draft = parse_structured_draft(output_type, raw_payload).map_err(|issue| {
            ValidationFailure {
                issues: vec![issue],
            }
        })?;
        self.validate_draft(output_type, &draft, context, status_resolver)
    }

    /// Validates a parsed [`StructuredBotDraft`] against authorized evidence,
    /// server calculations, observation/interpretation separation, conflict
    /// preservation and deterministic linked dissent.
    pub fn validate_draft(
        &self,
        output_type: BotOutputType,
        draft: &StructuredBotDraft,
        context: &GroundingContext,
        status_resolver: Option<&dyn EvidenceStatusResolver>,
    ) -> Result<ValidatedContribution, ValidationFailure> {
        let mut issues = Vec::new();

        // 1. Validate summary text safety and non-blankness.
        // Only conversational message bodies support Markdown line breaks.
        // Check both word boundaries and markers split across lines. Preserve
        // the original for grounding and rendering. Audit text stays single-line.
        if output_type == BotOutputType::Contribution
            && self.policy.allow_conversational_without_tool_evidence
            && draft.summary.contains('\n')
        {
            let prose = draft.summary.replace("\r\n", "\n");
            validate_safe_claim_text("summary", &prose.replace('\n', " "), &mut issues);
            if issues.is_empty() {
                validate_safe_claim_text("summary", &prose.replace('\n', ""), &mut issues);
            }
        } else {
            validate_safe_claim_text("summary", &draft.summary, &mut issues);
        }

        let conversational_no_tool_evidence =
            self.policy.allow_conversational_without_tool_evidence
                && context.evidence.is_empty()
                && output_type == BotOutputType::Contribution;

        // 2. Validate top-level citations and build cited authorized evidence set.
        let mut cited_evidence_ids = BTreeSet::new();
        let mut verified_lineages: BTreeMap<CalculationId, CalculationLineage> = BTreeMap::new();

        for (idx, raw_id) in draft.citations.iter().enumerate() {
            let trimmed_id = raw_id.trim();
            if conversational_no_tool_evidence && !trimmed_id.starts_with("ev_") {
                // In plain conversational turns with zero tool evidence envelopes,
                // ignore non-`ev_*` message/conversational pointers without
                // promoting them into tool citations; fabricated `ev_*` IDs still
                // fail closed below.
                continue;
            }
            if let Some(ev_id) = verify_citation(
                raw_id,
                &format!("citations[{idx}]"),
                context,
                status_resolver,
                &mut issues,
            ) {
                cited_evidence_ids.insert(ev_id);
            }
        }

        // 3. Enforce observation vs. interpretation separation.
        let mut validated_observations = Vec::with_capacity(draft.observations.len());
        let mut surviving_observation_indices: BTreeMap<usize, usize> = BTreeMap::new();
        let mut demoted_conversational_interpretations: Vec<ValidatedInterpretation> = Vec::new();
        let mut validated_numerical_values = Vec::new();
        let mut inline_dissent_drafts: Vec<DissentLinkDraft> = Vec::new();

        if self.policy.require_observation_interpretation_separation
            && matches!(
                output_type,
                BotOutputType::Contribution
                    | BotOutputType::EvidenceSummary
                    | BotOutputType::CalculationReport
            )
            && draft.observations.is_empty()
            && draft.numerical_claims.is_empty()
        {
            issues.push(ValidationIssue::new(
                ValidationIssueCode::MissingObservationSeparation,
                "observations",
                "structured answer must separate grounded observations from interpretation and include at least one grounded observation",
            ));
        }

        for (idx, obs) in draft.observations.iter().enumerate() {
            let field_prefix = format!("observations[{idx}]");
            validate_safe_claim_text(&format!("{field_prefix}.text"), &obs.text, &mut issues);

            // Deterministically parse explicit `DISSENT:` callsign lines if embedded.
            match parse_structured_dissent_line(&obs.text) {
                Ok(Some(parsed_dissent)) => {
                    let mut combined_ev = obs.evidence_ids.clone();
                    combined_ev.extend(parsed_dissent.evidence_ids);
                    inline_dissent_drafts.push(DissentLinkDraft {
                        callsign: parsed_dissent.callsign,
                        originating_contribution_id: parsed_dissent
                            .originating_contribution_id
                            .unwrap_or_default(),
                        label: Some("challenge".to_owned()),
                        position: parsed_dissent.position,
                        rationale: None,
                        evidence_ids: combined_ev,
                    });
                }
                Ok(None) => {}
                Err(reason) => {
                    issues.push(ValidationIssue::new(
                        ValidationIssueCode::InvalidDissentAttribution,
                        format!("{field_prefix}.text"),
                        reason,
                    ));
                }
            }

            // Every material factual observation must reference at least one authorized evidence ID.
            let mut obs_ev_ids = Vec::new();
            let effective_raw_ids: Vec<&String> = if obs.evidence_ids.is_empty() {
                draft.citations.iter().collect()
            } else {
                obs.evidence_ids.iter().collect()
            };
            let cites_tool_evidence_id = effective_raw_ids
                .iter()
                .any(|raw| raw.trim().starts_with("ev_"));
            if conversational_no_tool_evidence
                && !cites_tool_evidence_id
                && obs.calculation_id.is_none()
                && obs.numerical_claims.is_empty()
            {
                // Preserve honesty: without brokered tool envelopes, never promote
                // un-cited prose into `validated_observations`; keep it as an
                // interpretation note after text-safety checks.
                demoted_conversational_interpretations.push(ValidatedInterpretation {
                    text: obs.text.trim().to_owned(),
                    supporting_evidence_ids: Vec::new(),
                    based_on_observations: Vec::new(),
                });
                continue;
            }
            if effective_raw_ids.is_empty() {
                issues.push(ValidationIssue::new(
                    ValidationIssueCode::UngroundedClaim,
                    format!("{field_prefix}.evidence_ids"),
                    "material factual observation must cite at least one authorized evidence envelope or server calculation",
                ));
            } else {
                let mut seen_obs_ev = BTreeSet::new();
                for (ev_idx, raw_id) in effective_raw_ids.iter().enumerate() {
                    if let Some(ev_id) = verify_citation(
                        raw_id,
                        &format!("{field_prefix}.evidence_ids[{ev_idx}]"),
                        context,
                        status_resolver,
                        &mut issues,
                    ) {
                        cited_evidence_ids.insert(ev_id.clone());
                        if seen_obs_ev.insert(ev_id.clone()) {
                            obs_ev_ids.push(ev_id);
                        }
                    }
                }
            }

            // Verify optional explicit calculation_id binding.
            let verified_calc_id = if let Some(raw_calc_id) = &obs.calculation_id {
                verify_calculation_reference(
                    raw_calc_id,
                    &obs_ev_ids,
                    &format!("{field_prefix}.calculation_id"),
                    context,
                    status_resolver,
                    &mut verified_lineages,
                    &mut issues,
                )
            } else {
                // Collect calculation lineage automatically when citing a derived calculation envelope.
                collect_envelopes_lineages(
                    &obs_ev_ids,
                    context,
                    status_resolver,
                    &mut verified_lineages,
                    &mut issues,
                );
                None
            };

            // Verify explicit numerical claims nested under this observation.
            for (num_idx, num_claim) in obs.numerical_claims.iter().enumerate() {
                if let Some(validated_num) = verify_numerical_claim(
                    num_claim,
                    &format!("{field_prefix}.numerical_claims[{num_idx}]"),
                    context,
                    status_resolver,
                    &mut cited_evidence_ids,
                    &mut verified_lineages,
                    &mut issues,
                ) {
                    validated_numerical_values.push(validated_num);
                }
            }

            // Verify every numeric token appearing in the observation text against cited authorized evidence.
            if self.policy.require_numerical_grounding && !obs_ev_ids.is_empty() {
                verify_text_numbers_against_evidence(
                    &obs.text,
                    &obs_ev_ids,
                    &format!("{field_prefix}.text"),
                    context,
                    &mut issues,
                );
            }

            let validated_idx = validated_observations.len();
            validated_observations.push(ValidatedObservation {
                text: obs.text.trim().to_owned(),
                evidence_ids: obs_ev_ids,
                calculation_id: verified_calc_id,
            });
            surviving_observation_indices.insert(idx, validated_idx);
        }

        // 4. Validate top-level numerical claims against authorized evidence / server calculations.
        for (idx, num_claim) in draft.numerical_claims.iter().enumerate() {
            if let Some(validated_num) = verify_numerical_claim(
                num_claim,
                &format!("numerical_claims[{idx}]"),
                context,
                status_resolver,
                &mut cited_evidence_ids,
                &mut verified_lineages,
                &mut issues,
            ) {
                validated_numerical_values.push(validated_num);
            }
        }

        // 5. Validate interpretations separately from observations.
        let mut validated_interpretations = Vec::with_capacity(
            demoted_conversational_interpretations.len() + draft.interpretations.len(),
        );
        validated_interpretations.extend(demoted_conversational_interpretations);
        for (idx, interp) in draft.interpretations.iter().enumerate() {
            let field_prefix = format!("interpretations[{idx}]");
            validate_safe_claim_text(&format!("{field_prefix}.text"), &interp.text, &mut issues);

            // Parse explicit structured `DISSENT:` callsign lines if present in interpretations.
            match parse_structured_dissent_line(&interp.text) {
                Ok(Some(parsed_dissent)) => {
                    let mut combined_ev = interp.supporting_evidence_ids.clone();
                    combined_ev.extend(parsed_dissent.evidence_ids);
                    inline_dissent_drafts.push(DissentLinkDraft {
                        callsign: parsed_dissent.callsign,
                        originating_contribution_id: parsed_dissent
                            .originating_contribution_id
                            .unwrap_or_default(),
                        label: Some("challenge".to_owned()),
                        position: parsed_dissent.position,
                        rationale: None,
                        evidence_ids: combined_ev,
                    });
                }
                Ok(None) => {}
                Err(reason) => {
                    issues.push(ValidationIssue::new(
                        ValidationIssueCode::InvalidDissentAttribution,
                        format!("{field_prefix}.text"),
                        reason,
                    ));
                }
            }

            let mut supporting_ids = Vec::new();
            let mut seen_interp_ev = BTreeSet::new();
            for (ev_idx, raw_id) in interp.supporting_evidence_ids.iter().enumerate() {
                if let Some(ev_id) = verify_citation(
                    raw_id,
                    &format!("{field_prefix}.supporting_evidence_ids[{ev_idx}]"),
                    context,
                    status_resolver,
                    &mut issues,
                ) {
                    cited_evidence_ids.insert(ev_id.clone());
                    if seen_interp_ev.insert(ev_id.clone()) {
                        supporting_ids.push(ev_id);
                    }
                }
            }

            // Ensure any observation indices referenced by an interpretation exist
            // in the surviving `validated_observations` list (never dangling to
            // out-of-range or demoted entries).
            let mut mapped_based_on = Vec::with_capacity(interp.based_on_observations.len());
            for &obs_idx in &interp.based_on_observations {
                if let Some(&mapped_idx) = surviving_observation_indices.get(&obs_idx) {
                    mapped_based_on.push(mapped_idx);
                } else {
                    issues.push(ValidationIssue::new(
                        ValidationIssueCode::MalformedOutput,
                        format!("{field_prefix}.based_on_observations"),
                        format!(
                            "interpretation references out-of-range or ungrounded observation index {obs_idx}"
                        ),
                    ));
                }
            }

            // If an interpretation states concrete numbers, they must also be grounded in
            // cited authorized evidence or server calculations (except in plain
            // conversational turns where zero tool evidence envelopes exist).
            if self.policy.require_numerical_grounding && !conversational_no_tool_evidence {
                let interp_numbers = extract_numeric_tokens(&interp.text);
                if !interp_numbers.is_empty() {
                    let scope_ids: Vec<EvidenceId> = if !supporting_ids.is_empty() {
                        supporting_ids.clone()
                    } else {
                        cited_evidence_ids.iter().cloned().collect()
                    };
                    verify_text_numbers_against_evidence(
                        &interp.text,
                        &scope_ids,
                        &format!("{field_prefix}.text"),
                        context,
                        &mut issues,
                    );
                }
            }

            validated_interpretations.push(ValidatedInterpretation {
                text: interp.text.trim().to_owned(),
                supporting_evidence_ids: supporting_ids,
                based_on_observations: mapped_based_on,
            });
        }

        // Verify numeric tokens in summary against the combined authorized cited evidence set.
        if self.policy.require_numerical_grounding && !conversational_no_tool_evidence {
            let summary_numbers = extract_numeric_tokens(&draft.summary);
            if !summary_numbers.is_empty() {
                let all_cited: Vec<EvidenceId> = cited_evidence_ids.iter().cloned().collect();
                verify_text_numbers_against_evidence(
                    &draft.summary,
                    &all_cited,
                    "summary",
                    context,
                    &mut issues,
                );
            }
        }

        // Check for any top-level `DISSENT:` line inside `summary`.
        match parse_structured_dissent_line(&draft.summary) {
            Ok(Some(parsed_dissent)) => {
                let mut combined_ev = draft.citations.clone();
                combined_ev.extend(parsed_dissent.evidence_ids);
                inline_dissent_drafts.push(DissentLinkDraft {
                    callsign: parsed_dissent.callsign,
                    originating_contribution_id: parsed_dissent
                        .originating_contribution_id
                        .unwrap_or_default(),
                    label: Some("challenge".to_owned()),
                    position: parsed_dissent.position,
                    rationale: None,
                    evidence_ids: combined_ev,
                });
            }
            Ok(None) => {}
            Err(reason) => {
                issues.push(ValidationIssue::new(
                    ValidationIssueCode::InvalidDissentAttribution,
                    "summary",
                    reason,
                ));
            }
        }

        // 6. Validate and preserve conflicting evidence.
        let mut validated_conflicts = Vec::with_capacity(draft.conflicts.len());
        let mut covered_conflict_pairs: BTreeSet<(EvidenceId, EvidenceId)> = BTreeSet::new();
        for (idx, conflict) in draft.conflicts.iter().enumerate() {
            let field_prefix = format!("conflicts[{idx}]");
            validate_safe_claim_text(
                &format!("{field_prefix}.summary"),
                &conflict.summary,
                &mut issues,
            );
            if conflict.conflict_id.trim().is_empty() {
                issues.push(ValidationIssue::new(
                    ValidationIssueCode::InvalidConflictRecord,
                    format!("{field_prefix}.conflict_id"),
                    "conflict_id must not be blank",
                ));
            }
            let left = verify_citation(
                &conflict.left_evidence_id,
                &format!("{field_prefix}.left_evidence_id"),
                context,
                status_resolver,
                &mut issues,
            );
            let right = verify_citation(
                &conflict.right_evidence_id,
                &format!("{field_prefix}.right_evidence_id"),
                context,
                status_resolver,
                &mut issues,
            );
            if let (Some(left_id), Some(right_id)) = (left, right) {
                if left_id == right_id {
                    issues.push(ValidationIssue::new(
                        ValidationIssueCode::InvalidConflictRecord,
                        field_prefix,
                        "conflict must reference two distinct evidence envelopes",
                    ));
                } else {
                    cited_evidence_ids.insert(left_id.clone());
                    cited_evidence_ids.insert(right_id.clone());
                    let pair = canonical_evidence_pair(&left_id, &right_id);
                    covered_conflict_pairs.insert(pair);
                    validated_conflicts.push(ValidatedConflict {
                        conflict_id: conflict.conflict_id.trim().to_owned(),
                        left_evidence_id: left_id,
                        right_evidence_id: right_id,
                        summary: conflict.summary.trim().to_owned(),
                    });
                }
            }
        }

        if self.policy.require_conflict_preservation {
            for required in &context.required_conflicts {
                let pair = canonical_evidence_pair(
                    &required.left_evidence_id,
                    &required.right_evidence_id,
                );
                if !covered_conflict_pairs.contains(&pair) {
                    issues.push(ValidationIssue::new(
                        ValidationIssueCode::OmittedConflictingEvidence,
                        "conflicts",
                        format!(
                            "required conflicting evidence '{}' ({} vs {}) must be preserved",
                            required.conflict_id,
                            required.left_evidence_id,
                            required.right_evidence_id
                        ),
                    ));
                }
            }
        }

        // 7. Validate structured linked dissent (explicit + parsed `DISSENT:` callsigns).
        let mut all_dissent_drafts = draft.dissent_links.clone();
        all_dissent_drafts.extend(inline_dissent_drafts);

        let mut validated_dissent_links = Vec::new();
        let mut seen_dissent_keys: BTreeSet<(String, String)> = BTreeSet::new();
        let mut linked_dissent_contribution_ids: BTreeSet<String> = BTreeSet::new();

        for (idx, dissent) in all_dissent_drafts.iter().enumerate() {
            let field_prefix = format!("dissent_links[{idx}]");
            if let Some(validated_link) = verify_dissent_link(
                dissent,
                &field_prefix,
                context,
                status_resolver,
                &mut cited_evidence_ids,
                &mut issues,
            ) {
                let dedup_key = (
                    validated_link.callsign.clone(),
                    validated_link.originating_contribution_id.clone(),
                );
                if seen_dissent_keys.insert(dedup_key) {
                    linked_dissent_contribution_ids
                        .insert(validated_link.originating_contribution_id.clone());
                    validated_dissent_links.push(validated_link);
                }
            }
        }

        if self.policy.require_dissent_linkage {
            if output_type == BotOutputType::Dissent && validated_dissent_links.is_empty() {
                issues.push(ValidationIssue::new(
                    ValidationIssueCode::UnlinkedDissentContribution,
                    "dissent_links",
                    "dissent output must link to its originating contribution via deterministic DISSENT:<CALLSIGN>(<CONTRIBUTION_ID>) attribution",
                ));
            }
            for required_contrib_id in &context.required_dissent_contribution_ids {
                if !linked_dissent_contribution_ids.contains(required_contrib_id) {
                    issues.push(ValidationIssue::new(
                        ValidationIssueCode::OmittedRequiredDissent,
                        "dissent_links",
                        format!(
                            "required originating dissent contribution '{required_contrib_id}' must be preserved and linked"
                        ),
                    ));
                }
            }
        }

        // Collect lineages for all remaining cited derived-calculation envelopes.
        let cited_vec: Vec<EvidenceId> = cited_evidence_ids.iter().cloned().collect();
        collect_envelopes_lineages(
            &cited_vec,
            context,
            status_resolver,
            &mut verified_lineages,
            &mut issues,
        );

        if !issues.is_empty() {
            return Err(ValidationFailure { issues });
        }

        Ok(ValidatedContribution {
            run_id: context.run_id.clone(),
            room_id: context.room_id.clone(),
            bot_id: context.bot_id.clone(),
            bot_version: context.bot_version,
            execution_generation: context.execution_generation,
            output_type,
            summary: draft.summary.trim().to_owned(),
            observations: validated_observations,
            interpretations: validated_interpretations,
            numerical_values: validated_numerical_values,
            conflicts: validated_conflicts,
            dissent_links: validated_dissent_links,
            cited_evidence_ids: cited_vec,
            calculation_lineages: verified_lineages.into_values().collect(),
            claims_current_live_evidence: draft.claims_current_live_evidence,
        })
    }
}

// ---------------------------------------------------------------------------
// Parsing: Both Rich StructuredBotDraft and Compact LocalAnvilAdapter Schemas
// ---------------------------------------------------------------------------

/// Parses either a rich [`StructuredBotDraft`] or one of the compact closed
/// JSON schemas emitted by `LocalAnvilAdapter::structured_output_schema`.
pub fn parse_structured_draft(
    output_type: BotOutputType,
    raw: &Value,
) -> Result<StructuredBotDraft, ValidationIssue> {
    let Some(obj) = raw.as_object() else {
        return Err(ValidationIssue::new(
            ValidationIssueCode::MalformedOutput,
            "$",
            "model output must be a JSON object",
        ));
    };

    // First try direct deserialization as rich `StructuredBotDraft` when rich keys
    // are present (`conflicts`, `dissent_links`, `numerical_claims`, or structured
    // observation objects).
    let has_rich_shape = obj.contains_key("conflicts")
        || obj.contains_key("dissent_links")
        || obj.contains_key("numerical_claims")
        || obj.contains_key("claims_current_live_evidence")
        || obj
            .get("observations")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(Value::is_object))
        || obj
            .get("interpretations")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(Value::is_object));

    if has_rich_shape {
        return serde_json::from_value::<StructuredBotDraft>(raw.clone()).map_err(|err| {
            ValidationIssue::new(
                ValidationIssueCode::MalformedOutput,
                "$",
                format!("malformed structured draft JSON: {err}"),
            )
        });
    }

    // Otherwise parse the exact compact `LocalAnvilAdapter::structured_output_schema` shape.
    match output_type {
        BotOutputType::Contribution => parse_compact_contribution(obj),
        BotOutputType::EvidenceSummary => parse_compact_evidence_summary(obj),
        BotOutputType::Dissent => parse_compact_dissent(obj),
        BotOutputType::CalculationReport => parse_compact_calculation_report(obj),
        BotOutputType::HandoffRequest => parse_compact_handoff_request(obj),
    }
}

fn require_string_field(
    obj: &serde_json::Map<String, Value>,
    field: &'static str,
) -> Result<String, ValidationIssue> {
    obj.get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            ValidationIssue::new(
                ValidationIssueCode::MalformedOutput,
                field,
                format!("required string field '{field}' is missing or not a string"),
            )
        })
}

fn optional_string_array(
    obj: &serde_json::Map<String, Value>,
    field: &'static str,
) -> Result<Vec<String>, ValidationIssue> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                let Some(s) = item.as_str() else {
                    return Err(ValidationIssue::new(
                        ValidationIssueCode::MalformedOutput,
                        format!("{field}[{idx}]"),
                        format!("'{field}[{idx}]' must be a string"),
                    ));
                };
                out.push(s.to_owned());
            }
            Ok(out)
        }
        Some(_) => Err(ValidationIssue::new(
            ValidationIssueCode::MalformedOutput,
            field,
            format!("'{field}' must be an array of strings or null"),
        )),
    }
}

fn optional_citation_array(
    obj: &serde_json::Map<String, Value>,
    field: &'static str,
) -> Result<Vec<String>, ValidationIssue> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                if let Some(s) = item.as_str() {
                    out.push(s.to_owned());
                } else if let Some(ev_id) = item
                    .as_object()
                    .and_then(|map| map.get("evidence_id"))
                    .and_then(Value::as_str)
                {
                    out.push(ev_id.to_owned());
                } else {
                    return Err(ValidationIssue::new(
                        ValidationIssueCode::MalformedOutput,
                        format!("{field}[{idx}]"),
                        format!(
                            "'{field}[{idx}]' must be an evidence_id string or materialized citation object"
                        ),
                    ));
                }
            }
            Ok(out)
        }
        Some(_) => Err(ValidationIssue::new(
            ValidationIssueCode::MalformedOutput,
            field,
            format!("'{field}' must be an array of citation references or null"),
        )),
    }
}

fn optional_receipt_id(
    obj: &serde_json::Map<String, Value>,
) -> Result<Option<String>, ValidationIssue> {
    match obj.get("receipt_id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(ValidationIssue::new(
            ValidationIssueCode::MalformedOutput,
            "receipt_id",
            "'receipt_id' must be a string or null",
        )),
    }
}

fn reject_unknown_keys(
    obj: &serde_json::Map<String, Value>,
    allowed: &[&str],
) -> Result<(), ValidationIssue> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            let safe_key = sanitize_and_cap_feedback_fragment(key, MAX_UNKNOWN_KEY_PREVIEW_BYTES);
            return Err(ValidationIssue::new(
                ValidationIssueCode::MalformedOutput,
                safe_key.clone(),
                format!("unexpected property '{safe_key}' in structured output"),
            ));
        }
    }
    Ok(())
}

fn parse_compact_contribution(
    obj: &serde_json::Map<String, Value>,
) -> Result<StructuredBotDraft, ValidationIssue> {
    reject_unknown_keys(
        obj,
        &[
            "summary",
            "observations",
            "interpretations",
            "citations",
            "receipt_id",
        ],
    )?;
    let summary = require_string_field(obj, "summary")?;
    let citations = optional_citation_array(obj, "citations")?;
    let obs_strings = optional_string_array(obj, "observations")?;
    let interp_strings = optional_string_array(obj, "interpretations")?;
    let receipt_id = optional_receipt_id(obj)?;

    let observations = obs_strings
        .into_iter()
        .map(|text| ObservationClaim {
            text,
            evidence_ids: citations.clone(),
            calculation_id: None,
            numerical_claims: Vec::new(),
        })
        .collect();
    let interpretations = interp_strings
        .into_iter()
        .map(|text| InterpretationNote {
            text,
            supporting_evidence_ids: Vec::new(),
            based_on_observations: Vec::new(),
        })
        .collect();

    Ok(StructuredBotDraft {
        summary,
        observations,
        interpretations,
        numerical_claims: Vec::new(),
        conflicts: Vec::new(),
        dissent_links: Vec::new(),
        citations,
        claims_current_live_evidence: false,
        receipt_id,
    })
}

fn parse_compact_evidence_summary(
    obj: &serde_json::Map<String, Value>,
) -> Result<StructuredBotDraft, ValidationIssue> {
    reject_unknown_keys(obj, &["summary", "citations", "gaps", "receipt_id"])?;
    let summary = require_string_field(obj, "summary")?;
    let citations = optional_citation_array(obj, "citations")?;
    let gaps = optional_string_array(obj, "gaps")?;
    let receipt_id = optional_receipt_id(obj)?;

    let observations = if citations.is_empty() {
        Vec::new()
    } else {
        vec![ObservationClaim {
            text: summary.clone(),
            evidence_ids: citations.clone(),
            calculation_id: None,
            numerical_claims: Vec::new(),
        }]
    };
    let interpretations = gaps
        .into_iter()
        .map(|gap| InterpretationNote {
            text: gap,
            supporting_evidence_ids: Vec::new(),
            based_on_observations: Vec::new(),
        })
        .collect();

    Ok(StructuredBotDraft {
        summary,
        observations,
        interpretations,
        numerical_claims: Vec::new(),
        conflicts: Vec::new(),
        dissent_links: Vec::new(),
        citations,
        claims_current_live_evidence: false,
        receipt_id,
    })
}

fn parse_compact_dissent(
    obj: &serde_json::Map<String, Value>,
) -> Result<StructuredBotDraft, ValidationIssue> {
    reject_unknown_keys(
        obj,
        &["summary", "counter_evidence", "target_ref", "receipt_id"],
    )?;
    let summary = require_string_field(obj, "summary")?;
    let counter_evidence = optional_citation_array(obj, "counter_evidence")?;
    let receipt_id = optional_receipt_id(obj)?;
    let target_ref = match obj.get("target_ref") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(ValidationIssue::new(
                ValidationIssueCode::MalformedOutput,
                "target_ref",
                "'target_ref' must be a string or null",
            ));
        }
    };

    let mut dissent_links = Vec::new();
    if let Ok(Some(parsed)) = parse_structured_dissent_line(&summary) {
        let mut ev = counter_evidence.clone();
        ev.extend(parsed.evidence_ids);
        dissent_links.push(DissentLinkDraft {
            callsign: parsed.callsign,
            originating_contribution_id: parsed
                .originating_contribution_id
                .or(target_ref)
                .unwrap_or_default(),
            label: Some("objection".to_owned()),
            position: parsed.position,
            rationale: None,
            evidence_ids: ev,
        });
    } else if let Some(target) = target_ref {
        // Explicit target_ref without a `DISSENT:` callsign still triggers structured
        // callsign attribution validation (empty callsign -> InvalidDissentAttribution).
        dissent_links.push(DissentLinkDraft {
            callsign: String::new(),
            originating_contribution_id: target,
            label: Some("objection".to_owned()),
            position: summary.clone(),
            rationale: None,
            evidence_ids: counter_evidence.clone(),
        });
    }

    let observations = if counter_evidence.is_empty() {
        Vec::new()
    } else {
        vec![ObservationClaim {
            text: summary.clone(),
            evidence_ids: counter_evidence.clone(),
            calculation_id: None,
            numerical_claims: Vec::new(),
        }]
    };

    Ok(StructuredBotDraft {
        summary,
        observations,
        interpretations: Vec::new(),
        numerical_claims: Vec::new(),
        conflicts: Vec::new(),
        dissent_links,
        citations: counter_evidence,
        claims_current_live_evidence: false,
        receipt_id,
    })
}

fn parse_compact_calculation_report(
    obj: &serde_json::Map<String, Value>,
) -> Result<StructuredBotDraft, ValidationIssue> {
    reject_unknown_keys(obj, &["summary", "calculations", "citations", "receipt_id"])?;
    let summary = require_string_field(obj, "summary")?;
    let citations = optional_citation_array(obj, "citations")?;
    let receipt_id = optional_receipt_id(obj)?;
    let Some(calcs) = obj.get("calculations").and_then(Value::as_array) else {
        return Err(ValidationIssue::new(
            ValidationIssueCode::MalformedOutput,
            "calculations",
            "'calculations' must be an array of calculation objects",
        ));
    };

    let default_ev_id = citations.first().cloned().unwrap_or_default();
    let mut numerical_claims = Vec::with_capacity(calcs.len());
    for (idx, item) in calcs.iter().enumerate() {
        let Some(calc_obj) = item.as_object() else {
            return Err(ValidationIssue::new(
                ValidationIssueCode::MalformedOutput,
                format!("calculations[{idx}]"),
                "calculation entry must be a JSON object",
            ));
        };
        reject_unknown_keys(calc_obj, &["label", "value", "unit"])?;
        let label = require_string_field(calc_obj, "label")?;
        let value = require_string_field(calc_obj, "value")?;
        let unit = match calc_obj.get("unit") {
            None | Some(Value::Null) => None,
            Some(Value::String(u)) => Some(u.clone()),
            Some(_) => {
                return Err(ValidationIssue::new(
                    ValidationIssueCode::MalformedOutput,
                    format!("calculations[{idx}].unit"),
                    "calculation 'unit' must be a string or null",
                ));
            }
        };
        numerical_claims.push(NumericalClaim {
            label,
            value,
            unit,
            evidence_id: default_ev_id.clone(),
            calculation_id: None,
        });
    }

    let observations = if citations.is_empty() {
        Vec::new()
    } else {
        vec![ObservationClaim {
            text: summary.clone(),
            evidence_ids: citations.clone(),
            calculation_id: None,
            numerical_claims: Vec::new(),
        }]
    };

    Ok(StructuredBotDraft {
        summary,
        observations,
        interpretations: Vec::new(),
        numerical_claims,
        conflicts: Vec::new(),
        dissent_links: Vec::new(),
        citations,
        claims_current_live_evidence: false,
        receipt_id,
    })
}

fn parse_compact_handoff_request(
    obj: &serde_json::Map<String, Value>,
) -> Result<StructuredBotDraft, ValidationIssue> {
    reject_unknown_keys(
        obj,
        &[
            "summary",
            "target_role",
            "question",
            "citations",
            "receipt_id",
        ],
    )?;
    let summary = require_string_field(obj, "summary")?;
    let _target_role = require_string_field(obj, "target_role")?;
    let question = require_string_field(obj, "question")?;
    let citations = optional_citation_array(obj, "citations")?;
    let receipt_id = optional_receipt_id(obj)?;

    Ok(StructuredBotDraft {
        summary,
        observations: Vec::new(),
        interpretations: vec![InterpretationNote {
            text: question,
            supporting_evidence_ids: citations.clone(),
            based_on_observations: Vec::new(),
        }],
        numerical_claims: Vec::new(),
        conflicts: Vec::new(),
        dissent_links: Vec::new(),
        citations,
        claims_current_live_evidence: false,
        receipt_id,
    })
}

// ---------------------------------------------------------------------------
// Internal Verification Helpers
// ---------------------------------------------------------------------------

fn validate_safe_claim_text(field: &str, text: &str, issues: &mut Vec<ValidationIssue>) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        issues.push(ValidationIssue::new(
            ValidationIssueCode::MalformedOutput,
            field,
            "text field must not be blank",
        ));
        return;
    }
    if trimmed.chars().count() > MAX_CLAIM_TEXT_CHARS {
        issues.push(ValidationIssue::new(
            ValidationIssueCode::MalformedOutput,
            field,
            format!("text field exceeds {MAX_CLAIM_TEXT_CHARS} characters"),
        ));
    }
    if contains_forbidden_runtime_content(trimmed) {
        issues.push(ValidationIssue::new(
            ValidationIssueCode::ForbiddenContent,
            field,
            "output contains forbidden credentials, private reasoning, raw process streams or private path/host markers",
        ));
    }
}

/// Verifies a single citation ID against the authorized evidence pool and optional
/// live [`EvidenceStatusResolver`], distinguishing invented, revoked and unauthorized citations.
fn verify_citation(
    raw_id: &str,
    field: &str,
    context: &GroundingContext,
    status_resolver: Option<&dyn EvidenceStatusResolver>,
    issues: &mut Vec<ValidationIssue>,
) -> Option<EvidenceId> {
    let Ok(ev_id) = EvidenceId::parse(raw_id) else {
        issues.push(
            ValidationIssue::new(
                ValidationIssueCode::InventedCitation,
                field,
                format!("citation '{raw_id}' is not a valid evidence identifier"),
            )
            .with_evidence_id(raw_id),
        );
        return None;
    };

    let Some(entry) = context.evidence.get(&ev_id) else {
        // Check resolver in case the evidence existed historically but was revoked.
        if let Some(status) = status_resolver.and_then(|r| r.status_for(&ev_id)) {
            if status.revoked || status.visibility == EvidenceVisibility::RedactedAfterRevocation {
                issues.push(
                    ValidationIssue::new(
                        ValidationIssueCode::RevokedCitation,
                        field,
                        format!("citation '{ev_id}' has been revoked and cannot be published"),
                    )
                    .with_evidence_id(ev_id.as_str()),
                );
                return None;
            }
        }
        issues.push(
            ValidationIssue::new(
                ValidationIssueCode::InventedCitation,
                field,
                format!("citation '{ev_id}' does not match any authorized evidence envelope"),
            )
            .with_evidence_id(ev_id.as_str()),
        );
        return None;
    };

    // 1. Check envelope & live resolver revocation status.
    let live_status = status_resolver.and_then(|r| r.status_for(&ev_id));
    if entry.envelope.revoked
        || entry.envelope.visibility == EvidenceVisibility::RedactedAfterRevocation
        || live_status.as_ref().is_some_and(|s| {
            s.revoked || s.visibility == EvidenceVisibility::RedactedAfterRevocation
        })
    {
        issues.push(
            ValidationIssue::new(
                ValidationIssueCode::RevokedCitation,
                field,
                format!("citation '{ev_id}' has been revoked and cannot be published"),
            )
            .with_evidence_id(ev_id.as_str()),
        );
        return None;
    }

    // 2. Check audience authorization (pre-disclosure & cross-room / private-owner isolation).
    if !entry.authorized_for_audience {
        issues.push(
            ValidationIssue::new(
                ValidationIssueCode::UnauthorizedCitation,
                field,
                format!("citation '{ev_id}' is not authorized for the target disclosure audience"),
            )
            .with_evidence_id(ev_id.as_str()),
        );
        return None;
    }

    if !check_audience_compatibility(entry, live_status.as_ref(), &context.target_audience) {
        issues.push(
            ValidationIssue::new(
                ValidationIssueCode::UnauthorizedCitation,
                field,
                format!(
                    "citation '{ev_id}' violates visibility or room/owner boundary for target audience"
                ),
            )
            .with_evidence_id(ev_id.as_str()),
        );
        return None;
    }

    // 3. Validate envelope internal provenance invariants.
    if entry.envelope.validate().is_err() {
        issues.push(
            ValidationIssue::new(
                ValidationIssueCode::InvalidCalculationLineage,
                field,
                format!("cited evidence envelope '{ev_id}' failed integrity validation"),
            )
            .with_evidence_id(ev_id.as_str()),
        );
        return None;
    }

    // 4. If derived calculation, verify all input_evidence_ids are also non-revoked and authorized!
    if let Some(lineage) = &entry.envelope.calculation_lineage {
        for input_id in &lineage.input_evidence_ids {
            let input_live = status_resolver.and_then(|r| r.status_for(input_id));
            if input_live.as_ref().is_some_and(|s| {
                s.revoked || s.visibility == EvidenceVisibility::RedactedAfterRevocation
            }) {
                issues.push(
                    ValidationIssue::new(
                        ValidationIssueCode::RevokedCitation,
                        field,
                        format!(
                            "derived calculation '{ev_id}' depends on revoked input evidence '{input_id}'"
                        ),
                    )
                    .with_evidence_id(input_id.as_str()),
                );
                return None;
            }
            if let Some(input_entry) = context.evidence.get(input_id) {
                if input_entry.envelope.revoked
                    || input_entry.envelope.visibility
                        == EvidenceVisibility::RedactedAfterRevocation
                {
                    issues.push(
                        ValidationIssue::new(
                            ValidationIssueCode::RevokedCitation,
                            field,
                            format!(
                                "derived calculation '{ev_id}' depends on revoked input evidence '{input_id}'"
                            ),
                        )
                        .with_evidence_id(input_id.as_str()),
                    );
                    return None;
                }
                if !input_entry.authorized_for_audience
                    || !check_audience_compatibility(
                        input_entry,
                        input_live.as_ref(),
                        &context.target_audience,
                    )
                {
                    issues.push(
                        ValidationIssue::new(
                            ValidationIssueCode::UnauthorizedCitation,
                            field,
                            format!(
                                "derived calculation '{ev_id}' depends on unauthorized input evidence '{input_id}'"
                            ),
                        )
                        .with_evidence_id(input_id.as_str()),
                    );
                    return None;
                }
            }
        }
    }

    Some(ev_id)
}

fn check_audience_compatibility(
    entry: &AuthorizedEvidence,
    live_status: Option<&EvidenceRecordStatus>,
    audience: &DisclosureAudience,
) -> bool {
    let effective_visibility = live_status.map_or(entry.envelope.visibility, |status| {
        entry
            .envelope
            .visibility
            .most_restrictive(status.visibility)
    });
    match audience {
        DisclosureAudience::Room(target_room) => {
            if effective_visibility != EvidenceVisibility::Room {
                return false;
            }
            if entry
                .origin_room_id
                .as_ref()
                .is_some_and(|origin| origin != target_room)
            {
                return false;
            }
            if live_status
                .and_then(|status| status.room_id.as_ref())
                .is_some_and(|status_room| status_room != target_room)
            {
                return false;
            }
            true
        }
        DisclosureAudience::PrivateOwner(target_owner) => match effective_visibility {
            EvidenceVisibility::RedactedAfterRevocation => false,
            EvidenceVisibility::Room => true,
            EvidenceVisibility::PrivateOwner => {
                if entry
                    .owner_principal_id
                    .as_ref()
                    .is_some_and(|owner| owner != target_owner)
                {
                    return false;
                }
                if live_status
                    .and_then(|status| status.owner_principal_id.as_ref())
                    .is_some_and(|status_owner| status_owner != target_owner)
                {
                    return false;
                }
                true
            }
        },
    }
}

fn collect_envelopes_lineages(
    ev_ids: &[EvidenceId],
    context: &GroundingContext,
    _status_resolver: Option<&dyn EvidenceStatusResolver>,
    verified_lineages: &mut BTreeMap<CalculationId, CalculationLineage>,
    issues: &mut Vec<ValidationIssue>,
) {
    for ev_id in ev_ids {
        let Some(entry) = context.evidence.get(ev_id) else {
            continue;
        };
        if entry.envelope.effect_class == ToolEffectClass::DerivedCalculation {
            match &entry.envelope.calculation_lineage {
                Some(lineage) => {
                    if lineage.validate().is_ok() {
                        verified_lineages
                            .entry(lineage.calculation_id.clone())
                            .or_insert_with(|| lineage.clone());
                    } else {
                        issues.push(
                            ValidationIssue::new(
                                ValidationIssueCode::InvalidCalculationLineage,
                                "calculation_lineage",
                                format!(
                                    "derived calculation envelope '{ev_id}' has invalid calculation lineage"
                                ),
                            )
                            .with_evidence_id(ev_id.as_str()),
                        );
                    }
                }
                None => {
                    issues.push(
                        ValidationIssue::new(
                            ValidationIssueCode::InvalidCalculationLineage,
                            "calculation_lineage",
                            format!(
                                "derived calculation envelope '{ev_id}' is missing required calculation lineage"
                            ),
                        )
                        .with_evidence_id(ev_id.as_str()),
                    );
                }
            }
        }
    }
}

fn verify_calculation_reference(
    raw_calc_id: &str,
    cited_ev_ids: &[EvidenceId],
    field: &str,
    context: &GroundingContext,
    _status_resolver: Option<&dyn EvidenceStatusResolver>,
    verified_lineages: &mut BTreeMap<CalculationId, CalculationLineage>,
    issues: &mut Vec<ValidationIssue>,
) -> Option<CalculationId> {
    let Ok(calc_id) = CalculationId::parse(raw_calc_id) else {
        issues.push(ValidationIssue::new(
            ValidationIssueCode::InvalidCalculationLineage,
            field,
            format!("invalid calculation_id '{raw_calc_id}'"),
        ));
        return None;
    };

    for ev_id in cited_ev_ids {
        if let Some(lineage) = context
            .evidence
            .get(ev_id)
            .and_then(|entry| entry.envelope.calculation_lineage.as_ref())
        {
            if lineage.calculation_id == calc_id {
                if lineage.validate().is_ok() {
                    verified_lineages
                        .entry(calc_id.clone())
                        .or_insert_with(|| lineage.clone());
                    return Some(calc_id);
                }
                issues.push(ValidationIssue::new(
                    ValidationIssueCode::InvalidCalculationLineage,
                    field,
                    format!("calculation lineage '{calc_id}' failed integrity checks"),
                ));
                return None;
            }
        }
    }

    issues.push(ValidationIssue::new(
        ValidationIssueCode::InvalidCalculationLineage,
        field,
        format!("calculation_id '{calc_id}' does not match any cited derived calculation envelope"),
    ));
    None
}

fn verify_numerical_claim(
    claim: &NumericalClaim,
    field: &str,
    context: &GroundingContext,
    status_resolver: Option<&dyn EvidenceStatusResolver>,
    cited_evidence_ids: &mut BTreeSet<EvidenceId>,
    verified_lineages: &mut BTreeMap<CalculationId, CalculationLineage>,
    issues: &mut Vec<ValidationIssue>,
) -> Option<ValidatedNumericalValue> {
    validate_safe_claim_text(&format!("{field}.label"), &claim.label, issues);
    validate_safe_claim_text(&format!("{field}.value"), &claim.value, issues);
    if let Some(unit) = &claim.unit {
        validate_safe_claim_text(&format!("{field}.unit"), unit, issues);
    }

    let ev_id = verify_citation(
        &claim.evidence_id,
        &format!("{field}.evidence_id"),
        context,
        status_resolver,
        issues,
    )?;
    cited_evidence_ids.insert(ev_id.clone());

    let entry = context.evidence.get(&ev_id)?;
    let server_calculated = entry.envelope.calculation_lineage.is_some();

    let calc_id = if let Some(raw_calc_id) = &claim.calculation_id {
        verify_calculation_reference(
            raw_calc_id,
            std::slice::from_ref(&ev_id),
            &format!("{field}.calculation_id"),
            context,
            status_resolver,
            verified_lineages,
            issues,
        )
    } else if let Some(lineage) = &entry.envelope.calculation_lineage {
        if lineage.validate().is_ok() {
            verified_lineages
                .entry(lineage.calculation_id.clone())
                .or_insert_with(|| lineage.clone());
            Some(lineage.calculation_id.clone())
        } else {
            None
        }
    } else {
        None
    };

    let extracted = extract_numeric_tokens(&claim.value);
    if extracted.is_empty() {
        issues.push(ValidationIssue::new(
            ValidationIssueCode::UngroundedNumericalValue,
            format!("{field}.value"),
            format!(
                "numerical claim '{}' value '{}' does not contain a verifiable number",
                claim.label, claim.value
            ),
        ));
        return None;
    }

    let corpus = build_authorized_numeric_corpus(&entry.envelope);
    for num in &extracted {
        if !corpus.matches(num) {
            issues.push(
                ValidationIssue::new(
                    ValidationIssueCode::UngroundedNumericalValue,
                    format!("{field}.value"),
                    format!(
                        "numerical value '{}' for '{}' is not grounded in authorized evidence '{ev_id}'",
                        num.raw, claim.label
                    ),
                )
                .with_evidence_id(ev_id.as_str()),
            );
            return None;
        }
    }

    Some(ValidatedNumericalValue {
        label: claim.label.trim().to_owned(),
        value: claim.value.trim().to_owned(),
        unit: claim.unit.as_ref().map(|u| u.trim().to_owned()),
        evidence_id: ev_id,
        calculation_id: calc_id,
        server_calculated,
    })
}

fn verify_text_numbers_against_evidence(
    text: &str,
    ev_ids: &[EvidenceId],
    field: &str,
    context: &GroundingContext,
    issues: &mut Vec<ValidationIssue>,
) {
    let numbers = extract_numeric_tokens(text);
    if numbers.is_empty() {
        return;
    }
    let mut combined = AuthorizedNumericCorpus::default();
    for ev_id in ev_ids {
        if let Some(entry) = context.evidence.get(ev_id) {
            combined.merge_envelope(&entry.envelope);
        }
    }

    for num in numbers {
        if !combined.matches(&num) {
            issues.push(ValidationIssue::new(
                ValidationIssueCode::UngroundedNumericalValue,
                field,
                format!(
                    "numerical value '{}' is not supported by any cited authorized evidence or server calculation",
                    num.raw
                ),
            ));
        }
    }
}

fn verify_dissent_link(
    dissent: &DissentLinkDraft,
    field: &str,
    context: &GroundingContext,
    status_resolver: Option<&dyn EvidenceStatusResolver>,
    cited_evidence_ids: &mut BTreeSet<EvidenceId>,
    issues: &mut Vec<ValidationIssue>,
) -> Option<ValidatedDissentLink> {
    let callsign = dissent.callsign.trim();
    if !is_valid_callsign(callsign) {
        issues.push(ValidationIssue::new(
            ValidationIssueCode::InvalidDissentAttribution,
            format!("{field}.callsign"),
            "dissent attribution requires a valid deterministic callsign (e.g. DISSENT:RISK(contrib_1): ...)",
        ));
        return None;
    }

    validate_safe_claim_text(&format!("{field}.position"), &dissent.position, issues);
    if let Some(rationale) = &dissent.rationale {
        validate_safe_claim_text(&format!("{field}.rationale"), rationale, issues);
    }

    // Resolve originating contribution ID deterministically (explicit ID or unique callsign lookup).
    let resolved_contrib: &KnownContribution = if !dissent
        .originating_contribution_id
        .trim()
        .is_empty()
    {
        let contrib_id = dissent.originating_contribution_id.trim();
        let Some(known) = context.known_contributions.get(contrib_id) else {
            issues.push(ValidationIssue::new(
                ValidationIssueCode::UnlinkedDissentContribution,
                format!("{field}.originating_contribution_id"),
                format!(
                    "dissent originating contribution '{contrib_id}' does not exist in room context"
                ),
            ));
            return None;
        };
        if !known.author_callsign.eq_ignore_ascii_case(callsign) {
            issues.push(ValidationIssue::new(
                ValidationIssueCode::InvalidDissentAttribution,
                format!("{field}.callsign"),
                format!(
                    "dissent callsign '{callsign}' does not match originating contribution '{contrib_id}' author callsign '{}'",
                    known.author_callsign
                ),
            ));
            return None;
        }
        known
    } else {
        let matches: Vec<&KnownContribution> = context
            .known_contributions
            .values()
            .filter(|c| c.author_callsign.eq_ignore_ascii_case(callsign))
            .collect();
        if matches.len() != 1 {
            issues.push(ValidationIssue::new(
                ValidationIssueCode::UnlinkedDissentContribution,
                format!("{field}.originating_contribution_id"),
                format!(
                    "dissent callsign '{callsign}' must explicitly specify originating_contribution_id (matched {} known contributions)",
                    matches.len()
                ),
            ));
            return None;
        }
        matches[0]
    };

    let mut verified_ev_ids = Vec::new();
    let mut seen_ev = BTreeSet::new();
    let ev_candidates: Vec<String> = if dissent.evidence_ids.is_empty() {
        resolved_contrib
            .evidence_ids
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect()
    } else {
        dissent.evidence_ids.clone()
    };

    for (ev_idx, raw_id) in ev_candidates.iter().enumerate() {
        if let Some(ev_id) = verify_citation(
            raw_id,
            &format!("{field}.evidence_ids[{ev_idx}]"),
            context,
            status_resolver,
            issues,
        ) {
            cited_evidence_ids.insert(ev_id.clone());
            if seen_ev.insert(ev_id.clone()) {
                verified_ev_ids.push(ev_id);
            }
        }
    }

    if verified_ev_ids.is_empty() {
        issues.push(ValidationIssue::new(
            ValidationIssueCode::UngroundedClaim,
            format!("{field}.evidence_ids"),
            format!(
                "dissent link for '{callsign}' ({}) must cite at least one authorized evidence envelope",
                resolved_contrib.contribution_id
            ),
        ));
        return None;
    }

    let label = match dissent.label.as_deref().map(str::trim) {
        Some("objection") => "objection".to_owned(),
        _ => "challenge".to_owned(),
    };
    let position = dissent.position.trim().to_owned();
    let rendered_attribution = format!(
        "{DISSENT_PREFIX}{}({}): {}",
        resolved_contrib.author_callsign, resolved_contrib.contribution_id, position
    );

    Some(ValidatedDissentLink {
        callsign: resolved_contrib.author_callsign.clone(),
        originating_contribution_id: resolved_contrib.contribution_id.clone(),
        originating_principal_id: resolved_contrib.author_principal_id.clone(),
        label,
        position,
        rationale: dissent.rationale.as_ref().map(|r| r.trim().to_owned()),
        evidence_ids: verified_ev_ids,
        rendered_attribution,
    })
}

fn canonical_evidence_pair(a: &EvidenceId, b: &EvidenceId) -> (EvidenceId, EvidenceId) {
    if a <= b {
        (a.clone(), b.clone())
    } else {
        (b.clone(), a.clone())
    }
}

// ---------------------------------------------------------------------------
// Deterministic Numeric Extraction & Grounding Corpus
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct ExtractedNumber {
    raw: String,
    value: f64,
}

#[derive(Debug, Default)]
struct AuthorizedNumericCorpus {
    values: Vec<f64>,
    exact_strings: BTreeSet<String>,
}

impl AuthorizedNumericCorpus {
    fn push_value(&mut self, value: f64) {
        if value.is_finite() {
            self.values.push(value);
        }
    }

    fn merge_envelope(&mut self, envelope: &EvidenceEnvelope) {
        self.collect_json_value(None, &envelope.output);
    }

    fn collect_json_value(&mut self, key: Option<&str>, value: &Value) {
        match value {
            Value::Number(num) => {
                if let Some(v) = num.as_f64() {
                    self.push_value(v);
                    // Derive canonical financial display projections for exact integer
                    // `terminalq-finance` fields so formatted currency/percentage claims
                    // match deterministically without ad-hoc guessing.
                    if let Some(k) = key {
                        if k.ends_with("_cents") {
                            self.push_value(v / 100.0);
                        } else if k.ends_with("_tenths_pct") || k == "pts_tenths" {
                            self.push_value(v / 10.0);
                            self.push_value(v.abs() / 10.0);
                        } else if k.ends_with("_bps") {
                            self.push_value(v / 100.0);
                            self.push_value(v.abs() / 100.0);
                        }
                    }
                }
            }
            Value::String(s) => {
                let normalized = normalize_numeric_display(s);
                if !normalized.is_empty() {
                    self.exact_strings.insert(normalized);
                }
                for extracted in extract_numeric_tokens(s) {
                    self.push_value(extracted.value);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.collect_json_value(key, item);
                }
            }
            Value::Object(map) => {
                for (k, v) in map {
                    self.collect_json_value(Some(k.as_str()), v);
                }
            }
            Value::Null | Value::Bool(_) => {}
        }
    }

    fn matches(&self, candidate: &ExtractedNumber) -> bool {
        let normalized = normalize_numeric_display(&candidate.raw);
        if self.exact_strings.contains(&normalized) {
            return true;
        }
        self.values.iter().any(|&known| {
            let diff = (known - candidate.value).abs();
            let scale = known.abs().max(candidate.value.abs());
            diff <= NUMERIC_ABSOLUTE_TOLERANCE || diff <= scale * NUMERIC_RELATIVE_TOLERANCE
        })
    }
}

fn build_authorized_numeric_corpus(envelope: &EvidenceEnvelope) -> AuthorizedNumericCorpus {
    let mut corpus = AuthorizedNumericCorpus::default();
    corpus.merge_envelope(envelope);
    corpus
}

fn normalize_numeric_display(raw: &str) -> String {
    raw.trim()
        .replace('\u{00A0}', " ")
        .replace('\u{2212}', "-")
        .replace(',', "")
}

/// Deterministically extracts numerical tokens (integers, decimals, currency
/// amounts, percentages, basis points, signed values) while skipping
/// identifiers (`ev_01`, `doc_2026`), semantic versions (`v1.0.0`), and ISO
/// dates/timestamps (`2026-01-10T09:00:00Z`).
fn extract_numeric_tokens(text: &str) -> Vec<ExtractedNumber> {
    let mut out = Vec::new();
    // Strip deterministic `DISSENT:<CALLSIGN>(<CONTRIB_ID>)[...]:` header so
    // contribution/evidence IDs inside the structured prefix are not scanned as numbers.
    let body = if let Some(rest) = text.trim_start().strip_prefix(DISSENT_PREFIX) {
        rest.split_once(':').map_or(text, |(_, pos)| pos)
    } else {
        text
    };

    for raw_word in body.split(|c: char| {
        c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | ';' | '"' | '\'')
    }) {
        let word = raw_word.trim_matches(|c: char| matches!(c, ',' | '.' | ':' | '!' | '?'));
        if word.is_empty() {
            continue;
        }
        if is_non_numerical_identifier_or_date(word) {
            continue;
        }
        if let Some(parsed) = parse_numeric_word(word) {
            out.push(parsed);
        }
    }
    out
}

fn is_non_numerical_identifier_or_date(word: &str) -> bool {
    // Skip identifiers with underscores or letters adjacent to digits (e.g., `ev_01`, `v1.0.0`, `Q4`).
    if word.contains('_') || word.contains("://") || word.contains('/') {
        return true;
    }
    // Skip ISO dates like `2026-01-10` or timestamps `2026-01-10T09:00:00Z`.
    if word.len() >= 10
        && word.as_bytes().get(4) == Some(&b'-')
        && word.as_bytes().get(7) == Some(&b'-')
        && word.bytes().take(4).all(|b| b.is_ascii_digit())
    {
        return true;
    }
    // Skip semver like `1.0.0` (more than one dot).
    if word.bytes().filter(|&b| b == b'.').count() > 1 {
        return true;
    }
    // Skip words containing ASCII letters except recognized numeric unit suffixes
    // (`%`, `bps`, `pts`, `k`, `m`, `b`).
    let stripped = strip_numeric_affixes(word);
    stripped.chars().any(|c| c.is_ascii_alphabetic())
}

fn strip_numeric_affixes(word: &str) -> &str {
    let mut s = word.trim();
    s = s.trim_start_matches(['~', '≈', '$', '+', '-', '\u{2212}']);
    if let Some(rest) = s.strip_suffix('%') {
        s = rest;
    } else if let Some(rest) = s.strip_suffix("bps") {
        s = rest;
    } else if let Some(rest) = s.strip_suffix("pts") {
        s = rest;
    }
    s
}

fn parse_numeric_word(word: &str) -> Option<ExtractedNumber> {
    let normalized = word
        .replace('\u{2212}', "-")
        .replace(['~', '≈', '$', ','], "");
    let trimmed = normalized
        .strip_suffix('%')
        .or_else(|| normalized.strip_suffix("bps"))
        .or_else(|| normalized.strip_suffix("pts"))
        .unwrap_or(&normalized);

    if trimmed.is_empty() || !trimmed.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.'))
    {
        return None;
    }

    let value = trimmed.parse::<f64>().ok()?;
    if !value.is_finite() {
        return None;
    }
    Some(ExtractedNumber {
        raw: word.to_owned(),
        value,
    })
}

#[cfg(test)]
mod conversational_live_tests {
    use super::*;
    use serde_json::json;

    fn empty_grounding_context() -> GroundingContext {
        GroundingContext::new(
            RoomId::parse("room_live_chat").expect("valid room id"),
            BotRunId::parse("run_live_chat_1").expect("valid run id"),
            BotId::parse("bot_general_assistant").expect("valid bot id"),
            BotVersion::new(1).expect("valid version"),
            ExecutionGeneration::new(1).expect("valid generation"),
            DisclosureAudience::Room(RoomId::parse("room_live_chat").expect("valid room id")),
        )
    }

    #[test]
    fn conversational_live_policy_accepts_compact_model_reply_without_tool_evidence() {
        let validator = OutputValidator::new(ValidationPolicy {
            require_observation_interpretation_separation: false,
            allow_conversational_without_tool_evidence: true,
            ..ValidationPolicy::default()
        });
        let payload = json!({
            "summary": "Pinterest, Inc. trades on the NYSE under the ticker PINS (founded 2010).",
            "observations": [
                "Room message seq 32 asks for the Pinterest stock ticker."
            ],
            "interpretations": [
                "Higher 10-year Treasury yields around 4.5% typically compress growth multiples."
            ],
            "citations": [
                "msg:ctb_46cb403594ae81db9ad5c4c3, seq 32"
            ]
        });

        let validated = validator
            .validate_value(
                BotOutputType::Contribution,
                &payload,
                &empty_grounding_context(),
                None,
            )
            .expect("conversational live output should validate cleanly");
        assert!(validated.summary.contains("PINS"));
        // Never fabricates tool observations or tool citations when no tool evidence exists.
        assert!(validated.observations.is_empty());
        assert!(validated.cited_evidence_ids.is_empty());
        assert_eq!(validated.interpretations.len(), 2);
    }

    #[test]
    fn conversational_markdown_preserves_lines_and_checks_forbidden_text_across_them() {
        let validator = OutputValidator::new(ValidationPolicy {
            require_observation_interpretation_separation: false,
            allow_conversational_without_tool_evidence: true,
            ..ValidationPolicy::default()
        });
        let validate = |summary: &str| {
            validator.validate_value(
                BotOutputType::Contribution,
                &json!({"summary": summary, "observations": [], "interpretations": [], "citations": []}),
                &empty_grounding_context(),
                None,
            )
        };
        let body = "## Session\r\n\n- **Open**\n- Close";
        assert_eq!(validate(body).unwrap().summary, body);
        for text in [
            "Header\n/home/operator/file",
            "Header\n/ho\nme/operator/file",
            "Header\n<th\nink>private",
            "Header\ninvalid\u{0007}control",
        ] {
            assert!(
                validate(text)
                    .unwrap_err()
                    .has_code(ValidationIssueCode::ForbiddenContent)
            );
        }
    }

    #[test]
    fn conversational_live_policy_still_rejects_fabricated_ev_citations_and_forbidden_content() {
        let validator = OutputValidator::new(ValidationPolicy {
            require_observation_interpretation_separation: false,
            allow_conversational_without_tool_evidence: true,
            ..ValidationPolicy::default()
        });

        let fabricated = json!({
            "summary": "Ticker is PINS.",
            "observations": [],
            "interpretations": [],
            "citations": ["ev_fabricated_001"]
        });
        let err = validator
            .validate_value(
                BotOutputType::Contribution,
                &fabricated,
                &empty_grounding_context(),
                None,
            )
            .expect_err("fabricated ev_* citation must fail closed");
        assert!(err.has_code(ValidationIssueCode::InventedCitation));

        let forbidden = json!({
            "summary": "Bearer sk-1234567890abcdef1234567890abcdef leaked",
            "observations": [],
            "interpretations": [],
            "citations": []
        });
        let err = validator
            .validate_value(
                BotOutputType::Contribution,
                &forbidden,
                &empty_grounding_context(),
                None,
            )
            .expect_err("forbidden credentials must fail closed");
        assert!(err.has_code(ValidationIssueCode::ForbiddenContent));

        // F4 regression: interpretation referencing a demoted observation index must fail closed.
        let dangling_ref = json!({
            "summary": "Pinterest trades as PINS.",
            "observations": [
                { "text": "Un-cited observation demoted in conversational mode.", "evidence_ids": [] }
            ],
            "interpretations": [
                { "text": "Derived from demoted observation.", "based_on_observations": [0] }
            ]
        });
        let err = validator
            .validate_value(
                BotOutputType::Contribution,
                &dangling_ref,
                &empty_grounding_context(),
                None,
            )
            .expect_err("dangling based_on_observations index must fail closed");
        assert!(err.has_code(ValidationIssueCode::MalformedOutput));

        // F5 regression: strict default validator rejects blank compact entries instead of dropping them.
        let strict = OutputValidator::default();
        let blank_entry = json!({
            "summary": "Summary text.",
            "observations": ["   "],
            "interpretations": [],
            "citations": []
        });
        let err = strict
            .validate_value(
                BotOutputType::Contribution,
                &blank_entry,
                &empty_grounding_context(),
                None,
            )
            .expect_err("strict validator must reject blank observation strings");
        assert!(err.has_code(ValidationIssueCode::MalformedOutput));
    }
}
