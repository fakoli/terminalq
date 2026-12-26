//! Network, credential, filesystem and adapter-fallthrough isolation guards for
//! deterministic synthetic qualification.
//!
//! During synthetic qualification, external networking and real credential
//! access are blocked by default. Only explicitly registered local loopback
//! application and test-harness endpoints are permitted, and missing scripted
//! adapter responses fail explicitly rather than falling through to a live
//! integration. Every error and audit record is redacted so private data and
//! secret values cannot leak across boundary failures.

use crate::evidence::{ArtifactKind, CheckStatus, EvidenceManifest, RevisionPin};
use crate::fixtures::{
    FixtureError, QualificationFixture, canonical_sha256, validate_offline_value,
};
use crate::harness::{
    CanonicalQualificationOutcome, HarnessConfig, HarnessError, LoopbackServerHandle,
    SyntheticQualificationHarness, execute_qualification_on_harness,
};
use crate::live::{
    LiveAuthorization, LiveGateError, LiveVerificationGate, ReleaseCapabilityInventory,
};
use crate::promotion::{PromotionDecision, PromotionError, PromotionGate};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use terminalq_api::config::{AppConfig, Mode, env_home};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream as TokioTcpStream;

/// Default timeout applied to permitted local loopback connections.
pub const DEFAULT_LOCAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Maximum bounded response size accepted from a permitted local HTTP endpoint.
pub const MAX_LOCAL_HTTP_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum bounded file size read through [`IsolatedPathPolicy`].
pub const MAX_ISOLATED_FILE_BYTES: u64 = 1024 * 1024;

/// Strictly allowlisted non-secret process environment variables permitted during
/// synthetic qualification and child-process execution.
pub const ALLOWED_SYNTHETIC_ENV_VARS: &[&str] = &[
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TERM",
    "TMPDIR",
    "TEMP",
    "TMP",
    "RUST_LOG",
    "RUST_BACKTRACE",
    "NO_COLOR",
];

const LIVE_MODE_ENV_VARS: &[&str] = &[
    "TERMINALQ_LIVE_OPT_IN",
    "TERMINALQ_LIVE_ENDPOINT",
    "TERMINALQ_MODE",
    "TERMINALQ_HOME",
    "TERMINALQ_BROWSER",
];

const PROXY_ENV_VARS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "FTP_PROXY",
    "NO_PROXY",
    "SOCKS_PROXY",
];

const EXACT_CREDENTIAL_ENV_VARS: &[&str] = &[
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "GPG_AGENT_INFO",
    "KUBECONFIG",
    "DOCKER_CONFIG",
    "NETRC",
    "NPM_CONFIG_USERCONFIG",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "AWS_PROFILE",
    "AWS_DEFAULT_PROFILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CONFIG_FILE",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "AZURE_CONFIG_DIR",
    "GH_CONFIG_DIR",
];

const CREDENTIAL_ENV_FRAGMENTS: &[&str] = &[
    "API_KEY",
    "APIKEY",
    "SECRET",
    "TOKEN",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "PRIVATE_KEY",
    "PRIVATEKEY",
    "AUTH",
    "BEARER",
    "OAUTH",
    "COOKIE",
    "SESSION",
    "JWT",
    "KEYRING",
    "KEYCHAIN",
];

const FORBIDDEN_HTTP_CREDENTIAL_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "x-api-key",
    "api-key",
    "x-auth-token",
    "x-access-token",
    "x-secret-key",
    "x-amz-security-token",
    "x-goog-api-key",
];

const FORBIDDEN_QUERY_CREDENTIAL_EXACT_KEYS: &[&str] = &["key", "auth", "authorization", "session"];

const FORBIDDEN_QUERY_CREDENTIAL_FRAGMENTS: &[&str] = &[
    "apikey",
    "token",
    "secret",
    "password",
    "passwd",
    "privatekey",
    "bearer",
    "cookie",
    "jwt",
];

const FORBIDDEN_CREDENTIAL_PATH_SEGMENTS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".docker",
    ".config",
    ".env",
    ".netrc",
    ".git-credentials",
    ".npmrc",
    ".pypirc",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
    "credentials",
    "token.json",
    "auth.json",
];

const FORBIDDEN_CREDENTIAL_EXTENSIONS: &[&str] = &["pem", "key", "p12", "pfx", "jks", "kdbx"];

/// Credential-free classification explaining why an outbound network attempt was blocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkBlockReason {
    NonLoopbackAddress,
    UnregisteredLoopbackEndpoint,
    DnsHostnameForbidden,
    DisallowedScheme,
    InvalidPort,
    EmbeddedCredentialsForbidden,
    ForbiddenCredentialHeader,
    HostHeaderMismatch,
    OriginHeaderMismatch,
    MalformedEndpoint,
}

impl NetworkBlockReason {
    /// Stable machine-readable code safe for logs and canonical audit records.
    pub const fn code(self) -> &'static str {
        match self {
            Self::NonLoopbackAddress => "non_loopback_address",
            Self::UnregisteredLoopbackEndpoint => "unregistered_loopback_endpoint",
            Self::DnsHostnameForbidden => "dns_hostname_forbidden",
            Self::DisallowedScheme => "disallowed_scheme",
            Self::InvalidPort => "invalid_port",
            Self::EmbeddedCredentialsForbidden => "embedded_credentials_forbidden",
            Self::ForbiddenCredentialHeader => "forbidden_credential_header",
            Self::HostHeaderMismatch => "host_header_mismatch",
            Self::OriginHeaderMismatch => "origin_header_mismatch",
            Self::MalformedEndpoint => "malformed_endpoint",
        }
    }

    const fn message(self) -> &'static str {
        match self {
            Self::NonLoopbackAddress => {
                "outbound connection to non-loopback address is blocked during synthetic qualification"
            }
            Self::UnregisteredLoopbackEndpoint => {
                "loopback endpoint is not a registered local application or test-harness listener"
            }
            Self::DnsHostnameForbidden => {
                "hostname and DNS resolution are blocked during synthetic qualification"
            }
            Self::DisallowedScheme => {
                "only plain local http:// endpoints registered by the qualification harness are permitted"
            }
            Self::InvalidPort => "network endpoint must specify a non-zero local port",
            Self::EmbeddedCredentialsForbidden => {
                "embedded URL credentials or secret query parameters are forbidden"
            }
            Self::ForbiddenCredentialHeader => {
                "real authorization or API-key HTTP headers are blocked during synthetic qualification"
            }
            Self::HostHeaderMismatch => {
                "HTTP Host header does not match the registered local loopback endpoint"
            }
            Self::OriginHeaderMismatch => {
                "HTTP Origin header does not match the registered local loopback origin"
            }
            Self::MalformedEndpoint => "network endpoint or HTTP request framing is malformed",
        }
    }
}

impl fmt::Display for NetworkBlockReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

/// Credential-free classification explaining why a credential or filesystem access was blocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialBlockReason {
    CredentialEnvironmentVariable,
    LiveModeConfiguration,
    ProxyConfiguration,
    NonAllowlistedEnvironmentVariable,
    LiveStateAccessForbidden,
    RealCredentialPathForbidden,
    SymlinkEscapeForbidden,
    PathTraversalForbidden,
    OutsideIsolatedRoot,
}

impl CredentialBlockReason {
    /// Stable machine-readable code safe for logs and canonical audit records.
    pub const fn code(self) -> &'static str {
        match self {
            Self::CredentialEnvironmentVariable => "credential_environment_variable",
            Self::LiveModeConfiguration => "live_mode_configuration",
            Self::ProxyConfiguration => "proxy_configuration",
            Self::NonAllowlistedEnvironmentVariable => "non_allowlisted_environment_variable",
            Self::LiveStateAccessForbidden => "live_state_access_forbidden",
            Self::RealCredentialPathForbidden => "real_credential_path_forbidden",
            Self::SymlinkEscapeForbidden => "symlink_escape_forbidden",
            Self::PathTraversalForbidden => "path_traversal_forbidden",
            Self::OutsideIsolatedRoot => "outside_isolated_root",
        }
    }

    const fn message(self) -> &'static str {
        match self {
            Self::CredentialEnvironmentVariable => {
                "access to credential environment variables is blocked during synthetic qualification"
            }
            Self::LiveModeConfiguration => {
                "live-mode environment configuration is blocked during synthetic qualification"
            }
            Self::ProxyConfiguration => {
                "network proxy environment configuration is blocked during synthetic qualification"
            }
            Self::NonAllowlistedEnvironmentVariable => {
                "environment variable is outside the synthetic qualification allowlist"
            }
            Self::LiveStateAccessForbidden => {
                "access to live state storage is blocked during synthetic qualification"
            }
            Self::RealCredentialPathForbidden => {
                "access to real credential files or directories is blocked during synthetic qualification"
            }
            Self::SymlinkEscapeForbidden => {
                "symlink traversal is blocked during synthetic qualification"
            }
            Self::PathTraversalForbidden => {
                "parent-directory path traversal is blocked during synthetic qualification"
            }
            Self::OutsideIsolatedRoot => {
                "filesystem access outside the isolated synthetic root is blocked"
            }
        }
    }
}

impl fmt::Display for CredentialBlockReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

/// Fail-closed, credential-free isolation error. Neither `Display` nor `Debug`
/// echoes raw URLs, headers, environment values, file contents or private payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IsolationError {
    NetworkBlocked(NetworkBlockReason),
    CredentialBlocked(CredentialBlockReason),
    MissingScriptedResponse { adapter: String, operation: String },
    ForbiddenFixtureContent(&'static str),
    InvalidPolicy(&'static str),
    LocalTransportFailed(&'static str),
    LiveGateMisconfigured(&'static str),
}

impl fmt::Display for IsolationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NetworkBlocked(reason) => {
                write!(formatter, "network isolation blocked: {reason}")
            }
            Self::CredentialBlocked(reason) => {
                write!(formatter, "credential isolation blocked: {reason}")
            }
            Self::MissingScriptedResponse { adapter, operation } => write!(
                formatter,
                "synthetic adapter {adapter:?} has no scripted response for operation {operation:?}; live fallthrough is blocked"
            ),
            Self::ForbiddenFixtureContent(detail) => {
                write!(
                    formatter,
                    "synthetic isolation rejected fixture content: {detail}"
                )
            }
            Self::InvalidPolicy(detail) => {
                write!(formatter, "invalid synthetic isolation policy: {detail}")
            }
            Self::LocalTransportFailed(detail) => {
                write!(
                    formatter,
                    "permitted local loopback transport failed: {detail}"
                )
            }
            Self::LiveGateMisconfigured(detail) => {
                write!(
                    formatter,
                    "synthetic live-gate isolation violation: {detail}"
                )
            }
        }
    }
}

impl std::error::Error for IsolationError {}

/// Combined error returned by [`execute_isolated_qualification_run`].
#[derive(Debug)]
pub enum IsolatedRunError {
    Isolation(IsolationError),
    Harness(HarnessError),
}

impl fmt::Display for IsolatedRunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Isolation(error) => error.fmt(formatter),
            Self::Harness(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for IsolatedRunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Isolation(error) => Some(error),
            Self::Harness(error) => Some(error),
        }
    }
}

impl From<IsolationError> for IsolatedRunError {
    fn from(error: IsolationError) -> Self {
        Self::Isolation(error)
    }
}

impl From<HarnessError> for IsolatedRunError {
    fn from(error: HarnessError) -> Self {
        Self::Harness(error)
    }
}

/// Decision recorded in the deterministic isolation audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationDecision {
    Allowed,
    Blocked,
}

/// Isolation boundary surface exercised by an audit entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationSurface {
    Network,
    Environment,
    Filesystem,
    Adapter,
    LiveGate,
}

/// Credential-free audit entry produced for every checked isolation decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolationAuditEvent {
    pub seq: u64,
    pub surface: IsolationSurface,
    pub decision: IsolationDecision,
    pub reason: String,
}

/// Explicit honesty classification for what an [`IsolationGuard`] enforces.
///
/// [`IsolationGuard`] enforces deny-all network, environment, filesystem and
/// scripted-adapter policies cooperatively across harness entrypoints and
/// sanitized child-process launches; it does not install kernel-level
/// seccomp/network-namespace filters over arbitrary in-process sockets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationEnforcementScope {
    #[default]
    CooperativeHarnessGuard,
}

/// Canonical summary of isolation checks performed during a qualification run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolationSummary {
    #[serde(default)]
    pub enforcement_scope: IsolationEnforcementScope,
    #[serde(default)]
    pub os_socket_sandbox_enforced: bool,
    pub allowed_count: usize,
    pub blocked_network_count: usize,
    pub blocked_credential_count: usize,
    pub blocked_missing_script_count: usize,
    pub blocked_adapter_payload_count: usize,
    pub registered_local_endpoint_count: usize,
    pub live_store_absent: bool,
    pub ambient_blocked_env_counts: BTreeMap<CredentialBlockReason, usize>,
    pub events: Vec<IsolationAuditEvent>,
}

/// Validated local loopback URL authorized by [`NetworkIsolationPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedLocalUrl {
    addr: SocketAddr,
    path_and_query: String,
}

impl AuthorizedLocalUrl {
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn path_and_query(&self) -> &str {
        &self.path_and_query
    }

    pub fn host_header(&self) -> String {
        format_host_header(self.addr)
    }

    pub fn origin(&self) -> String {
        format!("http://{}", self.host_header())
    }
}

/// Strict allowlist policy governing outbound sockets during synthetic qualification.
///
/// Starts completely deny-all. Only concrete canonical loopback endpoints
/// (`127.0.0.1:<port>` or `[::1]:<port>`, non-zero port) explicitly registered
/// by the qualification harness or application are permitted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkIsolationPolicy {
    allowed_endpoints: BTreeSet<SocketAddr>,
}

impl NetworkIsolationPolicy {
    /// Creates a strict deny-all policy with zero permitted endpoints.
    pub fn strict_deny_all() -> Self {
        Self::default()
    }

    /// Registers one local application or test-harness loopback endpoint.
    pub fn allow_loopback_addr(&mut self, addr: SocketAddr) -> Result<(), IsolationError> {
        if !is_canonical_loopback(addr.ip()) {
            return Err(IsolationError::NetworkBlocked(
                NetworkBlockReason::NonLoopbackAddress,
            ));
        }
        if addr.port() == 0 {
            return Err(IsolationError::NetworkBlocked(
                NetworkBlockReason::InvalidPort,
            ));
        }
        self.allowed_endpoints.insert(addr);
        Ok(())
    }

    /// Registers the bound loopback listener owned by a [`LoopbackServerHandle`].
    pub fn allow_loopback_server(
        &mut self,
        server: &LoopbackServerHandle,
    ) -> Result<(), IsolationError> {
        self.allow_loopback_addr(server.addr())
    }

    /// Returns true only when `addr` is an explicitly registered local endpoint.
    pub fn is_allowed(&self, addr: SocketAddr) -> bool {
        self.allowed_endpoints.contains(&addr)
    }

    /// Returns the sorted list of explicitly registered local endpoints.
    pub fn allowed_endpoints(&self) -> Vec<SocketAddr> {
        self.allowed_endpoints.iter().copied().collect()
    }

    /// Authorizes a concrete socket address without opening any socket.
    pub fn authorize_addr(&self, addr: SocketAddr) -> Result<SocketAddr, NetworkBlockReason> {
        if !is_canonical_loopback(addr.ip()) {
            return Err(NetworkBlockReason::NonLoopbackAddress);
        }
        if addr.port() == 0 {
            return Err(NetworkBlockReason::InvalidPort);
        }
        if !self.allowed_endpoints.contains(&addr) {
            return Err(NetworkBlockReason::UnregisteredLoopbackEndpoint);
        }
        Ok(addr)
    }

    /// Authorizes a `host:port` string without ever performing DNS resolution.
    pub fn authorize_host_port(&self, host_port: &str) -> Result<SocketAddr, NetworkBlockReason> {
        if host_port.is_empty()
            || host_port
                .bytes()
                .any(|byte| byte <= 0x20 || byte == 0x7f || byte == b'\\' || byte == b'/')
        {
            return Err(NetworkBlockReason::MalformedEndpoint);
        }
        if host_port.contains('@') {
            return Err(NetworkBlockReason::EmbeddedCredentialsForbidden);
        }
        match host_port.parse::<SocketAddr>() {
            Ok(addr) => self.authorize_addr(addr),
            Err(_) => {
                if looks_like_dns_hostname(host_port) {
                    Err(NetworkBlockReason::DnsHostnameForbidden)
                } else {
                    Err(NetworkBlockReason::MalformedEndpoint)
                }
            }
        }
    }

    /// Strictly parses and authorizes a local `http://<loopback-ip>:<port>/...` URL
    /// without invoking DNS and while rejecting embedded credentials or external hosts.
    pub fn authorize_url(&self, url: &str) -> Result<AuthorizedLocalUrl, NetworkBlockReason> {
        if url.is_empty()
            || url
                .bytes()
                .any(|byte| byte <= 0x20 || byte == 0x7f || byte == b'\\')
        {
            return Err(NetworkBlockReason::MalformedEndpoint);
        }
        let Some((scheme, rest)) = url.split_once("://") else {
            return Err(NetworkBlockReason::MalformedEndpoint);
        };
        if !scheme.eq_ignore_ascii_case("http") {
            return Err(NetworkBlockReason::DisallowedScheme);
        }
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        let remainder = &rest[authority_end..];
        if authority.is_empty() {
            return Err(NetworkBlockReason::MalformedEndpoint);
        }
        if authority.contains('@') {
            return Err(NetworkBlockReason::EmbeddedCredentialsForbidden);
        }

        // Reject fragment or query parameters carrying secret-like keys even on loopback.
        let (path_and_query_raw, fragment_opt) = match remainder.split_once('#') {
            Some((before, fragment)) => (before, Some(fragment)),
            None => (remainder, None),
        };
        if let Some(fragment) = fragment_opt {
            if query_contains_forbidden_credential(fragment) {
                return Err(NetworkBlockReason::EmbeddedCredentialsForbidden);
            }
        }
        if let Some((_, query)) = path_and_query_raw.split_once('?') {
            if query_contains_forbidden_credential(query) {
                return Err(NetworkBlockReason::EmbeddedCredentialsForbidden);
            }
        }

        let addr = self.authorize_host_port(authority)?;
        let path_and_query = match path_and_query_raw.as_bytes().first() {
            None => "/".to_owned(),
            Some(b'/') => path_and_query_raw.to_owned(),
            Some(_) => format!("/{path_and_query_raw}"),
        };
        Ok(AuthorizedLocalUrl {
            addr,
            path_and_query,
        })
    }
}

/// Local HTTP request sent through [`IsolationGuard::send_local_http`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalHttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl LocalHttpRequest {
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: "GET".to_owned(),
            url: url.into(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }
}

/// Bounded HTTP response returned by a permitted local loopback endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalHttpResponse {
    pub status_code: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Snapshot of process environment variables audited and filtered under a
/// default-deny allowlist so synthetic qualification cannot access real
/// credentials, live-mode toggles or proxy overrides.
///
/// `fmt::Debug` is implemented manually to emit only variable counts and
/// credential-free block categories so ambient secrets are never printed.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct IsolatedEnvSnapshot {
    vars: BTreeMap<String, String>,
}

impl fmt::Debug for IsolatedEnvSnapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IsolatedEnvSnapshot")
            .field("total_vars", &self.vars.len())
            .field("blocked_counts", &self.audit_blocked_vars())
            .finish()
    }
}

impl IsolatedEnvSnapshot {
    /// Captures the current process environment (UTF-8 lossy values are never exposed).
    pub fn from_current_process() -> Self {
        let mut vars = BTreeMap::new();
        for (key, value) in std::env::vars_os() {
            let key_text = key.to_string_lossy().into_owned();
            let value_text = value.to_string_lossy().into_owned();
            vars.insert(key_text, value_text);
        }
        Self { vars }
    }

    /// Constructs a deterministic snapshot from explicit key-value pairs for hermetic testing.
    pub fn from_pairs(
        pairs: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>,
    ) -> Self {
        let vars = pairs
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        Self { vars }
    }

    /// Classifies an environment variable name under synthetic isolation rules.
    pub fn classify_var_name(name: &str) -> Result<(), CredentialBlockReason> {
        let upper = name.to_ascii_uppercase();
        if LIVE_MODE_ENV_VARS.contains(&upper.as_str()) || upper.starts_with("TERMINALQ_LIVE_") {
            return Err(CredentialBlockReason::LiveModeConfiguration);
        }
        if PROXY_ENV_VARS.contains(&upper.as_str()) || upper.ends_with("_PROXY") {
            return Err(CredentialBlockReason::ProxyConfiguration);
        }
        if EXACT_CREDENTIAL_ENV_VARS.contains(&upper.as_str())
            || CREDENTIAL_ENV_FRAGMENTS
                .iter()
                .any(|fragment| upper.contains(fragment))
        {
            return Err(CredentialBlockReason::CredentialEnvironmentVariable);
        }
        if ALLOWED_SYNTHETIC_ENV_VARS.contains(&upper.as_str()) {
            Ok(())
        } else {
            Err(CredentialBlockReason::NonAllowlistedEnvironmentVariable)
        }
    }

    /// Counts ambient blocked environment variables by safe category without exposing values.
    pub fn audit_blocked_vars(&self) -> BTreeMap<CredentialBlockReason, usize> {
        let mut counts = BTreeMap::new();
        for key in self.vars.keys() {
            if let Err(reason) = Self::classify_var_name(key) {
                *counts.entry(reason).or_insert(0) += 1;
            }
        }
        counts
    }

    /// Builds a clean, credential-free subprocess environment pinned to synthetic mode
    /// and isolated home directories.
    pub fn sanitized_subprocess_env(
        &self,
        isolated_home: &Path,
        isolated_user_home: &Path,
    ) -> BTreeMap<String, String> {
        let mut sanitized = BTreeMap::new();
        for (key, value) in &self.vars {
            let upper = key.to_ascii_uppercase();
            if Self::classify_var_name(key).is_ok()
                && !matches!(upper.as_str(), "TMPDIR" | "TEMP" | "TMP")
            {
                sanitized.insert(key.clone(), value.clone());
            }
        }
        let isolated_tmp = isolated_home.join("synthetic").join("runtime");
        sanitized.insert(
            "HOME".to_owned(),
            isolated_user_home.to_string_lossy().into_owned(),
        );
        sanitized.insert(
            "TMPDIR".to_owned(),
            isolated_tmp.to_string_lossy().into_owned(),
        );
        sanitized.insert("TERMINALQ_MODE".to_owned(), "synthetic".to_owned());
        sanitized.insert(
            "TERMINALQ_HOME".to_owned(),
            isolated_home.to_string_lossy().into_owned(),
        );
        sanitized.insert("NO_PROXY".to_owned(), "127.0.0.1,::1".to_owned());
        sanitized.insert("no_proxy".to_owned(), "127.0.0.1,::1".to_owned());
        sanitized
    }

    /// Replaces a [`Command`]'s environment with the strictly sanitized synthetic environment.
    pub fn configure_command(
        &self,
        command: &mut Command,
        isolated_home: &Path,
        isolated_user_home: &Path,
    ) {
        command.env_clear();
        command.envs(self.sanitized_subprocess_env(isolated_home, isolated_user_home));
    }

    fn read_checked(&self, name: &str) -> Result<Option<String>, CredentialBlockReason> {
        Self::classify_var_name(name)?;
        Ok(self.vars.get(name).cloned())
    }
}

/// Filesystem containment policy confining synthetic qualification reads strictly
/// to the isolated synthetic state root while blocking live roots, symlinks,
/// parent-directory traversals and real credential files.
///
/// `fmt::Debug` is implemented manually to omit raw operator and filesystem paths.
#[derive(Clone, PartialEq, Eq)]
pub struct IsolatedPathPolicy {
    raw_synthetic_root: PathBuf,
    canonical_synthetic_root: PathBuf,
    raw_live_root: PathBuf,
    canonical_live_root: PathBuf,
    raw_operator_home: PathBuf,
    operator_home: PathBuf,
}

impl fmt::Debug for IsolatedPathPolicy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IsolatedPathPolicy")
            .field("isolated", &true)
            .finish()
    }
}

impl IsolatedPathPolicy {
    /// Builds a containment policy from a validated synthetic [`AppConfig`].
    pub fn for_app_config(config: &AppConfig) -> Result<Self, IsolationError> {
        if config.mode != Mode::Synthetic {
            return Err(IsolationError::CredentialBlocked(
                CredentialBlockReason::LiveModeConfiguration,
            ));
        }
        if !config.modes_are_isolated()
            || !config.modes_are_physically_isolated()
            || !config.state_paths_are_safe()
        {
            return Err(IsolationError::InvalidPolicy(
                "application config failed synthetic isolation and safety checks",
            ));
        }
        let canonical_synthetic_root = fs::canonicalize(&config.synthetic_root).map_err(|_| {
            IsolationError::InvalidPolicy("isolated synthetic root could not be canonicalized")
        })?;
        let canonical_live_root = fs::canonicalize(&config.live_root).map_err(|_| {
            IsolationError::InvalidPolicy("isolated live root could not be canonicalized")
        })?;
        let raw_operator_home = env_home();
        let operator_home = canonicalize_or_parent(&raw_operator_home);
        if paths_overlap(&canonical_synthetic_root, &operator_home)
            || paths_overlap(&canonical_synthetic_root, &canonical_live_root)
        {
            return Err(IsolationError::InvalidPolicy(
                "isolated synthetic root overlaps operator home or live state root",
            ));
        }
        Ok(Self {
            raw_synthetic_root: config.synthetic_root.clone(),
            canonical_synthetic_root,
            raw_live_root: config.live_root.clone(),
            canonical_live_root,
            raw_operator_home,
            operator_home,
        })
    }

    pub fn canonical_synthetic_root(&self) -> &Path {
        &self.canonical_synthetic_root
    }

    /// Authorizes `path` strictly within the isolated synthetic root without reading it.
    pub fn authorize_path(&self, path: &Path) -> Result<PathBuf, CredentialBlockReason> {
        if path.as_os_str().is_empty() || path.as_os_str().as_encoded_bytes().contains(&0) {
            return Err(CredentialBlockReason::OutsideIsolatedRoot);
        }
        if path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(CredentialBlockReason::PathTraversalForbidden);
        }

        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.canonical_synthetic_root.join(path)
        };

        // Detect live-root targeting before existence checks so missing live stores
        // still report the exact live-state block reason.
        if candidate.starts_with(&self.raw_live_root)
            || candidate.starts_with(&self.canonical_live_root)
            || candidate.starts_with(self.raw_operator_home.join("live"))
            || candidate.starts_with(self.operator_home.join("live"))
        {
            return Err(CredentialBlockReason::LiveStateAccessForbidden);
        }
        if candidate.starts_with(&self.raw_operator_home)
            || candidate.starts_with(&self.operator_home)
        {
            return Err(CredentialBlockReason::RealCredentialPathForbidden);
        }

        // Rebase onto canonical_synthetic_root when caller passed the raw temp path.
        // Only check credential patterns on outside paths as a whole; for paths inside
        // synthetic_root, check the relative components beneath synthetic_root so an
        // unrelated ancestor directory (such as a temp runner under `.config`) cannot
        // cause a false-positive block.
        let rel_inside_synthetic =
            if let Ok(rel) = candidate.strip_prefix(&self.canonical_synthetic_root) {
                rel.to_path_buf()
            } else if let Ok(rel) = candidate.strip_prefix(&self.raw_synthetic_root) {
                rel.to_path_buf()
            } else {
                if path_matches_credential_pattern(path) {
                    return Err(CredentialBlockReason::RealCredentialPathForbidden);
                }
                return Err(CredentialBlockReason::OutsideIsolatedRoot);
            };

        if path_matches_credential_pattern(&rel_inside_synthetic) {
            return Err(CredentialBlockReason::RealCredentialPathForbidden);
        }

        // Walk every component beneath canonical_synthetic_root to reject symlinks early.
        let mut current = self.canonical_synthetic_root.clone();
        for component in rel_inside_synthetic.components() {
            match component {
                Component::Normal(part) => {
                    current.push(part);
                    match fs::symlink_metadata(&current) {
                        Ok(meta) => {
                            if meta.file_type().is_symlink() {
                                return Err(CredentialBlockReason::SymlinkEscapeForbidden);
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                        Err(_) => return Err(CredentialBlockReason::OutsideIsolatedRoot),
                    }
                }
                Component::CurDir => {}
                Component::ParentDir => return Err(CredentialBlockReason::PathTraversalForbidden),
                Component::RootDir | Component::Prefix(_) => {
                    return Err(CredentialBlockReason::OutsideIsolatedRoot);
                }
            }
        }

        let target = self.canonical_synthetic_root.join(&rel_inside_synthetic);
        let canonical = match fs::canonicalize(&target) {
            Ok(canon) => canon,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Verify the deepest existing ancestor stays inside synthetic_root.
                let mut ancestor = target.as_path();
                while let Some(parent) = ancestor.parent() {
                    if let Ok(canon_parent) = fs::canonicalize(parent) {
                        if !canon_parent.starts_with(&self.canonical_synthetic_root) {
                            return Err(CredentialBlockReason::OutsideIsolatedRoot);
                        }
                        break;
                    }
                    ancestor = parent;
                }
                target
            }
            Err(_) => return Err(CredentialBlockReason::OutsideIsolatedRoot),
        };

        if canonical.starts_with(&self.canonical_live_root) {
            return Err(CredentialBlockReason::LiveStateAccessForbidden);
        }
        let Ok(canon_rel) = canonical.strip_prefix(&self.canonical_synthetic_root) else {
            return Err(CredentialBlockReason::OutsideIsolatedRoot);
        };
        if path_matches_credential_pattern(canon_rel) {
            return Err(CredentialBlockReason::RealCredentialPathForbidden);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let Ok(meta) = fs::symlink_metadata(&canonical) {
                if meta.is_file() && meta.nlink() != 1 {
                    return Err(CredentialBlockReason::SymlinkEscapeForbidden);
                }
            }
        }
        Ok(canonical)
    }

    /// Safely reads a UTF-8 file strictly inside the isolated synthetic root.
    pub fn read_to_string(&self, path: &Path) -> Result<String, IsolationError> {
        let authorized = self
            .authorize_path(path)
            .map_err(IsolationError::CredentialBlocked)?;
        self.read_authorized_to_string(&authorized)
    }

    fn read_authorized_to_string(&self, authorized: &Path) -> Result<String, IsolationError> {
        let metadata = fs::symlink_metadata(authorized).map_err(|_| {
            IsolationError::LocalTransportFailed("isolated synthetic file is unreadable")
        })?;
        if metadata.file_type().is_symlink() {
            return Err(IsolationError::CredentialBlocked(
                CredentialBlockReason::SymlinkEscapeForbidden,
            ));
        }
        if !metadata.is_file() {
            return Err(IsolationError::CredentialBlocked(
                CredentialBlockReason::OutsideIsolatedRoot,
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() != 1 {
                return Err(IsolationError::CredentialBlocked(
                    CredentialBlockReason::SymlinkEscapeForbidden,
                ));
            }
        }
        let file = File::open(authorized).map_err(|_| {
            IsolationError::LocalTransportFailed("isolated synthetic file could not be opened")
        })?;
        let opened_metadata = file.metadata().map_err(|_| {
            IsolationError::LocalTransportFailed("isolated synthetic file metadata is unreadable")
        })?;
        if !opened_metadata.is_file() {
            return Err(IsolationError::CredentialBlocked(
                CredentialBlockReason::OutsideIsolatedRoot,
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if opened_metadata.nlink() != 1
                || opened_metadata.dev() != metadata.dev()
                || opened_metadata.ino() != metadata.ino()
            {
                return Err(IsolationError::CredentialBlocked(
                    CredentialBlockReason::SymlinkEscapeForbidden,
                ));
            }
        }
        let mut bytes = Vec::new();
        file.take(MAX_ISOLATED_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| {
                IsolationError::LocalTransportFailed("isolated synthetic file read failed")
            })?;
        if bytes.len() as u64 > MAX_ISOLATED_FILE_BYTES {
            return Err(IsolationError::LocalTransportFailed(
                "isolated synthetic file exceeded bounded size limit",
            ));
        }
        String::from_utf8(bytes).map_err(|_| {
            IsolationError::LocalTransportFailed("isolated synthetic file is not valid UTF-8")
        })
    }
}

#[derive(Debug)]
struct GuardState {
    network: NetworkIsolationPolicy,
    next_seq: u64,
    events: Vec<IsolationAuditEvent>,
}

/// Active fail-closed isolation boundary shared across synthetic qualification runs.
///
/// `fmt::Debug` is implemented manually to emit only redacted counts and flags,
/// never raw filesystem paths, registered endpoints or environment values.
pub struct IsolationGuard {
    env: IsolatedEnvSnapshot,
    paths: Option<IsolatedPathPolicy>,
    state: Mutex<GuardState>,
}

impl fmt::Debug for IsolationGuard {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        formatter
            .debug_struct("IsolationGuard")
            .field("env", &self.env)
            .field("has_path_policy", &self.paths.is_some())
            .field(
                "registered_endpoint_count",
                &state.network.allowed_endpoints.len(),
            )
            .field("event_count", &state.events.len())
            .finish()
    }
}

impl IsolationGuard {
    /// Creates a deny-all isolation guard backed by `env`.
    pub fn new(env: IsolatedEnvSnapshot) -> Self {
        Self {
            env,
            paths: None,
            state: Mutex::new(GuardState {
                network: NetworkIsolationPolicy::strict_deny_all(),
                next_seq: 1,
                events: Vec::new(),
            }),
        }
    }

    /// Creates an isolation guard bound to a [`SyntheticQualificationHarness`]'s
    /// isolated synthetic filesystem root and a deny-all network allowlist.
    pub fn for_harness(
        harness: &SyntheticQualificationHarness,
        env: IsolatedEnvSnapshot,
    ) -> Result<Self, IsolationError> {
        let paths = IsolatedPathPolicy::for_app_config(harness.app_config())?;
        Ok(Self {
            env,
            paths: Some(paths),
            state: Mutex::new(GuardState {
                network: NetworkIsolationPolicy::strict_deny_all(),
                next_seq: 1,
                events: Vec::new(),
            }),
        })
    }

    pub fn env_snapshot(&self) -> &IsolatedEnvSnapshot {
        &self.env
    }

    pub fn path_policy(&self) -> Option<&IsolatedPathPolicy> {
        self.paths.as_ref()
    }

    /// Registers one concrete local application or test-harness loopback endpoint.
    pub fn allow_loopback_addr(&self, addr: SocketAddr) -> Result<(), IsolationError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.network.allow_loopback_addr(addr)
    }

    /// Registers the bound loopback listener owned by `server`.
    pub fn allow_loopback_server(
        &self,
        server: &LoopbackServerHandle,
    ) -> Result<(), IsolationError> {
        self.allow_loopback_addr(server.addr())
    }

    fn authorize_network<T>(
        &self,
        check: impl FnOnce(&NetworkIsolationPolicy) -> Result<T, NetworkBlockReason>,
    ) -> Result<T, IsolationError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match check(&state.network) {
            Ok(valid) => {
                record_event(
                    &mut state,
                    IsolationSurface::Network,
                    IsolationDecision::Allowed,
                    "registered_local_endpoint",
                );
                Ok(valid)
            }
            Err(reason) => {
                record_event(
                    &mut state,
                    IsolationSurface::Network,
                    IsolationDecision::Blocked,
                    reason.code(),
                );
                Err(IsolationError::NetworkBlocked(reason))
            }
        }
    }

    /// Connects a TCP stream ONLY if `addr` is an explicitly registered local loopback endpoint.
    pub fn connect_tcp(
        &self,
        addr: SocketAddr,
        timeout: Duration,
    ) -> Result<TcpStream, IsolationError> {
        let authorized = self.authorize_network(|policy| policy.authorize_addr(addr))?;
        TcpStream::connect_timeout(&authorized, timeout)
            .map_err(|_| IsolationError::LocalTransportFailed("loopback TCP connection failed"))
    }

    /// Connects a TCP stream from a `host:port` string without DNS resolution.
    pub fn connect_host_port(
        &self,
        host_port: &str,
        timeout: Duration,
    ) -> Result<TcpStream, IsolationError> {
        let authorized = self.authorize_network(|policy| policy.authorize_host_port(host_port))?;
        TcpStream::connect_timeout(&authorized, timeout)
            .map_err(|_| IsolationError::LocalTransportFailed("loopback TCP connection failed"))
    }

    /// Connects to a strictly validated local `http://<loopback>:<port>/...` URL.
    pub fn connect_url(
        &self,
        url: &str,
        timeout: Duration,
    ) -> Result<(TcpStream, AuthorizedLocalUrl), IsolationError> {
        let authorized = self.authorize_network(|policy| policy.authorize_url(url))?;
        let stream = TcpStream::connect_timeout(&authorized.addr(), timeout)
            .map_err(|_| IsolationError::LocalTransportFailed("loopback TCP connection failed"))?;
        Ok((stream, authorized))
    }

    /// Connects an async TCP stream ONLY if `addr` is an explicitly registered
    /// local loopback endpoint.
    pub async fn connect_tcp_async(
        &self,
        addr: SocketAddr,
        timeout: Duration,
    ) -> Result<TokioTcpStream, IsolationError> {
        let authorized = self.authorize_network(|policy| policy.authorize_addr(addr))?;
        tokio::time::timeout(timeout, TokioTcpStream::connect(&authorized))
            .await
            .map_err(|_| IsolationError::LocalTransportFailed("loopback TCP connection timed out"))?
            .map_err(|_| IsolationError::LocalTransportFailed("loopback TCP connection failed"))
    }

    /// Sends one bounded HTTP/1.1 request to a registered local loopback endpoint
    /// synchronously, blocking external URLs, unregistered loopback ports and
    /// credential headers before any socket is opened.
    pub fn send_local_http(
        &self,
        request: &LocalHttpRequest,
        timeout: Duration,
    ) -> Result<LocalHttpResponse, IsolationError> {
        let authorized = self.authorize_local_http_request(request)?;
        let wire = encode_local_http_request(request, &authorized);

        let deadline =
            Instant::now()
                .checked_add(timeout)
                .ok_or(IsolationError::LocalTransportFailed(
                    "loopback timeout exceeded representable range",
                ))?;
        let mut stream = TcpStream::connect_timeout(&authorized.addr(), remaining_until(deadline)?)
            .map_err(|_| IsolationError::LocalTransportFailed("loopback TCP connection failed"))?;
        set_stream_deadlines(&stream, deadline)?;

        stream
            .write_all(&wire)
            .and_then(|()| stream.flush())
            .map_err(|_| IsolationError::LocalTransportFailed("loopback HTTP write failed"))?;

        let mut raw = Vec::new();
        let mut buf = [0_u8; 4096];
        loop {
            stream
                .set_read_timeout(Some(remaining_until(deadline)?))
                .map_err(|_| {
                    IsolationError::LocalTransportFailed("loopback HTTP read timed out")
                })?;
            let read = match stream.read(&mut buf) {
                Ok(n) => n,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    return Err(IsolationError::LocalTransportFailed(
                        "loopback HTTP read failed",
                    ));
                }
            };
            if read == 0 {
                break;
            }
            if raw.len() + read > MAX_LOCAL_HTTP_RESPONSE_BYTES {
                return Err(IsolationError::LocalTransportFailed(
                    "loopback HTTP response exceeded bounded size limit",
                ));
            }
            raw.extend_from_slice(&buf[..read]);
        }

        parse_local_http_response(&raw, request.method != "HEAD")
    }

    /// Sends one bounded HTTP/1.1 request asynchronously to a registered local
    /// loopback endpoint without blocking a Tokio runtime worker thread.
    pub async fn send_local_http_async(
        &self,
        request: &LocalHttpRequest,
        timeout: Duration,
    ) -> Result<LocalHttpResponse, IsolationError> {
        let authorized = self.authorize_local_http_request(request)?;
        let wire = encode_local_http_request(request, &authorized);

        let deadline = tokio::time::Instant::now().checked_add(timeout).ok_or(
            IsolationError::LocalTransportFailed("loopback timeout exceeded representable range"),
        )?;
        let remaining = || -> Result<Duration, IsolationError> {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                Err(IsolationError::LocalTransportFailed(
                    "loopback operation exceeded deadline",
                ))
            } else {
                Ok(rem)
            }
        };

        let mut stream =
            tokio::time::timeout(remaining()?, TokioTcpStream::connect(&authorized.addr()))
                .await
                .map_err(|_| {
                    IsolationError::LocalTransportFailed("loopback TCP connection timed out")
                })?
                .map_err(|_| {
                    IsolationError::LocalTransportFailed("loopback TCP connection failed")
                })?;

        tokio::time::timeout(remaining()?, async {
            stream.write_all(&wire).await?;
            stream.flush().await
        })
        .await
        .map_err(|_| IsolationError::LocalTransportFailed("loopback HTTP write timed out"))?
        .map_err(|_| IsolationError::LocalTransportFailed("loopback HTTP write failed"))?;

        let mut raw = Vec::new();
        let mut buf = [0_u8; 4096];
        loop {
            let read = tokio::time::timeout(remaining()?, stream.read(&mut buf))
                .await
                .map_err(|_| IsolationError::LocalTransportFailed("loopback HTTP read timed out"))?
                .map_err(|_| IsolationError::LocalTransportFailed("loopback HTTP read failed"))?;
            if read == 0 {
                break;
            }
            if raw.len() + read > MAX_LOCAL_HTTP_RESPONSE_BYTES {
                return Err(IsolationError::LocalTransportFailed(
                    "loopback HTTP response exceeded bounded size limit",
                ));
            }
            raw.extend_from_slice(&buf[..read]);
        }

        parse_local_http_response(&raw, request.method != "HEAD")
    }

    fn authorize_local_http_request(
        &self,
        request: &LocalHttpRequest,
    ) -> Result<AuthorizedLocalUrl, IsolationError> {
        if !matches!(
            request.method.as_str(),
            "GET" | "POST" | "PUT" | "DELETE" | "HEAD"
        ) {
            self.record(
                IsolationSurface::Network,
                IsolationDecision::Blocked,
                NetworkBlockReason::MalformedEndpoint.code(),
            );
            return Err(IsolationError::NetworkBlocked(
                NetworkBlockReason::MalformedEndpoint,
            ));
        }

        self.authorize_network(|policy| {
            let parsed = policy.authorize_url(&request.url)?;
            validate_local_http_headers(&request.headers, &parsed, request.body.len())?;
            Ok(parsed)
        })
    }

    /// Reads an environment variable through the default-deny synthetic allowlist.
    /// Blocked variables fail closed without echoing their values.
    pub fn read_env(&self, name: &str) -> Result<Option<String>, IsolationError> {
        match self.env.read_checked(name) {
            Ok(value) => {
                self.record(
                    IsolationSurface::Environment,
                    IsolationDecision::Allowed,
                    "allowlisted_env_var",
                );
                Ok(value)
            }
            Err(reason) => {
                self.record(
                    IsolationSurface::Environment,
                    IsolationDecision::Blocked,
                    reason.code(),
                );
                Err(IsolationError::CredentialBlocked(reason))
            }
        }
    }

    /// Authorizes a filesystem path strictly inside the isolated synthetic root.
    pub fn authorize_path(&self, path: &Path) -> Result<PathBuf, IsolationError> {
        let Some(policy) = self.paths.as_ref() else {
            self.record(
                IsolationSurface::Filesystem,
                IsolationDecision::Blocked,
                CredentialBlockReason::OutsideIsolatedRoot.code(),
            );
            return Err(IsolationError::CredentialBlocked(
                CredentialBlockReason::OutsideIsolatedRoot,
            ));
        };
        match policy.authorize_path(path) {
            Ok(canonical) => {
                self.record(
                    IsolationSurface::Filesystem,
                    IsolationDecision::Allowed,
                    "isolated_synthetic_path",
                );
                Ok(canonical)
            }
            Err(reason) => {
                self.record(
                    IsolationSurface::Filesystem,
                    IsolationDecision::Blocked,
                    reason.code(),
                );
                Err(IsolationError::CredentialBlocked(reason))
            }
        }
    }

    /// Safely reads a UTF-8 file strictly inside the isolated synthetic root.
    /// Records `Allowed` only after authorization and file read both succeed;
    /// any security denial is recorded as `Blocked`.
    pub fn read_isolated_file(&self, path: &Path) -> Result<String, IsolationError> {
        let Some(policy) = self.paths.as_ref() else {
            self.record(
                IsolationSurface::Filesystem,
                IsolationDecision::Blocked,
                CredentialBlockReason::OutsideIsolatedRoot.code(),
            );
            return Err(IsolationError::CredentialBlocked(
                CredentialBlockReason::OutsideIsolatedRoot,
            ));
        };
        let authorized = match policy.authorize_path(path) {
            Ok(canonical) => canonical,
            Err(reason) => {
                self.record(
                    IsolationSurface::Filesystem,
                    IsolationDecision::Blocked,
                    reason.code(),
                );
                return Err(IsolationError::CredentialBlocked(reason));
            }
        };
        match policy.read_authorized_to_string(&authorized) {
            Ok(contents) => {
                self.record(
                    IsolationSurface::Filesystem,
                    IsolationDecision::Allowed,
                    "isolated_synthetic_path",
                );
                Ok(contents)
            }
            Err(IsolationError::CredentialBlocked(reason)) => {
                self.record(
                    IsolationSurface::Filesystem,
                    IsolationDecision::Blocked,
                    reason.code(),
                );
                Err(IsolationError::CredentialBlocked(reason))
            }
            Err(other) => {
                self.record(
                    IsolationSurface::Filesystem,
                    IsolationDecision::Blocked,
                    "isolated_file_read_failed",
                );
                Err(other)
            }
        }
    }

    /// Verifies that the default live-verification gate stays disabled during synthetic
    /// qualification regardless of ambient live environment variables, never calling any adapter.
    pub fn verify_live_gate_blocked(
        &self,
        authorization: &LiveAuthorization,
        inventory: &ReleaseCapabilityInventory,
    ) -> Result<(), IsolationError> {
        struct ForbiddenLiveAdapter;
        impl crate::live::LocalAnvilSmokeAdapter for ForbiddenLiveAdapter {
            type Error = ();

            fn error_category(_error: &Self::Error) -> crate::live::AdapterErrorCategory {
                crate::live::AdapterErrorCategory::Execution
            }

            fn verify_local_test_book(
                &mut self,
                _request: &crate::live::LocalAnvilSmokeRequest<'_>,
            ) -> Result<crate::live::SmokeObservation, Self::Error> {
                Err(())
            }
        }

        let gate = LiveVerificationGate::default();
        let mut adapter = ForbiddenLiveAdapter;
        match gate.run_local_anvil_smoke(authorization, inventory, &mut adapter) {
            Err(LiveGateError::NotOptedIn) => {
                self.record(
                    IsolationSurface::LiveGate,
                    IsolationDecision::Blocked,
                    "default_live_gate_disabled",
                );
                Ok(())
            }
            _ => Err(IsolationError::LiveGateMisconfigured(
                "default live verification gate did not fail closed with NotOptedIn",
            )),
        }
    }

    /// Returns a snapshot of all credential-free isolation audit events in sequence order.
    pub fn audit_events(&self) -> Vec<IsolationAuditEvent> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .events
            .clone()
    }

    /// Builds a canonical summary of all isolation checks recorded on this guard.
    pub fn summary(&self, live_store_absent: bool) -> IsolationSummary {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let allowed_count = state
            .events
            .iter()
            .filter(|event| event.decision == IsolationDecision::Allowed)
            .count();
        let blocked_network_count = state
            .events
            .iter()
            .filter(|event| {
                event.surface == IsolationSurface::Network
                    && event.decision == IsolationDecision::Blocked
            })
            .count();
        let blocked_credential_count = state
            .events
            .iter()
            .filter(|event| {
                matches!(
                    event.surface,
                    IsolationSurface::Environment | IsolationSurface::Filesystem
                ) && event.decision == IsolationDecision::Blocked
            })
            .count();
        let blocked_missing_script_count = state
            .events
            .iter()
            .filter(|event| {
                event.surface == IsolationSurface::Adapter
                    && event.decision == IsolationDecision::Blocked
                    && event.reason == "missing_scripted_response"
            })
            .count();
        let blocked_adapter_payload_count = state
            .events
            .iter()
            .filter(|event| {
                event.surface == IsolationSurface::Adapter
                    && event.decision == IsolationDecision::Blocked
                    && event.reason == "forbidden_adapter_payload"
            })
            .count();
        IsolationSummary {
            enforcement_scope: IsolationEnforcementScope::CooperativeHarnessGuard,
            os_socket_sandbox_enforced: false,
            allowed_count,
            blocked_network_count,
            blocked_credential_count,
            blocked_missing_script_count,
            blocked_adapter_payload_count,
            registered_local_endpoint_count: state.network.allowed_endpoints.len(),
            live_store_absent,
            ambient_blocked_env_counts: self.env.audit_blocked_vars(),
            events: state.events.clone(),
        }
    }

    fn record(&self, surface: IsolationSurface, decision: IsolationDecision, reason: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        record_event(&mut state, surface, decision, reason);
    }
}

/// Probe trait representing a live integration fallback that synthetic execution
/// MUST NEVER invoke when a scripted response is absent.
pub trait LiveFallbackProbe {
    fn invoke_live_fallback(&mut self, adapter: &str, operation: &str) -> Value;
}

/// Strict offline-only adapter gateway for synthetic qualification scenarios.
///
/// Serves only pre-registered, offline-validated scripted responses. Missing
/// responses fail explicitly and never fall through to any live integration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IsolatedAdapterGateway {
    responses: BTreeMap<(String, String), Value>,
}

impl IsolatedAdapterGateway {
    /// Creates an empty scripted adapter gateway.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers one scripted `(adapter, operation)` response after verifying it
    /// contains no credential keys or external network locators.
    pub fn register_response(
        &mut self,
        adapter: impl Into<String>,
        operation: impl Into<String>,
        response: Value,
    ) -> Result<(), IsolationError> {
        let adapter = adapter.into();
        let operation = operation.into();
        if !is_safe_adapter_identifier(&adapter) || !is_safe_adapter_identifier(&operation) {
            return Err(IsolationError::InvalidPolicy(
                "adapter and operation identifiers must be safe non-empty ASCII identifiers",
            ));
        }
        validate_offline_value(&response).map_err(|_| {
            IsolationError::ForbiddenFixtureContent(
                "scripted adapter response contains forbidden credentials or external network URLs",
            )
        })?;
        self.responses.insert((adapter, operation), response);
        Ok(())
    }

    /// Resolves one scripted adapter call. Missing responses fail explicitly
    /// without leaking private request fields.
    pub fn invoke(
        &self,
        guard: &IsolationGuard,
        adapter: &str,
        operation: &str,
        request_payload: &Value,
    ) -> Result<Value, IsolationError> {
        let Some(response) = self
            .responses
            .get(&(adapter.to_owned(), operation.to_owned()))
        else {
            guard.record(
                IsolationSurface::Adapter,
                IsolationDecision::Blocked,
                "missing_scripted_response",
            );
            return Err(IsolationError::MissingScriptedResponse {
                adapter: sanitize_adapter_identifier(adapter),
                operation: sanitize_adapter_identifier(operation),
            });
        };
        if validate_offline_value(request_payload).is_err() {
            guard.record(
                IsolationSurface::Adapter,
                IsolationDecision::Blocked,
                "forbidden_adapter_payload",
            );
            return Err(IsolationError::ForbiddenFixtureContent(
                "adapter request payload contains forbidden credentials or external network URLs",
            ));
        }
        guard.record(
            IsolationSurface::Adapter,
            IsolationDecision::Allowed,
            "scripted_adapter_response",
        );
        Ok(response.clone())
    }

    /// Resolves one scripted adapter call while structurally guaranteeing that
    /// `_live_fallback` is never invoked when a scripted response is missing.
    pub fn invoke_without_live_fallthrough<F: LiveFallbackProbe>(
        &self,
        guard: &IsolationGuard,
        adapter: &str,
        operation: &str,
        request_payload: &Value,
        _live_fallback: &mut F,
    ) -> Result<Value, IsolationError> {
        self.invoke(guard, adapter, operation, request_payload)
    }
}

/// Validates that a [`QualificationFixture`] carries no external URLs or credential fields.
pub fn validate_fixture_isolation(fixture: &QualificationFixture) -> Result<(), IsolationError> {
    if fixture.principals.is_empty() {
        return Err(IsolationError::ForbiddenFixtureContent(
            "qualification fixture must declare at least one synthetic principal",
        ));
    }
    let prompt_value = Value::String(fixture.submission.prompt.clone());
    if validate_offline_value(&prompt_value).is_err() {
        return Err(IsolationError::ForbiddenFixtureContent(
            "qualification submission prompt contains an external network locator",
        ));
    }
    for request in &fixture.tool_requests {
        if validate_offline_value(&request.arguments).is_err() {
            return Err(IsolationError::ForbiddenFixtureContent(
                "qualification tool request contains forbidden credentials or external network URLs",
            ));
        }
    }
    Ok(())
}

/// Complete deterministic qualification outcome paired with its isolation audit summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolatedQualificationOutcome {
    pub qualification: CanonicalQualificationOutcome,
    pub local_health_status_code: u16,
    pub isolation: IsolationSummary,
}

/// Executes one complete isolated synthetic qualification run on a single
/// guarded [`SyntheticQualificationHarness`]: validates fixture hygiene,
/// verifies loopback-only application communication and isolated filesystem
/// access through [`IsolationGuard`], exercises the full production stack
/// (migrations, auth, preferences, live SSE + `SyntheticRuntime`, scripted tool
/// brokerage, Night Wire submission, snapshot, SSE replay and deterministic
/// heartbeat), confirms the live store remains absent after execution, and
/// unconditionally shuts down the server and harness on every exit path.
pub async fn execute_isolated_qualification_run(
    fixture: QualificationFixture,
    config: HarnessConfig,
    env: IsolatedEnvSnapshot,
) -> Result<IsolatedQualificationOutcome, IsolatedRunError> {
    validate_fixture_isolation(&fixture)?;

    let sse_timeout = config.sse_timeout;
    let owner_principal = fixture.principals.first().copied().ok_or_else(|| {
        HarnessError::Fixture(FixtureError::InvalidFixture(
            "fixture has no principals".to_owned(),
        ))
    })?;
    let harness = SyntheticQualificationHarness::boot(&fixture, config).await?;
    let guard = match IsolationGuard::for_harness(&harness, env) {
        Ok(guard) => guard,
        Err(error) => {
            let _ = harness.shutdown().await;
            return Err(error.into());
        }
    };
    let (server, _bootstrap_secret) = match harness.bind_loopback_server(owner_principal).await {
        Ok(bound) => bound,
        Err(error) => {
            let _ = harness.shutdown().await;
            return Err(error.into());
        }
    };

    let run_result: Result<(CanonicalQualificationOutcome, u16), IsolatedRunError> = async {
        guard.allow_loopback_server(&server)?;

        // 1. Verify real loopback TCP communication through `IsolationGuard` and
        //    validate the health response from the active harness.
        let health_url = format!("{}/api/v1/health", server.base_url());
        let local_health = guard
            .send_local_http_async(
                &LocalHttpRequest::get(health_url),
                DEFAULT_LOCAL_CONNECT_TIMEOUT,
            )
            .await?;
        if local_health.status_code != 200 {
            return Err(IsolationError::LocalTransportFailed(
                "permitted local health endpoint returned non-200 status",
            )
            .into());
        }
        let health_json: Value = serde_json::from_slice(&local_health.body).map_err(|_| {
            IsolationError::LocalTransportFailed("local health response was not valid JSON")
        })?;
        if health_json["mode"] != "synthetic" || health_json["synthetic_isolated"] != true {
            return Err(IsolationError::InvalidPolicy(
                "local loopback server did not report isolated synthetic mode",
            )
            .into());
        }

        // 2. Confirm synthetic config inside the isolated root is readable via the path guard.
        let synthetic_config = guard.read_isolated_file(&harness.app_config().config_path)?;
        if !synthetic_config.contains("mode = \"synthetic\"") {
            return Err(IsolationError::InvalidPolicy(
                "isolated synthetic config.toml drifted from synthetic mode",
            )
            .into());
        }

        // 3. Run the shared canonical qualification workflow on this guarded harness.
        let qualification =
            execute_qualification_on_harness(&harness, fixture, sse_timeout, Some(&health_json))
                .await?;
        Ok((qualification, local_health.status_code))
    }
    .await;

    // Capture post-run live-store absence from the exact harness that ran qualification,
    // then unconditionally shut down both the loopback listener and harness.
    let live_store_absent = !harness.live_store_path().exists();
    server.shutdown().await;
    let shutdown_result = harness.shutdown().await;

    let (qualification, local_health_status_code) = run_result?;
    shutdown_result?;
    if !live_store_absent {
        return Err(IsolationError::CredentialBlocked(
            CredentialBlockReason::LiveStateAccessForbidden,
        )
        .into());
    }

    let isolation = guard.summary(live_store_absent);
    Ok(IsolatedQualificationOutcome {
        qualification,
        local_health_status_code,
        isolation,
    })
}

/// Repository-relative contract files whose SHA-256 digests must be pinned in
/// every release-grade qualification manifest.
pub const REQUIRED_CONTRACT_PROVENANCE_PATHS: &[&str] = &[
    "contracts/openapi.yaml",
    "contracts/events.yaml",
    "contracts/v1-baseline.json",
];

/// Repository-relative fixture files whose SHA-256 digests must be pinned in
/// every release-grade qualification manifest.
pub const REQUIRED_FIXTURE_PROVENANCE_PATHS: &[&str] = &["scenarios/qualification/night-wire.json"];

/// Machine-readable reason why [`QualificationManifestGuard`] rejected a
/// qualification manifest or isolation summary fail-closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManifestGuardReason {
    InvalidManifestStructure,
    MissingRequiredProvenance,
    ProvenanceMismatch,
    FabricatedStubResult,
    IsolationAuditFailed,
    PromotionBlocked,
}

/// Single credential-free violation emitted by [`QualificationManifestGuard`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestGuardViolation {
    pub reason: ManifestGuardReason,
    pub field: String,
    pub detail: String,
}

/// Fail-closed error returned by [`QualificationManifestGuard`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestGuardError {
    pub violations: Vec<ManifestGuardViolation>,
}

impl ManifestGuardError {
    fn single(
        reason: ManifestGuardReason,
        field: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            violations: vec![ManifestGuardViolation {
                reason,
                field: field.into(),
                detail: detail.into(),
            }],
        }
    }

    /// Returns `true` if any recorded violation has the given [`ManifestGuardReason`].
    pub fn has_reason(&self, reason: ManifestGuardReason) -> bool {
        self.violations.iter().any(|item| item.reason == reason)
    }
}

impl fmt::Display for ManifestGuardError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            formatter,
            "qualification manifest guard rejected candidate ({} violation(s)):",
            self.violations.len()
        )?;
        for violation in &self.violations {
            writeln!(
                formatter,
                "- [{:?}] {}: {}",
                violation.reason, violation.field, violation.detail
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for ManifestGuardError {}

/// Expected repository provenance invariants enforced by [`QualificationManifestGuard`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestProvenanceExpectation {
    pub expected_git_commit: Option<String>,
    pub expected_dependency_lock_sha256: Option<String>,
    pub expected_web_lock_sha256: Option<String>,
    pub required_contract_pins: BTreeMap<String, String>,
    pub required_fixture_pins: BTreeMap<String, String>,
    pub require_clean_worktree: bool,
    pub require_web_lock_sha256: bool,
    pub require_check_outcome_and_artifacts: bool,
}

impl Default for ManifestProvenanceExpectation {
    fn default() -> Self {
        Self {
            expected_git_commit: None,
            expected_dependency_lock_sha256: None,
            expected_web_lock_sha256: None,
            required_contract_pins: BTreeMap::new(),
            required_fixture_pins: BTreeMap::new(),
            require_clean_worktree: true,
            require_web_lock_sha256: true,
            require_check_outcome_and_artifacts: true,
        }
    }
}

/// Canonical repository provenance pins computed once from disk and shared
/// between manifest generation, [`ManifestProvenanceExpectation`], and
/// [`crate::promotion::PromotionPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryProvenancePins {
    pub cargo_lock_pin: RevisionPin,
    pub web_lock_pin: RevisionPin,
    pub contract_pins: Vec<RevisionPin>,
    pub contracts_digest_sha256: String,
    pub fixture_pins: Vec<RevisionPin>,
    pub fixtures_digest_sha256: String,
}

impl RepositoryProvenancePins {
    /// Reads and hashes the canonical repository lockfiles, contract files, and
    /// qualification fixture files once under `repo_root`, returning sorted pins
    /// and their canonical aggregate digests.
    pub fn from_repo_root(repo_root: &Path) -> Result<Self, ManifestGuardError> {
        let cargo_lock_pin =
            read_repo_revision_pin("cargo-lock", "Cargo.lock", "workspace", repo_root)?;
        let web_lock_pin = read_repo_revision_pin(
            "web-lock",
            "apps/web/package-lock.json",
            "workspace",
            repo_root,
        )?;

        let mut contract_pins = vec![
            read_repo_revision_pin("events", "contracts/events.yaml", "1.0.0", repo_root)?,
            read_repo_revision_pin("openapi", "contracts/openapi.yaml", "1.0.0", repo_root)?,
            read_repo_revision_pin(
                "v1-baseline",
                "contracts/v1-baseline.json",
                "1.0.0",
                repo_root,
            )?,
        ];
        contract_pins.sort_by(|left, right| left.id.cmp(&right.id));
        let contracts_digest_sha256 = canonical_sha256(&contract_pins).map_err(|error| {
            ManifestGuardError::single(
                ManifestGuardReason::InvalidManifestStructure,
                "contract_revisions",
                error.to_string(),
            )
        })?;

        let mut fixture_pins = vec![read_repo_revision_pin(
            "night-wire-standard",
            "scenarios/qualification/night-wire.json",
            "schema-v1",
            repo_root,
        )?];
        fixture_pins.sort_by(|left, right| left.id.cmp(&right.id));
        let fixtures_digest_sha256 = canonical_sha256(&fixture_pins).map_err(|error| {
            ManifestGuardError::single(
                ManifestGuardReason::InvalidManifestStructure,
                "fixture_revisions",
                error.to_string(),
            )
        })?;

        Ok(Self {
            cargo_lock_pin,
            web_lock_pin,
            contract_pins,
            contracts_digest_sha256,
            fixture_pins,
            fixtures_digest_sha256,
        })
    }

    /// Converts these repository provenance pins into a
    /// [`ManifestProvenanceExpectation`] without re-hashing files on disk.
    pub fn to_expectation(
        &self,
        expected_git_commit: Option<String>,
        require_clean_worktree: bool,
    ) -> ManifestProvenanceExpectation {
        let required_contract_pins = self
            .contract_pins
            .iter()
            .map(|pin| (pin.path.clone(), pin.sha256.clone()))
            .collect();
        let required_fixture_pins = self
            .fixture_pins
            .iter()
            .map(|pin| (pin.path.clone(), pin.sha256.clone()))
            .collect();

        ManifestProvenanceExpectation {
            expected_git_commit,
            expected_dependency_lock_sha256: Some(self.cargo_lock_pin.sha256.clone()),
            expected_web_lock_sha256: Some(self.web_lock_pin.sha256.clone()),
            required_contract_pins,
            required_fixture_pins,
            require_clean_worktree,
            require_web_lock_sha256: true,
            require_check_outcome_and_artifacts: true,
        }
    }
}

impl ManifestProvenanceExpectation {
    /// Builds repository-bound provenance expectations by hashing the real
    /// lockfiles, contract files and qualification fixture files under `repo_root`.
    pub fn from_repo_root(
        repo_root: &Path,
        expected_git_commit: Option<String>,
        require_clean_worktree: bool,
    ) -> Result<Self, ManifestGuardError> {
        let pins = RepositoryProvenancePins::from_repo_root(repo_root)?;
        Ok(pins.to_expectation(expected_git_commit, require_clean_worktree))
    }
}

/// Fail-closed validator that rejects qualification manifests with missing
/// provenance fields, stale repository commits, mismatched lock/contract/fixture
/// digests, or fabricated stub check results.
#[derive(Debug, Clone, Default)]
pub struct QualificationManifestGuard {
    expectation: ManifestProvenanceExpectation,
}

impl QualificationManifestGuard {
    /// Constructs a guard with the given provenance expectations.
    pub fn new(expectation: ManifestProvenanceExpectation) -> Self {
        Self { expectation }
    }

    /// Parses and validates a raw serialized [`EvidenceManifest`] JSON document
    /// fail-closed against schema, integrity, provenance and anti-stub rules.
    pub fn validate_json(&self, raw_json: &str) -> Result<EvidenceManifest, ManifestGuardError> {
        let manifest = EvidenceManifest::from_json_str(raw_json).map_err(|error| {
            ManifestGuardError::single(
                ManifestGuardReason::InvalidManifestStructure,
                "manifest",
                error.to_string(),
            )
        })?;
        self.validate_manifest_verified(&manifest)?;
        Ok(manifest)
    }

    /// Validates an [`EvidenceManifest`] fail-closed against all provenance and
    /// anti-stub invariants.
    pub fn validate_manifest(&self, manifest: &EvidenceManifest) -> Result<(), ManifestGuardError> {
        if let Err(error) = manifest.verify_integrity() {
            return Err(ManifestGuardError::single(
                ManifestGuardReason::InvalidManifestStructure,
                "manifest",
                error.to_string(),
            ));
        }
        self.validate_manifest_verified(manifest)
    }

    fn validate_manifest_verified(
        &self,
        manifest: &EvidenceManifest,
    ) -> Result<(), ManifestGuardError> {
        let mut violations = Vec::new();
        let build = manifest.build();

        // 1. Reject fabricated/placeholder build digests and identifiers.
        if is_fabricated_hex_digest(&build.git_commit) {
            violations.push(ManifestGuardViolation {
                reason: ManifestGuardReason::FabricatedStubResult,
                field: "build.git_commit".to_owned(),
                detail: "build.git_commit uses a placeholder or low-entropy fabricated hex digest"
                    .to_owned(),
            });
        }
        if is_fabricated_hex_digest(&build.dependency_lock_sha256) {
            violations.push(ManifestGuardViolation {
                reason: ManifestGuardReason::FabricatedStubResult,
                field: "build.dependency_lock_sha256".to_owned(),
                detail: "build.dependency_lock_sha256 uses a placeholder or fabricated hex digest"
                    .to_owned(),
            });
        }
        if let Some(web_lock) = &build.web_lock_sha256 {
            if is_fabricated_hex_digest(web_lock) {
                violations.push(ManifestGuardViolation {
                    reason: ManifestGuardReason::FabricatedStubResult,
                    field: "build.web_lock_sha256".to_owned(),
                    detail: "build.web_lock_sha256 uses a placeholder or fabricated hex digest"
                        .to_owned(),
                });
            }
        } else if self.expectation.require_web_lock_sha256 {
            violations.push(ManifestGuardViolation {
                reason: ManifestGuardReason::MissingRequiredProvenance,
                field: "build.web_lock_sha256".to_owned(),
                detail: "build.web_lock_sha256 is required for release provenance".to_owned(),
            });
        }

        if !is_valid_rust_toolchain_provenance(&build.rust_toolchain) {
            violations.push(ManifestGuardViolation {
                reason: ManifestGuardReason::FabricatedStubResult,
                field: "build.rust_toolchain".to_owned(),
                detail: "build.rust_toolchain must record a real `rustc <major.minor.patch>` version without stub markers".to_owned(),
            });
        }
        if has_stub_marker(&build.release_id) {
            violations.push(ManifestGuardViolation {
                reason: ManifestGuardReason::FabricatedStubResult,
                field: "build.release_id".to_owned(),
                detail: "build.release_id contains a fabricated stub marker".to_owned(),
            });
        }
        if has_stub_marker(&build.build_profile) {
            violations.push(ManifestGuardViolation {
                reason: ManifestGuardReason::FabricatedStubResult,
                field: "build.build_profile".to_owned(),
                detail: "build.build_profile contains a fabricated stub marker".to_owned(),
            });
        }
        for env in manifest.environments() {
            if has_stub_marker(&env.environment_id) {
                violations.push(ManifestGuardViolation {
                    reason: ManifestGuardReason::FabricatedStubResult,
                    field: format!("environments.{}", env.environment_id),
                    detail: "execution environment_id contains a fabricated stub marker".to_owned(),
                });
            }
        }

        // 2. Enforce clean-worktree and repository provenance pins.
        if self.expectation.require_clean_worktree && !build.clean_worktree {
            violations.push(ManifestGuardViolation {
                reason: ManifestGuardReason::ProvenanceMismatch,
                field: "build.clean_worktree".to_owned(),
                detail: "manifest was generated from a dirty worktree".to_owned(),
            });
        }
        if let Some(expected_commit) = &self.expectation.expected_git_commit {
            if build.git_commit != *expected_commit {
                violations.push(ManifestGuardViolation {
                    reason: ManifestGuardReason::ProvenanceMismatch,
                    field: "build.git_commit".to_owned(),
                    detail: format!(
                        "manifest git_commit {} does not match expected commit {}",
                        build.git_commit, expected_commit
                    ),
                });
            }
        }
        if let Some(expected_cargo_lock) = &self.expectation.expected_dependency_lock_sha256 {
            if build.dependency_lock_sha256 != *expected_cargo_lock {
                violations.push(ManifestGuardViolation {
                    reason: ManifestGuardReason::ProvenanceMismatch,
                    field: "build.dependency_lock_sha256".to_owned(),
                    detail: "manifest Cargo.lock digest does not match repository Cargo.lock"
                        .to_owned(),
                });
            }
        }
        if let Some(expected_web_lock) = &self.expectation.expected_web_lock_sha256 {
            if build.web_lock_sha256.as_deref() != Some(expected_web_lock.as_str()) {
                violations.push(ManifestGuardViolation {
                    reason: ManifestGuardReason::ProvenanceMismatch,
                    field: "build.web_lock_sha256".to_owned(),
                    detail:
                        "manifest web_lock_sha256 does not match repository apps/web/package-lock.json"
                            .to_owned(),
                });
            }
        }

        // 2b. Validate isolation claims embedded in configuration.settings (TQ-136).
        validate_manifest_isolation_settings(manifest, &mut violations);

        validate_pin_set_provenance(
            "contract_revisions",
            manifest.contract_revisions(),
            &self.expectation.required_contract_pins,
            &mut violations,
        );
        validate_pin_set_provenance(
            "fixture_revisions",
            manifest.fixture_revisions(),
            &self.expectation.required_fixture_pins,
            &mut violations,
        );

        // 3. Enforce non-empty, real content-addressed artifacts.
        if self.expectation.require_check_outcome_and_artifacts && manifest.artifacts().is_empty() {
            violations.push(ManifestGuardViolation {
                reason: ManifestGuardReason::MissingRequiredProvenance,
                field: "artifacts".to_owned(),
                detail: "qualification manifest must attach at least one verifiable artifact"
                    .to_owned(),
            });
        }
        for artifact in manifest.artifacts() {
            if artifact.byte_len == 0 {
                violations.push(ManifestGuardViolation {
                    reason: ManifestGuardReason::FabricatedStubResult,
                    field: format!("artifacts.{}.byte_len", artifact.artifact_id),
                    detail: "artifact byte_len must be > 0 (empty stub artifacts are rejected)"
                        .to_owned(),
                });
            }
            if is_fabricated_hex_digest(&artifact.sha256) {
                violations.push(ManifestGuardViolation {
                    reason: ManifestGuardReason::FabricatedStubResult,
                    field: format!("artifacts.{}.sha256", artifact.artifact_id),
                    detail: "artifact sha256 uses a placeholder or fabricated hex digest"
                        .to_owned(),
                });
            }
        }

        // 4. Enforce non-stub check commands, outcome digests and linked artifacts.
        for check in manifest.checks() {
            if let Some(command) = &check.command {
                if let Some(stub_detail) = detect_stub_check_command(command) {
                    violations.push(ManifestGuardViolation {
                        reason: ManifestGuardReason::FabricatedStubResult,
                        field: format!("checks.{}.command", check.check_id),
                        detail: stub_detail,
                    });
                }
            }
            if let Some(outcome_sha256) = &check.outcome_sha256 {
                if is_fabricated_hex_digest(outcome_sha256) {
                    violations.push(ManifestGuardViolation {
                        reason: ManifestGuardReason::FabricatedStubResult,
                        field: format!("checks.{}.outcome_sha256", check.check_id),
                        detail: "check outcome_sha256 uses a placeholder or fabricated hex digest"
                            .to_owned(),
                    });
                }
            }

            if self.expectation.require_check_outcome_and_artifacts
                && check.required
                && check.status == CheckStatus::Passed
            {
                let Some(outcome_sha256) = &check.outcome_sha256 else {
                    violations.push(ManifestGuardViolation {
                        reason: ManifestGuardReason::MissingRequiredProvenance,
                        field: format!("checks.{}.outcome_sha256", check.check_id),
                        detail: "passed required check must bind a verifiable outcome_sha256"
                            .to_owned(),
                    });
                    continue;
                };
                if check.artifact_ids.is_empty() {
                    violations.push(ManifestGuardViolation {
                        reason: ManifestGuardReason::MissingRequiredProvenance,
                        field: format!("checks.{}.artifact_ids", check.check_id),
                        detail: "passed required check must link at least one evidence artifact"
                            .to_owned(),
                    });
                }
                let mut matched_linked_artifact = false;
                let mut canonical_mismatch = false;
                for artifact_id in &check.artifact_ids {
                    if let Some(artifact) = manifest.artifact(artifact_id) {
                        if artifact.sha256 == *outcome_sha256 {
                            matched_linked_artifact = true;
                        }
                        if artifact.kind == ArtifactKind::CanonicalOutcome
                            && artifact.sha256 != *outcome_sha256
                        {
                            canonical_mismatch = true;
                            violations.push(ManifestGuardViolation {
                                reason: ManifestGuardReason::ProvenanceMismatch,
                                field: format!("checks.{}.outcome_sha256", check.check_id),
                                detail: format!(
                                    "passed check outcome_sha256 does not match linked CanonicalOutcome artifact {:?}",
                                    artifact_id
                                ),
                            });
                        }
                    }
                }
                if !check.artifact_ids.is_empty() && !matched_linked_artifact && !canonical_mismatch
                {
                    violations.push(ManifestGuardViolation {
                        reason: ManifestGuardReason::ProvenanceMismatch,
                        field: format!("checks.{}.outcome_sha256", check.check_id),
                        detail: "passed check outcome_sha256 does not match any linked evidence artifact sha256"
                            .to_owned(),
                    });
                }
            }
        }

        if violations.is_empty() {
            Ok(())
        } else {
            Err(ManifestGuardError { violations })
        }
    }

    /// Validates `manifest` against all provenance and anti-stub rules and then
    /// enforces `gate`, failing closed on any provenance, stub or promotion violation.
    pub fn enforce_promotion(
        &self,
        gate: &PromotionGate,
        manifest: &EvidenceManifest,
    ) -> Result<PromotionDecision, ManifestGuardError> {
        self.validate_manifest(manifest)?;
        gate.enforce(manifest).map_err(|error| match error {
            PromotionError::Blocked(decision) => ManifestGuardError::single(
                ManifestGuardReason::PromotionBlocked,
                "promotion_decision",
                decision.format_blocking_summary(),
            ),
            other => ManifestGuardError::single(
                ManifestGuardReason::InvalidManifestStructure,
                "promotion_gate",
                other.to_string(),
            ),
        })
    }
}

/// Validates an [`IsolationSummary`] fail-closed so dishonest OS-sandbox claims
/// or failed live-store checks cannot slip into qualification receipts.
pub fn validate_isolation_summary(summary: &IsolationSummary) -> Result<(), ManifestGuardError> {
    let mut violations = Vec::new();
    if summary.enforcement_scope == IsolationEnforcementScope::CooperativeHarnessGuard
        && summary.os_socket_sandbox_enforced
    {
        violations.push(ManifestGuardViolation {
            reason: ManifestGuardReason::IsolationAuditFailed,
            field: "isolation.os_socket_sandbox_enforced".to_owned(),
            detail: "CooperativeHarnessGuard must never claim os_socket_sandbox_enforced=true"
                .to_owned(),
        });
    }
    if !summary.live_store_absent {
        violations.push(ManifestGuardViolation {
            reason: ManifestGuardReason::IsolationAuditFailed,
            field: "isolation.live_store_absent".to_owned(),
            detail: "isolated qualification run observed a live store on disk".to_owned(),
        });
    }
    if summary.registered_local_endpoint_count == 0 {
        violations.push(ManifestGuardViolation {
            reason: ManifestGuardReason::IsolationAuditFailed,
            field: "isolation.registered_local_endpoint_count".to_owned(),
            detail: "isolated qualification run did not register any local loopback listener"
                .to_owned(),
        });
    }
    if summary.allowed_count == 0 {
        violations.push(ManifestGuardViolation {
            reason: ManifestGuardReason::IsolationAuditFailed,
            field: "isolation.allowed_count".to_owned(),
            detail: "isolated qualification run recorded zero verified local harness checks"
                .to_owned(),
        });
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(ManifestGuardError { violations })
    }
}

/// Returns `true` when a hex digest looks like a placeholder or fabricated stub
/// (all-zero/repeated nibble, short periodic repetition of period `1..=8`, or
/// fewer than 4 distinct hex digits).
pub fn is_fabricated_hex_digest(hex: &str) -> bool {
    let bytes = hex.as_bytes();
    if bytes.is_empty() {
        return true;
    }
    let mut seen = [false; 16];
    let mut distinct = 0usize;
    for &byte in bytes {
        let nibble = match byte {
            b'0'..=b'9' => (byte - b'0') as usize,
            b'a'..=b'f' => (byte - b'a' + 10) as usize,
            b'A'..=b'F' => (byte - b'A' + 10) as usize,
            _ => return true,
        };
        if !seen[nibble] {
            seen[nibble] = true;
            distinct += 1;
        }
    }
    if distinct < 4 {
        return true;
    }
    for period in 1..=8usize {
        if period < bytes.len()
            && bytes
                .iter()
                .enumerate()
                .all(|(idx, &byte)| byte == bytes[idx % period])
        {
            return true;
        }
    }
    false
}

fn validate_pin_set_provenance(
    section: &str,
    pins: &[RevisionPin],
    required: &BTreeMap<String, String>,
    violations: &mut Vec<ManifestGuardViolation>,
) {
    let mut actual_by_path: BTreeMap<&str, &RevisionPin> = BTreeMap::new();
    for pin in pins {
        if is_fabricated_hex_digest(&pin.sha256) {
            violations.push(ManifestGuardViolation {
                reason: ManifestGuardReason::FabricatedStubResult,
                field: format!("{section}.{}.sha256", pin.id),
                detail: "revision pin sha256 uses a placeholder or fabricated hex digest"
                    .to_owned(),
            });
        }
        if pin.byte_len == 0 {
            violations.push(ManifestGuardViolation {
                reason: ManifestGuardReason::FabricatedStubResult,
                field: format!("{section}.{}.byte_len", pin.id),
                detail: "revision pin byte_len must be > 0".to_owned(),
            });
        }
        actual_by_path.insert(pin.path.as_str(), pin);
    }

    for (required_path, expected_sha256) in required {
        match actual_by_path.get(required_path.as_str()) {
            None => violations.push(ManifestGuardViolation {
                reason: ManifestGuardReason::MissingRequiredProvenance,
                field: format!("{section}.{required_path}"),
                detail: format!("required provenance pin for {required_path:?} is missing"),
            }),
            Some(pin) => {
                if pin.sha256 != *expected_sha256 {
                    violations.push(ManifestGuardViolation {
                        reason: ManifestGuardReason::ProvenanceMismatch,
                        field: format!("{section}.{required_path}"),
                        detail: format!(
                            "pinned digest for {required_path:?} does not match current repository content"
                        ),
                    });
                }
            }
        }
    }
}

/// Extracts and validates the isolation scope recorded in
/// `manifest.configuration().settings`, failing closed if `isolation_scope` is
/// missing/invalid or paired with a dishonest `os_socket_sandbox_enforced` claim.
pub fn verified_manifest_isolation_scope(
    manifest: &EvidenceManifest,
) -> Result<&str, ManifestGuardError> {
    let mut violations = Vec::new();
    validate_manifest_isolation_settings(manifest, &mut violations);
    let settings = &manifest.configuration().settings;
    let scope = match settings.get("isolation_scope") {
        Some(Value::String(scope)) if scope == "cooperative_harness_guard" => Some(scope.as_str()),
        Some(_) => None,
        None => {
            violations.push(ManifestGuardViolation {
                reason: ManifestGuardReason::IsolationAuditFailed,
                field: "configuration.settings.isolation_scope".to_owned(),
                detail: "manifest configuration.settings must declare isolation_scope".to_owned(),
            });
            None
        }
    };
    if !matches!(
        settings.get("os_socket_sandbox_enforced"),
        Some(Value::Bool(false))
    ) && !violations
        .iter()
        .any(|v| v.field == "configuration.settings.os_socket_sandbox_enforced")
    {
        violations.push(ManifestGuardViolation {
            reason: ManifestGuardReason::IsolationAuditFailed,
            field: "configuration.settings.os_socket_sandbox_enforced".to_owned(),
            detail: "manifest configuration.settings must declare os_socket_sandbox_enforced=false for cooperative_harness_guard"
                .to_owned(),
        });
    }
    if !violations.is_empty() {
        return Err(ManifestGuardError { violations });
    }
    Ok(scope.expect("validated cooperative_harness_guard isolation_scope"))
}

fn validate_manifest_isolation_settings(
    manifest: &EvidenceManifest,
    violations: &mut Vec<ManifestGuardViolation>,
) {
    let settings = &manifest.configuration().settings;
    if let Some(scope_value) = settings.get("isolation_scope") {
        match scope_value.as_str() {
            Some("cooperative_harness_guard") => {}
            _ => {
                violations.push(ManifestGuardViolation {
                    reason: ManifestGuardReason::IsolationAuditFailed,
                    field: "configuration.settings.isolation_scope".to_owned(),
                    detail: "configuration.settings.isolation_scope must be \"cooperative_harness_guard\""
                        .to_owned(),
                });
            }
        }
    }
    if let Some(os_sandbox_value) = settings.get("os_socket_sandbox_enforced") {
        match os_sandbox_value.as_bool() {
            Some(false) => {}
            Some(true) => {
                violations.push(ManifestGuardViolation {
                    reason: ManifestGuardReason::IsolationAuditFailed,
                    field: "configuration.settings.os_socket_sandbox_enforced".to_owned(),
                    detail: "configuration.settings cannot claim os_socket_sandbox_enforced=true without an OS-enforced socket sandbox"
                        .to_owned(),
                });
            }
            None => {
                violations.push(ManifestGuardViolation {
                    reason: ManifestGuardReason::IsolationAuditFailed,
                    field: "configuration.settings.os_socket_sandbox_enforced".to_owned(),
                    detail: "configuration.settings.os_socket_sandbox_enforced must be a boolean"
                        .to_owned(),
                });
            }
        }
    }
}

fn read_repo_revision_pin(
    id: &str,
    relative_path: &str,
    revision: &str,
    repo_root: &Path,
) -> Result<RevisionPin, ManifestGuardError> {
    RevisionPin::from_file(id, relative_path, revision, repo_root).map_err(|error| {
        ManifestGuardError::single(
            ManifestGuardReason::MissingRequiredProvenance,
            relative_path,
            format!("unable to read repository provenance file {relative_path:?}: {error}"),
        )
    })
}

fn is_valid_rust_toolchain_provenance(toolchain: &str) -> bool {
    if has_stub_marker(toolchain) {
        return false;
    }
    let Some(rest) = toolchain.trim().strip_prefix("rustc ") else {
        return false;
    };
    let version_token = rest.split_whitespace().next().unwrap_or("");
    let core_version = version_token.split('-').next().unwrap_or("");
    let mut parts = core_version.split('.');
    let Some(major) = parts.next().and_then(|value| value.parse::<u32>().ok()) else {
        return false;
    };
    let Some(minor) = parts.next().and_then(|value| value.parse::<u32>().ok()) else {
        return false;
    };
    let Some(_patch) = parts.next().and_then(|value| value.parse::<u32>().ok()) else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    major > 1 || (major == 1 && minor >= 85)
}

fn has_stub_marker(value: &str) -> bool {
    value
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|token| {
            matches!(
                token.to_ascii_lowercase().as_str(),
                "stub" | "fake" | "mock" | "placeholder" | "dummy" | "fabricated"
            )
        })
}

fn detect_stub_check_command(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Some("check command must not be empty".to_owned());
    }
    let normalized = trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();

    if matches!(
        normalized.as_str(),
        "true" | ":" | "exit 0" | "echo" | "printf"
    ) || normalized.starts_with("echo ")
        || normalized.starts_with("printf ")
    {
        return Some(format!(
            "check command {trimmed:?} is a no-op/stub command and cannot substantiate passing evidence"
        ));
    }

    for forbidden in [
        "set +e",
        "continue-on-error",
        "promotion_gate_tdd",
        "--stub",
        "--fake",
        "--mock",
        "stub-pass",
        "fake-pass",
        "mock-pass",
        "fabricated",
    ] {
        if normalized.contains(forbidden) {
            return Some(format!(
                "check command {trimmed:?} contains forbidden fail-open or fabricated stub directive {forbidden:?}"
            ));
        }
    }

    let compact = compact_shell_operators(&normalized);
    for fail_open in [
        "||true", "||:", ";true", ";:", "&&exit 0", ";exit 0", "||exit 0",
    ] {
        if contains_shell_directive_with_boundary(&compact, fail_open) {
            return Some(format!(
                "check command {trimmed:?} contains forbidden fail-open shell directive {fail_open:?}"
            ));
        }
    }

    None
}

fn compact_shell_operators(normalized: &str) -> String {
    let mut out = String::with_capacity(normalized.len());
    let bytes = normalized.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let is_op = bytes[i] == b';'
            || (i + 1 < bytes.len()
                && ((bytes[i] == b'|' && bytes[i + 1] == b'|')
                    || (bytes[i] == b'&' && bytes[i + 1] == b'&')));
        if is_op {
            while out.ends_with(' ') {
                out.pop();
            }
            if bytes[i] == b';' {
                out.push(';');
                i += 1;
            } else {
                out.push(bytes[i] as char);
                out.push(bytes[i + 1] as char);
                i += 2;
            }
            while i < bytes.len() && bytes[i] == b' ' {
                i += 1;
            }
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn contains_shell_directive_with_boundary(compact: &str, needle: &str) -> bool {
    let mut search_start = 0;
    while let Some(rel_idx) = compact[search_start..].find(needle) {
        let after = search_start + rel_idx + needle.len();
        let at_boundary = match compact.as_bytes().get(after) {
            None => true,
            Some(&next) => matches!(next, b' ' | b';' | b'&' | b'|' | b')' | b'\n'),
        };
        if at_boundary {
            return true;
        }
        search_start = search_start + rel_idx + 1;
    }
    false
}

fn record_event(
    state: &mut GuardState,
    surface: IsolationSurface,
    decision: IsolationDecision,
    reason: &str,
) {
    let seq = state.next_seq;
    state.next_seq += 1;
    state.events.push(IsolationAuditEvent {
        seq,
        surface,
        decision,
        reason: reason.to_owned(),
    });
}

fn is_canonical_loopback(ip: IpAddr) -> bool {
    matches!(
        ip,
        IpAddr::V4(Ipv4Addr::LOCALHOST) | IpAddr::V6(Ipv6Addr::LOCALHOST)
    )
}

fn format_host_header(addr: SocketAddr) -> String {
    match addr {
        SocketAddr::V4(v4) => v4.to_string(),
        SocketAddr::V6(v6) => format!("[{}]:{}", v6.ip(), v6.port()),
    }
}

fn looks_like_dns_hostname(host_port: &str) -> bool {
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split_once(']').map(|(inside, _)| inside).unwrap_or("")
    } else {
        host_port
            .rsplit_once(':')
            .map(|(before, _)| before)
            .unwrap_or(host_port)
    };
    !host.is_empty() && host.bytes().any(|byte| byte.is_ascii_alphabetic())
}

fn query_contains_forbidden_credential(query: &str) -> bool {
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let raw_key = pair.split_once('=').map(|(k, _)| k).unwrap_or(pair);
        let mut decoded = raw_key.to_owned();
        for _ in 0..3 {
            let next = percent_decode_ascii(&decoded);
            if next == decoded {
                break;
            }
            decoded = next;
        }
        let normalized: String = decoded
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|ch| ch.to_ascii_lowercase())
            .collect();
        if FORBIDDEN_QUERY_CREDENTIAL_EXACT_KEYS.contains(&normalized.as_str())
            || FORBIDDEN_QUERY_CREDENTIAL_FRAGMENTS
                .iter()
                .any(|fragment| normalized.contains(fragment))
        {
            return true;
        }
    }
    false
}

fn percent_decode_ascii(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%' && idx + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[idx + 1]), hex_nibble(bytes[idx + 2])) {
                let decoded = (hi << 4) | lo;
                if decoded.is_ascii() {
                    out.push(char::from(decoded));
                    idx += 3;
                    continue;
                }
            }
        }
        out.push(char::from(bytes[idx]));
        idx += 1;
    }
    out
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn validate_local_http_headers(
    headers: &[(String, String)],
    authorized: &AuthorizedLocalUrl,
    body_len: usize,
) -> Result<(), NetworkBlockReason> {
    let expected_host = authorized.host_header();
    let expected_origin = authorized.origin();
    let mut seen_host = false;
    let mut seen_origin = false;
    let mut seen_content_length = false;
    let mut seen_connection = false;
    for (name, value) in headers {
        if name.is_empty()
            || name
                .bytes()
                .any(|byte| byte <= 0x20 || byte == b':' || byte == 0x7f)
            || value
                .bytes()
                .any(|byte| byte == b'\r' || byte == b'\n' || byte == 0)
        {
            return Err(NetworkBlockReason::MalformedEndpoint);
        }
        let lowered = name.to_ascii_lowercase();
        if FORBIDDEN_HTTP_CREDENTIAL_HEADERS.contains(&lowered.as_str()) {
            return Err(NetworkBlockReason::ForbiddenCredentialHeader);
        }
        if lowered == "cookie" {
            let valid_synthetic_cookies = !value.trim().is_empty()
                && value.split(';').all(|pair| {
                    let trimmed = pair.trim();
                    trimmed.starts_with("tq_session=") || trimmed.starts_with("tq_bootstrap=")
                });
            if !valid_synthetic_cookies {
                return Err(NetworkBlockReason::ForbiddenCredentialHeader);
            }
        }
        if lowered == "transfer-encoding" {
            return Err(NetworkBlockReason::MalformedEndpoint);
        }
        if lowered == "content-length" {
            let trimmed = value.trim();
            let valid_len = !trimmed.is_empty()
                && trimmed.bytes().all(|byte| byte.is_ascii_digit())
                && trimmed.parse::<usize>() == Ok(body_len);
            if seen_content_length || !valid_len {
                return Err(NetworkBlockReason::MalformedEndpoint);
            }
            seen_content_length = true;
        }
        if lowered == "connection" {
            if seen_connection || !value.trim().eq_ignore_ascii_case("close") {
                return Err(NetworkBlockReason::MalformedEndpoint);
            }
            seen_connection = true;
        }
        if lowered == "host" {
            if seen_host || value.trim() != expected_host {
                return Err(NetworkBlockReason::HostHeaderMismatch);
            }
            seen_host = true;
        }
        if lowered == "origin" {
            if seen_origin || value.trim() != expected_origin {
                return Err(NetworkBlockReason::OriginHeaderMismatch);
            }
            seen_origin = true;
        }
    }
    Ok(())
}

fn encode_local_http_request(
    request: &LocalHttpRequest,
    authorized: &AuthorizedLocalUrl,
) -> Vec<u8> {
    let mut wire = Vec::new();
    let host_header = authorized.host_header();
    let has_host = request
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("host"));
    let has_connection = request
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("connection"));
    let has_content_length = request
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("content-length"));

    let head = format!(
        "{} {} HTTP/1.1\r\n",
        request.method,
        authorized.path_and_query()
    );
    wire.extend_from_slice(head.as_bytes());
    if !has_host {
        wire.extend_from_slice(format!("Host: {host_header}\r\n").as_bytes());
    }
    for (name, value) in &request.headers {
        wire.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    if !request.body.is_empty() && !has_content_length {
        wire.extend_from_slice(format!("Content-Length: {}\r\n", request.body.len()).as_bytes());
    }
    if !has_connection {
        wire.extend_from_slice(b"Connection: close\r\n");
    }
    wire.extend_from_slice(b"\r\n");
    wire.extend_from_slice(&request.body);
    wire
}

fn remaining_until(deadline: Instant) -> Result<Duration, IsolationError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or(IsolationError::LocalTransportFailed(
            "loopback operation exceeded deadline",
        ))
}

fn set_stream_deadlines(stream: &TcpStream, deadline: Instant) -> Result<(), IsolationError> {
    stream
        .set_read_timeout(Some(remaining_until(deadline)?))
        .map_err(|_| IsolationError::LocalTransportFailed("failed to configure read timeout"))?;
    stream
        .set_write_timeout(Some(remaining_until(deadline)?))
        .map_err(|_| IsolationError::LocalTransportFailed("failed to configure write timeout"))
}

fn parse_local_http_response(
    raw: &[u8],
    expect_body: bool,
) -> Result<LocalHttpResponse, IsolationError> {
    let header_end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or(IsolationError::LocalTransportFailed(
            "loopback HTTP response missing header terminator",
        ))?;
    let header_text = std::str::from_utf8(&raw[..header_end]).map_err(|_| {
        IsolationError::LocalTransportFailed("loopback HTTP headers are not valid UTF-8")
    })?;
    let mut lines = header_text.split("\r\n");
    let status_line = lines.next().ok_or(IsolationError::LocalTransportFailed(
        "loopback HTTP response missing status line",
    ))?;
    if !status_line.starts_with("HTTP/1.1 ") && !status_line.starts_with("HTTP/1.0 ") {
        return Err(IsolationError::LocalTransportFailed(
            "loopback HTTP response has unsupported protocol version",
        ));
    }
    let status_code = status_line
        .split_ascii_whitespace()
        .nth(1)
        .filter(|code| code.len() == 3 && code.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|code| (100..=599).contains(code))
        .ok_or(IsolationError::LocalTransportFailed(
            "loopback HTTP response has invalid status code",
        ))?;

    let mut headers = Vec::new();
    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return Err(IsolationError::LocalTransportFailed(
                "loopback HTTP response has malformed header line",
            ));
        };
        let trimmed_name = name.trim();
        let trimmed_value = value.trim();
        if trimmed_name.eq_ignore_ascii_case("transfer-encoding") {
            if is_chunked || !trimmed_value.eq_ignore_ascii_case("chunked") {
                return Err(IsolationError::LocalTransportFailed(
                    "loopback HTTP Transfer-Encoding is unsupported or duplicated",
                ));
            }
            is_chunked = true;
        }
        if trimmed_name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some()
                || trimmed_value.is_empty()
                || !trimmed_value.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(IsolationError::LocalTransportFailed(
                    "loopback HTTP response has invalid or duplicate Content-Length header",
                ));
            }
            let parsed = trimmed_value.parse::<usize>().map_err(|_| {
                IsolationError::LocalTransportFailed("loopback HTTP Content-Length is invalid")
            })?;
            content_length = Some(parsed);
        }
        headers.push((trimmed_name.to_owned(), trimmed_value.to_owned()));
    }

    if is_chunked && content_length.is_some() {
        return Err(IsolationError::LocalTransportFailed(
            "loopback HTTP response combined Transfer-Encoding and Content-Length",
        ));
    }

    let raw_body = &raw[header_end + 4..];
    let bodyless_response =
        !expect_body || (100..=199).contains(&status_code) || matches!(status_code, 204 | 304);
    let body = if bodyless_response {
        if !raw_body.is_empty() {
            return Err(IsolationError::LocalTransportFailed(
                "bodyless HTTP response unexpectedly contained body bytes",
            ));
        }
        Vec::new()
    } else if is_chunked {
        decode_chunked_body(raw_body)?
    } else if let Some(expected) = content_length {
        if raw_body.len() != expected {
            return Err(IsolationError::LocalTransportFailed(
                "loopback HTTP body length did not match Content-Length",
            ));
        }
        raw_body.to_vec()
    } else {
        raw_body.to_vec()
    };

    Ok(LocalHttpResponse {
        status_code,
        headers,
        body,
    })
}

fn decode_chunked_body(raw: &[u8]) -> Result<Vec<u8>, IsolationError> {
    let mut cursor = 0usize;
    let mut decoded = Vec::new();
    loop {
        let Some(rel_end) = raw[cursor..].windows(2).position(|w| w == b"\r\n") else {
            return Err(IsolationError::LocalTransportFailed(
                "malformed chunked HTTP response",
            ));
        };
        let size_line = std::str::from_utf8(&raw[cursor..cursor + rel_end]).map_err(|_| {
            IsolationError::LocalTransportFailed("invalid UTF-8 in chunked size line")
        })?;
        let size_hex = size_line
            .split_once(';')
            .map_or(size_line, |(head, _)| head)
            .trim();
        if size_hex.is_empty() || !size_hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(IsolationError::LocalTransportFailed(
                "invalid hex chunk size in HTTP response",
            ));
        }
        let chunk_len = usize::from_str_radix(size_hex, 16).map_err(|_| {
            IsolationError::LocalTransportFailed("invalid hex chunk size in HTTP response")
        })?;
        if chunk_len > MAX_LOCAL_HTTP_RESPONSE_BYTES {
            return Err(IsolationError::LocalTransportFailed(
                "decoded chunked HTTP response exceeded bounded size limit",
            ));
        }
        cursor = cursor
            .checked_add(rel_end)
            .and_then(|pos| pos.checked_add(2))
            .ok_or(IsolationError::LocalTransportFailed(
                "malformed chunked HTTP response",
            ))?;
        if chunk_len == 0 {
            if &raw[cursor..] != b"\r\n" {
                return Err(IsolationError::LocalTransportFailed(
                    "malformed chunked HTTP terminator",
                ));
            }
            break;
        }
        let chunk_end =
            cursor
                .checked_add(chunk_len)
                .ok_or(IsolationError::LocalTransportFailed(
                    "truncated chunked HTTP response",
                ))?;
        let next_cursor = chunk_end
            .checked_add(2)
            .ok_or(IsolationError::LocalTransportFailed(
                "truncated chunked HTTP response",
            ))?;
        if next_cursor > raw.len() || &raw[chunk_end..next_cursor] != b"\r\n" {
            return Err(IsolationError::LocalTransportFailed(
                "truncated chunked HTTP response",
            ));
        }
        let new_decoded_len =
            decoded
                .len()
                .checked_add(chunk_len)
                .ok_or(IsolationError::LocalTransportFailed(
                    "decoded chunked HTTP response exceeded bounded size limit",
                ))?;
        if new_decoded_len > MAX_LOCAL_HTTP_RESPONSE_BYTES {
            return Err(IsolationError::LocalTransportFailed(
                "decoded chunked HTTP response exceeded bounded size limit",
            ));
        }
        decoded.extend_from_slice(&raw[cursor..chunk_end]);
        cursor = next_cursor;
    }
    Ok(decoded)
}

fn path_matches_credential_pattern(path: &Path) -> bool {
    for component in path.components() {
        let Component::Normal(segment) = component else {
            continue;
        };
        let lower = segment.to_string_lossy().to_ascii_lowercase();
        if FORBIDDEN_CREDENTIAL_PATH_SEGMENTS.contains(&lower.as_str())
            || lower.starts_with(".env.")
            || lower.starts_with("credentials.")
            || lower.starts_with("secrets.")
        {
            return true;
        }
    }
    if let Some(ext) = path.extension() {
        let lower_ext = ext.to_string_lossy().to_ascii_lowercase();
        if FORBIDDEN_CREDENTIAL_EXTENSIONS.contains(&lower_ext.as_str()) {
            return true;
        }
    }
    false
}

fn canonicalize_or_parent(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| {
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            if let Ok(canon_parent) = fs::canonicalize(parent) {
                return canon_parent.join(name);
            }
        }
        path.to_path_buf()
    })
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    left == right || left.starts_with(right) || right.starts_with(left)
}

fn is_safe_adapter_identifier(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 64
        || !bytes[0].is_ascii_lowercase()
        || !bytes
            .last()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        || !bytes.iter().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(*byte, b'.' | b'_' | b'-')
        })
    {
        return false;
    }
    let normalized: String = value.chars().filter(char::is_ascii_alphanumeric).collect();
    !(value.starts_with("sk-")
        || value.starts_with("ghp-")
        || value.starts_with("ghp_")
        || value.starts_with("eyj")
        || normalized.contains("secret")
        || normalized.contains("token")
        || normalized.contains("password")
        || normalized.contains("apikey")
        || normalized.contains("bearer"))
}

fn sanitize_adapter_identifier(value: &str) -> String {
    if is_safe_adapter_identifier(value) {
        value.to_owned()
    } else {
        "<redacted>".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_adapter_identifier_redacts_secret_or_whitespace_inputs() {
        assert_eq!(
            sanitize_adapter_identifier("market_data.quote"),
            "market_data.quote"
        );
        assert_eq!(
            sanitize_adapter_identifier("https://user:SECRET@api.example.test/v1"),
            "<redacted>"
        );
        assert_eq!(sanitize_adapter_identifier(""), "<redacted>");
    }

    #[test]
    fn env_classification_separates_live_proxy_credential_and_allowlist() {
        assert_eq!(IsolatedEnvSnapshot::classify_var_name("PATH"), Ok(()));
        assert_eq!(
            IsolatedEnvSnapshot::classify_var_name("TERMINALQ_LIVE_OPT_IN"),
            Err(CredentialBlockReason::LiveModeConfiguration)
        );
        assert_eq!(
            IsolatedEnvSnapshot::classify_var_name("https_proxy"),
            Err(CredentialBlockReason::ProxyConfiguration)
        );
        assert_eq!(
            IsolatedEnvSnapshot::classify_var_name("OPENAI_API_KEY"),
            Err(CredentialBlockReason::CredentialEnvironmentVariable)
        );
        assert_eq!(
            IsolatedEnvSnapshot::classify_var_name("CUSTOM_UNLISTED_VAR"),
            Err(CredentialBlockReason::NonAllowlistedEnvironmentVariable)
        );
    }

    #[test]
    fn decode_chunked_body_rejects_overflow_plus_sign_and_malformed_framing() {
        assert_eq!(
            decode_chunked_body(b"4\r\nwiki\r\n5\r\npedia\r\n0\r\n\r\n").expect("valid chunked"),
            b"wikipedia"
        );
        for bad in [
            b"ffffffffffffffff\r\nabc\r\n0\r\n\r\n".as_slice(),
            b"+4\r\nwiki\r\n0\r\n\r\n".as_slice(),
            b"\r\n0\r\n\r\n".as_slice(),
            b"4\r\nwiki\r\n0\r\nextra".as_slice(),
        ] {
            assert!(
                matches!(
                    decode_chunked_body(bad),
                    Err(IsolationError::LocalTransportFailed(_))
                ),
                "malformed chunked body must fail closed without panicking"
            );
        }
    }

    #[test]
    fn parse_local_http_response_enforces_strict_status_chunked_and_content_length() {
        assert!(
            parse_local_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}", true)
                .is_ok()
        );
        // Compliant HEAD and 204 responses may report Content-Length > 0 with an empty body.
        let head_ok =
            parse_local_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 42\r\n\r\n", false)
                .expect("HEAD response with Content-Length > 0 and empty body is valid");
        assert_eq!(head_ok.status_code, 200);
        assert!(head_ok.body.is_empty());
        assert!(
            parse_local_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}", false)
                .is_err(),
            "HEAD response carrying non-empty body bytes must fail closed"
        );
        assert!(
            parse_local_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 42\r\n\r\n", true)
                .is_err(),
            "GET response with mismatched Content-Length must still fail closed"
        );
        for bad in [
            b"HTTP/1.1 99 Invalid\r\nContent-Length: 0\r\n\r\n".as_slice(),
            b"HTTP/1.1 600 Invalid\r\nContent-Length: 0\r\n\r\n".as_slice(),
            b"HTTP/1.1 2000 Invalid\r\nContent-Length: 0\r\n\r\n".as_slice(),
            b"HTTP/1.1 200 OK\r\nContent-Length: +2\r\n\r\n{}".as_slice(),
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n".as_slice(),
        ] {
            assert!(
                matches!(
                    parse_local_http_response(bad, true),
                    Err(IsolationError::LocalTransportFailed(_))
                ),
                "malformed HTTP response must fail closed"
            );
        }
    }

    #[test]
    fn query_credential_check_blocks_double_encoded_and_compound_keys_without_false_positives() {
        assert!(query_contains_forbidden_credential("%2561pi_key=secret"));
        assert!(query_contains_forbidden_credential("x_api_key=secret"));
        assert!(query_contains_forbidden_credential("id_token=abc"));
        assert!(query_contains_forbidden_credential("private_key=abc"));
        assert!(query_contains_forbidden_credential("jwt=abc"));
        assert!(!query_contains_forbidden_credential(
            "idempotency_key=qual-1"
        ));
        assert!(!query_contains_forbidden_credential(
            "room_id=room_night_wire"
        ));
    }
}
