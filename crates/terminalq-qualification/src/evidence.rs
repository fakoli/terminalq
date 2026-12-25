//! Reviewable, immutable, content-addressed release evidence manifests for
//! TerminalQ qualification.
//!
//! Every release candidate binds its build identity, configuration, pinned
//! contract and fixture revisions, execution environments, executed checks,
//! explicit missing or skipped checks, artifacts and capability verification
//! status into one canonical JSON manifest.
//!
//! Regenerating evidence for the same candidate produces stable candidate and
//! manifest identifiers and SHA-256 digests without relying on ambient
//! wall-clock timestamps, randomness or host-local paths. Unverified live
//! capabilities are always explicit; synthetic runs never claim live
//! verification.

use crate::canonical::CanonicalOutcome;
use crate::fixtures::{
    canonical_json_bytes, canonical_sha256, canonicalize_json, validate_offline_value,
};
use crate::live::{
    CostAuthorization, LOCAL_ANVIL_CAPABILITY, LOCAL_ANVIL_DESTINATION, LOCAL_TEST_BOOK_SCOPE,
    LiveSmokeEvidence, REQUIRED_RELEASE_LIVE_CAPABILITIES, ReleaseCapabilityInventory,
};
use crate::scenario::{QualificationScenario, ScenarioExecutionResult};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static STAGING_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Current schema version for immutable release evidence manifests.
pub const EVIDENCE_MANIFEST_SCHEMA_VERSION: u32 = 1;

const MAX_EVIDENCE_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CAPABILITY_INVENTORY_BYTES: u64 = 64 * 1024;
const MAX_HASHED_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const MAX_COLLECTION_ITEMS: usize = 512;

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

/// Fail-closed error returned while constructing, validating, reading or
/// writing a release evidence manifest.
#[derive(Debug)]
pub enum EvidenceError {
    Io(std::io::Error),
    TooLarge {
        path: Option<PathBuf>,
        max_bytes: u64,
    },
    Parse(String),
    InvalidManifest(String),
    DuplicateIdentifier {
        kind: &'static str,
        id: String,
    },
    MissingReference {
        kind: &'static str,
        id: String,
    },
    ForbiddenContent(String),
    IntegrityMismatch {
        field: &'static str,
        expected: String,
        actual: String,
    },
    AlreadyExists(PathBuf),
    UnsafePath(String),
}

impl fmt::Display for EvidenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "evidence I/O error: {error}"),
            Self::TooLarge {
                path: Some(path),
                max_bytes,
            } => write!(
                formatter,
                "evidence file {} exceeds maximum size of {max_bytes} bytes",
                path.display()
            ),
            Self::TooLarge {
                path: None,
                max_bytes,
            } => write!(
                formatter,
                "evidence document exceeds maximum size of {max_bytes} bytes"
            ),
            Self::Parse(detail) => write!(formatter, "evidence manifest parse error: {detail}"),
            Self::InvalidManifest(detail) => {
                write!(formatter, "invalid release evidence manifest: {detail}")
            }
            Self::DuplicateIdentifier { kind, id } => {
                write!(formatter, "duplicate {kind} identifier {id:?}")
            }
            Self::MissingReference { kind, id } => {
                write!(formatter, "unresolved {kind} reference {id:?}")
            }
            Self::ForbiddenContent(detail) => {
                write!(
                    formatter,
                    "release evidence rejected forbidden content: {detail}"
                )
            }
            Self::IntegrityMismatch {
                field,
                expected,
                actual,
            } => write!(
                formatter,
                "release evidence integrity mismatch for {field}: expected {expected}, actual {actual}"
            ),
            Self::AlreadyExists(path) => write!(
                formatter,
                "refusing to overwrite existing immutable evidence manifest at {}",
                path.display()
            ),
            Self::UnsafePath(detail) => {
                write!(formatter, "unsafe evidence path: {detail}")
            }
        }
    }
}

impl std::error::Error for EvidenceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for EvidenceError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Immutable build identity for one evaluated release candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildIdentity {
    pub release_id: String,
    pub git_commit: String,
    pub application_version: String,
    pub store_schema_version: u32,
    pub rust_toolchain: String,
    pub dependency_lock_sha256: String,
    pub web_lock_sha256: Option<String>,
    pub build_profile: String,
    pub clean_worktree: bool,
}

impl BuildIdentity {
    fn validate(&self) -> Result<(), EvidenceError> {
        if !is_safe_release_identifier(&self.release_id) {
            return Err(EvidenceError::InvalidManifest(format!(
                "invalid build.release_id {:?}",
                self.release_id
            )));
        }
        if !is_valid_git_commit(&self.git_commit) {
            return Err(EvidenceError::InvalidManifest(format!(
                "build.git_commit must be a 40- or 64-character lowercase hex digest, got {:?}",
                self.git_commit
            )));
        }
        validate_non_empty_text("build.application_version", &self.application_version, 64)?;
        if self.store_schema_version == 0 {
            return Err(EvidenceError::InvalidManifest(
                "build.store_schema_version must be >= 1".to_owned(),
            ));
        }
        validate_non_empty_text("build.rust_toolchain", &self.rust_toolchain, 128)?;
        if !is_sha256_hex(&self.dependency_lock_sha256) {
            return Err(EvidenceError::InvalidManifest(
                "build.dependency_lock_sha256 must be a 64-character lowercase hex SHA-256"
                    .to_owned(),
            ));
        }
        if let Some(web_lock) = &self.web_lock_sha256 {
            if !is_sha256_hex(web_lock) {
                return Err(EvidenceError::InvalidManifest(
                    "build.web_lock_sha256 must be a 64-character lowercase hex SHA-256".to_owned(),
                ));
            }
        }
        if !is_safe_slug(&self.build_profile) {
            return Err(EvidenceError::InvalidManifest(format!(
                "invalid build.build_profile {:?}",
                self.build_profile
            )));
        }
        Ok(())
    }
}

/// Canonical configuration snapshot bound to a release candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigurationIdentity {
    pub qualification_mode: String,
    pub scenario_seed: String,
    pub feature_flags: BTreeMap<String, bool>,
    pub settings: BTreeMap<String, Value>,
    pub config_sha256: String,
}

#[derive(Serialize)]
struct ConfigurationDigestProjection<'a> {
    qualification_mode: &'a str,
    scenario_seed: &'a str,
    feature_flags: &'a BTreeMap<String, bool>,
    settings: &'a BTreeMap<String, Value>,
}

impl ConfigurationIdentity {
    /// Builds a canonical configuration identity and computes its SHA-256 digest.
    pub fn new(
        qualification_mode: impl Into<String>,
        scenario_seed: impl Into<String>,
        feature_flags: impl IntoIterator<Item = (impl Into<String>, bool)>,
        settings: impl IntoIterator<Item = (impl Into<String>, Value)>,
    ) -> Result<Self, EvidenceError> {
        let qualification_mode = qualification_mode.into();
        let scenario_seed = scenario_seed.into();
        let feature_flags: BTreeMap<String, bool> = feature_flags
            .into_iter()
            .map(|(k, v)| (k.into(), v))
            .collect();
        let settings: BTreeMap<String, Value> = settings
            .into_iter()
            .map(|(k, v)| (k.into(), canonicalize_json(&v)))
            .collect();

        let mut config = Self {
            qualification_mode,
            scenario_seed,
            feature_flags,
            settings,
            config_sha256: String::new(),
        };
        config.config_sha256 = config.compute_digest()?;
        config.validate()?;
        Ok(config)
    }

    fn compute_digest(&self) -> Result<String, EvidenceError> {
        let projection = ConfigurationDigestProjection {
            qualification_mode: &self.qualification_mode,
            scenario_seed: &self.scenario_seed,
            feature_flags: &self.feature_flags,
            settings: &self.settings,
        };
        canonical_sha256(&projection).map_err(|error| EvidenceError::Parse(error.to_string()))
    }

    fn canonicalized(&self) -> Result<Self, EvidenceError> {
        let mut copy = Self {
            qualification_mode: self.qualification_mode.clone(),
            scenario_seed: self.scenario_seed.clone(),
            feature_flags: self.feature_flags.clone(),
            settings: self
                .settings
                .iter()
                .map(|(k, v)| (k.clone(), canonicalize_json(v)))
                .collect(),
            config_sha256: self.config_sha256.clone(),
        };
        if copy.config_sha256.is_empty() {
            copy.config_sha256 = copy.compute_digest()?;
        }
        Ok(copy)
    }

    fn validate(&self) -> Result<(), EvidenceError> {
        if !is_safe_slug(&self.qualification_mode) {
            return Err(EvidenceError::InvalidManifest(format!(
                "invalid configuration.qualification_mode {:?}",
                self.qualification_mode
            )));
        }
        validate_non_empty_text("configuration.scenario_seed", &self.scenario_seed, 128)?;
        for key in self.feature_flags.keys() {
            if !is_safe_slug(key) {
                return Err(EvidenceError::InvalidManifest(format!(
                    "invalid configuration.feature_flags key {key:?}"
                )));
            }
        }
        let mut settings_obj = Map::with_capacity(self.settings.len());
        for (key, value) in &self.settings {
            validate_non_empty_text("configuration.settings key", key, 128)?;
            settings_obj.insert(key.clone(), value.clone());
        }
        validate_safe_json_value(&Value::Object(settings_obj))?;
        if !is_sha256_hex(&self.config_sha256) {
            return Err(EvidenceError::InvalidManifest(
                "configuration.config_sha256 must be a 64-character lowercase hex SHA-256"
                    .to_owned(),
            ));
        }
        let recomputed = self.compute_digest()?;
        if self.config_sha256 != recomputed {
            return Err(EvidenceError::IntegrityMismatch {
                field: "configuration.config_sha256",
                expected: recomputed,
                actual: self.config_sha256.clone(),
            });
        }
        Ok(())
    }
}

/// Content-addressed pin for one contract or fixture artifact revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevisionPin {
    pub id: String,
    pub path: String,
    pub revision: String,
    pub sha256: String,
    pub byte_len: u64,
}

impl RevisionPin {
    /// Builds a revision pin directly from in-memory bytes.
    pub fn from_bytes(
        id: impl Into<String>,
        path: impl Into<String>,
        revision: impl Into<String>,
        bytes: &[u8],
    ) -> Result<Self, EvidenceError> {
        let pin = Self {
            id: id.into(),
            path: path.into(),
            revision: revision.into(),
            sha256: sha256_bytes_hex(bytes),
            byte_len: bytes.len() as u64,
        };
        pin.validate("revision")?;
        Ok(pin)
    }

    /// Reads and hashes a repository-relative file while rejecting path
    /// traversal, symlink escapes outside `root_dir`, and oversized inputs.
    pub fn from_file(
        id: impl Into<String>,
        relative_path: impl Into<String>,
        revision: impl Into<String>,
        root_dir: &Path,
    ) -> Result<Self, EvidenceError> {
        let relative_path = relative_path.into();
        let bytes = read_bounded_repo_file(root_dir, &relative_path, MAX_HASHED_FILE_BYTES)?;
        Self::from_bytes(id, relative_path, revision, &bytes)
    }

    /// Builds a content-addressed fixture pin from a validated
    /// [`QualificationScenario`].
    pub fn from_scenario(
        relative_path: impl Into<String>,
        scenario: &QualificationScenario,
    ) -> Result<Self, EvidenceError> {
        let bytes = canonical_json_bytes(scenario)
            .map_err(|error| EvidenceError::Parse(error.to_string()))?;
        Self::from_bytes(
            scenario.scenario_id.clone(),
            relative_path,
            format!("schema-v{}", scenario.schema_version),
            &bytes,
        )
    }

    fn validate(&self, kind: &'static str) -> Result<(), EvidenceError> {
        if !is_safe_slug(&self.id) {
            return Err(EvidenceError::InvalidManifest(format!(
                "invalid {kind} pin id {:?}",
                self.id
            )));
        }
        validate_safe_relative_path(&self.path)?;
        validate_non_empty_text("revision", &self.revision, 128)?;
        if !is_sha256_hex(&self.sha256) {
            return Err(EvidenceError::InvalidManifest(format!(
                "{kind} pin {:?} has invalid sha256",
                self.id
            )));
        }
        Ok(())
    }
}

/// Execution mode under which a qualification environment ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    SyntheticIsolated,
    LocalLoopbackSmoke,
}

/// Reviewable description of an execution environment participating in
/// candidate qualification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionEnvironment {
    pub environment_id: String,
    pub os: String,
    pub arch: String,
    pub execution_mode: ExecutionMode,
    pub browser: Option<String>,
    pub network_policy: String,
    pub storage_mode: String,
    pub labels: BTreeMap<String, String>,
}

impl ExecutionEnvironment {
    fn validate(&self) -> Result<(), EvidenceError> {
        if !is_safe_slug(&self.environment_id) {
            return Err(EvidenceError::InvalidManifest(format!(
                "invalid environment_id {:?}",
                self.environment_id
            )));
        }
        validate_non_empty_text("environment.os", &self.os, 64)?;
        validate_non_empty_text("environment.arch", &self.arch, 64)?;
        if let Some(browser) = &self.browser {
            validate_non_empty_text("environment.browser", browser, 64)?;
        }
        validate_non_empty_text("environment.network_policy", &self.network_policy, 128)?;
        validate_non_empty_text("environment.storage_mode", &self.storage_mode, 128)?;
        let mut labels_obj = Map::with_capacity(self.labels.len());
        for (key, value) in &self.labels {
            validate_non_empty_text("environment.labels key", key, 64)?;
            validate_non_empty_text("environment.labels value", value, 256)?;
            labels_obj.insert(key.clone(), Value::String(value.clone()));
        }
        validate_safe_json_value(&Value::Object(labels_obj))?;
        Ok(())
    }
}

/// Outcome recorded for one acceptance or verification check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Passed,
    Failed,
    Skipped,
    Missing,
}

/// Declarative specification for one required release acceptance check.
///
/// Any declared required check absent from observed execution records is
/// emitted explicitly in the manifest with [`CheckStatus::Missing`] rather
/// than omitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequiredCheckSpec {
    pub check_id: String,
    pub requirement_ids: Vec<String>,
    pub description: String,
}

impl RequiredCheckSpec {
    pub fn new(
        check_id: impl Into<String>,
        requirement_ids: impl IntoIterator<Item = impl Into<String>>,
        description: impl Into<String>,
    ) -> Self {
        let mut reqs: Vec<String> = requirement_ids.into_iter().map(Into::into).collect();
        reqs.sort();
        reqs.dedup();
        Self {
            check_id: check_id.into(),
            requirement_ids: reqs,
            description: description.into(),
        }
    }

    fn validate(&self) -> Result<(), EvidenceError> {
        if !is_safe_slug(&self.check_id) {
            return Err(EvidenceError::InvalidManifest(format!(
                "invalid required check_id {:?}",
                self.check_id
            )));
        }
        validate_requirement_ids(&self.check_id, &self.requirement_ids)?;
        validate_non_empty_text("required check description", &self.description, 512)?;
        Ok(())
    }
}

/// Evidence record for one executed, failed, skipped or explicitly missing check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckEvidence {
    pub check_id: String,
    pub requirement_ids: Vec<String>,
    pub required: bool,
    pub status: CheckStatus,
    pub environment_id: Option<String>,
    pub command: Option<String>,
    pub outcome_sha256: Option<String>,
    pub artifact_ids: Vec<String>,
    pub retry_count: u32,
    pub diagnosis: Option<String>,
    pub limitation_note: Option<String>,
    pub reason: Option<String>,
}

impl CheckEvidence {
    /// Constructs a passing check record bound to an environment and command.
    pub fn passed(
        check_id: impl Into<String>,
        requirement_ids: impl IntoIterator<Item = impl Into<String>>,
        required: bool,
        environment_id: impl Into<String>,
        command: impl Into<String>,
    ) -> Self {
        Self {
            check_id: check_id.into(),
            requirement_ids: sort_unique_strings(requirement_ids),
            required,
            status: CheckStatus::Passed,
            environment_id: Some(environment_id.into()),
            command: Some(command.into()),
            outcome_sha256: None,
            artifact_ids: Vec::new(),
            retry_count: 0,
            diagnosis: None,
            limitation_note: None,
            reason: None,
        }
    }

    /// Constructs a passing check record bound directly to a deterministic
    /// [`ScenarioExecutionResult`].
    pub fn from_scenario_result(
        check_id: impl Into<String>,
        requirement_ids: impl IntoIterator<Item = impl Into<String>>,
        required: bool,
        environment_id: impl Into<String>,
        command: impl Into<String>,
        result: &ScenarioExecutionResult,
        artifact_id: Option<String>,
    ) -> Self {
        let mut check = Self::passed(check_id, requirement_ids, required, environment_id, command);
        check.outcome_sha256 = Some(result.outcome_sha256.clone());
        if let Some(artifact_id) = artifact_id {
            check.artifact_ids.push(artifact_id);
        }
        check
    }

    /// Constructs a failing check record with an explicit failure reason.
    pub fn failed(
        check_id: impl Into<String>,
        requirement_ids: impl IntoIterator<Item = impl Into<String>>,
        required: bool,
        environment_id: impl Into<String>,
        command: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            check_id: check_id.into(),
            requirement_ids: sort_unique_strings(requirement_ids),
            required,
            status: CheckStatus::Failed,
            environment_id: Some(environment_id.into()),
            command: Some(command.into()),
            outcome_sha256: None,
            artifact_ids: Vec::new(),
            retry_count: 0,
            diagnosis: None,
            limitation_note: None,
            reason: Some(reason.into()),
        }
    }

    /// Constructs an explicitly skipped check record with a mandatory reason.
    pub fn skipped(
        check_id: impl Into<String>,
        requirement_ids: impl IntoIterator<Item = impl Into<String>>,
        required: bool,
        environment_id: Option<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            check_id: check_id.into(),
            requirement_ids: sort_unique_strings(requirement_ids),
            required,
            status: CheckStatus::Skipped,
            environment_id,
            command: None,
            outcome_sha256: None,
            artifact_ids: Vec::new(),
            retry_count: 0,
            diagnosis: None,
            limitation_note: None,
            reason: Some(reason.into()),
        }
    }

    /// Constructs an explicitly missing check record.
    pub fn missing(
        check_id: impl Into<String>,
        requirement_ids: impl IntoIterator<Item = impl Into<String>>,
        required: bool,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            check_id: check_id.into(),
            requirement_ids: sort_unique_strings(requirement_ids),
            required,
            status: CheckStatus::Missing,
            environment_id: None,
            command: None,
            outcome_sha256: None,
            artifact_ids: Vec::new(),
            retry_count: 0,
            diagnosis: None,
            limitation_note: None,
            reason: Some(reason.into()),
        }
    }

    pub fn with_outcome_sha256(mut self, sha256: impl Into<String>) -> Self {
        self.outcome_sha256 = Some(sha256.into());
        self
    }

    pub fn with_artifact_id(mut self, artifact_id: impl Into<String>) -> Self {
        self.artifact_ids.push(artifact_id.into());
        self
    }

    pub fn with_retry(mut self, retry_count: u32, diagnosis: Option<String>) -> Self {
        self.retry_count = retry_count;
        self.diagnosis = diagnosis;
        self
    }

    pub fn with_limitation_note(mut self, note: impl Into<String>) -> Self {
        self.limitation_note = Some(note.into());
        self
    }

    /// Returns `true` when retries occurred without an accompanying diagnosis.
    pub fn has_undiagnosed_retry(&self) -> bool {
        self.retry_count > 0
            && self
                .diagnosis
                .as_deref()
                .is_none_or(|value| value.trim().is_empty())
    }

    /// Returns `true` when this required check blocks release promotion.
    pub fn blocks_promotion(&self) -> bool {
        self.required && (self.status != CheckStatus::Passed || self.has_undiagnosed_retry())
    }

    fn canonicalized(mut self) -> Self {
        self.requirement_ids.sort();
        self.requirement_ids.dedup();
        self.artifact_ids.sort();
        self.artifact_ids.dedup();
        self
    }

    fn validate(
        &self,
        declared_environments: &BTreeSet<&str>,
        declared_artifacts: &BTreeSet<&str>,
    ) -> Result<(), EvidenceError> {
        if !is_safe_slug(&self.check_id) {
            return Err(EvidenceError::InvalidManifest(format!(
                "invalid check_id {:?}",
                self.check_id
            )));
        }
        validate_requirement_ids(&self.check_id, &self.requirement_ids)?;
        validate_strictly_sorted_unique("check.requirement_ids", &self.requirement_ids)?;
        validate_strictly_sorted_unique("check.artifact_ids", &self.artifact_ids)?;

        if let Some(env_id) = &self.environment_id {
            if !declared_environments.contains(env_id.as_str()) {
                return Err(EvidenceError::MissingReference {
                    kind: "environment",
                    id: env_id.clone(),
                });
            }
        }
        for artifact_id in &self.artifact_ids {
            if !declared_artifacts.contains(artifact_id.as_str()) {
                return Err(EvidenceError::MissingReference {
                    kind: "artifact",
                    id: artifact_id.clone(),
                });
            }
        }
        if let Some(command) = &self.command {
            validate_non_empty_text("check.command", command, 512)?;
        }
        if let Some(outcome_sha256) = &self.outcome_sha256 {
            if !is_sha256_hex(outcome_sha256) {
                return Err(EvidenceError::InvalidManifest(format!(
                    "check {:?} has invalid outcome_sha256",
                    self.check_id
                )));
            }
        }
        if let Some(diagnosis) = &self.diagnosis {
            validate_non_empty_text("check.diagnosis", diagnosis, 1024)?;
        }
        if let Some(note) = &self.limitation_note {
            validate_non_empty_text("check.limitation_note", note, 1024)?;
        }
        if let Some(reason) = &self.reason {
            validate_non_empty_text("check.reason", reason, 1024)?;
        }

        match self.status {
            CheckStatus::Passed => {
                if self.environment_id.is_none() || self.command.is_none() {
                    return Err(EvidenceError::InvalidManifest(format!(
                        "passed check {:?} must specify environment_id and command",
                        self.check_id
                    )));
                }
            }
            CheckStatus::Failed => {
                if self.environment_id.is_none() || self.command.is_none() || self.reason.is_none()
                {
                    return Err(EvidenceError::InvalidManifest(format!(
                        "failed check {:?} must specify environment_id, command and reason",
                        self.check_id
                    )));
                }
            }
            CheckStatus::Skipped => {
                if self.reason.is_none() || self.outcome_sha256.is_some() || self.retry_count > 0 {
                    return Err(EvidenceError::InvalidManifest(format!(
                        "skipped check {:?} must specify a reason and have no outcome_sha256 or retries",
                        self.check_id
                    )));
                }
            }
            CheckStatus::Missing => {
                if self.environment_id.is_some()
                    || self.command.is_some()
                    || self.outcome_sha256.is_some()
                    || !self.artifact_ids.is_empty()
                    || self.retry_count > 0
                    || self.diagnosis.is_some()
                    || self.reason.is_none()
                {
                    return Err(EvidenceError::InvalidManifest(format!(
                        "missing check {:?} must have no environment/command/outcome/artifacts/retries/diagnosis and must include a reason",
                        self.check_id
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Classification of an evidence artifact attached to a manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    CanonicalOutcome,
    TestReport,
    ContractReport,
    CoverageReport,
    VisualBaseline,
    AccessibilitySignoff,
    LiveSmokeReceipt,
    LogExcerpt,
}

/// Data provenance classification ensuring shared artifacts never expose
/// unredacted private content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactOrigin {
    Synthetic,
    RedactedLive,
}

/// Content-addressed record for one reviewable evidence artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRecord {
    pub artifact_id: String,
    pub kind: ArtifactKind,
    pub path: String,
    pub media_type: String,
    pub origin: ArtifactOrigin,
    pub sha256: String,
    pub byte_len: u64,
}

impl ArtifactRecord {
    /// Builds a content-addressed artifact record from in-memory bytes.
    pub fn from_bytes(
        artifact_id: impl Into<String>,
        kind: ArtifactKind,
        path: impl Into<String>,
        media_type: impl Into<String>,
        origin: ArtifactOrigin,
        bytes: &[u8],
    ) -> Result<Self, EvidenceError> {
        let record = Self {
            artifact_id: artifact_id.into(),
            kind,
            path: path.into(),
            media_type: media_type.into(),
            origin,
            sha256: sha256_bytes_hex(bytes),
            byte_len: bytes.len() as u64,
        };
        record.validate()?;
        Ok(record)
    }

    /// Builds a content-addressed artifact record from a validated
    /// [`CanonicalOutcome`].
    pub fn from_canonical_outcome(
        artifact_id: impl Into<String>,
        path: impl Into<String>,
        outcome: &CanonicalOutcome,
    ) -> Result<Self, EvidenceError> {
        outcome
            .validate_invariants()
            .map_err(|error| EvidenceError::InvalidManifest(error.to_string()))?;
        let bytes = outcome
            .canonical_json_bytes()
            .map_err(|error| EvidenceError::Parse(error.to_string()))?;
        Self::from_bytes(
            artifact_id,
            ArtifactKind::CanonicalOutcome,
            path,
            "application/json",
            ArtifactOrigin::Synthetic,
            &bytes,
        )
    }

    /// Reads and hashes a repository- or bundle-relative artifact file safely.
    pub fn from_file(
        artifact_id: impl Into<String>,
        kind: ArtifactKind,
        relative_path: impl Into<String>,
        media_type: impl Into<String>,
        origin: ArtifactOrigin,
        root_dir: &Path,
    ) -> Result<Self, EvidenceError> {
        let relative_path = relative_path.into();
        let bytes = read_bounded_repo_file(root_dir, &relative_path, MAX_HASHED_FILE_BYTES)?;
        Self::from_bytes(artifact_id, kind, relative_path, media_type, origin, &bytes)
    }

    fn validate(&self) -> Result<(), EvidenceError> {
        if !is_safe_slug(&self.artifact_id) {
            return Err(EvidenceError::InvalidManifest(format!(
                "invalid artifact_id {:?}",
                self.artifact_id
            )));
        }
        validate_safe_relative_path(&self.path)?;
        validate_media_type(&self.media_type)?;
        if !is_sha256_hex(&self.sha256) {
            return Err(EvidenceError::InvalidManifest(format!(
                "artifact {:?} has invalid sha256",
                self.artifact_id
            )));
        }
        Ok(())
    }
}

/// Explicit reason a declared release capability remains unverified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnverifiedReason {
    NotAuthorized,
    NotExecuted,
    SyntheticOnly,
    LiveSmokeFailed,
}

/// Record of one capability verified through explicitly authorized live
/// execution with zero paid spend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedCapabilityRecord {
    pub capability: String,
    pub destination_name: String,
    pub loopback_only: bool,
    pub data_scope: String,
    pub cost_authorization: String,
    pub paid_spend_microunits: u64,
    pub capability_manifest_sha256: String,
}

/// Record of one declared release capability that has NOT been verified live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnverifiedCapabilityRecord {
    pub capability: String,
    pub reason: UnverifiedReason,
    pub detail: String,
}

/// Explicit accounting of verified and unverified live capabilities for a
/// release candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityCoverage {
    pub live_verification_executed: bool,
    pub capability_inventory_sha256: Option<String>,
    pub verified_capabilities: Vec<VerifiedCapabilityRecord>,
    pub unverified_capabilities: Vec<UnverifiedCapabilityRecord>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CapabilityInventoryManifestDoc {
    #[allow(dead_code)]
    schema_version: u32,
    #[allow(dead_code)]
    release_id: String,
    #[allow(dead_code)]
    inventory_complete: bool,
    live_capabilities: Vec<String>,
}

impl CapabilityCoverage {
    /// Builds default synthetic-only capability coverage where no live
    /// capability is claimed verified and every baseline source-controlled
    /// live capability is explicitly listed as unverified.
    pub fn synthetic_only() -> Self {
        let mut unverified_capabilities: Vec<UnverifiedCapabilityRecord> =
            REQUIRED_RELEASE_LIVE_CAPABILITIES
                .iter()
                .map(|capability| UnverifiedCapabilityRecord {
                    capability: (*capability).to_owned(),
                    reason: UnverifiedReason::NotAuthorized,
                    detail: "live verification was not authorized; synthetic qualification does not verify live capabilities".to_owned(),
                })
                .collect();
        unverified_capabilities.sort_by(|left, right| left.capability.cmp(&right.capability));
        Self {
            live_verification_executed: false,
            capability_inventory_sha256: None,
            verified_capabilities: Vec::new(),
            unverified_capabilities,
        }
    }

    /// Validates an authoritative release capability inventory manifest via
    /// [`ReleaseCapabilityInventory::from_manifest_bytes`] and emits EVERY
    /// declared capability (including any extra per-run capabilities beyond
    /// [`REQUIRED_RELEASE_LIVE_CAPABILITIES`]) as explicitly unverified while
    /// binding the exact inventory SHA-256 digest and returning the bound
    /// `release_id`.
    pub fn synthetic_only_from_inventory_bytes(
        bytes: &[u8],
    ) -> Result<(String, Self), EvidenceError> {
        let inventory = ReleaseCapabilityInventory::from_manifest_bytes(bytes)
            .map_err(|error| EvidenceError::InvalidManifest(error.to_string()))?;
        let raw = std::str::from_utf8(bytes).map_err(|error| {
            EvidenceError::Parse(format!(
                "release capability inventory is not valid UTF-8: {error}"
            ))
        })?;
        let value = parse_strict_json_value(raw).map_err(|error| {
            EvidenceError::Parse(format!("invalid capability inventory JSON: {error}"))
        })?;
        let document: CapabilityInventoryManifestDoc =
            serde_json::from_value(value).map_err(|error| {
                EvidenceError::Parse(format!("invalid capability inventory schema: {error}"))
            })?;

        let mut unverified_capabilities: Vec<UnverifiedCapabilityRecord> = document
            .live_capabilities
            .into_iter()
            .map(|capability| UnverifiedCapabilityRecord {
                capability,
                reason: UnverifiedReason::NotAuthorized,
                detail: "live verification was not authorized; synthetic qualification does not verify live capabilities".to_owned(),
            })
            .collect();
        unverified_capabilities.sort_by(|left, right| left.capability.cmp(&right.capability));

        let coverage = Self {
            live_verification_executed: false,
            capability_inventory_sha256: Some(inventory.manifest_sha256().to_owned()),
            verified_capabilities: Vec::new(),
            unverified_capabilities,
        };
        coverage.validate()?;
        Ok((inventory.release_id().to_owned(), coverage))
    }

    /// Loads an authoritative release capability inventory file from disk with
    /// bounded regular-file I/O and delegates to
    /// [`Self::synthetic_only_from_inventory_bytes`].
    pub fn synthetic_only_from_inventory_file(
        path: &Path,
    ) -> Result<(String, Self), EvidenceError> {
        let file = File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(EvidenceError::UnsafePath(format!(
                "capability inventory path {} is not a regular file",
                path.display()
            )));
        }
        let mut bytes = Vec::new();
        file.take(MAX_CAPABILITY_INVENTORY_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_CAPABILITY_INVENTORY_BYTES {
            return Err(EvidenceError::TooLarge {
                path: Some(path.to_path_buf()),
                max_bytes: MAX_CAPABILITY_INVENTORY_BYTES,
            });
        }
        Self::synthetic_only_from_inventory_bytes(&bytes)
    }

    /// Adds an extra declared unverified capability (beyond the baseline
    /// source-controlled inventory) while preserving canonical ordering.
    pub fn with_additional_unverified(
        mut self,
        capability: impl Into<String>,
        reason: UnverifiedReason,
        detail: impl Into<String>,
    ) -> Result<Self, EvidenceError> {
        let capability = capability.into();
        let detail = detail.into();
        if !is_safe_capability_id(&capability) {
            return Err(EvidenceError::InvalidManifest(format!(
                "invalid capability identifier {capability:?}"
            )));
        }
        validate_non_empty_text("unverified capability detail", &detail, 512)?;
        if self
            .verified_capabilities
            .iter()
            .any(|item| item.capability == capability)
            || self
                .unverified_capabilities
                .iter()
                .any(|item| item.capability == capability)
        {
            return Err(EvidenceError::DuplicateIdentifier {
                kind: "capability",
                id: capability,
            });
        }
        self.unverified_capabilities
            .push(UnverifiedCapabilityRecord {
                capability,
                reason,
                detail,
            });
        self.unverified_capabilities
            .sort_by(|left, right| left.capability.cmp(&right.capability));
        Ok(self)
    }

    /// Builds capability coverage directly from verified [`LiveSmokeEvidence`]
    /// produced by [`crate::live::LiveVerificationGate`], re-validating every
    /// R016 policy invariant fail-closed.
    pub fn from_live_smoke(evidence: &LiveSmokeEvidence) -> Result<Self, EvidenceError> {
        if evidence.capability.as_str() != LOCAL_ANVIL_CAPABILITY {
            return Err(EvidenceError::InvalidManifest(format!(
                "live smoke evidence may only verify {LOCAL_ANVIL_CAPABILITY:?}, got {:?}",
                evidence.capability.as_str()
            )));
        }
        if evidence.destination.name() != LOCAL_ANVIL_DESTINATION
            || !evidence.destination.address().ip().is_loopback()
            || evidence.destination.address().port() == 0
        {
            return Err(EvidenceError::InvalidManifest(
                "live smoke destination must be the named local Anvil loopback endpoint".to_owned(),
            ));
        }
        if evidence.data_scope.as_str() != LOCAL_TEST_BOOK_SCOPE {
            return Err(EvidenceError::InvalidManifest(format!(
                "live smoke data scope must be {LOCAL_TEST_BOOK_SCOPE:?}"
            )));
        }
        if evidence.cost != CostAuthorization::NoPaidSpend || evidence.paid_spend_microunits != 0 {
            return Err(EvidenceError::InvalidManifest(
                "live smoke evidence must enforce zero paid spend".to_owned(),
            ));
        }
        if !is_sha256_hex(&evidence.capability_manifest_sha256) {
            return Err(EvidenceError::InvalidManifest(
                "live smoke capability_manifest_sha256 must be a valid SHA-256 hex digest"
                    .to_owned(),
            ));
        }
        if evidence.verified_capabilities.len() != 1
            || evidence.verified_capabilities[0] != evidence.capability
        {
            return Err(EvidenceError::InvalidManifest(
                "live smoke verified_capabilities must contain only the authorized capability"
                    .to_owned(),
            ));
        }

        let verified = vec![VerifiedCapabilityRecord {
            capability: evidence.capability.as_str().to_owned(),
            destination_name: evidence.destination.name().to_owned(),
            loopback_only: true,
            data_scope: evidence.data_scope.as_str().to_owned(),
            cost_authorization: "no-paid-spend".to_owned(),
            paid_spend_microunits: 0,
            capability_manifest_sha256: evidence.capability_manifest_sha256.clone(),
        }];

        let mut unverified_map = BTreeMap::new();
        for cap in &evidence.unverified_capabilities {
            let cap_str = cap.as_str();
            if !is_safe_capability_id(cap_str) {
                return Err(EvidenceError::InvalidManifest(format!(
                    "live smoke unverified capability {cap_str:?} is invalid"
                )));
            }
            if cap_str == evidence.capability.as_str() {
                return Err(EvidenceError::InvalidManifest(format!(
                    "capability {cap_str:?} cannot be both verified and unverified"
                )));
            }
            if unverified_map.contains_key(cap_str) {
                return Err(EvidenceError::DuplicateIdentifier {
                    kind: "capability",
                    id: cap_str.to_owned(),
                });
            }
            unverified_map.insert(
                cap_str.to_owned(),
                UnverifiedCapabilityRecord {
                    capability: cap_str.to_owned(),
                    reason: UnverifiedReason::NotAuthorized,
                    detail: "capability was not authorized in the local Anvil release smoke"
                        .to_owned(),
                },
            );
        }

        let coverage = Self {
            live_verification_executed: true,
            capability_inventory_sha256: Some(evidence.capability_manifest_sha256.clone()),
            verified_capabilities: verified,
            unverified_capabilities: unverified_map.into_values().collect(),
        };
        coverage.validate()?;
        Ok(coverage)
    }

    fn canonicalized(mut self) -> Self {
        self.verified_capabilities
            .sort_by(|left, right| left.capability.cmp(&right.capability));
        self.unverified_capabilities
            .sort_by(|left, right| left.capability.cmp(&right.capability));
        self
    }

    fn validate(&self) -> Result<(), EvidenceError> {
        if let Some(digest) = &self.capability_inventory_sha256 {
            if !is_sha256_hex(digest) {
                return Err(EvidenceError::InvalidManifest(
                    "capabilities.capability_inventory_sha256 must be a valid SHA-256 hex digest"
                        .to_owned(),
                ));
            }
        }

        if !self.live_verification_executed && !self.verified_capabilities.is_empty() {
            return Err(EvidenceError::InvalidManifest(
                "verified_capabilities must be empty when live_verification_executed is false"
                    .to_owned(),
            ));
        }
        if self.live_verification_executed {
            if self.capability_inventory_sha256.is_none() {
                return Err(EvidenceError::InvalidManifest(
                    "capability_inventory_sha256 is required when live_verification_executed is true"
                        .to_owned(),
                ));
            }
            if self.verified_capabilities.is_empty() {
                return Err(EvidenceError::InvalidManifest(
                    "verified_capabilities must not be empty when live_verification_executed is true"
                        .to_owned(),
                ));
            }
        }

        validate_strictly_sorted_by(
            &self.verified_capabilities,
            |record| record.capability.as_str(),
            "verified_capabilities must be strictly sorted and unique",
        )?;
        let mut verified_ids = BTreeSet::new();
        for record in &self.verified_capabilities {
            if !is_safe_capability_id(&record.capability) {
                return Err(EvidenceError::InvalidManifest(format!(
                    "invalid verified capability {:?}",
                    record.capability
                )));
            }
            if record.capability != LOCAL_ANVIL_CAPABILITY {
                return Err(EvidenceError::InvalidManifest(format!(
                    "unsupported verified live capability {:?}; only {LOCAL_ANVIL_CAPABILITY:?} is authorized by release policy",
                    record.capability
                )));
            }
            if record.destination_name != LOCAL_ANVIL_DESTINATION || !record.loopback_only {
                return Err(EvidenceError::InvalidManifest(
                    "verified local Anvil capability must bind the named loopback destination"
                        .to_owned(),
                ));
            }
            if record.data_scope != LOCAL_TEST_BOOK_SCOPE {
                return Err(EvidenceError::InvalidManifest(format!(
                    "verified local Anvil capability must use data_scope {LOCAL_TEST_BOOK_SCOPE:?}"
                )));
            }
            if record.cost_authorization != "no-paid-spend" || record.paid_spend_microunits != 0 {
                return Err(EvidenceError::InvalidManifest(
                    "verified live capability must enforce no-paid-spend with 0 microunits"
                        .to_owned(),
                ));
            }
            if !is_sha256_hex(&record.capability_manifest_sha256) {
                return Err(EvidenceError::InvalidManifest(
                    "verified capability missing valid capability_manifest_sha256".to_owned(),
                ));
            }
            if self.capability_inventory_sha256.as_deref()
                != Some(record.capability_manifest_sha256.as_str())
            {
                return Err(EvidenceError::IntegrityMismatch {
                    field: "capabilities.capability_inventory_sha256",
                    expected: record.capability_manifest_sha256.clone(),
                    actual: self
                        .capability_inventory_sha256
                        .clone()
                        .unwrap_or_else(|| "<missing>".to_owned()),
                });
            }
            verified_ids.insert(record.capability.as_str());
        }

        validate_strictly_sorted_by(
            &self.unverified_capabilities,
            |record| record.capability.as_str(),
            "unverified_capabilities must be strictly sorted and unique",
        )?;
        let mut unverified_ids = BTreeSet::new();
        for record in &self.unverified_capabilities {
            if !is_safe_capability_id(&record.capability) {
                return Err(EvidenceError::InvalidManifest(format!(
                    "invalid unverified capability {:?}",
                    record.capability
                )));
            }
            validate_non_empty_text("unverified_capabilities.detail", &record.detail, 512)?;
            if verified_ids.contains(record.capability.as_str()) {
                return Err(EvidenceError::InvalidManifest(format!(
                    "capability {:?} appears in both verified_capabilities and unverified_capabilities",
                    record.capability
                )));
            }
            unverified_ids.insert(record.capability.as_str());
        }

        for required in REQUIRED_RELEASE_LIVE_CAPABILITIES {
            if !verified_ids.contains(required) && !unverified_ids.contains(required) {
                return Err(EvidenceError::InvalidManifest(format!(
                    "required release capability {required:?} is omitted from capability coverage"
                )));
            }
        }
        Ok(())
    }
}

/// Deterministic rollup of check coverage and explicit release gaps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceSummary {
    pub total_checks: usize,
    pub required_checks: usize,
    pub passed_required_checks: usize,
    pub failed_required_checks: Vec<String>,
    pub missing_required_checks: Vec<String>,
    pub skipped_required_checks: Vec<String>,
    pub undiagnosed_retry_required_checks: Vec<String>,
    pub optional_non_passing_checks: Vec<String>,
    pub unverified_capabilities: Vec<String>,
    pub has_required_gaps: bool,
}

impl EvidenceSummary {
    fn compute(checks: &[CheckEvidence], capabilities: &CapabilityCoverage) -> Self {
        let mut required_checks = 0usize;
        let mut passed_required_checks = 0usize;
        let mut failed_required_checks = Vec::new();
        let mut missing_required_checks = Vec::new();
        let mut skipped_required_checks = Vec::new();
        let mut undiagnosed_retry_required_checks = Vec::new();
        let mut optional_non_passing_checks = Vec::new();

        for check in checks {
            if check.required {
                required_checks += 1;
                if check.has_undiagnosed_retry() {
                    undiagnosed_retry_required_checks.push(check.check_id.clone());
                }
                match check.status {
                    CheckStatus::Passed => {
                        if !check.has_undiagnosed_retry() {
                            passed_required_checks += 1;
                        }
                    }
                    CheckStatus::Failed => failed_required_checks.push(check.check_id.clone()),
                    CheckStatus::Missing => missing_required_checks.push(check.check_id.clone()),
                    CheckStatus::Skipped => skipped_required_checks.push(check.check_id.clone()),
                }
            } else if check.status != CheckStatus::Passed || check.has_undiagnosed_retry() {
                optional_non_passing_checks.push(check.check_id.clone());
            }
        }

        let unverified_capabilities: Vec<String> = capabilities
            .unverified_capabilities
            .iter()
            .map(|item| item.capability.clone())
            .collect();

        let has_required_gaps = !failed_required_checks.is_empty()
            || !missing_required_checks.is_empty()
            || !skipped_required_checks.is_empty()
            || !undiagnosed_retry_required_checks.is_empty();

        Self {
            total_checks: checks.len(),
            required_checks,
            passed_required_checks,
            failed_required_checks,
            missing_required_checks,
            skipped_required_checks,
            undiagnosed_retry_required_checks,
            optional_non_passing_checks,
            unverified_capabilities,
            has_required_gaps,
        }
    }
}

#[derive(Serialize)]
struct CandidateIdentityProjection<'a> {
    schema_version: u32,
    build: &'a BuildIdentity,
    configuration: &'a ConfigurationIdentity,
    contracts_digest_sha256: &'a str,
    fixtures_digest_sha256: &'a str,
}

#[derive(Serialize)]
struct ManifestPayloadProjection<'a> {
    schema_version: u32,
    candidate_id: &'a str,
    candidate_sha256: &'a str,
    build: &'a BuildIdentity,
    configuration: &'a ConfigurationIdentity,
    contract_revisions: &'a [RevisionPin],
    contracts_digest_sha256: &'a str,
    fixture_revisions: &'a [RevisionPin],
    fixtures_digest_sha256: &'a str,
    environments: &'a [ExecutionEnvironment],
    checks: &'a [CheckEvidence],
    artifacts: &'a [ArtifactRecord],
    capabilities: &'a CapabilityCoverage,
    summary: &'a EvidenceSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EvidenceManifestWire {
    schema_version: u32,
    manifest_id: String,
    manifest_sha256: String,
    candidate_id: String,
    candidate_sha256: String,
    build: BuildIdentity,
    configuration: ConfigurationIdentity,
    contract_revisions: Vec<RevisionPin>,
    contracts_digest_sha256: String,
    fixture_revisions: Vec<RevisionPin>,
    fixtures_digest_sha256: String,
    environments: Vec<ExecutionEnvironment>,
    checks: Vec<CheckEvidence>,
    artifacts: Vec<ArtifactRecord>,
    capabilities: CapabilityCoverage,
    summary: EvidenceSummary,
}

/// Reviewable, immutable, content-addressed release evidence manifest.
///
/// Fields are read-only after construction so in-memory manifests cannot be
/// silently mutated. Deserialization strictly rejects duplicate object keys,
/// unknown fields, forbidden credentials/URLs and tampered digests fail-closed;
/// callers parsing untrusted input who also want the 4 MiB byte cap should use
/// [`Self::from_json_str`] or [`Self::load_file`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceManifest {
    inner: EvidenceManifestWire,
}

impl Serialize for EvidenceManifest {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.inner.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for EvidenceManifest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let StrictValue(value) = StrictValue::deserialize(deserializer)?;
        validate_safe_json_value(&value).map_err(de::Error::custom)?;
        let wire: EvidenceManifestWire =
            serde_json::from_value(value).map_err(de::Error::custom)?;
        let manifest = Self { inner: wire };
        manifest.verify_integrity().map_err(de::Error::custom)?;
        Ok(manifest)
    }
}

impl EvidenceManifest {
    /// Parses, strictly checks for duplicate JSON keys and unknown fields,
    /// and verifies every digest and invariant of a serialized manifest.
    pub fn from_json_str(raw: &str) -> Result<Self, EvidenceError> {
        if raw.len() as u64 > MAX_EVIDENCE_MANIFEST_BYTES {
            return Err(EvidenceError::TooLarge {
                path: None,
                max_bytes: MAX_EVIDENCE_MANIFEST_BYTES,
            });
        }
        let value = parse_strict_json_value(raw)
            .map_err(|error| EvidenceError::Parse(format!("invalid JSON: {error}")))?;
        validate_safe_json_value(&value)?;
        let wire: EvidenceManifestWire = serde_json::from_value(value)
            .map_err(|error| EvidenceError::Parse(format!("invalid manifest schema: {error}")))?;
        let manifest = Self { inner: wire };
        manifest.verify_integrity()?;
        Ok(manifest)
    }

    /// Loads and verifies an evidence manifest from disk with bounded regular-file I/O.
    pub fn load_file(path: impl AsRef<Path>) -> Result<Self, EvidenceError> {
        let path = path.as_ref();
        let file = File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(EvidenceError::UnsafePath(format!(
                "manifest path {} is not a regular file",
                path.display()
            )));
        }
        let mut bytes = Vec::new();
        file.take(MAX_EVIDENCE_MANIFEST_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_EVIDENCE_MANIFEST_BYTES {
            return Err(EvidenceError::TooLarge {
                path: Some(path.to_path_buf()),
                max_bytes: MAX_EVIDENCE_MANIFEST_BYTES,
            });
        }
        let raw = String::from_utf8(bytes).map_err(|error| {
            EvidenceError::Parse(format!("manifest is not valid UTF-8: {error}"))
        })?;
        Self::from_json_str(&raw)
    }

    /// Re-verifies every structural invariant, content digest, identifier,
    /// referential link, offline/redaction rule and summary rollup.
    pub fn verify_integrity(&self) -> Result<(), EvidenceError> {
        let wire = &self.inner;
        let serialized =
            serde_json::to_value(wire).map_err(|error| EvidenceError::Parse(error.to_string()))?;
        validate_safe_json_value(&serialized)?;

        if wire.schema_version != EVIDENCE_MANIFEST_SCHEMA_VERSION {
            return Err(EvidenceError::InvalidManifest(format!(
                "unsupported schema_version {}, expected {EVIDENCE_MANIFEST_SCHEMA_VERSION}",
                wire.schema_version
            )));
        }

        wire.build.validate()?;
        wire.configuration.validate()?;

        validate_revision_pins(
            "contract",
            &wire.contract_revisions,
            &wire.contracts_digest_sha256,
            "contracts_digest_sha256",
        )?;
        validate_revision_pins(
            "fixture",
            &wire.fixture_revisions,
            &wire.fixtures_digest_sha256,
            "fixtures_digest_sha256",
        )?;

        if wire.environments.is_empty() {
            return Err(EvidenceError::InvalidManifest(
                "environments must not be empty".to_owned(),
            ));
        }
        if wire.environments.len() > MAX_COLLECTION_ITEMS
            || wire.checks.len() > MAX_COLLECTION_ITEMS
            || wire.artifacts.len() > MAX_COLLECTION_ITEMS
        {
            return Err(EvidenceError::InvalidManifest(format!(
                "manifest collection exceeds maximum bound of {MAX_COLLECTION_ITEMS} entries"
            )));
        }

        validate_strictly_sorted_by(
            &wire.environments,
            |env| env.environment_id.as_str(),
            "environments must be strictly sorted and unique by environment_id",
        )?;
        let mut declared_environments = BTreeSet::new();
        for env in &wire.environments {
            env.validate()?;
            declared_environments.insert(env.environment_id.as_str());
        }

        validate_strictly_sorted_by(
            &wire.artifacts,
            |artifact| artifact.artifact_id.as_str(),
            "artifacts must be strictly sorted and unique by artifact_id",
        )?;
        let mut declared_artifacts = BTreeSet::new();
        let mut seen_artifact_paths = BTreeSet::new();
        for artifact in &wire.artifacts {
            artifact.validate()?;
            if !seen_artifact_paths.insert(artifact.path.as_str()) {
                return Err(EvidenceError::DuplicateIdentifier {
                    kind: "artifact path",
                    id: artifact.path.clone(),
                });
            }
            declared_artifacts.insert(artifact.artifact_id.as_str());
        }

        if wire.checks.is_empty() {
            return Err(EvidenceError::InvalidManifest(
                "checks must not be empty".to_owned(),
            ));
        }
        validate_strictly_sorted_by(
            &wire.checks,
            |check| check.check_id.as_str(),
            "checks must be strictly sorted and unique by check_id",
        )?;
        let mut required_count = 0usize;
        for check in &wire.checks {
            check.validate(&declared_environments, &declared_artifacts)?;
            if check.required {
                required_count += 1;
            }
        }
        if required_count == 0 {
            return Err(EvidenceError::InvalidManifest(
                "manifest must declare at least one required acceptance check".to_owned(),
            ));
        }

        wire.capabilities.validate()?;

        let expected_summary = EvidenceSummary::compute(&wire.checks, &wire.capabilities);
        if wire.summary != expected_summary {
            return Err(EvidenceError::IntegrityMismatch {
                field: "summary",
                expected: format!("{expected_summary:?}"),
                actual: format!("{:?}", wire.summary),
            });
        }

        let expected_candidate_sha256 = compute_candidate_sha256(
            wire.schema_version,
            &wire.build,
            &wire.configuration,
            &wire.contracts_digest_sha256,
            &wire.fixtures_digest_sha256,
        )?;
        if wire.candidate_sha256 != expected_candidate_sha256 {
            return Err(EvidenceError::IntegrityMismatch {
                field: "candidate_sha256",
                expected: expected_candidate_sha256,
                actual: wire.candidate_sha256.clone(),
            });
        }
        let expected_candidate_id = format_candidate_id(&expected_candidate_sha256);
        if wire.candidate_id != expected_candidate_id {
            return Err(EvidenceError::IntegrityMismatch {
                field: "candidate_id",
                expected: expected_candidate_id,
                actual: wire.candidate_id.clone(),
            });
        }

        let expected_manifest_sha256 = compute_manifest_sha256(wire)?;
        if wire.manifest_sha256 != expected_manifest_sha256 {
            return Err(EvidenceError::IntegrityMismatch {
                field: "manifest_sha256",
                expected: expected_manifest_sha256,
                actual: wire.manifest_sha256.clone(),
            });
        }
        let expected_manifest_id = format_manifest_id(&expected_manifest_sha256);
        if wire.manifest_id != expected_manifest_id {
            return Err(EvidenceError::IntegrityMismatch {
                field: "manifest_id",
                expected: expected_manifest_id,
                actual: wire.manifest_id.clone(),
            });
        }

        Ok(())
    }

    pub fn schema_version(&self) -> u32 {
        self.inner.schema_version
    }

    pub fn manifest_id(&self) -> &str {
        &self.inner.manifest_id
    }

    pub fn manifest_sha256(&self) -> &str {
        &self.inner.manifest_sha256
    }

    pub fn candidate_id(&self) -> &str {
        &self.inner.candidate_id
    }

    pub fn candidate_sha256(&self) -> &str {
        &self.inner.candidate_sha256
    }

    pub fn build(&self) -> &BuildIdentity {
        &self.inner.build
    }

    pub fn configuration(&self) -> &ConfigurationIdentity {
        &self.inner.configuration
    }

    pub fn contract_revisions(&self) -> &[RevisionPin] {
        &self.inner.contract_revisions
    }

    pub fn contracts_digest_sha256(&self) -> &str {
        &self.inner.contracts_digest_sha256
    }

    pub fn fixture_revisions(&self) -> &[RevisionPin] {
        &self.inner.fixture_revisions
    }

    pub fn fixtures_digest_sha256(&self) -> &str {
        &self.inner.fixtures_digest_sha256
    }

    pub fn environments(&self) -> &[ExecutionEnvironment] {
        &self.inner.environments
    }

    pub fn checks(&self) -> &[CheckEvidence] {
        &self.inner.checks
    }

    pub fn artifacts(&self) -> &[ArtifactRecord] {
        &self.inner.artifacts
    }

    pub fn capabilities(&self) -> &CapabilityCoverage {
        &self.inner.capabilities
    }

    pub fn summary(&self) -> &EvidenceSummary {
        &self.inner.summary
    }

    pub fn check(&self, check_id: &str) -> Option<&CheckEvidence> {
        self.inner
            .checks
            .binary_search_by(|item| item.check_id.as_str().cmp(check_id))
            .ok()
            .map(|index| &self.inner.checks[index])
    }

    pub fn artifact(&self, artifact_id: &str) -> Option<&ArtifactRecord> {
        self.inner
            .artifacts
            .binary_search_by(|item| item.artifact_id.as_str().cmp(artifact_id))
            .ok()
            .map(|index| &self.inner.artifacts[index])
    }

    pub fn environment(&self, environment_id: &str) -> Option<&ExecutionEnvironment> {
        self.inner
            .environments
            .binary_search_by(|item| item.environment_id.as_str().cmp(environment_id))
            .ok()
            .map(|index| &self.inner.environments[index])
    }

    /// Returns all required checks that currently block release promotion
    /// (failed, missing, skipped, or retried without diagnosis).
    pub fn blocking_checks(&self) -> Vec<&CheckEvidence> {
        self.inner
            .checks
            .iter()
            .filter(|check| check.blocks_promotion())
            .collect()
    }

    /// Encodes the manifest into compact canonical key-sorted JSON bytes.
    pub fn canonical_json_bytes(&self) -> Result<Vec<u8>, EvidenceError> {
        canonical_json_bytes(&self.inner).map_err(|error| EvidenceError::Parse(error.to_string()))
    }

    /// Encodes the manifest into human-reviewable, key-sorted pretty JSON with
    /// a trailing newline.
    pub fn to_pretty_json(&self) -> Result<String, EvidenceError> {
        let value = serde_json::to_value(&self.inner)
            .map_err(|error| EvidenceError::Parse(error.to_string()))?;
        let mut formatted = serde_json::to_string_pretty(&canonicalize_json(&value))
            .map_err(|error| EvidenceError::Parse(error.to_string()))?;
        formatted.push('\n');
        Ok(formatted)
    }

    /// Returns the deterministic content-addressed filename for this manifest.
    pub fn content_addressed_filename(&self) -> String {
        format!(
            "evidence-{}-{}.json",
            self.inner.build.release_id,
            &self.inner.manifest_sha256[..16]
        )
    }

    /// Persists the manifest once as an immutable read-only JSON file.
    ///
    /// Fails closed with [`EvidenceError::AlreadyExists`] if `path` already
    /// exists and never leaves a partially written file at `path`.
    pub fn write_immutable(&self, path: &Path) -> Result<(), EvidenceError> {
        let pretty = self.to_pretty_json()?;
        write_immutable_json_file(
            path,
            "evidence",
            &self.inner.manifest_sha256,
            pretty.as_bytes(),
        )
    }

    /// Writes the manifest into `directory` under its deterministic
    /// [`Self::content_addressed_filename`], refusing to overwrite any existing file.
    pub fn write_content_addressed(&self, directory: &Path) -> Result<PathBuf, EvidenceError> {
        let target = directory.join(self.content_addressed_filename());
        self.write_immutable(&target)?;
        Ok(target)
    }
}

/// Deterministic builder for an immutable [`EvidenceManifest`].
#[derive(Debug, Clone)]
pub struct EvidenceManifestBuilder {
    build: BuildIdentity,
    configuration: ConfigurationIdentity,
    contract_revisions: Vec<RevisionPin>,
    fixture_revisions: Vec<RevisionPin>,
    environments: Vec<ExecutionEnvironment>,
    required_checks: Vec<RequiredCheckSpec>,
    checks: Vec<CheckEvidence>,
    artifacts: Vec<ArtifactRecord>,
    capabilities: CapabilityCoverage,
    expected_inventory_release_id: Option<String>,
}

impl EvidenceManifestBuilder {
    /// Creates a new builder with default synthetic-only capability coverage
    /// (all source-controlled live capabilities explicitly unverified).
    pub fn new(build: BuildIdentity, configuration: ConfigurationIdentity) -> Self {
        Self {
            build,
            configuration,
            contract_revisions: Vec::new(),
            fixture_revisions: Vec::new(),
            environments: Vec::new(),
            required_checks: Vec::new(),
            checks: Vec::new(),
            artifacts: Vec::new(),
            capabilities: CapabilityCoverage::synthetic_only(),
            expected_inventory_release_id: None,
        }
    }

    pub fn add_contract_revision(mut self, pin: RevisionPin) -> Self {
        self.contract_revisions.push(pin);
        self
    }

    pub fn contract_revisions(mut self, pins: impl IntoIterator<Item = RevisionPin>) -> Self {
        self.contract_revisions.extend(pins);
        self
    }

    pub fn add_fixture_revision(mut self, pin: RevisionPin) -> Self {
        self.fixture_revisions.push(pin);
        self
    }

    pub fn fixture_revisions(mut self, pins: impl IntoIterator<Item = RevisionPin>) -> Self {
        self.fixture_revisions.extend(pins);
        self
    }

    pub fn add_environment(mut self, environment: ExecutionEnvironment) -> Self {
        self.environments.push(environment);
        self
    }

    pub fn environments(
        mut self,
        environments: impl IntoIterator<Item = ExecutionEnvironment>,
    ) -> Self {
        self.environments.extend(environments);
        self
    }

    pub fn add_required_check(mut self, spec: RequiredCheckSpec) -> Self {
        self.required_checks.push(spec);
        self
    }

    pub fn required_checks(mut self, specs: impl IntoIterator<Item = RequiredCheckSpec>) -> Self {
        self.required_checks.extend(specs);
        self
    }

    pub fn add_check(mut self, check: CheckEvidence) -> Self {
        self.checks.push(check);
        self
    }

    pub fn checks(mut self, checks: impl IntoIterator<Item = CheckEvidence>) -> Self {
        self.checks.extend(checks);
        self
    }

    pub fn add_artifact(mut self, artifact: ArtifactRecord) -> Self {
        self.artifacts.push(artifact);
        self
    }

    pub fn artifacts(mut self, artifacts: impl IntoIterator<Item = ArtifactRecord>) -> Self {
        self.artifacts.extend(artifacts);
        self
    }

    /// Binds an authoritative synthetic-only release capability inventory
    /// manifest (bytes) without claiming any live verification, emitting every
    /// declared capability in `unverified_capabilities` and enforcing
    /// release-ID parity against `build.release_id`.
    pub fn with_synthetic_capability_inventory_bytes(
        mut self,
        bytes: &[u8],
    ) -> Result<Self, EvidenceError> {
        let (release_id, coverage) =
            CapabilityCoverage::synthetic_only_from_inventory_bytes(bytes)?;
        self.capabilities = coverage;
        self.expected_inventory_release_id = Some(release_id);
        Ok(self)
    }

    /// Loads and binds an authoritative synthetic-only release capability
    /// inventory manifest file without claiming any live verification.
    pub fn with_synthetic_capability_inventory_file(
        mut self,
        path: &Path,
    ) -> Result<Self, EvidenceError> {
        let (release_id, coverage) = CapabilityCoverage::synthetic_only_from_inventory_file(path)?;
        self.capabilities = coverage;
        self.expected_inventory_release_id = Some(release_id);
        Ok(self)
    }

    /// Replaces the builder's capability coverage with a caller-constructed
    /// [`CapabilityCoverage`].
    pub fn with_capability_coverage(mut self, capabilities: CapabilityCoverage) -> Self {
        self.capabilities = capabilities;
        self.expected_inventory_release_id = None;
        self
    }

    /// Binds verified [`LiveSmokeEvidence`] from [`crate::live`], enforcing
    /// release-ID parity and zero-spend local loopback policy.
    pub fn with_live_smoke_evidence(
        mut self,
        evidence: &LiveSmokeEvidence,
    ) -> Result<Self, EvidenceError> {
        self.capabilities = CapabilityCoverage::from_live_smoke(evidence)?;
        self.expected_inventory_release_id = Some(evidence.release_id.clone());
        Ok(self)
    }

    /// Canonicalizes all inputs, materializes any unexecuted declared required
    /// checks as explicit [`CheckStatus::Missing`] entries, computes stable
    /// candidate and manifest identifiers/digests, and verifies all invariants.
    pub fn build(self) -> Result<EvidenceManifest, EvidenceError> {
        if let Some(expected_release_id) = &self.expected_inventory_release_id {
            if expected_release_id != &self.build.release_id {
                return Err(EvidenceError::IntegrityMismatch {
                    field: "build.release_id",
                    expected: self.build.release_id.clone(),
                    actual: expected_release_id.clone(),
                });
            }
        }

        let configuration = self.configuration.canonicalized()?;

        let contract_revisions = canonicalize_revision_pins("contract", self.contract_revisions)?;
        let contracts_digest_sha256 = canonical_sha256(&contract_revisions)
            .map_err(|error| EvidenceError::Parse(error.to_string()))?;

        let fixture_revisions = canonicalize_revision_pins("fixture", self.fixture_revisions)?;
        let fixtures_digest_sha256 = canonical_sha256(&fixture_revisions)
            .map_err(|error| EvidenceError::Parse(error.to_string()))?;

        let mut env_map = BTreeMap::new();
        for env in self.environments {
            if env_map.contains_key(&env.environment_id) {
                return Err(EvidenceError::DuplicateIdentifier {
                    kind: "environment",
                    id: env.environment_id,
                });
            }
            env_map.insert(env.environment_id.clone(), env);
        }
        let environments: Vec<ExecutionEnvironment> = env_map.into_values().collect();

        let mut artifact_map = BTreeMap::new();
        for artifact in self.artifacts {
            if artifact_map.contains_key(&artifact.artifact_id) {
                return Err(EvidenceError::DuplicateIdentifier {
                    kind: "artifact",
                    id: artifact.artifact_id,
                });
            }
            artifact_map.insert(artifact.artifact_id.clone(), artifact);
        }
        let artifacts: Vec<ArtifactRecord> = artifact_map.into_values().collect();

        let mut required_map = BTreeMap::new();
        for spec in self.required_checks {
            spec.validate()?;
            if required_map.contains_key(&spec.check_id) {
                return Err(EvidenceError::DuplicateIdentifier {
                    kind: "required check",
                    id: spec.check_id,
                });
            }
            required_map.insert(spec.check_id.clone(), spec);
        }

        let mut check_map: BTreeMap<String, CheckEvidence> = BTreeMap::new();
        for check in self.checks {
            let check = check.canonicalized();
            if check_map.contains_key(&check.check_id) {
                return Err(EvidenceError::DuplicateIdentifier {
                    kind: "check",
                    id: check.check_id,
                });
            }
            if let Some(spec) = required_map.get(&check.check_id) {
                if !check.required {
                    return Err(EvidenceError::InvalidManifest(format!(
                        "required check {:?} cannot be recorded with required=false",
                        check.check_id
                    )));
                }
                let check_reqs: BTreeSet<&str> =
                    check.requirement_ids.iter().map(String::as_str).collect();
                for required_req in &spec.requirement_ids {
                    if !check_reqs.contains(required_req.as_str()) {
                        return Err(EvidenceError::InvalidManifest(format!(
                            "required check {:?} omitted required requirement_id {required_req:?}",
                            check.check_id
                        )));
                    }
                }
            }
            check_map.insert(check.check_id.clone(), check);
        }

        for (check_id, spec) in required_map {
            check_map.entry(check_id).or_insert_with(|| {
                CheckEvidence::missing(
                    spec.check_id,
                    spec.requirement_ids,
                    true,
                    format!("required check was not executed: {}", spec.description),
                )
            });
        }
        let checks: Vec<CheckEvidence> = check_map.into_values().collect();
        let capabilities = self.capabilities.canonicalized();
        let summary = EvidenceSummary::compute(&checks, &capabilities);

        let candidate_sha256 = compute_candidate_sha256(
            EVIDENCE_MANIFEST_SCHEMA_VERSION,
            &self.build,
            &configuration,
            &contracts_digest_sha256,
            &fixtures_digest_sha256,
        )?;
        let candidate_id = format_candidate_id(&candidate_sha256);

        let mut wire = EvidenceManifestWire {
            schema_version: EVIDENCE_MANIFEST_SCHEMA_VERSION,
            manifest_id: String::new(),
            manifest_sha256: String::new(),
            candidate_id,
            candidate_sha256,
            build: self.build,
            configuration,
            contract_revisions,
            contracts_digest_sha256,
            fixture_revisions,
            fixtures_digest_sha256,
            environments,
            checks,
            artifacts,
            capabilities,
            summary,
        };
        let manifest_sha256 = compute_manifest_sha256(&wire)?;
        wire.manifest_id = format_manifest_id(&manifest_sha256);
        wire.manifest_sha256 = manifest_sha256;

        let manifest = EvidenceManifest { inner: wire };
        manifest.verify_integrity()?;
        Ok(manifest)
    }
}

fn canonicalize_revision_pins(
    kind: &'static str,
    pins: Vec<RevisionPin>,
) -> Result<Vec<RevisionPin>, EvidenceError> {
    let mut by_id = BTreeMap::new();
    let mut seen_paths = BTreeSet::new();
    for pin in pins {
        pin.validate(kind)?;
        if by_id.contains_key(&pin.id) {
            return Err(EvidenceError::DuplicateIdentifier { kind, id: pin.id });
        }
        if !seen_paths.insert(pin.path.clone()) {
            return Err(EvidenceError::DuplicateIdentifier {
                kind: "revision path",
                id: pin.path,
            });
        }
        by_id.insert(pin.id.clone(), pin);
    }
    Ok(by_id.into_values().collect())
}

fn validate_revision_pins(
    kind: &'static str,
    pins: &[RevisionPin],
    declared_digest: &str,
    digest_field: &'static str,
) -> Result<(), EvidenceError> {
    if pins.is_empty() {
        return Err(EvidenceError::InvalidManifest(format!(
            "{kind}_revisions must not be empty"
        )));
    }
    if pins.len() > MAX_COLLECTION_ITEMS {
        return Err(EvidenceError::InvalidManifest(format!(
            "{kind}_revisions exceeds maximum bound of {MAX_COLLECTION_ITEMS}"
        )));
    }
    validate_strictly_sorted_by(
        pins,
        |pin| pin.id.as_str(),
        &format!("{kind}_revisions must be strictly sorted and unique by id"),
    )?;
    let mut seen_paths = BTreeSet::new();
    for pin in pins {
        pin.validate(kind)?;
        if !seen_paths.insert(pin.path.as_str()) {
            return Err(EvidenceError::DuplicateIdentifier {
                kind: "revision path",
                id: pin.path.clone(),
            });
        }
    }
    if !is_sha256_hex(declared_digest) {
        return Err(EvidenceError::InvalidManifest(format!(
            "{digest_field} must be a 64-character lowercase hex SHA-256"
        )));
    }
    let expected_digest =
        canonical_sha256(&pins).map_err(|error| EvidenceError::Parse(error.to_string()))?;
    if declared_digest != expected_digest {
        return Err(EvidenceError::IntegrityMismatch {
            field: digest_field,
            expected: expected_digest,
            actual: declared_digest.to_owned(),
        });
    }
    Ok(())
}

fn compute_candidate_sha256(
    schema_version: u32,
    build: &BuildIdentity,
    configuration: &ConfigurationIdentity,
    contracts_digest_sha256: &str,
    fixtures_digest_sha256: &str,
) -> Result<String, EvidenceError> {
    let projection = CandidateIdentityProjection {
        schema_version,
        build,
        configuration,
        contracts_digest_sha256,
        fixtures_digest_sha256,
    };
    canonical_sha256(&projection).map_err(|error| EvidenceError::Parse(error.to_string()))
}

fn compute_manifest_sha256(wire: &EvidenceManifestWire) -> Result<String, EvidenceError> {
    let projection = ManifestPayloadProjection {
        schema_version: wire.schema_version,
        candidate_id: &wire.candidate_id,
        candidate_sha256: &wire.candidate_sha256,
        build: &wire.build,
        configuration: &wire.configuration,
        contract_revisions: &wire.contract_revisions,
        contracts_digest_sha256: &wire.contracts_digest_sha256,
        fixture_revisions: &wire.fixture_revisions,
        fixtures_digest_sha256: &wire.fixtures_digest_sha256,
        environments: &wire.environments,
        checks: &wire.checks,
        artifacts: &wire.artifacts,
        capabilities: &wire.capabilities,
        summary: &wire.summary,
    };
    canonical_sha256(&projection).map_err(|error| EvidenceError::Parse(error.to_string()))
}

fn format_candidate_id(candidate_sha256: &str) -> String {
    format!("cand_{}", &candidate_sha256[..24])
}

fn format_manifest_id(manifest_sha256: &str) -> String {
    format!("evid_{}", &manifest_sha256[..24])
}

fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    format!("{digest:x}")
}

fn sort_unique_strings(values: impl IntoIterator<Item = impl Into<String>>) -> Vec<String> {
    let mut items: Vec<String> = values.into_iter().map(Into::into).collect();
    items.sort();
    items.dedup();
    items
}

fn validate_strictly_sorted_by<'a, T>(
    items: &'a [T],
    key: impl Fn(&'a T) -> &'a str,
    message: &str,
) -> Result<(), EvidenceError> {
    for pair in items.windows(2) {
        if key(&pair[1]) <= key(&pair[0]) {
            return Err(EvidenceError::InvalidManifest(message.to_owned()));
        }
    }
    Ok(())
}

fn validate_strictly_sorted_unique(field: &str, values: &[String]) -> Result<(), EvidenceError> {
    validate_strictly_sorted_by(
        values,
        String::as_str,
        &format!("{field} must be strictly sorted and contain unique values"),
    )
}

pub(crate) fn is_valid_requirement_id(requirement_id: &str) -> bool {
    !requirement_id.is_empty()
        && requirement_id.len() <= 128
        && requirement_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':' | b'.'))
        && !requirement_id.contains("..")
}

fn validate_requirement_ids(
    check_id: &str,
    requirement_ids: &[String],
) -> Result<(), EvidenceError> {
    if requirement_ids.is_empty() {
        return Err(EvidenceError::InvalidManifest(format!(
            "check {check_id:?} must bind at least one requirement_id"
        )));
    }
    for requirement_id in requirement_ids {
        if !is_valid_requirement_id(requirement_id) {
            return Err(EvidenceError::InvalidManifest(format!(
                "check {check_id:?} has invalid requirement_id {requirement_id:?}"
            )));
        }
    }
    Ok(())
}

fn validate_non_empty_text(field: &str, value: &str, max_len: usize) -> Result<(), EvidenceError> {
    if value.trim().is_empty() || value.len() > max_len {
        return Err(EvidenceError::InvalidManifest(format!(
            "{field} must be non-empty and at most {max_len} bytes"
        )));
    }
    if value
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    {
        return Err(EvidenceError::InvalidManifest(format!(
            "{field} contains forbidden control characters"
        )));
    }
    validate_safe_text_content(value)
}

pub(crate) fn validate_safe_text_content(text: &str) -> Result<(), EvidenceError> {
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
            return Err(EvidenceError::ForbiddenContent(format!(
                "manifest text matched forbidden secret pattern {pattern:?}"
            )));
        }
    }
    Ok(())
}

pub(crate) fn validate_safe_json_value(value: &Value) -> Result<(), EvidenceError> {
    validate_offline_value(value)
        .map_err(|error| EvidenceError::ForbiddenContent(error.to_string()))?;
    scan_json_strings_for_secrets(value)
}

fn scan_json_strings_for_secrets(value: &Value) -> Result<(), EvidenceError> {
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

fn validate_media_type(value: &str) -> Result<(), EvidenceError> {
    let Some((major, minor)) = value.split_once('/') else {
        return Err(EvidenceError::InvalidManifest(format!(
            "invalid artifact media_type {value:?}"
        )));
    };
    let valid_part = |part: &str| {
        !part.is_empty()
            && part.len() <= 64
            && part.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'-' | b'.' | b'+')
            })
    };
    if !valid_part(major) || !valid_part(minor) {
        return Err(EvidenceError::InvalidManifest(format!(
            "invalid artifact media_type {value:?}"
        )));
    }
    Ok(())
}

fn validate_safe_relative_path(path: &str) -> Result<(), EvidenceError> {
    if path.is_empty() || path.len() > 256 {
        return Err(EvidenceError::UnsafePath(
            "relative path must be 1..=256 bytes".to_owned(),
        ));
    }
    if path.starts_with('/') || path.contains('\\') || path.contains('\0') || path.contains(':') {
        return Err(EvidenceError::UnsafePath(format!(
            "path {path:?} must be a normalized POSIX relative path"
        )));
    }
    let mut segment_count = 0usize;
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(EvidenceError::UnsafePath(format!(
                "path {path:?} must be normalized without empty, '.' or '..' segments"
            )));
        }
        if segment.chars().any(char::is_control) {
            return Err(EvidenceError::UnsafePath(format!(
                "path {path:?} contains forbidden control characters"
            )));
        }
        segment_count += 1;
    }
    if segment_count == 0 {
        return Err(EvidenceError::UnsafePath(
            "relative path must contain at least one path segment".to_owned(),
        ));
    }
    Ok(())
}

fn read_bounded_repo_file(
    root_dir: &Path,
    relative_path: &str,
    max_bytes: u64,
) -> Result<Vec<u8>, EvidenceError> {
    validate_safe_relative_path(relative_path)?;
    let canonical_root = fs::canonicalize(root_dir)?;
    let joined = canonical_root.join(relative_path);
    let canonical_target = fs::canonicalize(&joined)?;
    if !canonical_target.starts_with(&canonical_root) {
        return Err(EvidenceError::UnsafePath(format!(
            "path {relative_path:?} escapes root directory"
        )));
    }
    let file = File::open(&canonical_target)?;
    if !file.metadata()?.is_file() {
        return Err(EvidenceError::UnsafePath(format!(
            "path {relative_path:?} is not a regular file"
        )));
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(EvidenceError::TooLarge {
            path: Some(joined),
            max_bytes,
        });
    }
    Ok(bytes)
}

pub(crate) fn write_immutable_json_file(
    path: &Path,
    staging_label: &str,
    digest: &str,
    contents: &[u8],
) -> Result<(), EvidenceError> {
    let parent = path.parent().ok_or_else(|| {
        EvidenceError::UnsafePath(format!(
            "{staging_label} destination must include a parent directory"
        ))
    })?;
    if !parent.as_os_str().is_empty() && !parent.exists() {
        return Err(EvidenceError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("parent directory {} does not exist", parent.display()),
        )));
    }

    let dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let (tmp_path, mut tmp_file) = create_staging_file(dir, staging_label, digest)?;
    let write_result = (|| -> Result<(), EvidenceError> {
        tmp_file.write_all(contents)?;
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
                Err(EvidenceError::AlreadyExists(path.to_path_buf()))
            }
            Err(error) => Err(EvidenceError::Io(error)),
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

fn create_staging_file(
    dir: &Path,
    staging_label: &str,
    digest: &str,
) -> Result<(PathBuf, File), EvidenceError> {
    let prefix = &digest[..16];
    let pid = std::process::id();
    for _ in 0..64u32 {
        let seq = STAGING_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{staging_label}-staging-{prefix}-{pid}-{seq}.tmp"));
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
            Err(error) => return Err(EvidenceError::Io(error)),
        }
    }
    Err(EvidenceError::Io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!("could not allocate unique staging file for {staging_label}"),
    )))
}

#[cfg(unix)]
fn make_readonly(path: &Path) -> Result<(), EvidenceError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o400))?;
    Ok(())
}

#[cfg(not(unix))]
fn make_readonly(path: &Path) -> Result<(), EvidenceError> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(path, permissions)?;
    Ok(())
}

#[cfg(not(unix))]
fn clear_readonly(path: &Path) -> Result<(), EvidenceError> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions)?;
    Ok(())
}

pub(crate) fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

pub(crate) fn is_valid_git_commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

pub(crate) fn is_safe_release_identifier(value: &str) -> bool {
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

pub(crate) fn is_safe_capability_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !value.starts_with('-')
        && !value.ends_with('-')
}

pub(crate) fn is_safe_slug(value: &str) -> bool {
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

pub(crate) struct StrictValue(pub(crate) Value);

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

pub(crate) fn parse_strict_json_value(raw: &str) -> Result<Value, String> {
    let parsed: StrictValue = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    Ok(parsed.0)
}
