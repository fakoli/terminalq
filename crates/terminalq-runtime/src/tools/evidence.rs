//! Uniform structured `EvidenceEnvelope` and `CalculationLineage` types
//! returned by every brokered tool invocation (R014).

use std::collections::BTreeSet;
use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use terminalq_domain::approval::CanonicalArgsDigest;
use terminalq_domain::bot::{ToolId, ToolVersion};
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::policy::contains_sensitive_marker;

use crate::tools::manifest::{
    SemanticVersion, ToolEffectClass, contains_personal_path_or_userinfo,
    validate_canonical_utc_timestamp, validate_openapi_identifier,
};

/// Maximum character length of a source locator (`contracts/openapi.yaml`).
pub const MAX_SOURCE_LOCATOR_LEN: usize = 512;

/// Maximum character length of a source display name.
pub const MAX_SOURCE_NAME_LEN: usize = 120;

/// Maximum character length of an individual evidence warning (`contracts/openapi.yaml`).
pub const MAX_WARNING_LEN: usize = 240;

/// Maximum character length of a confidence label (`contracts/openapi.yaml`).
pub const MAX_CONFIDENCE_LABEL_LEN: usize = 120;

/// Maximum character length of a calculation name (`contracts/openapi.yaml`).
pub const MAX_CALCULATION_NAME_LEN: usize = 128;

/// Maximum character length of a calculation formula summary (`contracts/openapi.yaml`).
pub const MAX_FORMULA_SUMMARY_LEN: usize = 400;

/// Maximum character length of a safe post-revocation redaction reason.
pub const MAX_REDACTED_REASON_LEN: usize = 160;

/// Validated identifier for a single tool invocation (`tool_call_id`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ToolCallId(String);

impl ToolCallId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, EvidenceValidationError> {
        let value = value.as_ref();
        if !validate_openapi_identifier(value) {
            return Err(EvidenceValidationError::InvalidIdentifier {
                field: "tool_call_id",
                value: value.to_owned(),
            });
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for ToolCallId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for ToolCallId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Validated identifier for an evidence item (`evidence_id`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct EvidenceId(String);

impl EvidenceId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, EvidenceValidationError> {
        let value = value.as_ref();
        if !validate_openapi_identifier(value) {
            return Err(EvidenceValidationError::InvalidIdentifier {
                field: "evidence_id",
                value: value.to_owned(),
            });
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for EvidenceId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for EvidenceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Validated identifier for a deterministic derived calculation (`calculation_id`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct CalculationId(String);

impl CalculationId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, EvidenceValidationError> {
        let value = value.as_ref();
        if !validate_openapi_identifier(value) {
            return Err(EvidenceValidationError::InvalidIdentifier {
                field: "calculation_id",
                value: value.to_owned(),
            });
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for CalculationId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for CalculationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Execution mode under which a tool invocation ran (`contracts/openapi.yaml`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    Synthetic,
    Live,
}

impl ExecutionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Synthetic => "synthetic",
            Self::Live => "live",
        }
    }
}

impl fmt::Display for ExecutionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Cache provenance classification (`contracts/openapi.yaml` `EvidenceCacheStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheStatus {
    LiveFetch,
    CacheHit,
    StaleCache,
    NotApplicable,
}

impl CacheStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LiveFetch => "live_fetch",
            Self::CacheHit => "cache_hit",
            Self::StaleCache => "stale_cache",
            Self::NotApplicable => "not_applicable",
        }
    }
}

impl fmt::Display for CacheStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Visibility classification for tool evidence (`contracts/openapi.yaml` `EvidenceEnvelopeMetadata.visibility`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceVisibility {
    PrivateOwner,
    Room,
    RedactedAfterRevocation,
}

impl EvidenceVisibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrivateOwner => "private_owner",
            Self::Room => "room",
            Self::RedactedAfterRevocation => "redacted_after_revocation",
        }
    }

    /// Combines two visibility levels fail-closed by keeping the more restrictive one:
    /// `RedactedAfterRevocation` > `PrivateOwner` > `Room`.
    pub const fn most_restrictive(self, other: Self) -> Self {
        match (self, other) {
            (Self::RedactedAfterRevocation, _) | (_, Self::RedactedAfterRevocation) => {
                Self::RedactedAfterRevocation
            }
            (Self::PrivateOwner, _) | (_, Self::PrivateOwner) => Self::PrivateOwner,
            (Self::Room, Self::Room) => Self::Room,
        }
    }
}

impl fmt::Display for EvidenceVisibility {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Source category matching `contracts/openapi.yaml` `EvidenceItem.source_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSourceKind {
    Filing,
    MarketData,
    Portfolio,
    Calculation,
    Document,
}

impl EvidenceSourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Filing => "filing",
            Self::MarketData => "market_data",
            Self::Portfolio => "portfolio",
            Self::Calculation => "calculation",
            Self::Document => "document",
        }
    }
}

impl fmt::Display for EvidenceSourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Safe, credential-free source reference attached to an [`EvidenceEnvelope`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceReference {
    pub locator: String,
    pub source_name: String,
    pub source_kind: EvidenceSourceKind,
    pub evidence_id: Option<EvidenceId>,
}

impl SourceReference {
    pub fn new(
        locator: impl Into<String>,
        source_name: impl Into<String>,
        source_kind: EvidenceSourceKind,
        evidence_id: Option<EvidenceId>,
    ) -> Result<Self, EvidenceValidationError> {
        let candidate = Self {
            locator: locator.into(),
            source_name: source_name.into(),
            source_kind,
            evidence_id,
        };
        candidate.validate()?;
        Ok(candidate)
    }

    pub fn validate(&self) -> Result<(), EvidenceValidationError> {
        validate_safe_text("source_ref.locator", &self.locator, MAX_SOURCE_LOCATOR_LEN)?;
        validate_safe_text(
            "source_ref.source_name",
            &self.source_name,
            MAX_SOURCE_NAME_LEN,
        )?;
        Ok(())
    }
}

/// Available confidence metadata carried on an [`EvidenceEnvelope`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfidenceInfo {
    pub label: Option<String>,
    pub score: Option<f64>,
}

impl ConfidenceInfo {
    pub fn new(label: Option<String>, score: Option<f64>) -> Result<Self, EvidenceValidationError> {
        let info = Self { label, score };
        info.validate()?;
        Ok(info)
    }

    /// Confidence descriptor for exact deterministic calculations (`score = 1.0`).
    pub fn deterministic(label: impl Into<String>) -> Result<Self, EvidenceValidationError> {
        Self::new(Some(label.into()), Some(1.0))
    }

    pub fn validate(&self) -> Result<(), EvidenceValidationError> {
        if let Some(label) = &self.label {
            validate_safe_text("confidence.label", label, MAX_CONFIDENCE_LABEL_LEN)?;
        }
        if let Some(score) = self.score {
            if !score.is_finite() || !(0.0..=1.0).contains(&score) {
                return Err(EvidenceValidationError::InvalidConfidenceScore { score });
            }
        }
        Ok(())
    }
}

/// Deterministic calculation lineage linking derived metrics to every input
/// evidence reference and the exact calculation version (`contracts/openapi.yaml`
/// `CalculationLineage`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalculationLineage {
    pub calculation_id: CalculationId,
    pub calculation_name: String,
    pub calculation_version: ToolVersion,
    pub input_evidence_ids: Vec<EvidenceId>,
    pub formula_summary: String,
    pub inputs_digest: CanonicalArgsDigest,
    pub computed_at: String,
}

impl CalculationLineage {
    pub fn new(
        calculation_id: CalculationId,
        calculation_name: impl Into<String>,
        calculation_version: ToolVersion,
        input_evidence_ids: Vec<EvidenceId>,
        formula_summary: impl Into<String>,
        inputs_digest: CanonicalArgsDigest,
        computed_at: impl Into<String>,
    ) -> Result<Self, EvidenceValidationError> {
        let lineage = Self {
            calculation_id,
            calculation_name: calculation_name.into(),
            calculation_version,
            input_evidence_ids,
            formula_summary: formula_summary.into(),
            inputs_digest,
            computed_at: computed_at.into(),
        };
        lineage.validate()?;
        Ok(lineage)
    }

    pub fn validate(&self) -> Result<(), EvidenceValidationError> {
        self.validate_and_parse_computed_at().map(|_| ())
    }

    pub(crate) fn validate_and_parse_computed_at(
        &self,
    ) -> Result<DateTime<Utc>, EvidenceValidationError> {
        validate_safe_text(
            "calculation_lineage.calculation_name",
            &self.calculation_name,
            MAX_CALCULATION_NAME_LEN,
        )?;
        SemanticVersion::parse(self.calculation_version.as_str()).map_err(|_| {
            EvidenceValidationError::InvalidCalculationVersion {
                version: self.calculation_version.as_str().to_owned(),
            }
        })?;
        if self.input_evidence_ids.is_empty() {
            return Err(EvidenceValidationError::EmptyInputEvidenceIds);
        }
        let mut seen = BTreeSet::new();
        for evidence_id in &self.input_evidence_ids {
            if !seen.insert(evidence_id) {
                return Err(EvidenceValidationError::DuplicateInputEvidenceId {
                    evidence_id: evidence_id.clone(),
                });
            }
        }
        validate_safe_text(
            "calculation_lineage.formula_summary",
            &self.formula_summary,
            MAX_FORMULA_SUMMARY_LEN,
        )?;
        validate_canonical_utc_timestamp(&self.computed_at).map_err(|reason| {
            EvidenceValidationError::InvalidTimestamp {
                field: "calculation_lineage.computed_at",
                reason,
            }
        })
    }

    /// Serializes to the exact `CalculationLineage` OpenAPI JSON schema.
    pub fn to_openapi_json(&self) -> Value {
        let ids: Vec<&str> = self
            .input_evidence_ids
            .iter()
            .map(EvidenceId::as_str)
            .collect();
        json!({
            "calculation_id": self.calculation_id.as_str(),
            "calculation_name": self.calculation_name,
            "calculation_version": self.calculation_version.as_str(),
            "input_evidence_ids": ids,
            "formula_summary": self.formula_summary,
            "inputs_digest": self.inputs_digest.as_str(),
            "computed_at": self.computed_at,
        })
    }
}

/// Wire-compatible metadata matching `contracts/openapi.yaml` `EvidenceEnvelopeMetadata`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceEnvelopeMetadata {
    pub tool_call_id: ToolCallId,
    pub tool_id: String,
    pub tool_version: String,
    pub run_id: String,
    pub execution_mode: ExecutionMode,
    pub cache_status: CacheStatus,
    pub visibility: EvidenceVisibility,
    pub source_refs: Vec<String>,
    pub warnings: Vec<String>,
    pub confidence_label: Option<String>,
    pub confidence_score: Option<f64>,
    pub revoked: bool,
}

/// Complete uniform evidence envelope returned by every brokered tool invocation (R014).
#[derive(Debug, Clone, PartialEq)]
pub struct EvidenceEnvelope {
    pub call_id: ToolCallId,
    pub evidence_id: EvidenceId,
    pub run_id: BotRunId,
    pub tool_id: ToolId,
    pub tool_version: ToolVersion,
    pub effect_class: ToolEffectClass,
    pub source_refs: Vec<SourceReference>,
    pub observation_time: String,
    pub retrieved_at: String,
    pub execution_mode: ExecutionMode,
    pub cache_status: CacheStatus,
    pub warnings: Vec<String>,
    pub visibility: EvidenceVisibility,
    pub confidence: Option<ConfidenceInfo>,
    pub revoked: bool,
    pub redacted_reason: Option<String>,
    pub calculation_lineage: Option<CalculationLineage>,
    pub output: Value,
}

impl EvidenceEnvelope {
    /// Validates every R014 provenance, timestamp, safety and lineage invariant.
    pub fn validate(&self) -> Result<(), EvidenceValidationError> {
        SemanticVersion::parse(self.tool_version.as_str()).map_err(|_| {
            EvidenceValidationError::InvalidToolVersion {
                version: self.tool_version.as_str().to_owned(),
            }
        })?;

        let observed =
            validate_canonical_utc_timestamp(&self.observation_time).map_err(|reason| {
                EvidenceValidationError::InvalidTimestamp {
                    field: "observation_time",
                    reason,
                }
            })?;
        let retrieved = validate_canonical_utc_timestamp(&self.retrieved_at).map_err(|reason| {
            EvidenceValidationError::InvalidTimestamp {
                field: "retrieved_at",
                reason,
            }
        })?;
        if observed > retrieved {
            return Err(EvidenceValidationError::ObservationAfterRetrieval {
                observation_time: self.observation_time.clone(),
                retrieved_at: self.retrieved_at.clone(),
            });
        }

        if self.source_refs.is_empty() {
            return Err(EvidenceValidationError::EmptySourceRefs);
        }
        let mut seen_locators = BTreeSet::new();
        for source_ref in &self.source_refs {
            source_ref.validate()?;
            if !seen_locators.insert(source_ref.locator.as_str()) {
                return Err(EvidenceValidationError::DuplicateSourceLocator {
                    locator: source_ref.locator.clone(),
                });
            }
        }

        for warning in &self.warnings {
            validate_safe_text("warnings[]", warning, MAX_WARNING_LEN)?;
        }

        if let Some(confidence) = &self.confidence {
            confidence.validate()?;
        }

        if self.revoked {
            if self.visibility != EvidenceVisibility::RedactedAfterRevocation {
                return Err(EvidenceValidationError::RevocationVisibilityMismatch);
            }
            let Some(reason) = &self.redacted_reason else {
                return Err(EvidenceValidationError::MissingRedactedReason);
            };
            validate_safe_text("redacted_reason", reason, MAX_REDACTED_REASON_LEN)?;
        } else if self.visibility == EvidenceVisibility::RedactedAfterRevocation {
            return Err(EvidenceValidationError::RevocationVisibilityMismatch);
        } else if let Some(reason) = &self.redacted_reason {
            validate_safe_text("redacted_reason", reason, MAX_REDACTED_REASON_LEN)?;
        }

        if self.effect_class.is_derived_calculation() && self.calculation_lineage.is_none() {
            return Err(EvidenceValidationError::MissingCalculationLineage);
        }

        if let Some(lineage) = &self.calculation_lineage {
            let computed = lineage.validate_and_parse_computed_at()?;
            if observed > computed {
                return Err(EvidenceValidationError::ObservationAfterRetrieval {
                    observation_time: self.observation_time.clone(),
                    retrieved_at: lineage.computed_at.clone(),
                });
            }
            for input_id in &lineage.input_evidence_ids {
                let expected_locator = format!("evidence://{input_id}");
                let present = self.source_refs.iter().any(|src| {
                    src.evidence_id.as_ref() == Some(input_id) || src.locator == expected_locator
                });
                if !present {
                    return Err(EvidenceValidationError::UnreferencedLineageInput {
                        evidence_id: input_id.clone(),
                    });
                }
            }
        }

        Ok(())
    }

    /// Projects this envelope to OpenAPI-compatible [`EvidenceEnvelopeMetadata`].
    pub fn to_metadata(&self) -> EvidenceEnvelopeMetadata {
        EvidenceEnvelopeMetadata {
            tool_call_id: self.call_id.clone(),
            tool_id: self.tool_id.as_str().to_owned(),
            tool_version: self.tool_version.as_str().to_owned(),
            run_id: self.run_id.as_str().to_owned(),
            execution_mode: self.execution_mode,
            cache_status: self.cache_status,
            visibility: self.visibility,
            source_refs: self
                .source_refs
                .iter()
                .map(|src| src.locator.clone())
                .collect(),
            warnings: self.warnings.clone(),
            confidence_label: self.confidence.as_ref().and_then(|c| c.label.clone()),
            confidence_score: self.confidence.as_ref().and_then(|c| c.score),
            revoked: self.revoked,
        }
    }

    /// Redacts sensitive payload data after source revocation while preserving
    /// immutable call, version, timestamp and lineage provenance for audits.
    ///
    /// Validation runs against a staged copy so a failed validation leaves
    /// `self` unchanged.
    pub fn redact_after_revocation(
        &mut self,
        reason: impl Into<String>,
    ) -> Result<(), EvidenceValidationError> {
        let mut staged = self.clone();
        staged.revoked = true;
        staged.visibility = EvidenceVisibility::RedactedAfterRevocation;
        staged.redacted_reason = Some(reason.into());
        staged.output = json!({ "redacted": true });
        staged.validate()?;
        *self = staged;
        Ok(())
    }
}

/// Errors raised when an [`EvidenceEnvelope`] or its provenance fields are invalid.
#[derive(Debug, Clone, PartialEq)]
pub enum EvidenceValidationError {
    InvalidIdentifier {
        field: &'static str,
        value: String,
    },
    InvalidToolVersion {
        version: String,
    },
    InvalidCalculationVersion {
        version: String,
    },
    InvalidTimestamp {
        field: &'static str,
        reason: String,
    },
    ObservationAfterRetrieval {
        observation_time: String,
        retrieved_at: String,
    },
    EmptySourceRefs,
    DuplicateSourceLocator {
        locator: String,
    },
    EmptyInputEvidenceIds,
    DuplicateInputEvidenceId {
        evidence_id: EvidenceId,
    },
    MissingCalculationLineage,
    UnreferencedLineageInput {
        evidence_id: EvidenceId,
    },
    InvalidConfidenceScore {
        score: f64,
    },
    RevocationVisibilityMismatch,
    MissingRedactedReason,
    UnsafeOrInvalidText {
        field: &'static str,
        reason: String,
    },
}

impl fmt::Display for EvidenceValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIdentifier { field, value } => {
                write!(f, "invalid identifier for '{field}': '{value}'")
            }
            Self::InvalidToolVersion { version } => {
                write!(f, "invalid semantic tool_version '{version}' on evidence envelope")
            }
            Self::InvalidCalculationVersion { version } => {
                write!(
                    f,
                    "invalid semantic calculation_version '{version}' on calculation lineage"
                )
            }
            Self::InvalidTimestamp { field, reason } => {
                write!(f, "invalid timestamp for '{field}': {reason}")
            }
            Self::ObservationAfterRetrieval {
                observation_time,
                retrieved_at,
            } => write!(
                f,
                "observation_time ({observation_time}) must not be later than retrieved_at ({retrieved_at})"
            ),
            Self::EmptySourceRefs => {
                f.write_str("evidence envelope must record at least one source reference")
            }
            Self::DuplicateSourceLocator { locator } => {
                write!(f, "duplicate source_ref locator '{locator}' in evidence envelope")
            }
            Self::EmptyInputEvidenceIds => {
                f.write_str("calculation lineage must reference at least one input evidence id")
            }
            Self::DuplicateInputEvidenceId { evidence_id } => {
                write!(
                    f,
                    "calculation lineage contains duplicate input evidence id '{evidence_id}'"
                )
            }
            Self::MissingCalculationLineage => {
                f.write_str("derived_calculation tool results must include calculation_lineage")
            }
            Self::UnreferencedLineageInput { evidence_id } => write!(
                f,
                "calculation lineage input '{evidence_id}' must also be listed in envelope source_refs"
            ),
            Self::InvalidConfidenceScore { score } => {
                write!(f, "confidence score {score} must be finite and within 0.0..=1.0")
            }
            Self::RevocationVisibilityMismatch => f.write_str(
                "revoked evidence envelopes must use redacted_after_revocation visibility and vice versa",
            ),
            Self::MissingRedactedReason => {
                f.write_str("revoked evidence envelopes must carry a safe redacted_reason")
            }
            Self::UnsafeOrInvalidText { field, reason } => {
                write!(f, "invalid text in '{field}': {reason}")
            }
        }
    }
}

impl std::error::Error for EvidenceValidationError {}

fn validate_safe_text(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), EvidenceValidationError> {
    if value.trim().is_empty() {
        return Err(EvidenceValidationError::UnsafeOrInvalidText {
            field,
            reason: "must not be blank".to_owned(),
        });
    }
    if value.chars().count() > max_chars {
        return Err(EvidenceValidationError::UnsafeOrInvalidText {
            field,
            reason: format!("exceeds maximum length of {max_chars} characters"),
        });
    }
    if contains_sensitive_marker(value) {
        return Err(EvidenceValidationError::UnsafeOrInvalidText {
            field,
            reason: "contains forbidden credential or secret marker".to_owned(),
        });
    }
    if contains_personal_path_or_userinfo(value) {
        return Err(EvidenceValidationError::UnsafeOrInvalidText {
            field,
            reason: "contains personal path, URL userinfo or control characters".to_owned(),
        });
    }
    Ok(())
}
