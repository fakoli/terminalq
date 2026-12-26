//! Deterministic tool argument canonicalization, schema validation, SHA-256
//! digesting and safe summary generation for `ToolBroker` (R006, R007).
//!
//! All argument payloads must be closed JSON objects bounded in byte size and
//! nesting depth. Canonicalization recursively sorts object keys matching
//! `crate::harness::sha256_canonical_json` so semantically identical proposals
//! produce identical `CanonicalArgsDigest` bindings for single-use approvals.

use std::fmt;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use terminalq_domain::approval::CanonicalArgsDigest;
use terminalq_domain::policy::contains_sensitive_marker;

use crate::tools::manifest::{
    MAX_SCHEMA_DEPTH, SchemaValidationError, ToolManifest, ToolManifestKey,
    contains_personal_path_or_userinfo,
};

/// Maximum serialized UTF-8 byte size permitted for canonicalized tool arguments.
pub const MAX_CANONICAL_ARGS_BYTES: usize = 65_536;

/// Maximum UTF-8 character length of a sanitized `safe_input_summary`
/// (`contracts/openapi.yaml` `ToolCallReceipt.safe_input_summary`).
pub const MAX_SAFE_INPUT_SUMMARY_LEN: usize = 500;

/// Errors raised while canonicalizing or schema-validating proposed tool arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonicalArgsError {
    NonObjectRoot,
    DepthExceeded {
        max_depth: usize,
    },
    PayloadTooLarge {
        actual_bytes: usize,
        max_bytes: usize,
    },
    ControlCharacterInKeyOrValue {
        path: String,
    },
    SchemaViolation {
        key: ToolManifestKey,
        error: SchemaValidationError,
    },
    SerializationFailed {
        reason: String,
    },
}

impl CanonicalArgsError {
    /// Machine-readable safe reason code suitable for sanitized receipts.
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::NonObjectRoot => "args_non_object_root",
            Self::DepthExceeded { .. } => "args_depth_exceeded",
            Self::PayloadTooLarge { .. } => "args_payload_too_large",
            Self::ControlCharacterInKeyOrValue { .. } => "args_control_character_rejected",
            Self::SchemaViolation { .. } => "args_schema_violation",
            Self::SerializationFailed { .. } => "args_serialization_failed",
        }
    }
}

impl fmt::Display for CanonicalArgsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonObjectRoot => f.write_str("tool arguments root must be a JSON object"),
            Self::DepthExceeded { max_depth } => write!(
                f,
                "tool arguments nesting depth exceeds maximum {max_depth}"
            ),
            Self::PayloadTooLarge {
                actual_bytes,
                max_bytes,
            } => write!(
                f,
                "tool arguments payload ({actual_bytes} bytes) exceeds limit ({max_bytes} bytes)"
            ),
            Self::ControlCharacterInKeyOrValue { path } => write!(
                f,
                "tool arguments contain forbidden control or NUL characters at '{path}'"
            ),
            Self::SchemaViolation { key, error } => {
                write!(f, "tool arguments failed input schema for {key}: {error}")
            }
            Self::SerializationFailed { reason } => {
                write!(f, "failed to serialize canonical tool arguments: {reason}")
            }
        }
    }
}

impl std::error::Error for CanonicalArgsError {}

/// Canonicalized, schema-validated tool arguments paired with their
/// deterministic SHA-256 digest and sanitized structural summary.
#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalizedArgs {
    canonical_value: Value,
    canonical_json: String,
    digest: CanonicalArgsDigest,
    byte_len: usize,
    safe_input_summary: String,
}

impl CanonicalizedArgs {
    /// Canonicalized JSON object (recursively key-sorted).
    pub fn canonical_value(&self) -> &Value {
        &self.canonical_value
    }

    /// Compact canonical JSON string representation.
    pub fn canonical_json(&self) -> &str {
        &self.canonical_json
    }

    /// Lowercase 64-character SHA-256 hex digest of `canonical_json`.
    pub fn digest(&self) -> &CanonicalArgsDigest {
        &self.digest
    }

    /// UTF-8 byte length of `canonical_json`.
    pub const fn byte_len(&self) -> usize {
        self.byte_len
    }

    /// Bounded, credential-free structural summary safe for receipts and logs.
    pub fn safe_input_summary(&self) -> &str {
        &self.safe_input_summary
    }
}

/// Recursively canonicalizes a JSON value (sorted object keys), enforcing
/// depth, size, and control-character safety bounds.
pub fn canonicalize_value(value: &Value) -> Result<Value, CanonicalArgsError> {
    let mut estimated_bytes = 0usize;
    preflight_bounds(value, "$", 0, &mut estimated_bytes)?;
    Ok(canonicalize_node(value))
}

/// Serializes `value` into deterministic canonical UTF-8 JSON bytes and checks
/// [`MAX_CANONICAL_ARGS_BYTES`].
pub fn canonical_json_bytes(value: &Value) -> Result<Vec<u8>, CanonicalArgsError> {
    let canonical = canonicalize_value(value)?;
    let bytes =
        serde_json::to_vec(&canonical).map_err(|err| CanonicalArgsError::SerializationFailed {
            reason: err.to_string(),
        })?;
    if bytes.len() > MAX_CANONICAL_ARGS_BYTES {
        return Err(CanonicalArgsError::PayloadTooLarge {
            actual_bytes: bytes.len(),
            max_bytes: MAX_CANONICAL_ARGS_BYTES,
        });
    }
    Ok(bytes)
}

/// Computes the deterministic SHA-256 [`CanonicalArgsDigest`] for any bounded
/// JSON value.
pub fn compute_canonical_args_digest(
    value: &Value,
) -> Result<CanonicalArgsDigest, CanonicalArgsError> {
    let bytes = canonical_json_bytes(value)?;
    Ok(sha256_digest_bytes(&bytes))
}

/// Canonicalizes `raw_args`, enforces size/depth/control-char bounds, validates
/// against `manifest.input_schema()`, computes the deterministic SHA-256
/// [`CanonicalArgsDigest`], and builds a sanitized `safe_input_summary`.
pub fn canonicalize_and_validate_args(
    manifest: &ToolManifest,
    raw_args: &Value,
) -> Result<CanonicalizedArgs, CanonicalArgsError> {
    if !raw_args.is_object() {
        return Err(CanonicalArgsError::NonObjectRoot);
    }

    let canonical_value = canonicalize_value(raw_args)?;
    let canonical_json = serde_json::to_string(&canonical_value).map_err(|err| {
        CanonicalArgsError::SerializationFailed {
            reason: err.to_string(),
        }
    })?;
    let byte_len = canonical_json.len();
    if byte_len > MAX_CANONICAL_ARGS_BYTES {
        return Err(CanonicalArgsError::PayloadTooLarge {
            actual_bytes: byte_len,
            max_bytes: MAX_CANONICAL_ARGS_BYTES,
        });
    }

    manifest.validate_input(&canonical_value).map_err(|error| {
        CanonicalArgsError::SchemaViolation {
            key: manifest.key(),
            error,
        }
    })?;

    let digest = sha256_digest_bytes(canonical_json.as_bytes());
    let safe_input_summary = build_safe_input_summary(&manifest.key(), &canonical_value, &digest);

    Ok(CanonicalizedArgs {
        canonical_value,
        canonical_json,
        digest,
        byte_len,
        safe_input_summary,
    })
}

/// Builds a bounded, credential-free structural input summary (`1..=500` chars)
/// containing only sanitized tool identity, sanitized top-level key names with
/// JSON type tags, and the leading digest prefix — never raw argument values.
pub fn build_safe_input_summary(
    key: &ToolManifestKey,
    canonical_value: &Value,
    digest: &CanonicalArgsDigest,
) -> String {
    let safe_key_label = format_safe_manifest_key(key);
    let digest_prefix = &digest.as_str()[..12];
    let prefix = format!("tool={safe_key_label} keys=[");
    let suffix = format!("] sha256={digest_prefix}");

    let Some(obj) = canonical_value.as_object() else {
        return truncate_to_chars(
            &format!("tool={safe_key_label} root=non_object sha256={digest_prefix}"),
            MAX_SAFE_INPUT_SUMMARY_LEN,
        );
    };

    if obj.is_empty() {
        return truncate_to_chars(
            &format!("tool={safe_key_label} keys=[] sha256={digest_prefix}"),
            MAX_SAFE_INPUT_SUMMARY_LEN,
        );
    }

    let mut entries: Vec<(&String, &Value)> = obj.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));

    let ellipsis = ",...";
    let max_body_chars = MAX_SAFE_INPUT_SUMMARY_LEN
        .saturating_sub(prefix.chars().count())
        .saturating_sub(suffix.chars().count())
        .saturating_sub(ellipsis.chars().count());

    let mut body = String::new();
    let mut truncated = false;
    for (name, value) in entries {
        let safe_key = sanitize_key_label(name);
        let type_tag = value_type_tag(value);
        let entry = format!("{safe_key}:{type_tag}");
        let sep = if body.is_empty() { 0 } else { 1 };
        if body.chars().count() + sep + entry.chars().count() > max_body_chars {
            truncated = true;
            break;
        }
        if !body.is_empty() {
            body.push(',');
        }
        body.push_str(&entry);
    }
    if truncated {
        if body.is_empty() {
            body.push_str("...");
        } else {
            body.push_str(ellipsis);
        }
    }

    let summary = format!("{prefix}{body}{suffix}");
    truncate_to_chars(&summary, MAX_SAFE_INPUT_SUMMARY_LEN)
}

/// Computes a deterministic fallback digest when proposed arguments are
/// rejected before canonicalization succeeds (for example, oversized payload or
/// malformed non-object root).
pub fn rejected_args_digest(
    key: &ToolManifestKey,
    raw_args: &Value,
    reason_code: &str,
) -> CanonicalArgsDigest {
    if let Ok(digest) = compute_canonical_args_digest(raw_args) {
        return digest;
    }
    let fallback = format!("rejected:{key}:{reason_code}");
    sha256_digest_bytes(fallback.as_bytes())
}

/// Builds a safe bounded input summary when arguments were rejected prior to
/// validation or when the manifest itself was rejected.
pub fn build_rejected_input_summary(key: &ToolManifestKey, reason_code: &str) -> String {
    let safe_key_label = format_safe_manifest_key(key);
    let summary = format!("tool={safe_key_label} rejected={reason_code}");
    truncate_to_chars(&summary, MAX_SAFE_INPUT_SUMMARY_LEN)
}

fn preflight_bounds(
    value: &Value,
    path: &str,
    depth: usize,
    estimated_bytes: &mut usize,
) -> Result<(), CanonicalArgsError> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(CanonicalArgsError::DepthExceeded {
            max_depth: MAX_SCHEMA_DEPTH,
        });
    }
    // Fail fast on clearly oversized payloads before deep cloning.
    let soft_limit = MAX_CANONICAL_ARGS_BYTES.saturating_mul(2);
    match value {
        Value::Null => *estimated_bytes = estimated_bytes.saturating_add(4),
        Value::Bool(flag) => {
            *estimated_bytes = estimated_bytes.saturating_add(if *flag { 4 } else { 5 });
        }
        Value::Number(num) => {
            *estimated_bytes = estimated_bytes.saturating_add(num.to_string().len());
        }
        Value::String(text) => {
            if text
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
            {
                return Err(CanonicalArgsError::ControlCharacterInKeyOrValue {
                    path: path.to_owned(),
                });
            }
            *estimated_bytes = estimated_bytes.saturating_add(text.len().saturating_add(2));
        }
        Value::Array(items) => {
            *estimated_bytes = estimated_bytes.saturating_add(2);
            if *estimated_bytes > soft_limit {
                return Err(CanonicalArgsError::PayloadTooLarge {
                    actual_bytes: *estimated_bytes,
                    max_bytes: MAX_CANONICAL_ARGS_BYTES,
                });
            }
            for (idx, item) in items.iter().enumerate() {
                let child_path = format!("{path}[{idx}]");
                preflight_bounds(item, &child_path, depth + 1, estimated_bytes)?;
                *estimated_bytes = estimated_bytes.saturating_add(1);
                if *estimated_bytes > soft_limit {
                    return Err(CanonicalArgsError::PayloadTooLarge {
                        actual_bytes: *estimated_bytes,
                        max_bytes: MAX_CANONICAL_ARGS_BYTES,
                    });
                }
            }
        }
        Value::Object(map) => {
            *estimated_bytes = estimated_bytes.saturating_add(2);
            if *estimated_bytes > soft_limit {
                return Err(CanonicalArgsError::PayloadTooLarge {
                    actual_bytes: *estimated_bytes,
                    max_bytes: MAX_CANONICAL_ARGS_BYTES,
                });
            }
            for (k, v) in map {
                if k.chars().any(char::is_control) {
                    return Err(CanonicalArgsError::ControlCharacterInKeyOrValue {
                        path: path.to_owned(),
                    });
                }
                *estimated_bytes = estimated_bytes.saturating_add(k.len().saturating_add(4));
                if *estimated_bytes > soft_limit {
                    return Err(CanonicalArgsError::PayloadTooLarge {
                        actual_bytes: *estimated_bytes,
                        max_bytes: MAX_CANONICAL_ARGS_BYTES,
                    });
                }
                let child_path = format!("{path}.{k}");
                preflight_bounds(v, &child_path, depth + 1, estimated_bytes)?;
            }
        }
    }
    if *estimated_bytes > soft_limit {
        return Err(CanonicalArgsError::PayloadTooLarge {
            actual_bytes: *estimated_bytes,
            max_bytes: MAX_CANONICAL_ARGS_BYTES,
        });
    }
    Ok(())
}

fn canonicalize_node(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            let mut sorted = Map::with_capacity(entries.len());
            for (k, v) in entries {
                sorted.insert(k.clone(), canonicalize_node(v));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_node).collect()),
        other => other.clone(),
    }
}

fn sha256_digest_bytes(bytes: &[u8]) -> CanonicalArgsDigest {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    CanonicalArgsDigest::parse(hex)
        .expect("SHA-256 hex digest is always 64 lowercase hexadecimal characters")
}

fn format_safe_manifest_key(key: &ToolManifestKey) -> String {
    let safe_tool_id = sanitize_key_label(key.tool_id.as_str());
    let safe_version = sanitize_version_label(key.version.as_str());
    format!("{safe_tool_id}@{safe_version}")
}

fn sanitize_version_label(version: &str) -> String {
    if version.trim().is_empty()
        || version.len() > 64
        || contains_sensitive_marker(version)
        || contains_personal_path_or_userinfo(version)
        || !version
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '+' | '-'))
    {
        "[redacted]".to_owned()
    } else {
        version.to_owned()
    }
}

fn sanitize_key_label(name: &str) -> String {
    if name.trim().is_empty()
        || name.len() > 64
        || contains_sensitive_marker(name)
        || contains_personal_path_or_userinfo(name)
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
    {
        "[redacted]".to_owned()
    } else {
        name.to_owned()
    }
}

fn value_type_tag(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "num",
        Value::String(_) => "str",
        Value::Array(_) => "arr",
        Value::Object(_) => "obj",
    }
}

fn truncate_to_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    value.chars().take(max_chars).collect()
}
