//! Fail-closed release promotion gate for TerminalQ qualification evidence.
//!
//! Evaluates an immutable, verified [`EvidenceManifest`] against an explicit
//! [`PromotionPolicy`] and emits a deterministic, content-addressed
//! [`PromotionDecision`].
//!
//! Promotion is blocked whenever any required acceptance check fails, is
//! missing (explicitly or omitted from the manifest), is skipped, is downgraded
//! to optional, omits a required requirement binding, relies on an undiagnosed
//! retry, or attempts to substitute a limitation note or unrelated passing test
//! for passing required evidence. Every blocking requirement is explicitly
//! identified.

use crate::evidence::{
    CheckEvidence, CheckStatus, EvidenceError, EvidenceManifest, RequiredCheckSpec,
};
use crate::fixtures::{
    canonical_json_bytes, canonical_sha256, canonicalize_json, validate_offline_value,
};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static DECISION_STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Current schema version for serialized release promotion policies.
pub const PROMOTION_POLICY_SCHEMA_VERSION: u32 = 1;

/// Current schema version for immutable release promotion decisions.
pub const PROMOTION_DECISION_SCHEMA_VERSION: u32 = 1;

const MAX_POLICY_BYTES: u64 = 256 * 1024;
const MAX_DECISION_BYTES: u64 = 4 * 1024 * 1024;
const MAX_COLLECTION_ITEMS: usize = 512;

const FORBIDDEN_SECRET_SUBSTRINGS: &[&str] = &[
    "-----begin ",
    "authorization:",
    "bearer ",
    "ghp_",
    "gho_",
    "github_pat_",
    "sk-proj-",
    "sk-ant-",
    "sk-live-",
    "xoxb-",
    "xoxp-",
    "password=",
    "api_key=",
    "apikey=",
    "access_token=",
    "client_secret=",
    "token=",
];

/// Fail-closed error returned while loading policies, evaluating manifests,
/// verifying decisions or enforcing release promotion eligibility.
#[derive(Debug)]
pub enum PromotionError {
    Evidence(EvidenceError),
    InvalidPolicy(String),
    InvalidDecision(String),
    Io(std::io::Error),
    TooLarge {
        path: Option<PathBuf>,
        max_bytes: u64,
    },
    Parse(String),
    ForbiddenContent(String),
    IntegrityMismatch {
        field: &'static str,
        expected: String,
        actual: String,
    },
    AlreadyExists(PathBuf),
    UnsafePath(String),
    Blocked(Box<PromotionDecision>),
}

impl fmt::Display for PromotionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Evidence(error) => write!(formatter, "promotion evidence error: {error}"),
            Self::InvalidPolicy(detail) => write!(formatter, "invalid promotion policy: {detail}"),
            Self::InvalidDecision(detail) => {
                write!(formatter, "invalid promotion decision: {detail}")
            }
            Self::Io(error) => write!(formatter, "promotion I/O error: {error}"),
            Self::TooLarge {
                path: Some(path),
                max_bytes,
            } => write!(
                formatter,
                "promotion file {} exceeds maximum size of {max_bytes} bytes",
                path.display()
            ),
            Self::TooLarge {
                path: None,
                max_bytes,
            } => write!(
                formatter,
                "promotion document exceeds maximum size of {max_bytes} bytes"
            ),
            Self::Parse(detail) => write!(formatter, "promotion parse error: {detail}"),
            Self::ForbiddenContent(detail) => {
                write!(formatter, "promotion rejected forbidden content: {detail}")
            }
            Self::IntegrityMismatch {
                field,
                expected,
                actual,
            } => write!(
                formatter,
                "promotion integrity mismatch for {field}: expected {expected}, actual {actual}"
            ),
            Self::AlreadyExists(path) => write!(
                formatter,
                "refusing to overwrite existing immutable promotion decision at {}",
                path.display()
            ),
            Self::UnsafePath(detail) => write!(formatter, "unsafe promotion path: {detail}"),
            Self::Blocked(decision) => {
                write!(formatter, "{}", decision.format_blocking_summary())
            }
        }
    }
}

impl std::error::Error for PromotionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Evidence(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<EvidenceError> for PromotionError {
    fn from(error: EvidenceError) -> Self {
        Self::Evidence(error)
    }
}

impl From<std::io::Error> for PromotionError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Authoritative release promotion policy declaring which acceptance checks,
/// requirements, build provenance invariants and optional live capabilities
/// must pass before a release candidate is eligible for promotion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PromotionPolicy {
    pub schema_version: u32,
    pub required_checks: Vec<RequiredCheckSpec>,
    pub required_requirements: Vec<String>,
    pub required_verified_capabilities: Vec<String>,
    pub require_clean_worktree: bool,
    pub expected_release_id: Option<String>,
    pub expected_git_commit: Option<String>,
    pub expected_contracts_digest_sha256: Option<String>,
    pub expected_fixtures_digest_sha256: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PromotionPolicyWire {
    schema_version: u32,
    required_checks: Vec<RequiredCheckSpec>,
    required_requirements: Vec<String>,
    required_verified_capabilities: Vec<String>,
    require_clean_worktree: bool,
    expected_release_id: Option<String>,
    expected_git_commit: Option<String>,
    expected_contracts_digest_sha256: Option<String>,
    expected_fixtures_digest_sha256: Option<String>,
}

impl From<PromotionPolicyWire> for PromotionPolicy {
    fn from(wire: PromotionPolicyWire) -> Self {
        Self {
            schema_version: wire.schema_version,
            required_checks: wire.required_checks,
            required_requirements: wire.required_requirements,
            required_verified_capabilities: wire.required_verified_capabilities,
            require_clean_worktree: wire.require_clean_worktree,
            expected_release_id: wire.expected_release_id,
            expected_git_commit: wire.expected_git_commit,
            expected_contracts_digest_sha256: wire.expected_contracts_digest_sha256,
            expected_fixtures_digest_sha256: wire.expected_fixtures_digest_sha256,
        }
    }
}

impl<'de> Deserialize<'de> for PromotionPolicy {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let StrictValue(value) = StrictValue::deserialize(deserializer)?;
        validate_safe_json_value(&value).map_err(de::Error::custom)?;
        let wire: PromotionPolicyWire = serde_json::from_value(value).map_err(de::Error::custom)?;
        let policy = Self::from(wire);
        policy.validate().map_err(de::Error::custom)?;
        Ok(policy)
    }
}

impl PromotionPolicy {
    /// Creates a canonical fail-closed promotion policy from the declared
    /// required acceptance checks.
    ///
    /// At least one required acceptance check must be declared. `require_clean_worktree`
    /// defaults to `true`. All requirements referenced by `required_checks` are
    /// automatically enforced.
    pub fn new(
        required_checks: impl IntoIterator<Item = RequiredCheckSpec>,
    ) -> Result<Self, PromotionError> {
        let mut by_check_id = BTreeMap::new();
        for mut spec in required_checks {
            spec.requirement_ids.sort();
            spec.requirement_ids.dedup();
            if by_check_id.contains_key(&spec.check_id) {
                return Err(PromotionError::InvalidPolicy(format!(
                    "duplicate required check_id {:?}",
                    spec.check_id
                )));
            }
            by_check_id.insert(spec.check_id.clone(), spec);
        }

        let policy = Self {
            schema_version: PROMOTION_POLICY_SCHEMA_VERSION,
            required_checks: by_check_id.into_values().collect(),
            required_requirements: Vec::new(),
            required_verified_capabilities: Vec::new(),
            require_clean_worktree: true,
            expected_release_id: None,
            expected_git_commit: None,
            expected_contracts_digest_sha256: None,
            expected_fixtures_digest_sha256: None,
        };
        policy.validate()?;
        Ok(policy)
    }

    /// Parses and validates a promotion policy from strict JSON (rejecting
    /// duplicate object keys, unknown fields, forbidden secrets and external URLs).
    pub fn from_json_str(raw: &str) -> Result<Self, PromotionError> {
        if raw.len() as u64 > MAX_POLICY_BYTES {
            return Err(PromotionError::TooLarge {
                path: None,
                max_bytes: MAX_POLICY_BYTES,
            });
        }
        let value = parse_strict_json_value(raw)
            .map_err(|error| PromotionError::Parse(format!("invalid policy JSON: {error}")))?;
        validate_safe_json_value(&value)?;
        let wire: PromotionPolicyWire = serde_json::from_value(value)
            .map_err(|error| PromotionError::Parse(format!("invalid policy schema: {error}")))?;
        let policy = Self::from(wire);
        policy.validate()?;
        Ok(policy)
    }

    /// Loads and validates a promotion policy from disk with bounded regular-file I/O.
    pub fn load_file(path: impl AsRef<Path>) -> Result<Self, PromotionError> {
        let path = path.as_ref();
        let file = File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(PromotionError::UnsafePath(format!(
                "policy path {} is not a regular file",
                path.display()
            )));
        }
        let mut bytes = Vec::new();
        file.take(MAX_POLICY_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_POLICY_BYTES {
            return Err(PromotionError::TooLarge {
                path: Some(path.to_path_buf()),
                max_bytes: MAX_POLICY_BYTES,
            });
        }
        let raw = String::from_utf8(bytes).map_err(|error| {
            PromotionError::Parse(format!("policy is not valid UTF-8: {error}"))
        })?;
        Self::from_json_str(&raw)
    }

    /// Adds explicit release requirement identifiers that must be satisfied by
    /// at least one passing required check (and blocked by none).
    pub fn with_required_requirements(
        mut self,
        requirement_ids: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self, PromotionError> {
        self.required_requirements
            .extend(requirement_ids.into_iter().map(Into::into));
        self.required_requirements.sort();
        self.required_requirements.dedup();
        self.validate()?;
        Ok(self)
    }

    /// Requires that the named live capabilities are explicitly verified in the
    /// manifest's capability coverage (with zero paid spend and loopback policy).
    pub fn with_required_verified_capabilities(
        mut self,
        capabilities: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self, PromotionError> {
        self.required_verified_capabilities
            .extend(capabilities.into_iter().map(Into::into));
        self.required_verified_capabilities.sort();
        self.required_verified_capabilities.dedup();
        self.validate()?;
        Ok(self)
    }

    /// Controls whether `build.clean_worktree == true` is required for promotion.
    pub fn with_require_clean_worktree(mut self, require_clean_worktree: bool) -> Self {
        self.require_clean_worktree = require_clean_worktree;
        self
    }

    /// Pins the exact `build.release_id` that the candidate manifest must carry.
    pub fn with_expected_release_id(
        mut self,
        release_id: impl Into<String>,
    ) -> Result<Self, PromotionError> {
        self.expected_release_id = Some(release_id.into());
        self.validate()?;
        Ok(self)
    }

    /// Pins the exact `build.git_commit` that the candidate manifest must carry.
    pub fn with_expected_git_commit(
        mut self,
        git_commit: impl Into<String>,
    ) -> Result<Self, PromotionError> {
        self.expected_git_commit = Some(git_commit.into());
        self.validate()?;
        Ok(self)
    }

    /// Pins the exact `contracts_digest_sha256` that the candidate manifest must carry.
    pub fn with_expected_contracts_digest_sha256(
        mut self,
        digest: impl Into<String>,
    ) -> Result<Self, PromotionError> {
        self.expected_contracts_digest_sha256 = Some(digest.into());
        self.validate()?;
        Ok(self)
    }

    /// Pins the exact `fixtures_digest_sha256` that the candidate manifest must carry.
    pub fn with_expected_fixtures_digest_sha256(
        mut self,
        digest: impl Into<String>,
    ) -> Result<Self, PromotionError> {
        self.expected_fixtures_digest_sha256 = Some(digest.into());
        self.validate()?;
        Ok(self)
    }

    /// Validates all structural, identifier, digest and redaction invariants of this policy.
    pub fn validate(&self) -> Result<(), PromotionError> {
        let serialized =
            serde_json::to_value(self).map_err(|error| PromotionError::Parse(error.to_string()))?;
        validate_safe_json_value(&serialized)?;

        if self.schema_version != PROMOTION_POLICY_SCHEMA_VERSION {
            return Err(PromotionError::InvalidPolicy(format!(
                "unsupported schema_version {}, expected {PROMOTION_POLICY_SCHEMA_VERSION}",
                self.schema_version
            )));
        }
        if self.required_checks.is_empty() {
            return Err(PromotionError::InvalidPolicy(
                "promotion policy must declare at least one required acceptance check".to_owned(),
            ));
        }
        if self.required_checks.len() > MAX_COLLECTION_ITEMS
            || self.required_requirements.len() > MAX_COLLECTION_ITEMS
            || self.required_verified_capabilities.len() > MAX_COLLECTION_ITEMS
        {
            return Err(PromotionError::InvalidPolicy(format!(
                "policy collection exceeds maximum bound of {MAX_COLLECTION_ITEMS} entries"
            )));
        }

        validate_strictly_sorted_by(
            &self.required_checks,
            |spec| spec.check_id.as_str(),
            "policy.required_checks must be strictly sorted and unique by check_id",
        )?;
        for spec in &self.required_checks {
            if !is_safe_slug(&spec.check_id) {
                return Err(PromotionError::InvalidPolicy(format!(
                    "invalid required check_id {:?}",
                    spec.check_id
                )));
            }
            if spec.requirement_ids.is_empty() {
                return Err(PromotionError::InvalidPolicy(format!(
                    "required check {:?} must bind at least one requirement_id",
                    spec.check_id
                )));
            }
            validate_policy_sorted_unique(
                "policy.required_checks.requirement_ids",
                &spec.requirement_ids,
            )?;
            for req in &spec.requirement_ids {
                validate_policy_requirement_id(req)?;
            }
            validate_policy_non_empty_text(
                "policy.required_checks.description",
                &spec.description,
                512,
            )?;
        }

        validate_policy_sorted_unique("policy.required_requirements", &self.required_requirements)?;
        for req in &self.required_requirements {
            validate_policy_requirement_id(req)?;
        }

        validate_policy_sorted_unique(
            "policy.required_verified_capabilities",
            &self.required_verified_capabilities,
        )?;
        for cap in &self.required_verified_capabilities {
            if !is_safe_capability_id(cap) {
                return Err(PromotionError::InvalidPolicy(format!(
                    "invalid required_verified_capabilities entry {cap:?}"
                )));
            }
        }

        if let Some(release_id) = &self.expected_release_id {
            if !is_safe_release_identifier(release_id) {
                return Err(PromotionError::InvalidPolicy(format!(
                    "invalid expected_release_id {release_id:?}"
                )));
            }
        }
        if let Some(git_commit) = &self.expected_git_commit {
            if !is_valid_git_commit(git_commit) {
                return Err(PromotionError::InvalidPolicy(format!(
                    "invalid expected_git_commit {git_commit:?}"
                )));
            }
        }
        if let Some(digest) = &self.expected_contracts_digest_sha256 {
            if !is_sha256_hex(digest) {
                return Err(PromotionError::InvalidPolicy(
                    "expected_contracts_digest_sha256 must be a 64-character lowercase hex SHA-256"
                        .to_owned(),
                ));
            }
        }
        if let Some(digest) = &self.expected_fixtures_digest_sha256 {
            if !is_sha256_hex(digest) {
                return Err(PromotionError::InvalidPolicy(
                    "expected_fixtures_digest_sha256 must be a 64-character lowercase hex SHA-256"
                        .to_owned(),
                ));
            }
        }
        Ok(())
    }

    /// Computes the deterministic SHA-256 digest of this canonicalized policy.
    pub fn policy_sha256(&self) -> Result<String, PromotionError> {
        self.validate()?;
        canonical_sha256(self).map_err(|error| PromotionError::Parse(error.to_string()))
    }

    /// Encodes the validated policy into canonical key-sorted pretty JSON with a
    /// trailing newline.
    pub fn to_pretty_json(&self) -> Result<String, PromotionError> {
        self.validate()?;
        let value =
            serde_json::to_value(self).map_err(|error| PromotionError::Parse(error.to_string()))?;
        let mut formatted = serde_json::to_string_pretty(&canonicalize_json(&value))
            .map_err(|error| PromotionError::Parse(error.to_string()))?;
        formatted.push('\n');
        Ok(formatted)
    }

    /// Returns the full set of required requirement identifiers enforced by
    /// this policy (the union of all check bindings and explicit requirements).
    pub fn effective_required_requirements(&self) -> BTreeSet<String> {
        let mut all = BTreeSet::new();
        for spec in &self.required_checks {
            for req in &spec.requirement_ids {
                all.insert(req.clone());
            }
        }
        for req in &self.required_requirements {
            all.insert(req.clone());
        }
        all
    }
}

/// Explicit release promotion outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromotionStatus {
    Eligible,
    Blocked,
}

/// Machine-readable cause explaining why a candidate was blocked from promotion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockingCause {
    /// A required acceptance check ran and failed.
    CheckFailed,
    /// A required acceptance check was recorded with `status = missing`.
    CheckMissing,
    /// A required acceptance check was recorded with `status = skipped`.
    CheckSkipped,
    /// A policy-required acceptance check was completely omitted from the manifest.
    MissingFromManifest,
    /// A policy-required check was recorded in the manifest with `required = false`.
    DowngradedToOptional,
    /// A policy-required check omitted one or more policy-required requirement IDs.
    MissingRequirementBinding,
    /// A required check passed only after retries without a recorded diagnosis.
    UndiagnosedRetry,
    /// A required check carried a limitation note attempting to caveat passing evidence.
    LimitationNoteSubstitution,
    /// A required release requirement has no passing required check covering it.
    UncoveredRequirement,
    /// A live capability required by policy was not verified under zero-spend loopback rules.
    UnverifiedRequiredCapability,
    /// The release candidate was built from a dirty worktree while policy requires a clean worktree.
    DirtyWorktree,
    /// The candidate manifest identity (release ID, commit, contract or fixture digest) did not match policy pins.
    CandidateIdentityMismatch,
}

/// Single deterministic blocking finding recorded in a [`PromotionDecision`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromotionBlocker {
    pub cause: BlockingCause,
    pub check_id: Option<String>,
    pub requirement_ids: Vec<String>,
    pub capability: Option<String>,
    pub limitation_note_rejected: bool,
    pub undiagnosed_retry: bool,
    pub detail: String,
}

impl PromotionBlocker {
    fn canonicalized(mut self) -> Self {
        self.requirement_ids.sort();
        self.requirement_ids.dedup();
        self
    }

    fn sort_key(&self) -> (Option<&str>, BlockingCause, Option<&str>, &[String], &str) {
        (
            self.check_id.as_deref(),
            self.cause,
            self.capability.as_deref(),
            self.requirement_ids.as_slice(),
            self.detail.as_str(),
        )
    }

    fn validate(&self) -> Result<(), PromotionError> {
        match self.cause {
            BlockingCause::CheckFailed
            | BlockingCause::CheckMissing
            | BlockingCause::CheckSkipped
            | BlockingCause::MissingFromManifest
            | BlockingCause::DowngradedToOptional
            | BlockingCause::MissingRequirementBinding
            | BlockingCause::UndiagnosedRetry
            | BlockingCause::LimitationNoteSubstitution => {
                if self.check_id.is_none() {
                    return Err(PromotionError::InvalidDecision(format!(
                        "blocker with cause {:?} must specify check_id",
                        self.cause
                    )));
                }
            }
            BlockingCause::UnverifiedRequiredCapability => {
                if self.capability.is_none() || self.check_id.is_some() {
                    return Err(PromotionError::InvalidDecision(
                        "UnverifiedRequiredCapability blocker must specify capability and omit check_id"
                            .to_owned(),
                    ));
                }
            }
            BlockingCause::UncoveredRequirement
            | BlockingCause::DirtyWorktree
            | BlockingCause::CandidateIdentityMismatch => {
                if self.check_id.is_some() {
                    return Err(PromotionError::InvalidDecision(format!(
                        "blocker with cause {:?} must not specify check_id",
                        self.cause
                    )));
                }
            }
        }
        if let Some(check_id) = &self.check_id {
            if !is_safe_slug(check_id) {
                return Err(PromotionError::InvalidDecision(format!(
                    "blocker has invalid check_id {check_id:?}"
                )));
            }
        }
        if self.requirement_ids.is_empty() {
            return Err(PromotionError::InvalidDecision(
                "every promotion blocker must identify at least one blocking requirement_id"
                    .to_owned(),
            ));
        }
        validate_decision_sorted_unique("blocker.requirement_ids", &self.requirement_ids)?;
        for req in &self.requirement_ids {
            validate_decision_requirement_id(req)?;
        }
        if let Some(cap) = &self.capability {
            if !is_safe_capability_id(cap) {
                return Err(PromotionError::InvalidDecision(format!(
                    "blocker has invalid capability {cap:?}"
                )));
            }
        }
        validate_decision_non_empty_text("blocker.detail", &self.detail, 1024)?;
        Ok(())
    }
}

#[derive(Serialize)]
struct DecisionPayloadProjection<'a> {
    schema_version: u32,
    status: PromotionStatus,
    candidate_id: &'a str,
    candidate_sha256: &'a str,
    manifest_id: &'a str,
    manifest_sha256: &'a str,
    release_id: &'a str,
    git_commit: &'a str,
    policy_sha256: &'a str,
    required_checks_evaluated: usize,
    passed_required_checks: &'a [String],
    satisfied_requirements: &'a [String],
    blocking_checks: &'a [String],
    blocking_requirements: &'a [String],
    ignored_unrelated_passing_checks: &'a [String],
    verified_capabilities: &'a [String],
    unverified_capabilities: &'a [String],
    blockers: &'a [PromotionBlocker],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PromotionDecisionWire {
    schema_version: u32,
    decision_id: String,
    decision_sha256: String,
    status: PromotionStatus,
    candidate_id: String,
    candidate_sha256: String,
    manifest_id: String,
    manifest_sha256: String,
    release_id: String,
    git_commit: String,
    policy_sha256: String,
    required_checks_evaluated: usize,
    passed_required_checks: Vec<String>,
    satisfied_requirements: Vec<String>,
    blocking_checks: Vec<String>,
    blocking_requirements: Vec<String>,
    ignored_unrelated_passing_checks: Vec<String>,
    verified_capabilities: Vec<String>,
    unverified_capabilities: Vec<String>,
    blockers: Vec<PromotionBlocker>,
}

/// Immutable, content-addressed, reviewable release promotion decision.
///
/// Fields are read-only after construction. Deserialization strictly rejects
/// duplicate JSON keys, unknown fields, tampered eligibility status, inconsistent
/// requirement/blocker rollups, forbidden credentials/URLs and digest mismatches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotionDecision {
    inner: PromotionDecisionWire,
}

impl Serialize for PromotionDecision {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.inner.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PromotionDecision {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let StrictValue(value) = StrictValue::deserialize(deserializer)?;
        validate_safe_json_value(&value).map_err(de::Error::custom)?;
        let wire: PromotionDecisionWire =
            serde_json::from_value(value).map_err(de::Error::custom)?;
        let decision = Self { inner: wire };
        decision.verify_integrity().map_err(de::Error::custom)?;
        Ok(decision)
    }
}

impl PromotionDecision {
    /// Parses and verifies a serialized promotion decision from strict JSON.
    pub fn from_json_str(raw: &str) -> Result<Self, PromotionError> {
        if raw.len() as u64 > MAX_DECISION_BYTES {
            return Err(PromotionError::TooLarge {
                path: None,
                max_bytes: MAX_DECISION_BYTES,
            });
        }
        let value = parse_strict_json_value(raw)
            .map_err(|error| PromotionError::Parse(format!("invalid decision JSON: {error}")))?;
        validate_safe_json_value(&value)?;
        let wire: PromotionDecisionWire = serde_json::from_value(value)
            .map_err(|error| PromotionError::Parse(format!("invalid decision schema: {error}")))?;
        let decision = Self { inner: wire };
        decision.verify_integrity()?;
        Ok(decision)
    }

    /// Loads and verifies a promotion decision from disk with bounded regular-file I/O.
    pub fn load_file(path: impl AsRef<Path>) -> Result<Self, PromotionError> {
        let path = path.as_ref();
        let file = File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(PromotionError::UnsafePath(format!(
                "decision path {} is not a regular file",
                path.display()
            )));
        }
        let mut bytes = Vec::new();
        file.take(MAX_DECISION_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_DECISION_BYTES {
            return Err(PromotionError::TooLarge {
                path: Some(path.to_path_buf()),
                max_bytes: MAX_DECISION_BYTES,
            });
        }
        let raw = String::from_utf8(bytes).map_err(|error| {
            PromotionError::Parse(format!("decision is not valid UTF-8: {error}"))
        })?;
        Self::from_json_str(&raw)
    }

    /// Re-verifies every structural invariant, eligibility rule and SHA-256 digest.
    pub fn verify_integrity(&self) -> Result<(), PromotionError> {
        let wire = &self.inner;
        let serialized =
            serde_json::to_value(wire).map_err(|error| PromotionError::Parse(error.to_string()))?;
        validate_safe_json_value(&serialized)?;

        if wire.schema_version != PROMOTION_DECISION_SCHEMA_VERSION {
            return Err(PromotionError::InvalidDecision(format!(
                "unsupported schema_version {}, expected {PROMOTION_DECISION_SCHEMA_VERSION}",
                wire.schema_version
            )));
        }
        if !is_sha256_hex(&wire.candidate_sha256)
            || !is_sha256_hex(&wire.manifest_sha256)
            || !is_sha256_hex(&wire.policy_sha256)
        {
            return Err(PromotionError::InvalidDecision(
                "decision candidate/manifest/policy digests must be 64-char lowercase hex SHA-256"
                    .to_owned(),
            ));
        }
        if wire.candidate_id != format!("cand_{}", &wire.candidate_sha256[..24]) {
            return Err(PromotionError::InvalidDecision(
                "candidate_id does not match candidate_sha256".to_owned(),
            ));
        }
        if wire.manifest_id != format!("evid_{}", &wire.manifest_sha256[..24]) {
            return Err(PromotionError::InvalidDecision(
                "manifest_id does not match manifest_sha256".to_owned(),
            ));
        }
        if !is_safe_release_identifier(&wire.release_id) {
            return Err(PromotionError::InvalidDecision(format!(
                "invalid release_id {:?}",
                wire.release_id
            )));
        }
        if !is_valid_git_commit(&wire.git_commit) {
            return Err(PromotionError::InvalidDecision(format!(
                "invalid git_commit {:?}",
                wire.git_commit
            )));
        }

        if wire.passed_required_checks.len() > MAX_COLLECTION_ITEMS
            || wire.satisfied_requirements.len() > MAX_COLLECTION_ITEMS
            || wire.blocking_checks.len() > MAX_COLLECTION_ITEMS
            || wire.blocking_requirements.len() > MAX_COLLECTION_ITEMS
            || wire.ignored_unrelated_passing_checks.len() > MAX_COLLECTION_ITEMS
            || wire.verified_capabilities.len() > MAX_COLLECTION_ITEMS
            || wire.unverified_capabilities.len() > MAX_COLLECTION_ITEMS
            || wire.blockers.len() > MAX_COLLECTION_ITEMS
        {
            return Err(PromotionError::InvalidDecision(format!(
                "decision collection exceeds maximum bound of {MAX_COLLECTION_ITEMS} entries"
            )));
        }

        validate_decision_sorted_unique("passed_required_checks", &wire.passed_required_checks)?;
        validate_decision_sorted_unique("satisfied_requirements", &wire.satisfied_requirements)?;
        validate_decision_sorted_unique("blocking_checks", &wire.blocking_checks)?;
        validate_decision_sorted_unique("blocking_requirements", &wire.blocking_requirements)?;
        validate_decision_sorted_unique(
            "ignored_unrelated_passing_checks",
            &wire.ignored_unrelated_passing_checks,
        )?;
        validate_decision_sorted_unique("verified_capabilities", &wire.verified_capabilities)?;
        validate_decision_sorted_unique("unverified_capabilities", &wire.unverified_capabilities)?;

        for check_id in wire
            .passed_required_checks
            .iter()
            .chain(wire.ignored_unrelated_passing_checks.iter())
        {
            if !is_safe_slug(check_id) {
                return Err(PromotionError::InvalidDecision(format!(
                    "invalid check_id {check_id:?}"
                )));
            }
        }
        for req in &wire.satisfied_requirements {
            validate_decision_requirement_id(req)?;
        }
        let verified_cap_set: BTreeSet<&str> = wire
            .verified_capabilities
            .iter()
            .map(String::as_str)
            .collect();
        for cap in &wire.verified_capabilities {
            if !is_safe_capability_id(cap) {
                return Err(PromotionError::InvalidDecision(format!(
                    "invalid verified capability {cap:?}"
                )));
            }
        }
        for cap in &wire.unverified_capabilities {
            if !is_safe_capability_id(cap) {
                return Err(PromotionError::InvalidDecision(format!(
                    "invalid unverified capability {cap:?}"
                )));
            }
            if verified_cap_set.contains(cap.as_str()) {
                return Err(PromotionError::InvalidDecision(format!(
                    "capability {cap:?} cannot be both verified and unverified"
                )));
            }
        }

        for blocker in &wire.blockers {
            blocker.validate()?;
        }
        for pair in wire.blockers.windows(2) {
            if pair[1].sort_key() <= pair[0].sort_key() {
                return Err(PromotionError::InvalidDecision(
                    "blockers must be strictly sorted and unique".to_owned(),
                ));
            }
        }

        let mut derived_blocking_checks = BTreeSet::new();
        let mut derived_blocking_requirements = BTreeSet::new();
        for blocker in &wire.blockers {
            if let Some(check_id) = &blocker.check_id {
                derived_blocking_checks.insert(check_id.clone());
            }
            for req in &blocker.requirement_ids {
                derived_blocking_requirements.insert(req.clone());
            }
        }
        let expected_blocking_checks: Vec<String> = derived_blocking_checks.into_iter().collect();
        let expected_blocking_requirements: Vec<String> =
            derived_blocking_requirements.into_iter().collect();
        if wire.blocking_checks != expected_blocking_checks {
            return Err(PromotionError::IntegrityMismatch {
                field: "blocking_checks",
                expected: format!("{expected_blocking_checks:?}"),
                actual: format!("{:?}", wire.blocking_checks),
            });
        }
        if wire.blocking_requirements != expected_blocking_requirements {
            return Err(PromotionError::IntegrityMismatch {
                field: "blocking_requirements",
                expected: format!("{expected_blocking_requirements:?}"),
                actual: format!("{:?}", wire.blocking_requirements),
            });
        }

        let blocking_check_set: BTreeSet<&str> =
            wire.blocking_checks.iter().map(String::as_str).collect();
        let passed_check_set: BTreeSet<&str> = wire
            .passed_required_checks
            .iter()
            .map(String::as_str)
            .collect();
        for passed in &wire.passed_required_checks {
            if blocking_check_set.contains(passed.as_str()) {
                return Err(PromotionError::InvalidDecision(format!(
                    "check {passed:?} cannot appear in both passed_required_checks and blocking_checks"
                )));
            }
        }
        for ignored in &wire.ignored_unrelated_passing_checks {
            if blocking_check_set.contains(ignored.as_str())
                || passed_check_set.contains(ignored.as_str())
            {
                return Err(PromotionError::InvalidDecision(format!(
                    "optional check {ignored:?} cannot collide with required checks"
                )));
            }
        }
        if wire.passed_required_checks.len() + wire.blocking_checks.len()
            != wire.required_checks_evaluated
        {
            return Err(PromotionError::InvalidDecision(
                "required_checks_evaluated must equal passed_required_checks + blocking_checks"
                    .to_owned(),
            ));
        }

        let blocking_req_set: BTreeSet<&str> = wire
            .blocking_requirements
            .iter()
            .map(String::as_str)
            .collect();
        for satisfied in &wire.satisfied_requirements {
            if blocking_req_set.contains(satisfied.as_str()) {
                return Err(PromotionError::InvalidDecision(format!(
                    "requirement {satisfied:?} cannot appear in both satisfied_requirements and blocking_requirements"
                )));
            }
        }

        match wire.status {
            PromotionStatus::Eligible => {
                if !wire.blockers.is_empty()
                    || !wire.blocking_checks.is_empty()
                    || !wire.blocking_requirements.is_empty()
                    || wire.required_checks_evaluated == 0
                    || wire.passed_required_checks.is_empty()
                    || wire.satisfied_requirements.is_empty()
                {
                    return Err(PromotionError::InvalidDecision(
                        "eligible decision requires zero blockers and complete passing required evidence"
                            .to_owned(),
                    ));
                }
            }
            PromotionStatus::Blocked => {
                if wire.blockers.is_empty() || wire.blocking_requirements.is_empty() {
                    return Err(PromotionError::InvalidDecision(
                        "blocked decision must record at least one blocker and blocking requirement"
                            .to_owned(),
                    ));
                }
            }
        }

        let expected_sha256 = compute_decision_sha256(wire)?;
        if wire.decision_sha256 != expected_sha256 {
            return Err(PromotionError::IntegrityMismatch {
                field: "decision_sha256",
                expected: expected_sha256,
                actual: wire.decision_sha256.clone(),
            });
        }
        let expected_id = format_decision_id(&expected_sha256);
        if wire.decision_id != expected_id {
            return Err(PromotionError::IntegrityMismatch {
                field: "decision_id",
                expected: expected_id,
                actual: wire.decision_id.clone(),
            });
        }
        Ok(())
    }

    pub fn schema_version(&self) -> u32 {
        self.inner.schema_version
    }

    pub fn decision_id(&self) -> &str {
        &self.inner.decision_id
    }

    pub fn decision_sha256(&self) -> &str {
        &self.inner.decision_sha256
    }

    pub fn status(&self) -> PromotionStatus {
        self.inner.status
    }

    pub fn is_eligible(&self) -> bool {
        self.inner.status == PromotionStatus::Eligible
    }

    pub fn is_blocked(&self) -> bool {
        self.inner.status == PromotionStatus::Blocked
    }

    pub fn candidate_id(&self) -> &str {
        &self.inner.candidate_id
    }

    pub fn candidate_sha256(&self) -> &str {
        &self.inner.candidate_sha256
    }

    pub fn manifest_id(&self) -> &str {
        &self.inner.manifest_id
    }

    pub fn manifest_sha256(&self) -> &str {
        &self.inner.manifest_sha256
    }

    pub fn release_id(&self) -> &str {
        &self.inner.release_id
    }

    pub fn git_commit(&self) -> &str {
        &self.inner.git_commit
    }

    pub fn policy_sha256(&self) -> &str {
        &self.inner.policy_sha256
    }

    pub fn required_checks_evaluated(&self) -> usize {
        self.inner.required_checks_evaluated
    }

    pub fn passed_required_checks(&self) -> &[String] {
        &self.inner.passed_required_checks
    }

    pub fn satisfied_requirements(&self) -> &[String] {
        &self.inner.satisfied_requirements
    }

    pub fn blocking_checks(&self) -> &[String] {
        &self.inner.blocking_checks
    }

    pub fn blocking_requirements(&self) -> &[String] {
        &self.inner.blocking_requirements
    }

    pub fn ignored_unrelated_passing_checks(&self) -> &[String] {
        &self.inner.ignored_unrelated_passing_checks
    }

    pub fn verified_capabilities(&self) -> &[String] {
        &self.inner.verified_capabilities
    }

    pub fn unverified_capabilities(&self) -> &[String] {
        &self.inner.unverified_capabilities
    }

    pub fn blockers(&self) -> &[PromotionBlocker] {
        &self.inner.blockers
    }

    /// Formats a deterministic human-readable blocking summary naming every
    /// blocking requirement and check.
    pub fn format_blocking_summary(&self) -> String {
        if self.is_eligible() {
            return format!(
                "promotion eligible for {} (manifest {}, passed_required_checks={}, satisfied_requirements={})",
                self.inner.candidate_id,
                self.inner.manifest_id,
                self.inner.passed_required_checks.len(),
                self.inner.satisfied_requirements.join(","),
            );
        }
        let mut lines = vec![format!(
            "promotion blocked for {} (manifest {}): blocking_requirements=[{}] blocking_checks=[{}]",
            self.inner.candidate_id,
            self.inner.manifest_id,
            self.inner.blocking_requirements.join(", "),
            self.inner.blocking_checks.join(", "),
        )];
        for blocker in &self.inner.blockers {
            let target = blocker
                .check_id
                .as_deref()
                .or(blocker.capability.as_deref())
                .unwrap_or("candidate");
            lines.push(format!(
                "- [{:?}] {} (requirements: {}): {}",
                blocker.cause,
                target,
                blocker.requirement_ids.join(", "),
                blocker.detail,
            ));
        }
        lines.join("\n")
    }

    /// Encodes the decision into compact canonical key-sorted JSON bytes.
    pub fn canonical_json_bytes(&self) -> Result<Vec<u8>, PromotionError> {
        canonical_json_bytes(&self.inner).map_err(|error| PromotionError::Parse(error.to_string()))
    }

    /// Encodes the decision into human-reviewable, key-sorted pretty JSON with
    /// a trailing newline.
    pub fn to_pretty_json(&self) -> Result<String, PromotionError> {
        let value = serde_json::to_value(&self.inner)
            .map_err(|error| PromotionError::Parse(error.to_string()))?;
        let mut formatted = serde_json::to_string_pretty(&canonicalize_json(&value))
            .map_err(|error| PromotionError::Parse(error.to_string()))?;
        formatted.push('\n');
        Ok(formatted)
    }

    /// Returns the deterministic content-addressed filename for this decision.
    pub fn content_addressed_filename(&self) -> String {
        format!(
            "promotion-{}-{}.json",
            self.inner.release_id,
            &self.inner.decision_sha256[..16]
        )
    }

    /// Persists the decision once as an immutable read-only JSON file.
    pub fn write_immutable(&self, path: &Path) -> Result<(), PromotionError> {
        let pretty = self.to_pretty_json()?;
        let parent = path.parent().ok_or_else(|| {
            PromotionError::UnsafePath(
                "decision destination must include a parent directory".to_owned(),
            )
        })?;
        if !parent.as_os_str().is_empty() && !parent.exists() {
            return Err(PromotionError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("parent directory {} does not exist", parent.display()),
            )));
        }

        let dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        let (tmp_path, mut tmp_file) = create_staging_file(dir, &self.inner.decision_sha256)?;
        let write_result = (|| -> Result<(), PromotionError> {
            tmp_file.write_all(pretty.as_bytes())?;
            tmp_file.sync_all()?;
            drop(tmp_file);
            #[cfg(unix)]
            make_readonly(&tmp_path)?;
            match fs::hard_link(&tmp_path, path) {
                Ok(()) => {
                    #[cfg(not(unix))]
                    {
                        fs::remove_file(&tmp_path)?;
                        make_readonly(path)?;
                    }
                    Ok(())
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    Err(PromotionError::AlreadyExists(path.to_path_buf()))
                }
                Err(error) => Err(PromotionError::Io(error)),
            }
        })();
        #[cfg(unix)]
        let _ = fs::remove_file(&tmp_path);
        #[cfg(not(unix))]
        if tmp_path.exists() {
            let _ = clear_readonly(&tmp_path);
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }

    /// Writes the decision into `directory` under its deterministic
    /// [`Self::content_addressed_filename`], refusing to overwrite any existing file.
    pub fn write_content_addressed(&self, directory: &Path) -> Result<PathBuf, PromotionError> {
        let target = directory.join(self.content_addressed_filename());
        self.write_immutable(&target)?;
        Ok(target)
    }
}

/// Fail-closed release promotion gate bound to a validated [`PromotionPolicy`].
#[derive(Debug, Clone)]
pub struct PromotionGate {
    policy: PromotionPolicy,
    policy_sha256: String,
}

impl PromotionGate {
    /// Constructs a promotion gate after validating the supplied policy fail-closed.
    pub fn new(policy: PromotionPolicy) -> Result<Self, PromotionError> {
        let policy_sha256 = policy.policy_sha256()?;
        Ok(Self {
            policy,
            policy_sha256,
        })
    }

    /// Returns the immutable validated policy bound to this gate.
    pub fn policy(&self) -> &PromotionPolicy {
        &self.policy
    }

    /// Returns the deterministic SHA-256 digest of the bound policy.
    pub fn policy_sha256(&self) -> &str {
        &self.policy_sha256
    }

    /// Evaluates a verified [`EvidenceManifest`] and returns a deterministic
    /// [`PromotionDecision`] (`Eligible` or `Blocked`).
    pub fn evaluate(
        &self,
        manifest: &EvidenceManifest,
    ) -> Result<PromotionDecision, PromotionError> {
        self.policy.validate()?;
        manifest.verify_integrity()?;

        let mut blockers: Vec<PromotionBlocker> = Vec::new();
        let mut passed_required_checks: BTreeSet<String> = BTreeSet::new();
        let mut candidate_satisfied_requirements: BTreeSet<String> = BTreeSet::new();
        let mut blocking_checks: BTreeSet<String> = BTreeSet::new();
        let mut blocking_requirements: BTreeSet<String> = BTreeSet::new();
        let mut evaluated_required_checks: BTreeSet<String> = BTreeSet::new();
        let mut ignored_unrelated_passing_checks: BTreeSet<String> = BTreeSet::new();

        // 1. Build provenance and identity pin checks (R017).
        if self.policy.require_clean_worktree && !manifest.build().clean_worktree {
            push_blocker(
                &mut blockers,
                &mut blocking_checks,
                &mut blocking_requirements,
                PromotionBlocker {
                    cause: BlockingCause::DirtyWorktree,
                    check_id: None,
                    requirement_ids: vec!["R017".to_owned()],
                    capability: None,
                    limitation_note_rejected: false,
                    undiagnosed_retry: false,
                    detail: "release candidate build was produced from a dirty worktree".to_owned(),
                },
            );
        }
        if let Some(expected_release_id) = &self.policy.expected_release_id {
            if manifest.build().release_id != *expected_release_id {
                push_blocker(
                    &mut blockers,
                    &mut blocking_checks,
                    &mut blocking_requirements,
                    PromotionBlocker {
                        cause: BlockingCause::CandidateIdentityMismatch,
                        check_id: None,
                        requirement_ids: vec!["R017".to_owned()],
                        capability: None,
                        limitation_note_rejected: false,
                        undiagnosed_retry: false,
                        detail: format!(
                            "manifest build.release_id {:?} does not match expected policy release_id {:?}",
                            manifest.build().release_id,
                            expected_release_id
                        ),
                    },
                );
            }
        }
        if let Some(expected_commit) = &self.policy.expected_git_commit {
            if manifest.build().git_commit != *expected_commit {
                push_blocker(
                    &mut blockers,
                    &mut blocking_checks,
                    &mut blocking_requirements,
                    PromotionBlocker {
                        cause: BlockingCause::CandidateIdentityMismatch,
                        check_id: None,
                        requirement_ids: vec!["R017".to_owned()],
                        capability: None,
                        limitation_note_rejected: false,
                        undiagnosed_retry: false,
                        detail: format!(
                            "manifest build.git_commit {:?} does not match expected policy git_commit {:?}",
                            manifest.build().git_commit,
                            expected_commit
                        ),
                    },
                );
            }
        }
        if let Some(expected_contracts) = &self.policy.expected_contracts_digest_sha256 {
            if manifest.contracts_digest_sha256() != expected_contracts {
                push_blocker(
                    &mut blockers,
                    &mut blocking_checks,
                    &mut blocking_requirements,
                    PromotionBlocker {
                        cause: BlockingCause::CandidateIdentityMismatch,
                        check_id: None,
                        requirement_ids: vec!["R017".to_owned()],
                        capability: None,
                        limitation_note_rejected: false,
                        undiagnosed_retry: false,
                        detail: format!(
                            "manifest contracts_digest_sha256 {} does not match expected policy digest {}",
                            manifest.contracts_digest_sha256(),
                            expected_contracts
                        ),
                    },
                );
            }
        }
        if let Some(expected_fixtures) = &self.policy.expected_fixtures_digest_sha256 {
            if manifest.fixtures_digest_sha256() != expected_fixtures {
                push_blocker(
                    &mut blockers,
                    &mut blocking_checks,
                    &mut blocking_requirements,
                    PromotionBlocker {
                        cause: BlockingCause::CandidateIdentityMismatch,
                        check_id: None,
                        requirement_ids: vec!["R017".to_owned()],
                        capability: None,
                        limitation_note_rejected: false,
                        undiagnosed_retry: false,
                        detail: format!(
                            "manifest fixtures_digest_sha256 {} does not match expected policy digest {}",
                            manifest.fixtures_digest_sha256(),
                            expected_fixtures
                        ),
                    },
                );
            }
        }

        // 2. Policy-required acceptance checks (R018).
        let policy_check_map: BTreeMap<&str, &RequiredCheckSpec> = self
            .policy
            .required_checks
            .iter()
            .map(|spec| (spec.check_id.as_str(), spec))
            .collect();

        for spec in &self.policy.required_checks {
            evaluated_required_checks.insert(spec.check_id.clone());
            match manifest.check(&spec.check_id) {
                None => {
                    push_blocker(
                        &mut blockers,
                        &mut blocking_checks,
                        &mut blocking_requirements,
                        PromotionBlocker {
                            cause: BlockingCause::MissingFromManifest,
                            check_id: Some(spec.check_id.clone()),
                            requirement_ids: spec.requirement_ids.clone(),
                            capability: None,
                            limitation_note_rejected: false,
                            undiagnosed_retry: false,
                            detail: format!(
                                "policy-required acceptance check {:?} ({}) is absent from evidence manifest",
                                spec.check_id, spec.description
                            ),
                        },
                    );
                }
                Some(check) => {
                    evaluate_required_check(
                        check,
                        Some(spec),
                        &mut blockers,
                        &mut blocking_checks,
                        &mut blocking_requirements,
                        &mut passed_required_checks,
                        &mut candidate_satisfied_requirements,
                    );
                }
            }
        }

        // 3. Any additional checks present in the manifest:
        //    - Extra `required = true` checks must ALSO pass cleanly (R018).
        //    - Optional (`required = false`) passing checks are recorded as
        //      ignored unrelated passing checks and NEVER satisfy required criteria.
        for check in manifest.checks() {
            if policy_check_map.contains_key(check.check_id.as_str()) {
                continue;
            }
            if check.required {
                evaluated_required_checks.insert(check.check_id.clone());
                evaluate_required_check(
                    check,
                    None,
                    &mut blockers,
                    &mut blocking_checks,
                    &mut blocking_requirements,
                    &mut passed_required_checks,
                    &mut candidate_satisfied_requirements,
                );
            } else if check.status == CheckStatus::Passed {
                ignored_unrelated_passing_checks.insert(check.check_id.clone());
            }
        }

        // 4. Verify every required release requirement has a passing required check.
        for req in self.policy.effective_required_requirements() {
            if !candidate_satisfied_requirements.contains(&req)
                && !blocking_requirements.contains(&req)
            {
                let note = if ignored_unrelated_passing_checks.is_empty() {
                    String::new()
                } else {
                    "; unrelated optional passing checks cannot substitute for required evidence"
                        .to_owned()
                };
                push_blocker(
                    &mut blockers,
                    &mut blocking_checks,
                    &mut blocking_requirements,
                    PromotionBlocker {
                        cause: BlockingCause::UncoveredRequirement,
                        check_id: None,
                        requirement_ids: vec![req.clone()],
                        capability: None,
                        limitation_note_rejected: false,
                        undiagnosed_retry: false,
                        detail: format!(
                            "required release requirement {req:?} has no passing required acceptance check{note}"
                        ),
                    },
                );
            }
        }

        // 5. Required live-verified capabilities (R016 / D008).
        let verified_capabilities: Vec<String> = manifest
            .capabilities()
            .verified_capabilities
            .iter()
            .map(|cap| cap.capability.clone())
            .collect();
        let unverified_capabilities: Vec<String> = manifest
            .capabilities()
            .unverified_capabilities
            .iter()
            .map(|cap| cap.capability.clone())
            .collect();
        let verified_cap_set: BTreeSet<&str> = manifest
            .capabilities()
            .verified_capabilities
            .iter()
            .filter(|cap| {
                cap.loopback_only
                    && cap.paid_spend_microunits == 0
                    && cap.cost_authorization == "no-paid-spend"
            })
            .map(|cap| cap.capability.as_str())
            .collect();

        for required_cap in &self.policy.required_verified_capabilities {
            let live_ok = manifest.capabilities().live_verification_executed
                && verified_cap_set.contains(required_cap.as_str());
            if !live_ok {
                push_blocker(
                    &mut blockers,
                    &mut blocking_checks,
                    &mut blocking_requirements,
                    PromotionBlocker {
                        cause: BlockingCause::UnverifiedRequiredCapability,
                        check_id: None,
                        requirement_ids: vec!["R016".to_owned()],
                        capability: Some(required_cap.clone()),
                        limitation_note_rejected: false,
                        undiagnosed_retry: false,
                        detail: format!(
                            "required live capability {required_cap:?} is not verified under zero-spend authorized live execution; synthetic runs do not verify live capabilities"
                        ),
                    },
                );
            }
        }

        // 6. Finalize canonical sorted collections & decision digest.
        blockers.sort_by(|left, right| left.sort_key().cmp(&right.sort_key()));
        blockers.dedup();

        // A requirement that is blocked by ANY check is never reported as satisfied.
        for blocked_req in &blocking_requirements {
            candidate_satisfied_requirements.remove(blocked_req);
        }

        let status = if blockers.is_empty() {
            PromotionStatus::Eligible
        } else {
            PromotionStatus::Blocked
        };

        let mut wire = PromotionDecisionWire {
            schema_version: PROMOTION_DECISION_SCHEMA_VERSION,
            decision_id: String::new(),
            decision_sha256: String::new(),
            status,
            candidate_id: manifest.candidate_id().to_owned(),
            candidate_sha256: manifest.candidate_sha256().to_owned(),
            manifest_id: manifest.manifest_id().to_owned(),
            manifest_sha256: manifest.manifest_sha256().to_owned(),
            release_id: manifest.build().release_id.clone(),
            git_commit: manifest.build().git_commit.clone(),
            policy_sha256: self.policy_sha256.clone(),
            required_checks_evaluated: evaluated_required_checks.len(),
            passed_required_checks: passed_required_checks.into_iter().collect(),
            satisfied_requirements: candidate_satisfied_requirements.into_iter().collect(),
            blocking_checks: blocking_checks.into_iter().collect(),
            blocking_requirements: blocking_requirements.into_iter().collect(),
            ignored_unrelated_passing_checks: ignored_unrelated_passing_checks
                .into_iter()
                .collect(),
            verified_capabilities,
            unverified_capabilities,
            blockers,
        };
        let decision_sha256 = compute_decision_sha256(&wire)?;
        wire.decision_id = format_decision_id(&decision_sha256);
        wire.decision_sha256 = decision_sha256;

        let decision = PromotionDecision { inner: wire };
        decision.verify_integrity()?;
        Ok(decision)
    }

    /// Evaluates a manifest and fails closed with [`PromotionError::Blocked`]
    /// unless promotion eligibility is explicit and unblocked.
    pub fn enforce(
        &self,
        manifest: &EvidenceManifest,
    ) -> Result<PromotionDecision, PromotionError> {
        let decision = self.evaluate(manifest)?;
        if decision.is_eligible() {
            Ok(decision)
        } else {
            Err(PromotionError::Blocked(Box::new(decision)))
        }
    }

    /// Parses, verifies and evaluates a serialized [`EvidenceManifest`] JSON string.
    pub fn evaluate_manifest_json(&self, raw: &str) -> Result<PromotionDecision, PromotionError> {
        let manifest = EvidenceManifest::from_json_str(raw)?;
        self.evaluate(&manifest)
    }

    /// Parses, verifies and enforces promotion eligibility for a serialized
    /// [`EvidenceManifest`] JSON string.
    pub fn enforce_manifest_json(&self, raw: &str) -> Result<PromotionDecision, PromotionError> {
        let manifest = EvidenceManifest::from_json_str(raw)?;
        self.enforce(&manifest)
    }

    /// Loads, verifies and evaluates an [`EvidenceManifest`] from disk.
    pub fn evaluate_manifest_file(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<PromotionDecision, PromotionError> {
        let manifest = EvidenceManifest::load_file(path)?;
        self.evaluate(&manifest)
    }

    /// Loads, verifies and enforces promotion eligibility for an
    /// [`EvidenceManifest`] from disk.
    pub fn enforce_manifest_file(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<PromotionDecision, PromotionError> {
        let manifest = EvidenceManifest::load_file(path)?;
        self.enforce(&manifest)
    }
}

fn evaluate_required_check(
    check: &CheckEvidence,
    policy_spec: Option<&RequiredCheckSpec>,
    blockers: &mut Vec<PromotionBlocker>,
    blocking_checks: &mut BTreeSet<String>,
    blocking_requirements: &mut BTreeSet<String>,
    passed_required_checks: &mut BTreeSet<String>,
    candidate_satisfied_requirements: &mut BTreeSet<String>,
) {
    let mut check_blocked = false;
    let combined_reqs = merge_requirement_ids(
        policy_spec
            .map(|spec| spec.requirement_ids.as_slice())
            .unwrap_or(&[]),
        &check.requirement_ids,
    );
    let limitation_note_present = check.limitation_note.is_some();
    let undiagnosed_retry = check.has_undiagnosed_retry();

    if let Some(spec) = policy_spec {
        if !check.required {
            check_blocked = true;
            push_blocker(
                blockers,
                blocking_checks,
                blocking_requirements,
                PromotionBlocker {
                    cause: BlockingCause::DowngradedToOptional,
                    check_id: Some(check.check_id.clone()),
                    requirement_ids: combined_reqs.clone(),
                    capability: None,
                    limitation_note_rejected: limitation_note_present,
                    undiagnosed_retry,
                    detail: format!(
                        "policy-required acceptance check {:?} was recorded with required=false; optional checks cannot satisfy required release criteria",
                        check.check_id
                    ),
                },
            );
        }

        let check_req_set: BTreeSet<&str> =
            check.requirement_ids.iter().map(String::as_str).collect();
        let missing_reqs: Vec<String> = spec
            .requirement_ids
            .iter()
            .filter(|req| !check_req_set.contains(req.as_str()))
            .cloned()
            .collect();
        if !missing_reqs.is_empty() {
            check_blocked = true;
            push_blocker(
                blockers,
                blocking_checks,
                blocking_requirements,
                PromotionBlocker {
                    cause: BlockingCause::MissingRequirementBinding,
                    check_id: Some(check.check_id.clone()),
                    requirement_ids: missing_reqs.clone(),
                    capability: None,
                    limitation_note_rejected: limitation_note_present,
                    undiagnosed_retry,
                    detail: format!(
                        "required acceptance check {:?} omitted required requirement binding(s): {}",
                        check.check_id,
                        missing_reqs.join(", ")
                    ),
                },
            );
        }
    }

    match check.status {
        CheckStatus::Failed => {
            check_blocked = true;
            let mut detail = format!(
                "required acceptance check {:?} failed: {}",
                check.check_id,
                check
                    .reason
                    .as_deref()
                    .unwrap_or("failure reason unavailable")
            );
            if limitation_note_present {
                detail.push_str(
                    "; limitation note rejected (cannot substitute for passing evidence)",
                );
            }
            if undiagnosed_retry {
                detail.push_str("; undiagnosed retry recorded");
            }
            push_blocker(
                blockers,
                blocking_checks,
                blocking_requirements,
                PromotionBlocker {
                    cause: BlockingCause::CheckFailed,
                    check_id: Some(check.check_id.clone()),
                    requirement_ids: combined_reqs,
                    capability: None,
                    limitation_note_rejected: limitation_note_present,
                    undiagnosed_retry,
                    detail,
                },
            );
        }
        CheckStatus::Missing => {
            check_blocked = true;
            let mut detail = format!(
                "required acceptance check {:?} is missing: {}",
                check.check_id,
                check
                    .reason
                    .as_deref()
                    .unwrap_or("required check was not executed")
            );
            if limitation_note_present {
                detail.push_str(
                    "; limitation note rejected (cannot substitute for missing evidence)",
                );
            }
            push_blocker(
                blockers,
                blocking_checks,
                blocking_requirements,
                PromotionBlocker {
                    cause: BlockingCause::CheckMissing,
                    check_id: Some(check.check_id.clone()),
                    requirement_ids: combined_reqs,
                    capability: None,
                    limitation_note_rejected: limitation_note_present,
                    undiagnosed_retry: false,
                    detail,
                },
            );
        }
        CheckStatus::Skipped => {
            check_blocked = true;
            let mut detail = format!(
                "required acceptance check {:?} was skipped: {}",
                check.check_id,
                check.reason.as_deref().unwrap_or("skip reason unavailable")
            );
            if limitation_note_present {
                detail.push_str(
                    "; limitation note rejected (cannot substitute for skipped evidence)",
                );
            }
            push_blocker(
                blockers,
                blocking_checks,
                blocking_requirements,
                PromotionBlocker {
                    cause: BlockingCause::CheckSkipped,
                    check_id: Some(check.check_id.clone()),
                    requirement_ids: combined_reqs,
                    capability: None,
                    limitation_note_rejected: limitation_note_present,
                    undiagnosed_retry: false,
                    detail,
                },
            );
        }
        CheckStatus::Passed => {
            if undiagnosed_retry {
                check_blocked = true;
                push_blocker(
                    blockers,
                    blocking_checks,
                    blocking_requirements,
                    PromotionBlocker {
                        cause: BlockingCause::UndiagnosedRetry,
                        check_id: Some(check.check_id.clone()),
                        requirement_ids: combined_reqs.clone(),
                        capability: None,
                        limitation_note_rejected: limitation_note_present,
                        undiagnosed_retry: true,
                        detail: format!(
                            "required acceptance check {:?} passed only after {} retry attempt(s) without a recorded diagnosis; undiagnosed retries cannot substitute for passing evidence",
                            check.check_id, check.retry_count
                        ),
                    },
                );
            }
            if limitation_note_present {
                check_blocked = true;
                push_blocker(
                    blockers,
                    blocking_checks,
                    blocking_requirements,
                    PromotionBlocker {
                        cause: BlockingCause::LimitationNoteSubstitution,
                        check_id: Some(check.check_id.clone()),
                        requirement_ids: combined_reqs,
                        capability: None,
                        limitation_note_rejected: true,
                        undiagnosed_retry,
                        detail: format!(
                            "required acceptance check {:?} carries a limitation note; a limitation note cannot substitute for complete passing evidence",
                            check.check_id
                        ),
                    },
                );
            }
        }
    }

    if !check_blocked {
        passed_required_checks.insert(check.check_id.clone());
        for req in &check.requirement_ids {
            candidate_satisfied_requirements.insert(req.clone());
        }
    }
}

fn push_blocker(
    blockers: &mut Vec<PromotionBlocker>,
    blocking_checks: &mut BTreeSet<String>,
    blocking_requirements: &mut BTreeSet<String>,
    blocker: PromotionBlocker,
) {
    let blocker = blocker.canonicalized();
    if let Some(check_id) = &blocker.check_id {
        blocking_checks.insert(check_id.clone());
    }
    for req in &blocker.requirement_ids {
        blocking_requirements.insert(req.clone());
    }
    blockers.push(blocker);
}

fn merge_requirement_ids(left: &[String], right: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in left.iter().chain(right.iter()) {
        set.insert(item.clone());
    }
    set.into_iter().collect()
}

fn compute_decision_sha256(wire: &PromotionDecisionWire) -> Result<String, PromotionError> {
    let projection = DecisionPayloadProjection {
        schema_version: wire.schema_version,
        status: wire.status,
        candidate_id: &wire.candidate_id,
        candidate_sha256: &wire.candidate_sha256,
        manifest_id: &wire.manifest_id,
        manifest_sha256: &wire.manifest_sha256,
        release_id: &wire.release_id,
        git_commit: &wire.git_commit,
        policy_sha256: &wire.policy_sha256,
        required_checks_evaluated: wire.required_checks_evaluated,
        passed_required_checks: &wire.passed_required_checks,
        satisfied_requirements: &wire.satisfied_requirements,
        blocking_checks: &wire.blocking_checks,
        blocking_requirements: &wire.blocking_requirements,
        ignored_unrelated_passing_checks: &wire.ignored_unrelated_passing_checks,
        verified_capabilities: &wire.verified_capabilities,
        unverified_capabilities: &wire.unverified_capabilities,
        blockers: &wire.blockers,
    };
    canonical_sha256(&projection).map_err(|error| PromotionError::Parse(error.to_string()))
}

fn format_decision_id(decision_sha256: &str) -> String {
    format!("prom_{}", &decision_sha256[..24])
}

fn validate_strictly_sorted_by<'a, T>(
    items: &'a [T],
    key: impl Fn(&'a T) -> &'a str,
    message: &str,
) -> Result<(), PromotionError> {
    for pair in items.windows(2) {
        if key(&pair[1]) <= key(&pair[0]) {
            return Err(PromotionError::InvalidPolicy(message.to_owned()));
        }
    }
    Ok(())
}

fn validate_policy_sorted_unique(field: &str, values: &[String]) -> Result<(), PromotionError> {
    for pair in values.windows(2) {
        if pair[1] <= pair[0] {
            return Err(PromotionError::InvalidPolicy(format!(
                "{field} must be strictly sorted and contain unique values"
            )));
        }
    }
    Ok(())
}

fn validate_decision_sorted_unique(field: &str, values: &[String]) -> Result<(), PromotionError> {
    for pair in values.windows(2) {
        if pair[1] <= pair[0] {
            return Err(PromotionError::InvalidDecision(format!(
                "{field} must be strictly sorted and contain unique values"
            )));
        }
    }
    Ok(())
}

fn is_valid_requirement_id(requirement_id: &str) -> bool {
    !requirement_id.is_empty()
        && requirement_id.len() <= 128
        && requirement_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':' | b'.'))
        && !requirement_id.contains("..")
}

fn validate_policy_requirement_id(requirement_id: &str) -> Result<(), PromotionError> {
    if !is_valid_requirement_id(requirement_id) {
        return Err(PromotionError::InvalidPolicy(format!(
            "invalid requirement_id {requirement_id:?}"
        )));
    }
    Ok(())
}

fn validate_decision_requirement_id(requirement_id: &str) -> Result<(), PromotionError> {
    if !is_valid_requirement_id(requirement_id) {
        return Err(PromotionError::InvalidDecision(format!(
            "invalid requirement_id {requirement_id:?}"
        )));
    }
    Ok(())
}

fn validate_policy_non_empty_text(
    field: &str,
    value: &str,
    max_len: usize,
) -> Result<(), PromotionError> {
    if value.trim().is_empty() || value.len() > max_len {
        return Err(PromotionError::InvalidPolicy(format!(
            "{field} must be non-empty and at most {max_len} bytes"
        )));
    }
    if value
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    {
        return Err(PromotionError::InvalidPolicy(format!(
            "{field} contains forbidden control characters"
        )));
    }
    validate_safe_text_content(value)
}

fn validate_decision_non_empty_text(
    field: &str,
    value: &str,
    max_len: usize,
) -> Result<(), PromotionError> {
    if value.trim().is_empty() || value.len() > max_len {
        return Err(PromotionError::InvalidDecision(format!(
            "{field} must be non-empty and at most {max_len} bytes"
        )));
    }
    if value
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    {
        return Err(PromotionError::InvalidDecision(format!(
            "{field} contains forbidden control characters"
        )));
    }
    validate_safe_text_content(value)
}

fn validate_safe_text_content(text: &str) -> Result<(), PromotionError> {
    let mut normalized = String::with_capacity(text.len());
    let mut prev_ws = false;
    for ch in text.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_ws {
                normalized.push(' ');
                prev_ws = true;
            }
        } else {
            normalized.push(ch.to_ascii_lowercase());
            prev_ws = false;
        }
    }
    for pattern in FORBIDDEN_SECRET_SUBSTRINGS {
        if normalized.contains(pattern) {
            return Err(PromotionError::ForbiddenContent(format!(
                "promotion document matched forbidden secret pattern {pattern:?}"
            )));
        }
    }
    Ok(())
}

fn validate_safe_json_value(value: &Value) -> Result<(), PromotionError> {
    validate_offline_value(value)
        .map_err(|error| PromotionError::ForbiddenContent(error.to_string()))?;
    scan_json_strings_for_secrets(value)
}

fn scan_json_strings_for_secrets(value: &Value) -> Result<(), PromotionError> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                validate_safe_text_content(key)?;
                scan_json_strings_for_secrets(child)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                scan_json_strings_for_secrets(item)?;
            }
        }
        Value::String(text) => validate_safe_text_content(text)?,
        _ => {}
    }
    Ok(())
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn is_valid_git_commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn is_safe_release_identifier(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(*byte, b'-' | b'.')
        })
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && !bytes.windows(2).any(|pair| pair == b"..")
}

fn is_safe_capability_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !value.starts_with('-')
        && !value.ends_with('-')
}

fn is_safe_slug(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 96
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(*byte, b'-' | b'_' | b'.')
        })
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && !bytes.windows(2).any(|pair| pair == b"..")
}

fn create_staging_file(dir: &Path, digest: &str) -> Result<(PathBuf, File), PromotionError> {
    let prefix = &digest[..16];
    let pid = std::process::id();
    for _ in 0..64u32 {
        let seq = DECISION_STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".promotion-staging-{prefix}-{pid}-{seq}.tmp"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(PromotionError::Io(error)),
        }
    }
    Err(PromotionError::Io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique staging file for promotion decision",
    )))
}

#[cfg(unix)]
fn make_readonly(path: &Path) -> Result<(), PromotionError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o400))?;
    Ok(())
}

#[cfg(not(unix))]
fn make_readonly(path: &Path) -> Result<(), PromotionError> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(path, permissions)?;
    Ok(())
}

#[cfg(not(unix))]
fn clear_readonly(path: &Path) -> Result<(), PromotionError> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions)?;
    Ok(())
}

struct StrictValue(Value);

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StrictVisitor;

        impl<'de> Visitor<'de> for StrictVisitor {
            type Value = Value;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any valid JSON value without duplicate object keys")
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
                Ok(Value::Bool(value))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                Ok(Value::from(value))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                Ok(Value::from(value))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                serde_json::Number::from_f64(value)
                    .map(Value::Number)
                    .ok_or_else(|| de::Error::custom("non-finite JSON number"))
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(Value::String(value.to_owned()))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
                Ok(Value::String(value))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(Value::Null)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(Value::Null)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut items = Vec::new();
                while let Some(StrictValue(element)) = seq.next_element()? {
                    items.push(element);
                }
                Ok(Value::Array(items))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut object = Map::new();
                while let Some((key, StrictValue(val))) = map.next_entry::<String, StrictValue>()? {
                    if object.contains_key(&key) {
                        return Err(de::Error::custom(format!(
                            "duplicate JSON object key {key:?}"
                        )));
                    }
                    object.insert(key, val);
                }
                Ok(Value::Object(object))
            }
        }

        deserializer.deserialize_any(StrictVisitor).map(StrictValue)
    }
}

fn parse_strict_json_value(raw: &str) -> Result<Value, String> {
    let parsed: StrictValue = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    Ok(parsed.0)
}
