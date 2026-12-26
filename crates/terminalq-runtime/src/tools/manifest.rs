//! Versioned, operator-approved `ToolManifest` registry with fail-closed
//! dispatch gating, deterministic JSON Schema validation and preserved
//! historical inspection for prior receipts (R006).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use terminalq_domain::approval::CanonicalArgsDigest;
use terminalq_domain::bot::{ProcessingDestination, ToolId, ToolVersion};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::{ServiceScope, contains_sensitive_marker};

use crate::harness::synthetic::sha256_canonical_json;

/// Maximum ASCII byte length of validated runtime slugs and scope identifiers.
pub const MAX_RUNTIME_SLUG_LEN: usize = 128;

/// Maximum UTF-8 character length of a manifest display name.
pub const MAX_DISPLAY_NAME_LEN: usize = 120;

/// Maximum UTF-8 character length of a manifest description.
pub const MAX_DESCRIPTION_LEN: usize = 500;

/// Maximum UTF-8 character length of a manifest schema summary.
pub const MAX_SCHEMA_SUMMARY_LEN: usize = 1000;

/// Maximum UTF-8 character length of a manifest disablement reason.
pub const MAX_DISABLE_REASON_LEN: usize = 240;

/// Maximum recursive nesting depth allowed for tool JSON schemas and payloads.
pub const MAX_SCHEMA_DEPTH: usize = 16;

/// Bounds matching `contracts/openapi.yaml` `ToolResourceLimits`.
pub const MIN_CPU_MILLIS: u32 = 100;
pub const MAX_CPU_MILLIS: u32 = 16_000;
pub const MIN_MEMORY_MIB: u32 = 16;
pub const MAX_MEMORY_MIB: u32 = 8_192;
pub const MIN_PIDS: u32 = 1;
pub const MAX_PIDS: u32 = 256;
pub const MIN_TIMEOUT_MS: u64 = 100;
pub const MAX_TIMEOUT_MS: u64 = 120_000;
pub const MIN_OUTPUT_BYTES: usize = 256;
pub const MAX_OUTPUT_BYTES: usize = 1_048_576;

/// Validated SemVer 2.0.0 components parsed from a [`ToolVersion`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SemanticVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre_release: Option<String>,
    pub build_metadata: Option<String>,
}

impl SemanticVersion {
    /// Parses a strict SemVer 2.0.0 string (`MAJOR.MINOR.PATCH[-prerelease][+build]`).
    pub fn parse(raw: &str) -> Result<Self, ManifestRegistryError> {
        if raw.is_empty() || raw.len() > 64 {
            return Err(ManifestRegistryError::InvalidSemanticVersion {
                version: raw.to_owned(),
                reason: "semantic version must be 1..=64 ASCII characters",
            });
        }
        let (without_build, build_metadata) = match raw.split_once('+') {
            Some((head, build)) => {
                if build.is_empty() || build.contains('+') {
                    return Err(ManifestRegistryError::InvalidSemanticVersion {
                        version: raw.to_owned(),
                        reason: "build metadata must be non-empty dot-separated identifiers",
                    });
                }
                for ident in build.split('.') {
                    if ident.is_empty()
                        || !ident
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    {
                        return Err(ManifestRegistryError::InvalidSemanticVersion {
                            version: raw.to_owned(),
                            reason: "build metadata identifiers must be non-empty [0-9A-Za-z-]",
                        });
                    }
                }
                (head, Some(build.to_owned()))
            }
            None => (raw, None),
        };

        let (core, pre_release) = match without_build.split_once('-') {
            Some((head, pre)) => {
                if pre.is_empty() {
                    return Err(ManifestRegistryError::InvalidSemanticVersion {
                        version: raw.to_owned(),
                        reason: "pre-release label must not be empty after '-'",
                    });
                }
                for ident in pre.split('.') {
                    if ident.is_empty()
                        || !ident
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    {
                        return Err(ManifestRegistryError::InvalidSemanticVersion {
                            version: raw.to_owned(),
                            reason: "pre-release identifiers must be non-empty [0-9A-Za-z-]",
                        });
                    }
                    if ident.bytes().all(|b| b.is_ascii_digit())
                        && ident.len() > 1
                        && ident.starts_with('0')
                    {
                        return Err(ManifestRegistryError::InvalidSemanticVersion {
                            version: raw.to_owned(),
                            reason: "numeric pre-release identifiers must not have leading zeros",
                        });
                    }
                }
                (head, Some(pre.to_owned()))
            }
            None => (without_build, None),
        };

        let mut parts = core.split('.');
        let major_str =
            parts
                .next()
                .ok_or_else(|| ManifestRegistryError::InvalidSemanticVersion {
                    version: raw.to_owned(),
                    reason: "expected MAJOR.MINOR.PATCH",
                })?;
        let minor_str =
            parts
                .next()
                .ok_or_else(|| ManifestRegistryError::InvalidSemanticVersion {
                    version: raw.to_owned(),
                    reason: "expected MAJOR.MINOR.PATCH",
                })?;
        let patch_str =
            parts
                .next()
                .ok_or_else(|| ManifestRegistryError::InvalidSemanticVersion {
                    version: raw.to_owned(),
                    reason: "expected MAJOR.MINOR.PATCH",
                })?;
        if parts.next().is_some() {
            return Err(ManifestRegistryError::InvalidSemanticVersion {
                version: raw.to_owned(),
                reason: "expected exactly three numeric core components MAJOR.MINOR.PATCH",
            });
        }

        let major = parse_semver_numeric(raw, major_str)?;
        let minor = parse_semver_numeric(raw, minor_str)?;
        let patch = parse_semver_numeric(raw, patch_str)?;

        Ok(Self {
            major,
            minor,
            patch,
            pre_release,
            build_metadata,
        })
    }
}

fn parse_semver_numeric(raw: &str, segment: &str) -> Result<u64, ManifestRegistryError> {
    if segment.is_empty() || !segment.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ManifestRegistryError::InvalidSemanticVersion {
            version: raw.to_owned(),
            reason: "MAJOR, MINOR and PATCH must be unsigned base-10 integers",
        });
    }
    if segment.len() > 1 && segment.starts_with('0') {
        return Err(ManifestRegistryError::InvalidSemanticVersion {
            version: raw.to_owned(),
            reason: "MAJOR, MINOR and PATCH must not contain leading zeros",
        });
    }
    segment
        .parse::<u64>()
        .map_err(|_| ManifestRegistryError::InvalidSemanticVersion {
            version: raw.to_owned(),
            reason: "MAJOR, MINOR and PATCH must fit u64",
        })
}

/// Validates a lowercase runtime slug matching `^[a-z][a-z0-9._-]{0,127}$`.
pub(crate) fn validate_runtime_slug(value: &str) -> bool {
    let bytes = value.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return false;
    };
    if bytes.len() > MAX_RUNTIME_SLUG_LEN || !first.is_ascii_lowercase() {
        return false;
    }
    rest.iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validates an OpenAPI `Identifier` matching `^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$`
/// with bounded length `<= 128` ASCII bytes (`contracts/openapi.yaml`).
pub(crate) fn validate_openapi_identifier(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_RUNTIME_SLUG_LEN {
        return false;
    }
    let Some((prefix, body)) = value.split_once('_') else {
        return false;
    };
    let Some((&p_first, p_rest)) = prefix.as_bytes().split_first() else {
        return false;
    };
    if !p_first.is_ascii_lowercase()
        || !p_rest
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return false;
    }
    let Some((&b_first, b_rest)) = body.as_bytes().split_first() else {
        return false;
    };
    if !(b_first.is_ascii_lowercase() || b_first.is_ascii_digit()) {
        return false;
    }
    b_rest
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-'))
}

/// Validates a canonical RFC 3339 UTC timestamp ending in `Z`.
pub(crate) fn validate_canonical_utc_timestamp(value: &str) -> Result<DateTime<Utc>, String> {
    let bytes = value.as_bytes();
    let shape_ok = bytes.len() >= 20
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[bytes.len() - 1] == b'Z'
        && [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18]
            .iter()
            .all(|&idx| bytes[idx].is_ascii_digit())
        && (bytes.len() == 20
            || (bytes.len() >= 22
                && bytes[19] == b'.'
                && bytes[20..bytes.len() - 1].iter().all(u8::is_ascii_digit)));
    if !shape_ok {
        return Err(format!(
            "timestamp '{value}' must be canonical RFC 3339 UTC ending in 'Z'"
        ));
    }
    let parsed = DateTime::parse_from_rfc3339(value)
        .map_err(|err| format!("timestamp '{value}' is not valid RFC 3339: {err}"))?;
    if parsed.offset().local_minus_utc() != 0 {
        return Err(format!("timestamp '{value}' must use UTC offset 'Z'"));
    }
    Ok(parsed.with_timezone(&Utc))
}

/// Returns true if a string contains personal filesystem paths, URL userinfo
/// (`user:pass@host`) or control characters unsuitable for public-safe metadata.
pub(crate) fn contains_personal_path_or_userinfo(value: &str) -> bool {
    if value.chars().any(|ch| ch.is_control()) {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    if lower.contains("/users/")
        || lower.contains("/home/")
        || lower.contains("c:\\users\\")
        || lower.contains("file://")
    {
        return true;
    }
    for (idx, _) in value.match_indices("://") {
        let rest = &value[idx + 3..];
        let authority = rest
            .split(['/', '?', '#', ' ', '\t', '\r', '\n'])
            .next()
            .unwrap_or("");
        if authority.contains('@') {
            return true;
        }
    }
    false
}

/// Effect classification for v1 operator-approved tools (`contracts/openapi.yaml` `ToolEffectClass`).
///
/// Write, trade and money-moving effects are intentionally unrepresentable in v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolEffectClass {
    ReadOnly,
    DerivedCalculation,
}

impl ToolEffectClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::DerivedCalculation => "derived_calculation",
        }
    }

    pub const fn is_derived_calculation(self) -> bool {
        matches!(self, Self::DerivedCalculation)
    }
}

impl fmt::Display for ToolEffectClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle status of a registered [`ToolManifest`] version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolManifestStatus {
    /// Staged candidate version not yet approved by a human operator; cannot dispatch.
    PendingApproval,
    /// Operator-approved and enabled for dispatch.
    Enabled,
    /// Safely disabled by a human operator; cannot dispatch, remains inspectable for receipts.
    Disabled,
}

impl ToolManifestStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PendingApproval => "pending_approval",
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
        }
    }

    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

impl fmt::Display for ToolManifestStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Network egress policy declared in [`ToolResourceLimits`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkEgressPolicy {
    None,
    BrokeredAllowlist,
}

impl NetworkEgressPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::BrokeredAllowlist => "brokered_allowlist",
        }
    }
}

impl fmt::Display for NetworkEgressPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Container-enforced CPU, memory, PID, wall-clock, output and egress ceilings
/// (`contracts/openapi.yaml` `ToolResourceLimits`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolResourceLimits {
    pub max_cpu_millis: u32,
    pub max_memory_mib: u32,
    pub max_pids: u32,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
    pub network_egress: NetworkEgressPolicy,
    pub read_only_root_fs: bool,
}

impl ToolResourceLimits {
    /// Default conservative limits for read-only retrieval tools.
    pub const fn default_readonly() -> Self {
        Self {
            max_cpu_millis: 1_000,
            max_memory_mib: 256,
            max_pids: 16,
            timeout_ms: 15_000,
            max_output_bytes: 131_072,
            network_egress: NetworkEgressPolicy::None,
            read_only_root_fs: true,
        }
    }

    /// Default conservative limits for pure deterministic financial calculations.
    pub const fn default_calculation() -> Self {
        Self {
            max_cpu_millis: 500,
            max_memory_mib: 128,
            max_pids: 8,
            timeout_ms: 5_000,
            max_output_bytes: 131_072,
            network_egress: NetworkEgressPolicy::None,
            read_only_root_fs: true,
        }
    }

    /// Validates every ceiling against `contracts/openapi.yaml` bounds.
    pub fn validate(&self) -> Result<(), ManifestRegistryError> {
        if !(MIN_CPU_MILLIS..=MAX_CPU_MILLIS).contains(&self.max_cpu_millis) {
            return Err(ManifestRegistryError::InvalidResourceLimits {
                reason: format!(
                    "max_cpu_millis must be in {MIN_CPU_MILLIS}..={MAX_CPU_MILLIS}, got {}",
                    self.max_cpu_millis
                ),
            });
        }
        if !(MIN_MEMORY_MIB..=MAX_MEMORY_MIB).contains(&self.max_memory_mib) {
            return Err(ManifestRegistryError::InvalidResourceLimits {
                reason: format!(
                    "max_memory_mib must be in {MIN_MEMORY_MIB}..={MAX_MEMORY_MIB}, got {}",
                    self.max_memory_mib
                ),
            });
        }
        if !(MIN_PIDS..=MAX_PIDS).contains(&self.max_pids) {
            return Err(ManifestRegistryError::InvalidResourceLimits {
                reason: format!(
                    "max_pids must be in {MIN_PIDS}..={MAX_PIDS}, got {}",
                    self.max_pids
                ),
            });
        }
        if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&self.timeout_ms) {
            return Err(ManifestRegistryError::InvalidResourceLimits {
                reason: format!(
                    "timeout_ms must be in {MIN_TIMEOUT_MS}..={MAX_TIMEOUT_MS}, got {}",
                    self.timeout_ms
                ),
            });
        }
        if !(MIN_OUTPUT_BYTES..=MAX_OUTPUT_BYTES).contains(&self.max_output_bytes) {
            return Err(ManifestRegistryError::InvalidResourceLimits {
                reason: format!(
                    "max_output_bytes must be in {MIN_OUTPUT_BYTES}..={MAX_OUTPUT_BYTES}, got {}",
                    self.max_output_bytes
                ),
            });
        }
        if !self.read_only_root_fs {
            return Err(ManifestRegistryError::InvalidResourceLimits {
                reason: "read_only_root_fs must be true for v1 isolated tool workers".to_owned(),
            });
        }
        Ok(())
    }
}

/// Composite primary key `(tool_id, version)` for a [`ToolManifest`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ToolManifestKey {
    pub tool_id: ToolId,
    pub version: ToolVersion,
}

impl ToolManifestKey {
    pub fn new(tool_id: ToolId, version: ToolVersion) -> Self {
        Self { tool_id, version }
    }

    pub fn parse(
        tool_id: impl AsRef<str>,
        version: impl AsRef<str>,
    ) -> Result<Self, ManifestRegistryError> {
        let tool_id =
            ToolId::parse(tool_id.as_ref()).map_err(|_| ManifestRegistryError::InvalidField {
                field: "tool_id",
                reason: "must match ^[a-z][a-z0-9._-]{0,127}$".to_owned(),
            })?;
        let version = ToolVersion::parse(version.as_ref()).map_err(|_| {
            ManifestRegistryError::InvalidField {
                field: "version",
                reason: "must match ToolVersion grammar".to_owned(),
            }
        })?;
        let _ = SemanticVersion::parse(version.as_str())?;
        Ok(Self { tool_id, version })
    }
}

impl fmt::Display for ToolManifestKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.tool_id, self.version)
    }
}

/// Input specification for registering an immutable [`ToolManifest`] version.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolManifestSpec {
    pub tool_id: ToolId,
    pub version: ToolVersion,
    pub display_name: String,
    pub description: String,
    pub effect_class: ToolEffectClass,
    pub required_scopes: BTreeSet<ServiceScope>,
    pub service_dependencies: BTreeSet<String>,
    pub allowed_destinations: BTreeSet<String>,
    pub approval_required: bool,
    pub input_schema: Value,
    pub output_schema: Value,
    pub input_schema_summary: String,
    pub output_schema_summary: String,
    pub resource_limits: ToolResourceLimits,
    pub container_isolation_required: bool,
}

/// Immutable versioned tool manifest with operator approval and safe
/// disablement metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolManifest {
    tool_id: ToolId,
    version: ToolVersion,
    semantic_version: SemanticVersion,
    revision: Revision,
    status: ToolManifestStatus,
    display_name: String,
    description: String,
    effect_class: ToolEffectClass,
    required_scopes: BTreeSet<ServiceScope>,
    service_dependencies: BTreeSet<String>,
    allowed_destinations: BTreeSet<String>,
    approval_required: bool,
    input_schema: Value,
    output_schema: Value,
    input_schema_digest: CanonicalArgsDigest,
    output_schema_digest: CanonicalArgsDigest,
    input_schema_summary: String,
    output_schema_summary: String,
    resource_limits: ToolResourceLimits,
    container_isolation_required: bool,
    submitted_by: PrincipalId,
    approved_by: Option<PrincipalId>,
    approved_at: Option<String>,
    created_at: String,
    updated_at: String,
    disabled_at: Option<String>,
    disabled_by: Option<PrincipalId>,
    disabled_reason: Option<String>,
}

impl ToolManifest {
    pub fn key(&self) -> ToolManifestKey {
        ToolManifestKey::new(self.tool_id.clone(), self.version.clone())
    }

    pub fn tool_id(&self) -> &ToolId {
        &self.tool_id
    }

    pub fn version(&self) -> &ToolVersion {
        &self.version
    }

    pub fn semantic_version(&self) -> &SemanticVersion {
        &self.semantic_version
    }

    pub const fn revision(&self) -> Revision {
        self.revision
    }

    pub const fn status(&self) -> ToolManifestStatus {
        self.status
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn description(&self) -> &str {
        &self.description
    }

    pub const fn effect_class(&self) -> ToolEffectClass {
        self.effect_class
    }

    pub fn required_scopes(&self) -> &BTreeSet<ServiceScope> {
        &self.required_scopes
    }

    pub fn service_dependencies(&self) -> &BTreeSet<String> {
        &self.service_dependencies
    }

    pub fn allowed_destinations(&self) -> &BTreeSet<String> {
        &self.allowed_destinations
    }

    pub const fn approval_required(&self) -> bool {
        self.approval_required
    }

    pub fn input_schema(&self) -> &Value {
        &self.input_schema
    }

    pub fn output_schema(&self) -> &Value {
        &self.output_schema
    }

    pub fn input_schema_digest(&self) -> &CanonicalArgsDigest {
        &self.input_schema_digest
    }

    pub fn output_schema_digest(&self) -> &CanonicalArgsDigest {
        &self.output_schema_digest
    }

    pub fn input_schema_summary(&self) -> &str {
        &self.input_schema_summary
    }

    pub fn output_schema_summary(&self) -> &str {
        &self.output_schema_summary
    }

    pub fn resource_limits(&self) -> &ToolResourceLimits {
        &self.resource_limits
    }

    pub const fn container_isolation_required(&self) -> bool {
        self.container_isolation_required
    }

    pub fn submitted_by(&self) -> &PrincipalId {
        &self.submitted_by
    }

    pub fn approved_by(&self) -> Option<&PrincipalId> {
        self.approved_by.as_ref()
    }

    pub fn approved_at(&self) -> Option<&str> {
        self.approved_at.as_deref()
    }

    pub fn created_at(&self) -> &str {
        &self.created_at
    }

    pub fn updated_at(&self) -> &str {
        &self.updated_at
    }

    pub fn disabled_at(&self) -> Option<&str> {
        self.disabled_at.as_deref()
    }

    pub fn disabled_by(&self) -> Option<&PrincipalId> {
        self.disabled_by.as_ref()
    }

    pub fn disabled_reason(&self) -> Option<&str> {
        self.disabled_reason.as_deref()
    }

    /// True strictly when the manifest is operator-approved and enabled.
    pub fn is_dispatchable(&self) -> bool {
        self.status == ToolManifestStatus::Enabled
            && self.approved_by.is_some()
            && self.container_isolation_required
    }

    /// Returns true if the given [`ProcessingDestination`] is permitted by this
    /// manifest's allowlist under v1 local-only rules (D007).
    pub fn allows_destination(&self, destination: &ProcessingDestination) -> bool {
        match destination {
            ProcessingDestination::Local { endpoint_id } => {
                self.allowed_destinations.contains(endpoint_id)
            }
            ProcessingDestination::External { .. } | ProcessingDestination::PaidApi { .. } => false,
        }
    }

    /// Validates a tool invocation input JSON object against `input_schema`.
    pub fn validate_input(&self, input: &Value) -> Result<(), SchemaValidationError> {
        validate_json_against_schema(&self.input_schema, input)
    }

    /// Validates a tool invocation output JSON object against `output_schema`.
    pub fn validate_output(&self, output: &Value) -> Result<(), SchemaValidationError> {
        validate_json_against_schema(&self.output_schema, output)
    }

    /// Renders an approved (`enabled` or `disabled`) manifest as an OpenAPI
    /// `ToolManifest` JSON object (`contracts/openapi.yaml`).
    pub fn to_openapi_json(&self) -> Result<Value, ManifestRegistryError> {
        let Some(approved_by) = &self.approved_by else {
            return Err(ManifestRegistryError::ManifestNotApproved { key: self.key() });
        };
        let status = match self.status {
            ToolManifestStatus::Enabled => "enabled",
            ToolManifestStatus::Disabled => "disabled",
            ToolManifestStatus::PendingApproval => {
                return Err(ManifestRegistryError::ManifestNotApproved { key: self.key() });
            }
        };
        let required_scopes: Vec<&str> = self
            .required_scopes
            .iter()
            .map(ServiceScope::as_str)
            .collect();
        let service_dependencies: Vec<&str> = self
            .service_dependencies
            .iter()
            .map(String::as_str)
            .collect();
        let allowed_destinations: Vec<&str> = self
            .allowed_destinations
            .iter()
            .map(String::as_str)
            .collect();

        Ok(json!({
            "tool_id": self.tool_id.as_str(),
            "version": self.version.as_str(),
            "revision": self.revision.get(),
            "status": status,
            "display_name": self.display_name,
            "description": self.description,
            "effect_class": self.effect_class,
            "required_scopes": required_scopes,
            "service_dependencies": service_dependencies,
            "allowed_destinations": allowed_destinations,
            "approval_required": self.approval_required,
            "input_schema_digest": self.input_schema_digest.as_str(),
            "output_schema_digest": self.output_schema_digest.as_str(),
            "input_schema_summary": self.input_schema_summary,
            "output_schema_summary": self.output_schema_summary,
            "resource_limits": self.resource_limits,
            "container_isolation_required": self.container_isolation_required,
            "approved_by_principal_id": approved_by.as_str(),
            "created_at": self.created_at,
            "updated_at": self.updated_at,
            "disabled_at": self.disabled_at,
        }))
    }
}

/// Errors raised while validating a JSON schema definition or instance payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaValidationError {
    pub path: String,
    pub message: String,
}

impl SchemaValidationError {
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for SchemaValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "schema validation failed at '{}': {}",
            self.path, self.message
        )
    }
}

impl std::error::Error for SchemaValidationError {}

/// Errors returned by [`ToolManifestRegistry`] mutations and validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestRegistryError {
    OperatorMustBeHuman {
        principal: PrincipalId,
    },
    DuplicateToolVersion {
        key: ToolManifestKey,
    },
    UnknownToolVersion {
        key: ToolManifestKey,
    },
    RevisionMismatch {
        key: ToolManifestKey,
        expected: Revision,
        actual: Revision,
    },
    ManifestNotApproved {
        key: ToolManifestKey,
    },
    ManifestAlreadyApproved {
        key: ToolManifestKey,
    },
    InvalidStatusTransition {
        key: ToolManifestKey,
        from: ToolManifestStatus,
        to: ToolManifestStatus,
    },
    InvalidSemanticVersion {
        version: String,
        reason: &'static str,
    },
    ForbiddenWriteScope {
        scope: String,
    },
    ContainerIsolationRequired {
        key: ToolManifestKey,
    },
    InvalidResourceLimits {
        reason: String,
    },
    InvalidSchema {
        schema_kind: &'static str,
        error: SchemaValidationError,
    },
    InvalidTimestamp {
        field: &'static str,
        reason: String,
    },
    InvalidField {
        field: &'static str,
        reason: String,
    },
    BlankDisableReason,
    SensitiveTextRejected {
        field: &'static str,
    },
}

impl fmt::Display for ManifestRegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OperatorMustBeHuman { principal } => {
                write!(f, "tool manifest operator {principal} must be human")
            }
            Self::DuplicateToolVersion { key } => {
                write!(f, "tool manifest {key} is already registered and immutable")
            }
            Self::UnknownToolVersion { key } => {
                write!(f, "tool manifest {key} is not registered")
            }
            Self::RevisionMismatch {
                key,
                expected,
                actual,
            } => write!(
                f,
                "tool manifest {key} revision mismatch: expected {expected}, actual {actual}"
            ),
            Self::ManifestNotApproved { key } => {
                write!(
                    f,
                    "tool manifest {key} has not been approved by a human operator"
                )
            }
            Self::ManifestAlreadyApproved { key } => {
                write!(f, "tool manifest {key} is already approved")
            }
            Self::InvalidStatusTransition { key, from, to } => {
                write!(
                    f,
                    "invalid status transition for tool manifest {key}: {from} -> {to}"
                )
            }
            Self::InvalidSemanticVersion { version, reason } => {
                write!(f, "invalid semantic version '{version}': {reason}")
            }
            Self::ForbiddenWriteScope { scope } => {
                write!(
                    f,
                    "forbidden write or money-moving scope '{scope}' in v1 tool manifest"
                )
            }
            Self::ContainerIsolationRequired { key } => {
                write!(
                    f,
                    "tool manifest {key} must require container isolation in v1"
                )
            }
            Self::InvalidResourceLimits { reason } => {
                write!(f, "invalid tool resource limits: {reason}")
            }
            Self::InvalidSchema { schema_kind, error } => {
                write!(f, "invalid {schema_kind}: {error}")
            }
            Self::InvalidTimestamp { field, reason } => {
                write!(f, "invalid timestamp for '{field}': {reason}")
            }
            Self::InvalidField { field, reason } => {
                write!(f, "invalid tool manifest field '{field}': {reason}")
            }
            Self::BlankDisableReason => {
                f.write_str("disabling a tool manifest requires a non-blank reason")
            }
            Self::SensitiveTextRejected { field } => {
                write!(
                    f,
                    "field '{field}' contains a forbidden credential/secret marker"
                )
            }
        }
    }
}

impl std::error::Error for ManifestRegistryError {}

/// Fail-closed dispatch denial errors returned by
/// [`ToolManifestRegistry::resolve_for_dispatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestDispatchError {
    UnknownToolVersion {
        key: ToolManifestKey,
    },
    UnapprovedToolVersion {
        key: ToolManifestKey,
    },
    DisabledToolVersion {
        key: ToolManifestKey,
        disabled_at: Option<String>,
        reason: Option<String>,
    },
}

impl fmt::Display for ManifestDispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownToolVersion { key } => {
                write!(f, "tool version {key} is unknown and cannot be dispatched")
            }
            Self::UnapprovedToolVersion { key } => {
                write!(
                    f,
                    "tool version {key} is not operator-approved and cannot be dispatched"
                )
            }
            Self::DisabledToolVersion { key, reason, .. } => match reason {
                Some(reason) => {
                    write!(f, "tool version {key} is disabled by operator: {reason}")
                }
                None => write!(f, "tool version {key} is disabled by operator"),
            },
        }
    }
}

impl std::error::Error for ManifestDispatchError {}

/// Operator-managed immutable registry of versioned [`ToolManifest`]s.
///
/// Only operator-approved enabled manifests may dispatch; unapproved, unknown
/// or disabled versions fail closed while every registered version remains
/// inspectable for historical receipts.
#[derive(Debug, Default, Clone)]
pub struct ToolManifestRegistry {
    manifests: BTreeMap<ToolManifestKey, ToolManifest>,
}

impl ToolManifestRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an operator-approved immutable tool manifest version in the
    /// `Enabled` state. Only human operators may approve manifests.
    pub fn register_approved(
        &mut self,
        operator: &Principal,
        spec: ToolManifestSpec,
        now: &str,
    ) -> Result<ToolManifest, ManifestRegistryError> {
        ensure_human_operator(operator)?;
        let manifest = build_validated_manifest(
            spec,
            operator.id().clone(),
            Some(operator.id().clone()),
            ToolManifestStatus::Enabled,
            now,
        )?;
        self.insert_immutable(manifest)
    }

    /// Stages an unapproved candidate tool manifest version (`PendingApproval`).
    ///
    /// Staged manifests fail closed on dispatch until a human operator calls
    /// [`Self::approve`], while remaining inspectable for review.
    pub fn register_unapproved(
        &mut self,
        submitter: &Principal,
        spec: ToolManifestSpec,
        now: &str,
    ) -> Result<ToolManifest, ManifestRegistryError> {
        let manifest = build_validated_manifest(
            spec,
            submitter.id().clone(),
            None,
            ToolManifestStatus::PendingApproval,
            now,
        )?;
        self.insert_immutable(manifest)
    }

    /// Operator approval transition from `PendingApproval` to `Enabled`.
    pub fn approve(
        &mut self,
        operator: &Principal,
        key: &ToolManifestKey,
        expected_revision: Revision,
        now: &str,
    ) -> Result<ToolManifest, ManifestRegistryError> {
        ensure_human_operator(operator)?;
        validate_timestamp_field("approved_at", now)?;

        let entry = self
            .manifests
            .get_mut(key)
            .ok_or_else(|| ManifestRegistryError::UnknownToolVersion { key: key.clone() })?;
        if entry.revision != expected_revision {
            return Err(ManifestRegistryError::RevisionMismatch {
                key: key.clone(),
                expected: expected_revision,
                actual: entry.revision,
            });
        }
        if entry.approved_by.is_some() {
            return Err(ManifestRegistryError::ManifestAlreadyApproved { key: key.clone() });
        }
        if entry.status != ToolManifestStatus::PendingApproval {
            return Err(ManifestRegistryError::InvalidStatusTransition {
                key: key.clone(),
                from: entry.status,
                to: ToolManifestStatus::Enabled,
            });
        }

        let next_revision =
            entry
                .revision
                .checked_next()
                .map_err(|_| ManifestRegistryError::InvalidField {
                    field: "revision",
                    reason: "revision overflow".to_owned(),
                })?;
        entry.revision = next_revision;
        entry.status = ToolManifestStatus::Enabled;
        entry.approved_by = Some(operator.id().clone());
        entry.approved_at = Some(now.to_owned());
        entry.updated_at = now.to_owned();
        entry.disabled_at = None;
        entry.disabled_by = None;
        entry.disabled_reason = None;
        Ok(entry.clone())
    }

    /// Safely disables an existing manifest version without deleting or
    /// mutating its immutable contract so prior receipts remain inspectable.
    pub fn disable(
        &mut self,
        operator: &Principal,
        key: &ToolManifestKey,
        expected_revision: Revision,
        reason: impl Into<String>,
        now: &str,
    ) -> Result<ToolManifest, ManifestRegistryError> {
        ensure_human_operator(operator)?;
        validate_timestamp_field("disabled_at", now)?;
        let reason = reason.into();
        if reason.trim().is_empty() {
            return Err(ManifestRegistryError::BlankDisableReason);
        }
        validate_bounded_text("disabled_reason", &reason, MAX_DISABLE_REASON_LEN)?;

        let entry = self
            .manifests
            .get_mut(key)
            .ok_or_else(|| ManifestRegistryError::UnknownToolVersion { key: key.clone() })?;
        if entry.revision != expected_revision {
            return Err(ManifestRegistryError::RevisionMismatch {
                key: key.clone(),
                expected: expected_revision,
                actual: entry.revision,
            });
        }
        if entry.status != ToolManifestStatus::Enabled {
            return Err(ManifestRegistryError::InvalidStatusTransition {
                key: key.clone(),
                from: entry.status,
                to: ToolManifestStatus::Disabled,
            });
        }

        let next_revision =
            entry
                .revision
                .checked_next()
                .map_err(|_| ManifestRegistryError::InvalidField {
                    field: "revision",
                    reason: "revision overflow".to_owned(),
                })?;
        entry.revision = next_revision;
        entry.status = ToolManifestStatus::Disabled;
        entry.updated_at = now.to_owned();
        entry.disabled_at = Some(now.to_owned());
        entry.disabled_by = Some(operator.id().clone());
        entry.disabled_reason = Some(reason);
        Ok(entry.clone())
    }

    /// Re-enables a previously approved and disabled manifest version.
    ///
    /// Never bypasses human approval: a manifest without `approved_by` fails closed.
    pub fn enable(
        &mut self,
        operator: &Principal,
        key: &ToolManifestKey,
        expected_revision: Revision,
        now: &str,
    ) -> Result<ToolManifest, ManifestRegistryError> {
        ensure_human_operator(operator)?;
        validate_timestamp_field("updated_at", now)?;

        let entry = self
            .manifests
            .get_mut(key)
            .ok_or_else(|| ManifestRegistryError::UnknownToolVersion { key: key.clone() })?;
        if entry.revision != expected_revision {
            return Err(ManifestRegistryError::RevisionMismatch {
                key: key.clone(),
                expected: expected_revision,
                actual: entry.revision,
            });
        }
        if entry.approved_by.is_none() {
            return Err(ManifestRegistryError::ManifestNotApproved { key: key.clone() });
        }
        if entry.status == ToolManifestStatus::Enabled {
            return Err(ManifestRegistryError::InvalidStatusTransition {
                key: key.clone(),
                from: entry.status,
                to: ToolManifestStatus::Enabled,
            });
        }

        let next_revision =
            entry
                .revision
                .checked_next()
                .map_err(|_| ManifestRegistryError::InvalidField {
                    field: "revision",
                    reason: "revision overflow".to_owned(),
                })?;
        entry.revision = next_revision;
        entry.status = ToolManifestStatus::Enabled;
        entry.updated_at = now.to_owned();
        entry.disabled_at = None;
        entry.disabled_by = None;
        entry.disabled_reason = None;
        Ok(entry.clone())
    }

    /// Fail-closed lookup for tool execution dispatch.
    ///
    /// Succeeds strictly for operator-approved enabled manifests.
    pub fn resolve_for_dispatch(
        &self,
        key: &ToolManifestKey,
    ) -> Result<&ToolManifest, ManifestDispatchError> {
        let Some(manifest) = self.manifests.get(key) else {
            return Err(ManifestDispatchError::UnknownToolVersion { key: key.clone() });
        };
        match manifest.status {
            ToolManifestStatus::PendingApproval => {
                Err(ManifestDispatchError::UnapprovedToolVersion { key: key.clone() })
            }
            ToolManifestStatus::Disabled => Err(ManifestDispatchError::DisabledToolVersion {
                key: key.clone(),
                disabled_at: manifest.disabled_at.clone(),
                reason: manifest.disabled_reason.clone(),
            }),
            ToolManifestStatus::Enabled => {
                if manifest.approved_by.is_none() {
                    return Err(ManifestDispatchError::UnapprovedToolVersion { key: key.clone() });
                }
                Ok(manifest)
            }
        }
    }

    /// Inspects any registered manifest version (enabled, disabled, or pending
    /// approval) so historical receipts remain auditable after disablement.
    pub fn inspect(&self, key: &ToolManifestKey) -> Option<&ToolManifest> {
        self.manifests.get(key)
    }

    /// Convenience lookup for verifying a historical receipt's `(tool_id, version)`.
    pub fn inspect_for_receipt(
        &self,
        tool_id: &ToolId,
        version: &ToolVersion,
    ) -> Option<&ToolManifest> {
        self.manifests
            .get(&ToolManifestKey::new(tool_id.clone(), version.clone()))
    }

    /// Lists every registered version of `tool_id`, including disabled versions.
    pub fn list_versions(&self, tool_id: &ToolId) -> Vec<&ToolManifest> {
        self.manifests
            .values()
            .filter(|manifest| &manifest.tool_id == tool_id)
            .collect()
    }

    /// Lists every registered manifest in deterministic `(tool_id, version)` order.
    pub fn list_all(&self) -> Vec<&ToolManifest> {
        self.manifests.values().collect()
    }

    /// Lists strictly the manifests currently eligible for dispatch.
    pub fn list_dispatchable(&self) -> Vec<&ToolManifest> {
        self.manifests
            .values()
            .filter(|manifest| manifest.is_dispatchable())
            .collect()
    }

    fn insert_immutable(
        &mut self,
        manifest: ToolManifest,
    ) -> Result<ToolManifest, ManifestRegistryError> {
        let key = manifest.key();
        if self.manifests.contains_key(&key) {
            return Err(ManifestRegistryError::DuplicateToolVersion { key });
        }
        self.manifests.insert(key, manifest.clone());
        Ok(manifest)
    }
}

fn ensure_human_operator(operator: &Principal) -> Result<(), ManifestRegistryError> {
    if operator.kind() != PrincipalKind::Human {
        return Err(ManifestRegistryError::OperatorMustBeHuman {
            principal: operator.id().clone(),
        });
    }
    Ok(())
}

fn validate_timestamp_field(field: &'static str, value: &str) -> Result<(), ManifestRegistryError> {
    validate_canonical_utc_timestamp(value)
        .map(|_| ())
        .map_err(|reason| ManifestRegistryError::InvalidTimestamp { field, reason })
}

fn is_forbidden_tool_scope(scope: &ServiceScope) -> bool {
    let raw = scope.as_str();
    scope.is_forbidden_write_scope()
        || raw.ends_with(".delete")
        || raw.ends_with(".admin")
        || raw.ends_with(".mutate")
        || raw.ends_with(".exec")
        || raw.starts_with("shell.")
        || raw.starts_with("payment.")
        || raw.starts_with("brokerage.")
}

fn validate_bounded_text(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ManifestRegistryError> {
    if value.trim().is_empty() {
        return Err(ManifestRegistryError::InvalidField {
            field,
            reason: "must not be blank".to_owned(),
        });
    }
    if value.chars().count() > max_chars {
        return Err(ManifestRegistryError::InvalidField {
            field,
            reason: format!("must not exceed {max_chars} characters"),
        });
    }
    if contains_sensitive_marker(value) {
        return Err(ManifestRegistryError::SensitiveTextRejected { field });
    }
    if contains_personal_path_or_userinfo(value) {
        return Err(ManifestRegistryError::InvalidField {
            field,
            reason: "must not contain personal paths, URL userinfo or control characters"
                .to_owned(),
        });
    }
    Ok(())
}

fn build_validated_manifest(
    spec: ToolManifestSpec,
    submitted_by: PrincipalId,
    approved_by: Option<PrincipalId>,
    status: ToolManifestStatus,
    now: &str,
) -> Result<ToolManifest, ManifestRegistryError> {
    let key = ToolManifestKey::new(spec.tool_id.clone(), spec.version.clone());
    let semantic_version = SemanticVersion::parse(spec.version.as_str())?;
    validate_timestamp_field("created_at", now)?;

    validate_bounded_text("display_name", &spec.display_name, MAX_DISPLAY_NAME_LEN)?;
    validate_bounded_text("description", &spec.description, MAX_DESCRIPTION_LEN)?;
    validate_bounded_text(
        "input_schema_summary",
        &spec.input_schema_summary,
        MAX_SCHEMA_SUMMARY_LEN,
    )?;
    validate_bounded_text(
        "output_schema_summary",
        &spec.output_schema_summary,
        MAX_SCHEMA_SUMMARY_LEN,
    )?;

    for scope in &spec.required_scopes {
        if is_forbidden_tool_scope(scope) {
            return Err(ManifestRegistryError::ForbiddenWriteScope {
                scope: scope.as_str().to_owned(),
            });
        }
    }

    for dep in &spec.service_dependencies {
        if !validate_runtime_slug(dep) {
            return Err(ManifestRegistryError::InvalidField {
                field: "service_dependencies",
                reason: format!("invalid service dependency slug '{dep}'"),
            });
        }
    }

    if spec.allowed_destinations.is_empty() {
        return Err(ManifestRegistryError::InvalidField {
            field: "allowed_destinations",
            reason: "must declare at least one allowed processing destination".to_owned(),
        });
    }
    for destination in &spec.allowed_destinations {
        if !validate_runtime_slug(destination) {
            return Err(ManifestRegistryError::InvalidField {
                field: "allowed_destinations",
                reason: format!("invalid allowed destination slug '{destination}'"),
            });
        }
    }

    spec.resource_limits.validate()?;
    if !spec.container_isolation_required {
        return Err(ManifestRegistryError::ContainerIsolationRequired { key });
    }

    validate_root_tool_schema(&spec.input_schema).map_err(|error| {
        ManifestRegistryError::InvalidSchema {
            schema_kind: "input_schema",
            error,
        }
    })?;
    validate_root_tool_schema(&spec.output_schema).map_err(|error| {
        ManifestRegistryError::InvalidSchema {
            schema_kind: "output_schema",
            error,
        }
    })?;

    let input_schema_digest = CanonicalArgsDigest::parse(sha256_canonical_json(&spec.input_schema))
        .map_err(|_| ManifestRegistryError::InvalidField {
            field: "input_schema_digest",
            reason: "failed to construct SHA-256 schema digest".to_owned(),
        })?;
    let output_schema_digest =
        CanonicalArgsDigest::parse(sha256_canonical_json(&spec.output_schema)).map_err(|_| {
            ManifestRegistryError::InvalidField {
                field: "output_schema_digest",
                reason: "failed to construct SHA-256 schema digest".to_owned(),
            }
        })?;

    let initial_revision = Revision::new(1).map_err(|_| ManifestRegistryError::InvalidField {
        field: "revision",
        reason: "initial revision must be 1".to_owned(),
    })?;
    let approved_at = approved_by.as_ref().map(|_| now.to_owned());

    Ok(ToolManifest {
        tool_id: spec.tool_id,
        version: spec.version,
        semantic_version,
        revision: initial_revision,
        status,
        display_name: spec.display_name,
        description: spec.description,
        effect_class: spec.effect_class,
        required_scopes: spec.required_scopes,
        service_dependencies: spec.service_dependencies,
        allowed_destinations: spec.allowed_destinations,
        approval_required: spec.approval_required,
        input_schema: spec.input_schema,
        output_schema: spec.output_schema,
        input_schema_digest,
        output_schema_digest,
        input_schema_summary: spec.input_schema_summary,
        output_schema_summary: spec.output_schema_summary,
        resource_limits: spec.resource_limits,
        container_isolation_required: spec.container_isolation_required,
        submitted_by,
        approved_by,
        approved_at,
        created_at: now.to_owned(),
        updated_at: now.to_owned(),
        disabled_at: None,
        disabled_by: None,
        disabled_reason: None,
    })
}

/// Validates that a top-level tool schema is a closed JSON object schema
/// (`type: "object"`, `additionalProperties: false` per D009) and that all
/// nested schema keywords are structurally valid.
pub fn validate_root_tool_schema(schema: &Value) -> Result<(), SchemaValidationError> {
    let obj = schema
        .as_object()
        .ok_or_else(|| SchemaValidationError::new("$", "root schema must be a JSON object"))?;
    if obj.get("type").and_then(Value::as_str) != Some("object") {
        return Err(SchemaValidationError::new(
            "$",
            "root tool schema must declare \"type\": \"object\"",
        ));
    }
    if obj.get("additionalProperties").and_then(Value::as_bool) != Some(false) {
        return Err(SchemaValidationError::new(
            "$",
            "root tool schema must declare \"additionalProperties\": false",
        ));
    }
    validate_schema_node(schema, "$", 0)
}

const SUPPORTED_SCHEMA_KEYWORDS: &[&str] = &[
    "type",
    "const",
    "enum",
    "required",
    "properties",
    "additionalProperties",
    "minProperties",
    "maxProperties",
    "items",
    "minItems",
    "maxItems",
    "uniqueItems",
    "minLength",
    "maxLength",
    "format",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "anyOf",
    "allOf",
    "oneOf",
    "title",
    "description",
];

fn validate_schema_node(
    schema: &Value,
    path: &str,
    depth: usize,
) -> Result<(), SchemaValidationError> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(SchemaValidationError::new(
            path,
            format!("schema nesting depth exceeds maximum {MAX_SCHEMA_DEPTH}"),
        ));
    }
    let obj = schema
        .as_object()
        .ok_or_else(|| SchemaValidationError::new(path, "schema node must be a JSON object"))?;

    for key in obj.keys() {
        if !SUPPORTED_SCHEMA_KEYWORDS.contains(&key.as_str()) {
            return Err(SchemaValidationError::new(
                path,
                format!("unsupported JSON schema keyword '{key}'"),
            ));
        }
    }

    for doc_key in ["title", "description"] {
        if let Some(val) = obj.get(doc_key) {
            if !val.is_string() {
                return Err(SchemaValidationError::new(
                    path,
                    format!("{doc_key} must be a string"),
                ));
            }
        }
    }

    if let Some(ty) = obj.get("type") {
        match ty {
            Value::String(name) => validate_type_name(name, path)?,
            Value::Array(names) if !names.is_empty() => {
                for item in names {
                    let Some(name) = item.as_str() else {
                        return Err(SchemaValidationError::new(
                            path,
                            "type array entries must be strings",
                        ));
                    };
                    validate_type_name(name, path)?;
                }
            }
            _ => {
                return Err(SchemaValidationError::new(
                    path,
                    "type must be a valid JSON type string or non-empty array of type strings",
                ));
            }
        }
    }

    if let Some(required) = obj.get("required") {
        let Some(items) = required.as_array() else {
            return Err(SchemaValidationError::new(
                path,
                "required must be an array of property names",
            ));
        };
        for item in items {
            if item.as_str().is_none_or(str::is_empty) {
                return Err(SchemaValidationError::new(
                    path,
                    "required entries must be non-empty strings",
                ));
            }
        }
    }

    if let Some(props) = obj.get("properties") {
        let Some(map) = props.as_object() else {
            return Err(SchemaValidationError::new(
                path,
                "properties must be a JSON object",
            ));
        };
        for (key, subschema) in map {
            let child_path = format!("{path}.properties.{key}");
            validate_schema_node(subschema, &child_path, depth + 1)?;
        }
    }

    if let Some(additional) = obj.get("additionalProperties") {
        match additional {
            Value::Bool(_) => {}
            Value::Object(_) => {
                let child_path = format!("{path}.additionalProperties");
                validate_schema_node(additional, &child_path, depth + 1)?;
            }
            _ => {
                return Err(SchemaValidationError::new(
                    path,
                    "additionalProperties must be a boolean or schema object",
                ));
            }
        }
    }

    if let Some(items) = obj.get("items") {
        let child_path = format!("{path}.items");
        validate_schema_node(items, &child_path, depth + 1)?;
    }

    if let Some(enum_values) = obj.get("enum") {
        let Some(arr) = enum_values.as_array() else {
            return Err(SchemaValidationError::new(
                path,
                "enum must be a non-empty array",
            ));
        };
        if arr.is_empty() {
            return Err(SchemaValidationError::new(path, "enum must not be empty"));
        }
    }

    validate_u64_pair(obj, "minLength", "maxLength", path)?;
    validate_u64_pair(obj, "minItems", "maxItems", path)?;
    validate_u64_pair(obj, "minProperties", "maxProperties", path)?;
    validate_f64_pair(obj, "minimum", "maximum", path)?;
    validate_f64_pair(obj, "exclusiveMinimum", "exclusiveMaximum", path)?;

    if let Some(unique_items) = obj.get("uniqueItems") {
        if !unique_items.is_boolean() {
            return Err(SchemaValidationError::new(
                path,
                "uniqueItems must be a boolean",
            ));
        }
    }

    if let Some(format) = obj.get("format") {
        if format.as_str() != Some("date-time") {
            return Err(SchemaValidationError::new(
                path,
                "only format 'date-time' is supported in deterministic tool schemas",
            ));
        }
    }

    for combinator in ["anyOf", "allOf", "oneOf"] {
        if let Some(sub) = obj.get(combinator) {
            let Some(arr) = sub.as_array() else {
                return Err(SchemaValidationError::new(
                    path,
                    format!("{combinator} must be a non-empty array of schemas"),
                ));
            };
            if arr.is_empty() {
                return Err(SchemaValidationError::new(
                    path,
                    format!("{combinator} must not be empty"),
                ));
            }
            for (idx, subschema) in arr.iter().enumerate() {
                let child_path = format!("{path}.{combinator}[{idx}]");
                validate_schema_node(subschema, &child_path, depth + 1)?;
            }
        }
    }

    Ok(())
}

fn validate_type_name(name: &str, path: &str) -> Result<(), SchemaValidationError> {
    if matches!(
        name,
        "object" | "array" | "string" | "integer" | "number" | "boolean" | "null"
    ) {
        Ok(())
    } else {
        Err(SchemaValidationError::new(
            path,
            format!("unsupported JSON schema type '{name}'"),
        ))
    }
}

fn validate_u64_pair(
    obj: &Map<String, Value>,
    min_key: &str,
    max_key: &str,
    path: &str,
) -> Result<(), SchemaValidationError> {
    let min_val = match obj.get(min_key) {
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            SchemaValidationError::new(path, format!("{min_key} must be a non-negative integer"))
        })?),
        None => None,
    };
    let max_val = match obj.get(max_key) {
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            SchemaValidationError::new(path, format!("{max_key} must be a non-negative integer"))
        })?),
        None => None,
    };
    if let (Some(min_v), Some(max_v)) = (min_val, max_val) {
        if min_v > max_v {
            return Err(SchemaValidationError::new(
                path,
                format!("{min_key} ({min_v}) must not exceed {max_key} ({max_v})"),
            ));
        }
    }
    Ok(())
}

fn validate_f64_pair(
    obj: &Map<String, Value>,
    min_key: &str,
    max_key: &str,
    path: &str,
) -> Result<(), SchemaValidationError> {
    let min_val = match obj.get(min_key) {
        Some(v) => Some(
            v.as_number()
                .filter(|n| n.as_f64().is_some_and(f64::is_finite))
                .ok_or_else(|| {
                    SchemaValidationError::new(path, format!("{min_key} must be a finite number"))
                })?,
        ),
        None => None,
    };
    let max_val = match obj.get(max_key) {
        Some(v) => Some(
            v.as_number()
                .filter(|n| n.as_f64().is_some_and(f64::is_finite))
                .ok_or_else(|| {
                    SchemaValidationError::new(path, format!("{max_key} must be a finite number"))
                })?,
        ),
        None => None,
    };
    if let (Some(min_v), Some(max_v)) = (min_val, max_val) {
        if compare_json_numbers(min_v, max_v) == Some(std::cmp::Ordering::Greater) {
            return Err(SchemaValidationError::new(
                path,
                format!("{min_key} ({min_v}) must not exceed {max_key} ({max_v})"),
            ));
        }
    }
    Ok(())
}

/// Deterministically validates a JSON instance against a JSON Schema subset
/// with zero external dependencies.
pub fn validate_json_against_schema(
    schema: &Value,
    instance: &Value,
) -> Result<(), SchemaValidationError> {
    validate_instance_node(schema, instance, "$", 0)
}

fn validate_instance_node(
    schema: &Value,
    instance: &Value,
    path: &str,
    depth: usize,
) -> Result<(), SchemaValidationError> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(SchemaValidationError::new(
            path,
            format!("payload nesting depth exceeds maximum {MAX_SCHEMA_DEPTH}"),
        ));
    }
    let obj = schema
        .as_object()
        .ok_or_else(|| SchemaValidationError::new(path, "schema must be a JSON object"))?;

    if let Some(ty) = obj.get("type") {
        let matched = match ty {
            Value::String(expected) => matches_json_type(expected, instance),
            Value::Array(allowed) => allowed
                .iter()
                .filter_map(Value::as_str)
                .any(|expected| matches_json_type(expected, instance)),
            _ => false,
        };
        if !matched {
            return Err(SchemaValidationError::new(
                path,
                format!(
                    "expected type {}, found {}",
                    ty,
                    describe_json_type(instance)
                ),
            ));
        }
    }

    if let Some(expected_const) = obj.get("const") {
        if instance != expected_const {
            return Err(SchemaValidationError::new(
                path,
                format!("value must equal constant {expected_const}"),
            ));
        }
    }

    if let Some(enum_values) = obj.get("enum").and_then(Value::as_array) {
        if !enum_values.iter().any(|candidate| candidate == instance) {
            return Err(SchemaValidationError::new(
                path,
                format!("value {instance} is not in allowed enum"),
            ));
        }
    }

    match instance {
        Value::Object(map) => validate_object_instance(obj, map, path, depth)?,
        Value::Array(items) => validate_array_instance(obj, items, path, depth)?,
        Value::String(text) => validate_string_instance(obj, text, path)?,
        Value::Number(num) => validate_number_instance(obj, num, path)?,
        Value::Bool(_) | Value::Null => {}
    }

    if let Some(all_of) = obj.get("allOf").and_then(Value::as_array) {
        for subschema in all_of {
            validate_instance_node(subschema, instance, path, depth + 1)?;
        }
    }

    if let Some(any_of) = obj.get("anyOf").and_then(Value::as_array) {
        if !any_of
            .iter()
            .any(|subschema| validate_instance_node(subschema, instance, path, depth + 1).is_ok())
        {
            return Err(SchemaValidationError::new(
                path,
                "value did not satisfy any branch of anyOf",
            ));
        }
    }

    if let Some(one_of) = obj.get("oneOf").and_then(Value::as_array) {
        let matches = one_of
            .iter()
            .filter(|subschema| {
                validate_instance_node(subschema, instance, path, depth + 1).is_ok()
            })
            .count();
        if matches != 1 {
            return Err(SchemaValidationError::new(
                path,
                format!("value matched {matches} branches of oneOf (expected exactly 1)"),
            ));
        }
    }

    Ok(())
}

fn validate_object_instance(
    schema: &Map<String, Value>,
    map: &Map<String, Value>,
    path: &str,
    depth: usize,
) -> Result<(), SchemaValidationError> {
    if let Some(min_props) = schema.get("minProperties").and_then(Value::as_u64) {
        if (map.len() as u64) < min_props {
            return Err(SchemaValidationError::new(
                path,
                format!(
                    "object has {} properties, minimum is {min_props}",
                    map.len()
                ),
            ));
        }
    }
    if let Some(max_props) = schema.get("maxProperties").and_then(Value::as_u64) {
        if (map.len() as u64) > max_props {
            return Err(SchemaValidationError::new(
                path,
                format!(
                    "object has {} properties, maximum is {max_props}",
                    map.len()
                ),
            ));
        }
    }

    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for req in required {
            if let Some(key) = req.as_str() {
                if !map.contains_key(key) {
                    return Err(SchemaValidationError::new(
                        format!("{path}.{key}"),
                        format!("missing required property '{key}'"),
                    ));
                }
            }
        }
    }

    let properties = schema.get("properties").and_then(Value::as_object);
    let additional = schema.get("additionalProperties");

    for (key, value) in map {
        let child_path = format!("{path}.{key}");
        if let Some(prop_schema) = properties.and_then(|props| props.get(key)) {
            validate_instance_node(prop_schema, value, &child_path, depth + 1)?;
        } else {
            match additional {
                Some(Value::Bool(false)) => {
                    return Err(SchemaValidationError::new(
                        child_path,
                        format!(
                            "unknown property '{key}' is forbidden by additionalProperties: false"
                        ),
                    ));
                }
                Some(add_schema @ Value::Object(_)) => {
                    validate_instance_node(add_schema, value, &child_path, depth + 1)?;
                }
                _ => {}
            }
        }
    }

    Ok(())
}

fn validate_array_instance(
    schema: &Map<String, Value>,
    items: &[Value],
    path: &str,
    depth: usize,
) -> Result<(), SchemaValidationError> {
    if let Some(min_items) = schema.get("minItems").and_then(Value::as_u64) {
        if (items.len() as u64) < min_items {
            return Err(SchemaValidationError::new(
                path,
                format!("array has {} items, minimum is {min_items}", items.len()),
            ));
        }
    }
    if let Some(max_items) = schema.get("maxItems").and_then(Value::as_u64) {
        if (items.len() as u64) > max_items {
            return Err(SchemaValidationError::new(
                path,
                format!("array has {} items, maximum is {max_items}", items.len()),
            ));
        }
    }
    if schema.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
        let mut seen = BTreeSet::new();
        for (idx, item) in items.iter().enumerate() {
            let digest = sha256_canonical_json(item);
            if !seen.insert(digest) {
                return Err(SchemaValidationError::new(
                    format!("{path}[{idx}]"),
                    "duplicate array item violates uniqueItems: true",
                ));
            }
        }
    }
    if let Some(item_schema) = schema.get("items") {
        for (idx, item) in items.iter().enumerate() {
            let child_path = format!("{path}[{idx}]");
            validate_instance_node(item_schema, item, &child_path, depth + 1)?;
        }
    }
    Ok(())
}

fn validate_string_instance(
    schema: &Map<String, Value>,
    text: &str,
    path: &str,
) -> Result<(), SchemaValidationError> {
    let len = text.chars().count() as u64;
    if let Some(min_len) = schema.get("minLength").and_then(Value::as_u64) {
        if len < min_len {
            return Err(SchemaValidationError::new(
                path,
                format!("string length {len} is less than minLength {min_len}"),
            ));
        }
    }
    if let Some(max_len) = schema.get("maxLength").and_then(Value::as_u64) {
        if len > max_len {
            return Err(SchemaValidationError::new(
                path,
                format!("string length {len} exceeds maxLength {max_len}"),
            ));
        }
    }
    if schema.get("format").and_then(Value::as_str) == Some("date-time") {
        validate_canonical_utc_timestamp(text)
            .map_err(|reason| SchemaValidationError::new(path, reason))?;
    }
    Ok(())
}

fn compare_json_numbers(
    lhs: &serde_json::Number,
    rhs: &serde_json::Number,
) -> Option<std::cmp::Ordering> {
    if let (Some(a), Some(b)) = (lhs.as_i64(), rhs.as_i64()) {
        return Some(a.cmp(&b));
    }
    if let (Some(a), Some(b)) = (lhs.as_u64(), rhs.as_u64()) {
        return Some(a.cmp(&b));
    }
    if let (Some(a), Some(b)) = (lhs.as_i64(), rhs.as_u64()) {
        return Some(if a < 0 {
            std::cmp::Ordering::Less
        } else {
            (a as u64).cmp(&b)
        });
    }
    if let (Some(a), Some(b)) = (lhs.as_u64(), rhs.as_i64()) {
        return Some(if b < 0 {
            std::cmp::Ordering::Greater
        } else {
            a.cmp(&(b as u64))
        });
    }
    let a = lhs.as_f64().filter(|n| n.is_finite())?;
    let b = rhs.as_f64().filter(|n| n.is_finite())?;
    a.partial_cmp(&b)
}

fn validate_number_instance(
    schema: &Map<String, Value>,
    num: &serde_json::Number,
    path: &str,
) -> Result<(), SchemaValidationError> {
    if num.as_f64().is_none_or(|n| !n.is_finite()) {
        return Err(SchemaValidationError::new(path, "number must be finite"));
    }
    if let Some(min_num) = schema.get("minimum").and_then(Value::as_number) {
        if compare_json_numbers(num, min_num) == Some(std::cmp::Ordering::Less) {
            return Err(SchemaValidationError::new(
                path,
                format!("number {num} is less than minimum {min_num}"),
            ));
        }
    }
    if let Some(max_num) = schema.get("maximum").and_then(Value::as_number) {
        if compare_json_numbers(num, max_num) == Some(std::cmp::Ordering::Greater) {
            return Err(SchemaValidationError::new(
                path,
                format!("number {num} exceeds maximum {max_num}"),
            ));
        }
    }
    if let Some(ex_min) = schema.get("exclusiveMinimum").and_then(Value::as_number) {
        if matches!(
            compare_json_numbers(num, ex_min),
            Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
        ) {
            return Err(SchemaValidationError::new(
                path,
                format!("number {num} must be strictly greater than {ex_min}"),
            ));
        }
    }
    if let Some(ex_max) = schema.get("exclusiveMaximum").and_then(Value::as_number) {
        if matches!(
            compare_json_numbers(num, ex_max),
            Some(std::cmp::Ordering::Greater | std::cmp::Ordering::Equal)
        ) {
            return Err(SchemaValidationError::new(
                path,
                format!("number {num} must be strictly less than {ex_max}"),
            ));
        }
    }
    Ok(())
}

fn matches_json_type(expected: &str, instance: &Value) -> bool {
    match expected {
        "object" => instance.is_object(),
        "array" => instance.is_array(),
        "string" => instance.is_string(),
        "integer" => instance.is_i64() || instance.is_u64(),
        "number" => instance.is_number(),
        "boolean" => instance.is_boolean(),
        "null" => instance.is_null(),
        _ => false,
    }
}

fn describe_json_type(instance: &Value) -> &'static str {
    match instance {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}
