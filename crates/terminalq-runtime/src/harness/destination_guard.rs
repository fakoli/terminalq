//! Fail-closed destination, loopback endpoint and anti-substitution guard.
//!
//! Enforces R003 and R005/D007 across all harness adapters:
//! - Local processing is the default; external destinations without consent and
//!   all external/paid destinations in v1 are explicitly refused.
//! - Live network endpoints must be canonical IPv4 loopback (`http://127.0.0.1:<port>`)
//!   with zero DNS lookups, zero `localhost` ambiguity, zero userinfo, and zero
//!   HTTP redirect following.
//! - Silent harness or model substitutions are detected and rejected rather than
//!   routed elsewhere or satisfied with synthetic output.

use std::collections::BTreeSet;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use terminalq_domain::bot::{
    DEFAULT_LOCAL_ENDPOINT_ID, HarnessId, ModelSelection, ProcessingDestination,
    ProcessingPolicyError,
};

use crate::harness::events::{AuthorizationDenialReason, TerminalOutcomeDetail};
use crate::harness::{HarnessExecutionRequest, HarnessStartError};

/// Ambient paid-API credential environment variable names that must never
/// activate paid or external processing destinations.
pub const FORBIDDEN_PAID_API_ENV_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "XAI_API_KEY",
    "MISTRAL_API_KEY",
    "COHERE_API_KEY",
];

/// Validated canonical IPv4 loopback HTTP endpoint (`http://127.0.0.1:<port>[/base]`).
///
/// Constructing a `LoopbackEndpoint` requires passing [`DestinationGuard::validate_loopback_url`],
/// guaranteeing zero DNS resolution, zero non-loopback hosts, zero userinfo, and
/// zero query/fragment or header-injection characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LoopbackEndpoint {
    addr: SocketAddrV4,
    base_path: String,
}

impl LoopbackEndpoint {
    /// Canonical `127.0.0.1:<port>` socket address.
    pub const fn socket_addr(&self) -> SocketAddrV4 {
        self.addr
    }

    /// Validated non-zero TCP port.
    pub const fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Optional normalized base path without trailing slash (for example `""` or `"/anvil"`).
    pub fn base_path(&self) -> &str {
        &self.base_path
    }

    /// Host header value (`127.0.0.1:<port>`).
    pub fn host_header(&self) -> String {
        format!("{}:{}", self.addr.ip(), self.addr.port())
    }

    /// Builds an HTTP/1.1 request target combining `base_path` with a leading-slash `suffix`.
    pub fn request_target(&self, suffix: &str) -> String {
        debug_assert!(suffix.starts_with('/'));
        if self.base_path.is_empty() {
            suffix.to_owned()
        } else {
            format!("{}{}", self.base_path, suffix)
        }
    }

    /// Canonical display URL (`http://127.0.0.1:<port>[/base]`).
    pub fn canonical_url(&self) -> String {
        format!("http://{}{}", self.host_header(), self.base_path)
    }
}

impl fmt::Display for LoopbackEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical_url())
    }
}

/// Fail-closed violation returned by [`DestinationGuard`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestinationGuardError {
    PolicyDenied(ProcessingPolicyError),
    ExternalDestinationDisabledInV1 {
        destination_id: String,
    },
    PaidApiDisabledInV1 {
        provider_id: String,
    },
    LocalEndpointNotPermitted {
        endpoint_id: String,
        allowed: BTreeSet<String>,
    },
    InvalidEndpointUrl {
        reason: String,
    },
    NonLoopbackEndpoint {
        host: String,
    },
    RedirectForbidden {
        status_code: u16,
        location: Option<String>,
    },
    MissingActualModelIdentity,
    SilentModelSubstitution {
        selected: ModelSelection,
        actual_model_id: String,
    },
    SilentHarnessSubstitution {
        selected: HarnessId,
        actual: HarnessId,
    },
}

impl DestinationGuardError {
    /// Converts this guard failure into a typed [`HarnessStartError`].
    pub fn to_start_error(
        &self,
        requested_harness: HarnessId,
        requested_model: ModelSelection,
    ) -> HarnessStartError {
        match self {
            Self::SilentModelSubstitution { .. }
            | Self::SilentHarnessSubstitution { .. }
            | Self::MissingActualModelIdentity => HarnessStartError::UnavailableSelection {
                requested_harness,
                requested_model,
                reason: self.to_string(),
            },
            Self::PolicyDenied(_)
            | Self::ExternalDestinationDisabledInV1 { .. }
            | Self::PaidApiDisabledInV1 { .. }
            | Self::LocalEndpointNotPermitted { .. }
            | Self::InvalidEndpointUrl { .. }
            | Self::NonLoopbackEndpoint { .. }
            | Self::RedirectForbidden { .. } => HarnessStartError::AuthorizationDenied {
                reason: AuthorizationDenialReason::ProcessingPolicyDenied,
                message: self.to_string(),
            },
        }
    }

    /// Converts this guard failure into a typed [`TerminalOutcomeDetail`].
    pub fn to_terminal_detail(
        &self,
        requested_harness: HarnessId,
        requested_model: ModelSelection,
    ) -> TerminalOutcomeDetail {
        match self {
            Self::SilentModelSubstitution { .. } | Self::SilentHarnessSubstitution { .. } => {
                TerminalOutcomeDetail::UnavailableSelection {
                    requested_harness,
                    requested_model,
                    reason: self.to_string(),
                }
            }
            Self::MissingActualModelIdentity => TerminalOutcomeDetail::InvalidOutput {
                reason: self.to_string(),
            },
            Self::PolicyDenied(_)
            | Self::ExternalDestinationDisabledInV1 { .. }
            | Self::PaidApiDisabledInV1 { .. }
            | Self::LocalEndpointNotPermitted { .. }
            | Self::InvalidEndpointUrl { .. }
            | Self::NonLoopbackEndpoint { .. }
            | Self::RedirectForbidden { .. } => TerminalOutcomeDetail::AuthorizationDenied {
                reason: AuthorizationDenialReason::ProcessingPolicyDenied,
                message: self.to_string(),
            },
        }
    }
}

impl fmt::Display for DestinationGuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PolicyDenied(err) => write!(f, "processing policy denied destination: {err}"),
            Self::ExternalDestinationDisabledInV1 { destination_id } => write!(
                f,
                "external processing destination {destination_id} is disabled in v1 local-only mode"
            ),
            Self::PaidApiDisabledInV1 { provider_id } => write!(
                f,
                "paid API processing for provider {provider_id} is disabled in v1"
            ),
            Self::LocalEndpointNotPermitted {
                endpoint_id,
                allowed,
            } => {
                let allowed_list = allowed.iter().cloned().collect::<Vec<_>>().join(", ");
                write!(
                    f,
                    "local endpoint {endpoint_id} is not permitted by destination guard (allowed: [{allowed_list}])"
                )
            }
            Self::InvalidEndpointUrl { reason } => {
                write!(f, "invalid loopback endpoint URL: {reason}")
            }
            Self::NonLoopbackEndpoint { host } => write!(
                f,
                "destination host {host:?} is refused; only canonical IPv4 loopback 127.0.0.1 is permitted"
            ),
            Self::RedirectForbidden {
                status_code,
                location,
            } => match location {
                Some(loc) => write!(
                    f,
                    "HTTP {status_code} redirect to {loc:?} is forbidden by destination guard"
                ),
                None => write!(
                    f,
                    "HTTP {status_code} redirect is forbidden by destination guard"
                ),
            },
            Self::MissingActualModelIdentity => {
                f.write_str("upstream response omitted actual model identity")
            }
            Self::SilentModelSubstitution {
                selected,
                actual_model_id,
            } => write!(
                f,
                "silent model substitution rejected: selected {}:{}, upstream returned {}",
                selected.provider_alias(),
                selected.model_id(),
                actual_model_id
            ),
            Self::SilentHarnessSubstitution { selected, actual } => write!(
                f,
                "silent harness substitution rejected: selected {selected}, actual {actual}"
            ),
        }
    }
}

impl std::error::Error for DestinationGuardError {}

/// Policy and network destination guard enforced before and after adapter I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestinationGuard {
    allowed_local_endpoints: BTreeSet<String>,
}

impl Default for DestinationGuard {
    fn default() -> Self {
        Self::v1_local_default()
    }
}

impl DestinationGuard {
    /// Strict v1 local-only guard permitting only `local_anvil`.
    pub fn v1_local_default() -> Self {
        Self {
            allowed_local_endpoints: BTreeSet::from([DEFAULT_LOCAL_ENDPOINT_ID.to_owned()]),
        }
    }

    /// Strict v1 local-only guard permitting an explicit set of local endpoint IDs.
    pub fn v1_local_only<I, S>(allowed_local_endpoints: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            allowed_local_endpoints: allowed_local_endpoints
                .into_iter()
                .map(Into::into)
                .filter(|id| !id.trim().is_empty())
                .collect(),
        }
    }

    /// Returns the set of local endpoint identifiers permitted by this guard.
    pub fn allowed_local_endpoints(&self) -> &BTreeSet<String> {
        &self.allowed_local_endpoints
    }

    /// True when the environment variable name belongs to the forbidden paid-API key list.
    pub fn is_forbidden_paid_env_var(name: &str) -> bool {
        let upper = name.to_ascii_uppercase();
        FORBIDDEN_PAID_API_ENV_VARS.contains(&upper.as_str()) || upper.ends_with("_API_KEY")
    }

    /// Evaluates the request's processing policy, disclosure consent, v1 local-only
    /// restriction and allowed local endpoint IDs.
    pub fn authorize_request(
        &self,
        request: &HarnessExecutionRequest,
    ) -> Result<ProcessingDestination, DestinationGuardError> {
        let resolved = request
            .bot_definition
            .processing_policy()
            .authorize_destination(
                request.requested_destination.as_ref(),
                request.disclosure_authorization.as_ref(),
                request.disclosure_data_scope.as_deref(),
                request.active_policy_revision,
            )
            .map_err(DestinationGuardError::PolicyDenied)?;

        match &resolved {
            ProcessingDestination::Local { endpoint_id } => {
                if !self.allowed_local_endpoints.contains(endpoint_id) {
                    return Err(DestinationGuardError::LocalEndpointNotPermitted {
                        endpoint_id: endpoint_id.clone(),
                        allowed: self.allowed_local_endpoints.clone(),
                    });
                }
                Ok(resolved)
            }
            ProcessingDestination::External { destination_id } => {
                Err(DestinationGuardError::ExternalDestinationDisabledInV1 {
                    destination_id: destination_id.clone(),
                })
            }
            ProcessingDestination::PaidApi { provider_id, .. } => {
                Err(DestinationGuardError::PaidApiDisabledInV1 {
                    provider_id: provider_id.clone(),
                })
            }
        }
    }

    /// Strictly parses and validates a loopback HTTP endpoint URL.
    ///
    /// Only canonical IPv4 loopback URLs of the form `http://127.0.0.1:<port>[/path]`
    /// are accepted. Hostnames (including `localhost`), IPv6, non-loopback IPv4,
    /// `https://`, userinfo (`@`), queries (`?`), fragments (`#`), path traversal (`..`)
    /// and control characters are rejected fail-closed.
    pub fn validate_loopback_url(url: &str) -> Result<LoopbackEndpoint, DestinationGuardError> {
        if url.is_empty() {
            return Err(DestinationGuardError::InvalidEndpointUrl {
                reason: "endpoint URL must not be empty".to_owned(),
            });
        }
        if url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
            return Err(DestinationGuardError::InvalidEndpointUrl {
                reason: "endpoint URL must not contain whitespace or control characters".to_owned(),
            });
        }
        if url.contains('@') || url.contains('?') || url.contains('#') || url.contains('\\') {
            return Err(DestinationGuardError::InvalidEndpointUrl {
                reason: "endpoint URL must not contain userinfo, query, fragment or backslashes"
                    .to_owned(),
            });
        }

        let rest = url.strip_prefix("http://").ok_or_else(|| {
            DestinationGuardError::InvalidEndpointUrl {
                reason: "only plain http://127.0.0.1:<port> loopback URLs are permitted".to_owned(),
            }
        })?;

        let (authority, raw_path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };

        if authority.is_empty() {
            return Err(DestinationGuardError::InvalidEndpointUrl {
                reason: "endpoint URL is missing authority".to_owned(),
            });
        }

        let (host, port_str) = authority.rsplit_once(':').ok_or_else(|| {
            DestinationGuardError::InvalidEndpointUrl {
                reason: "loopback endpoint must specify an explicit TCP port".to_owned(),
            }
        })?;

        if host != "127.0.0.1" {
            return Err(DestinationGuardError::NonLoopbackEndpoint {
                host: host.to_owned(),
            });
        }

        if port_str.is_empty()
            || (port_str.len() > 1 && port_str.starts_with('0'))
            || !port_str.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(DestinationGuardError::InvalidEndpointUrl {
                reason: "loopback endpoint port must be a canonical decimal TCP port".to_owned(),
            });
        }
        let port: u16 =
            port_str
                .parse()
                .map_err(|_| DestinationGuardError::InvalidEndpointUrl {
                    reason: "loopback endpoint port out of range (1..=65535)".to_owned(),
                })?;
        if port == 0 {
            return Err(DestinationGuardError::InvalidEndpointUrl {
                reason: "loopback endpoint port must be non-zero".to_owned(),
            });
        }

        let base_path = normalize_and_validate_base_path(raw_path)?;

        Ok(LoopbackEndpoint {
            addr: SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
            base_path,
        })
    }

    /// Validates that a live connected peer socket address is canonical `127.0.0.1:<port>`.
    pub fn validate_socket_addr(addr: SocketAddr) -> Result<SocketAddrV4, DestinationGuardError> {
        match addr {
            SocketAddr::V4(v4) if *v4.ip() == Ipv4Addr::LOCALHOST && v4.port() != 0 => Ok(v4),
            other => Err(DestinationGuardError::NonLoopbackEndpoint {
                host: other.ip().to_string(),
            }),
        }
    }

    /// Rejects any HTTP `3xx` redirect status to prevent SSRF or off-loopback routing.
    pub fn reject_redirect(
        status_code: u16,
        location: Option<&str>,
    ) -> Result<(), DestinationGuardError> {
        if (300..=399).contains(&status_code) {
            return Err(DestinationGuardError::RedirectForbidden {
                status_code,
                location: location.map(sanitize_location_for_error),
            });
        }
        Ok(())
    }

    /// Verifies that the upstream-reported model identifier matches the exact selected
    /// model, preventing silent model substitution (R003).
    pub fn verify_no_model_substitution(
        selected: &ModelSelection,
        actual_model_id: &str,
    ) -> Result<ModelSelection, DestinationGuardError> {
        if actual_model_id.trim().is_empty() {
            return Err(DestinationGuardError::MissingActualModelIdentity);
        }
        if actual_model_id != selected.model_id() {
            return Err(DestinationGuardError::SilentModelSubstitution {
                selected: selected.clone(),
                actual_model_id: actual_model_id.to_owned(),
            });
        }
        ModelSelection::new(selected.provider_alias(), actual_model_id).map_err(|_| {
            DestinationGuardError::SilentModelSubstitution {
                selected: selected.clone(),
                actual_model_id: actual_model_id.to_owned(),
            }
        })
    }

    /// Verifies that the executing harness matches the selected harness.
    pub fn verify_no_harness_substitution(
        selected: &HarnessId,
        actual: &HarnessId,
    ) -> Result<(), DestinationGuardError> {
        if selected != actual {
            return Err(DestinationGuardError::SilentHarnessSubstitution {
                selected: selected.clone(),
                actual: actual.clone(),
            });
        }
        Ok(())
    }
}

fn normalize_and_validate_base_path(raw_path: &str) -> Result<String, DestinationGuardError> {
    if raw_path.is_empty() || raw_path == "/" {
        return Ok(String::new());
    }
    if !raw_path.starts_with('/') || raw_path.contains("//") {
        return Err(DestinationGuardError::InvalidEndpointUrl {
            reason: "endpoint base path must start with '/' and contain no empty segments"
                .to_owned(),
        });
    }
    let trimmed = raw_path.trim_end_matches('/');
    for segment in trimmed.split('/').skip(1) {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(DestinationGuardError::InvalidEndpointUrl {
                reason: "endpoint base path must not contain empty or traversal segments"
                    .to_owned(),
            });
        }
        if !segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(DestinationGuardError::InvalidEndpointUrl {
                reason: "endpoint base path contains unsupported characters".to_owned(),
            });
        }
    }
    Ok(trimmed.to_owned())
}

fn sanitize_location_for_error(location: &str) -> String {
    // Strip query parameters and fragments to prevent leaking tokens or secrets in diagnostics.
    let without_query_or_frag = location.split(['?', '#']).next().unwrap_or("");
    // Strip any userinfo@ from scheme://userinfo@host/path.
    let redacted_authority = if let Some(scheme_end) = without_query_or_frag.find("://") {
        let prefix = &without_query_or_frag[..scheme_end + 3];
        let rest = &without_query_or_frag[scheme_end + 3..];
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        if let Some((_, host_part)) = authority.rsplit_once('@') {
            format!("{prefix}[REDACTED]@{host_part}{path}")
        } else {
            without_query_or_frag.to_owned()
        }
    } else if let Some((_, after_at)) = without_query_or_frag.rsplit_once('@') {
        format!("[REDACTED]@{after_at}")
    } else {
        without_query_or_frag.to_owned()
    };

    redacted_authority
        .chars()
        .filter(|ch| !ch.is_control())
        .take(128)
        .collect()
}
