//! API request-isolation middleware, loopback/Host/Origin/no-store enforcement,
//! private file-permission guards, global `~/.env` rejection, and redacted
//! audit/diagnostic serialization (R001, R002, R018, R019, R020).

use crate::auth::{AuthState, Session};
use crate::config::Mode;
use crate::errors::{ForbiddenCode, ProblemDetails, safe_known_instance};
use crate::routes::authenticated_session;
use axum::extract::{Request, State};
use axum::http::header::{CACHE_CONTROL, HOST, ORIGIN, X_CONTENT_TYPE_OPTIONS};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::net::SocketAddr;
use std::path::{Component, Path};
use std::time::{SystemTime, UNIX_EPOCH};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::{
    CallerIdentity, CallerResolutionInput, OperationKind, PolicyAuditRecord, PolicyDenial,
    PolicyMode, PolicyService, PrincipalRole, ProtectedSurface, ResolvedCaller,
    contains_prefixed_credential_token, contains_sensitive_marker,
};

/// Client-supplied headers that must never establish principal identity and
/// trigger fail-closed spoofing rejection when any value disagrees with the
/// authenticated session or is sent without an authenticated session.
pub const CLIENT_IDENTITY_SPOOF_HEADERS: &[&str] = &[
    "x-user-id",
    "x-principal-id",
    "x-forwarded-user",
    "x-remote-user",
    "x-authenticated-user",
    "x-acting-as",
];

/// Forbidden JSON keys that must be redacted from any diagnostic payload.
const SENSITIVE_DIAGNOSTIC_KEYS: &[&str] = &[
    "secret",
    "token",
    "password",
    "cookie",
    "bearer",
    "apikey",
    "api_key",
    "authorization",
    "jwt",
    "tq_session",
    "conversation_text",
    "message_text",
    "content_preview",
    "holdings",
    "positions",
    "account_number",
];

/// Request extension injected by [`enforce_authenticated_policy_guard`] after
/// verifying the server-side `tq_session` cookie via [`PolicyService`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedCaller {
    pub session: Session,
    pub caller: ResolvedCaller,
    pub audit: PolicyAuditRecord,
}

/// Shared state for [`enforce_authenticated_policy_guard`].
#[derive(Clone)]
pub struct PolicyGuardState {
    auth: AuthState,
    policy: PolicyService,
    policy_revision: Revision,
    fixed_timestamp_epoch_ms: Option<u64>,
}

impl PolicyGuardState {
    pub fn new(auth: AuthState, mode: Mode) -> Self {
        let policy_mode = match mode {
            Mode::Synthetic => PolicyMode::Synthetic,
            Mode::Live => PolicyMode::Live,
        };
        Self {
            auth,
            policy: PolicyService::new(policy_mode),
            policy_revision: Revision::zero(),
            fixed_timestamp_epoch_ms: None,
        }
    }

    /// Sets the active policy revision recorded on middleware audit records.
    pub const fn with_policy_revision(mut self, revision: Revision) -> Self {
        self.policy_revision = revision;
        self
    }

    /// Overrides the decision clock for deterministic synthetic tests.
    pub const fn with_fixed_timestamp_epoch_ms(mut self, timestamp_epoch_ms: u64) -> Self {
        self.fixed_timestamp_epoch_ms = Some(timestamp_epoch_ms);
        self
    }

    pub fn auth(&self) -> &AuthState {
        &self.auth
    }

    pub const fn policy(&self) -> &PolicyService {
        &self.policy
    }

    pub const fn policy_revision(&self) -> Revision {
        self.policy_revision
    }

    fn current_timestamp_epoch_ms(&self) -> u64 {
        if let Some(fixed) = self.fixed_timestamp_epoch_ms {
            return fixed;
        }
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    }
}

/// Validates that a bind address is strictly loopback (`127.0.0.1` or `::1`).
///
/// Wildcard addresses (`0.0.0.0`, `::`) and non-loopback interface addresses
/// fail closed (R018).
pub fn validate_loopback_bind_addr(addr: SocketAddr) -> Result<(), ForbiddenCode> {
    if addr.ip().is_loopback() {
        Ok(())
    } else {
        Err(ForbiddenCode::ForbiddenHost)
    }
}

/// Error returned when parsing an opt-in HTTPS [`AllowedOrigin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedOriginError(String);

impl std::fmt::Display for AllowedOriginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AllowedOriginError {}

/// Canonical opt-in HTTPS origin permitted alongside loopback when running
/// behind a TLS-terminating reverse proxy (for example, tailnet-only serving).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedOrigin {
    origin: String,
    authority: String,
}

impl AllowedOrigin {
    /// Parses a strict `https://<hostname>[:port]` origin.
    ///
    /// Rejects non-HTTPS schemes, paths/queries/fragments/credentials/wildcards,
    /// raw IP literals, `localhost`/`*.localhost`, and invalid/zero/leading-zero ports.
    /// Explicit `:443` is canonicalized away to match browser `Origin` headers.
    pub fn parse(raw: &str) -> Result<Self, AllowedOriginError> {
        let invalid = |msg: &str| Err(AllowedOriginError(msg.to_owned()));
        if raw.is_empty()
            || raw
                .bytes()
                .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
        {
            return invalid("origin must be non-empty without whitespace or control characters");
        }
        let authority_raw = raw
            .strip_prefix("https://")
            .ok_or_else(|| AllowedOriginError("origin must use the https:// scheme".to_owned()))?;
        if authority_raw.is_empty()
            || authority_raw.contains(['/', '?', '#', '@', '*', '\\', '[', ']'])
        {
            return invalid(
                "origin must not contain path, query, fragment, userinfo, wildcard or bracket characters",
            );
        }
        let (host_raw, port) = match authority_raw.rsplit_once(':') {
            Some((host, port_raw)) => {
                if host.contains(':') {
                    return invalid("origin must not contain multiple colons");
                }
                if port_raw.is_empty()
                    || port_raw.starts_with('0')
                    || !port_raw.bytes().all(|byte| byte.is_ascii_digit())
                {
                    return invalid("origin port must be a canonical integer in 1..=65535");
                }
                let parsed = port_raw.parse::<u16>().map_err(|_| {
                    AllowedOriginError("origin port must be in 1..=65535".to_owned())
                })?;
                let canonical_port = if parsed == 443 { None } else { Some(parsed) };
                (host, canonical_port)
            }
            None => (authority_raw, None),
        };
        let host = host_raw.to_ascii_lowercase();
        if host.is_empty() || host.len() > 253 || host.ends_with('.') {
            return invalid("origin hostname length or format is invalid");
        }
        let labels: Vec<&str> = host.split('.').collect();
        if labels.len() < 2 {
            return invalid("origin hostname must contain at least two labels");
        }
        for label in &labels {
            if label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                return invalid("origin hostname contains an invalid DNS label");
            }
        }
        let last_label = labels[labels.len() - 1];
        if last_label.bytes().all(|b| b.is_ascii_digit()) || last_label == "localhost" {
            return invalid("origin hostname must not be a raw IP literal or localhost");
        }
        let authority = match port {
            Some(port) => format!("{host}:{port}"),
            None => host,
        };
        let origin = format!("https://{authority}");
        Ok(Self { origin, authority })
    }

    /// Canonical `https://<host>[:port]` origin string.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Canonical `<host>[:port]` authority string.
    pub fn authority(&self) -> &str {
        &self.authority
    }
}

enum HostKind {
    Loopback(String),
    AllowedRemote,
}

/// Validates loopback `Host` and browser `Origin` headers (R018).
///
/// Accepts `127.0.0.1[:port]`, `localhost[:port]` and bracketed IPv6 loopback
/// `[::1][:port]`. Rejects missing, duplicate or non-loopback `Host` headers,
/// cross-origin or non-`http://` `Origin` headers, and missing `Origin` on
/// state-changing methods (`POST`, `PUT`, `PATCH`, `DELETE`, etc.).
pub fn validate_loopback_host_and_origin(
    headers: &HeaderMap,
    method: &Method,
) -> Result<(), ForbiddenCode> {
    validate_request_host_and_origin(headers, method, None)
}

/// Validates `Host` and `Origin` headers against loopback and an optional
/// opt-in HTTPS [`AllowedOrigin`].
pub fn validate_request_host_and_origin(
    headers: &HeaderMap,
    method: &Method,
    allowed_origin: Option<&AllowedOrigin>,
) -> Result<(), ForbiddenCode> {
    let require_origin = !matches!(*method, Method::GET | Method::HEAD);

    let mut hosts = headers.get_all(HOST).iter();
    let raw_host = hosts
        .next()
        .and_then(|value| value.to_str().ok())
        .ok_or(ForbiddenCode::ForbiddenHost)?;
    if hosts.next().is_some() {
        return Err(ForbiddenCode::ForbiddenHost);
    }

    let host_kind = if let Some(loopback_auth) = normalize_loopback_authority(raw_host) {
        HostKind::Loopback(loopback_auth)
    } else if allowed_origin.is_some_and(|allowed| {
        AllowedOrigin::parse(&format!("https://{raw_host}"))
            .ok()
            .as_ref()
            == Some(allowed)
    }) {
        HostKind::AllowedRemote
    } else {
        return Err(ForbiddenCode::ForbiddenHost);
    };

    let mut origins = headers.get_all(ORIGIN).iter();
    let origin = origins.next();
    if origins.next().is_some() {
        return Err(ForbiddenCode::ForbiddenOrigin);
    }

    match origin {
        Some(value) => {
            let value = value.to_str().map_err(|_| ForbiddenCode::ForbiddenOrigin)?;
            let matches_allowed_remote = allowed_origin
                .is_some_and(|allowed| AllowedOrigin::parse(value).ok().as_ref() == Some(allowed));
            match host_kind {
                HostKind::Loopback(loopback_auth) => {
                    let matches_loopback = value
                        .strip_prefix("http://")
                        .and_then(normalize_loopback_authority)
                        .as_deref()
                        == Some(loopback_auth.as_str());
                    if !matches_loopback && !matches_allowed_remote {
                        return Err(ForbiddenCode::ForbiddenOrigin);
                    }
                }
                HostKind::AllowedRemote => {
                    if !matches_allowed_remote {
                        return Err(ForbiddenCode::ForbiddenOrigin);
                    }
                }
            }
        }
        None if require_origin => return Err(ForbiddenCode::ForbiddenOrigin),
        None => {}
    }

    Ok(())
}

/// Collects every client-supplied principal assertion header value across all
/// recognized spoofing headers and duplicate header occurrences.
pub fn extract_client_supplied_principals(headers: &HeaderMap) -> Vec<&str> {
    let mut supplied = Vec::new();
    for &name in CLIENT_IDENTITY_SPOOF_HEADERS {
        for value in headers.get_all(name) {
            supplied.push(value.to_str().unwrap_or("<invalid-header>"));
        }
    }
    supplied
}

/// Axum middleware enforcing loopback (plus optional allowed HTTPS origin)
/// Host/Origin checks and `Cache-Control: no-store` plus
/// `X-Content-Type-Options: nosniff` on every response (R018).
pub async fn enforce_request_safety(request: Request, next: Next) -> Response {
    let instance = safe_known_instance(request.uri().path());
    let allowed_origin = request.extensions().get::<AllowedOrigin>();
    if let Err(code) =
        validate_request_host_and_origin(request.headers(), request.method(), allowed_origin)
    {
        return finalized_forbidden(code, instance);
    }
    let mut response = next.run(request).await;
    apply_no_store_headers(&mut response);
    response
}

/// Axum middleware enforcing loopback (plus optional allowed HTTPS origin)
/// Host/Origin checks, server-side `tq_session` authentication via
/// [`PolicyService::resolve_caller`] (never trusting client-supplied user
/// headers), and `Cache-Control: no-store` plus
/// `X-Content-Type-Options: nosniff` on every response (R001, R002, R018).
pub async fn enforce_authenticated_policy_guard(
    State(state): State<PolicyGuardState>,
    mut request: Request,
    next: Next,
) -> Response {
    let instance = safe_known_instance(request.uri().path());
    let allowed_origin = request
        .extensions()
        .get::<AllowedOrigin>()
        .or_else(|| state.auth.allowed_origin());
    if let Err(code) =
        validate_request_host_and_origin(request.headers(), request.method(), allowed_origin)
    {
        return finalized_forbidden(code, instance);
    }

    let supplied_principals = extract_client_supplied_principals(request.headers());
    let session = authenticated_session(&state.auth, request.headers());
    let caller_identity = session.as_ref().and_then(session_to_caller_identity);

    let operation = match *request.method() {
        Method::GET | Method::HEAD => OperationKind::Read,
        Method::DELETE => OperationKind::Delete,
        _ => OperationKind::Write,
    };

    let resolution = state.policy.resolve_caller(CallerResolutionInput {
        authenticated_session: caller_identity,
        client_supplied_principal_ids: &supplied_principals,
        surface: ProtectedSurface::Rest,
        operation,
        policy_revision: state.policy_revision,
        timestamp_epoch_ms: state.current_timestamp_epoch_ms(),
    });

    match resolution {
        Ok((caller, audit)) => {
            let Some(session) = session else {
                let mut response = ProblemDetails::unauthorized(instance).into_response();
                apply_no_store_headers(&mut response);
                return response;
            };
            request.extensions_mut().insert(AuthenticatedCaller {
                session,
                caller,
                audit,
            });
            let mut response = next.run(request).await;
            apply_no_store_headers(&mut response);
            response
        }
        Err(denial) => policy_denial_to_response(&denial, instance),
    }
}

/// Converts a domain [`PolicyDenial`] into a safe RFC 9457 Problem response
/// with `Cache-Control: no-store`, `X-Content-Type-Options: nosniff` and zero
/// restricted content or previews.
pub fn policy_denial_to_response(denial: &PolicyDenial, instance: &str) -> Response {
    let safe_instance = safe_known_instance(instance);
    let mut response = match denial.reason {
        terminalq_domain::policy::PolicyDenialReason::Unauthenticated => {
            ProblemDetails::unauthorized(safe_instance).into_response()
        }
        _ => ProblemDetails::forbidden(ForbiddenCode::Forbidden, safe_instance).into_response(),
    };
    apply_no_store_headers(&mut response);
    response
}

fn finalized_forbidden(code: ForbiddenCode, instance: &str) -> Response {
    let mut response = ProblemDetails::forbidden(code, instance).into_response();
    apply_no_store_headers(&mut response);
    response
}

/// Applies `Cache-Control: no-store` and `X-Content-Type-Options: nosniff` to
/// a response.
pub fn apply_no_store_headers(response: &mut Response) {
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
}

/// Structured violation returned by private file-permission checks (R018).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilePermissionViolation {
    MissingOrUnreadable,
    SymlinkForbidden,
    WrongFileType,
    HardLinkForbidden,
    InsecureMode { expected: u32, actual: u32 },
}

impl std::fmt::Display for FilePermissionViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingOrUnreadable => f.write_str("private path is missing or unreadable"),
            Self::SymlinkForbidden => f.write_str("private path must not be a symbolic link"),
            Self::WrongFileType => f.write_str("private path has an unexpected file type"),
            Self::HardLinkForbidden => {
                f.write_str("private file must not have multiple hard links")
            }
            Self::InsecureMode { expected, actual } => write!(
                f,
                "private path mode {:04o} does not match required {:04o}",
                actual, expected
            ),
        }
    }
}

impl std::error::Error for FilePermissionViolation {}

/// Verifies that `path` is a real, non-symlink directory with mode `0700` on
/// Unix (R018).
pub fn verify_private_dir_permissions(path: &Path) -> Result<(), FilePermissionViolation> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| FilePermissionViolation::MissingOrUnreadable)?;
    if metadata.file_type().is_symlink() {
        return Err(FilePermissionViolation::SymlinkForbidden);
    }
    if !metadata.is_dir() {
        return Err(FilePermissionViolation::WrongFileType);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode() & 0o777;
        if mode != 0o700 {
            return Err(FilePermissionViolation::InsecureMode {
                expected: 0o700,
                actual: mode,
            });
        }
    }
    Ok(())
}

/// Verifies that `path` is a real, non-symlink, singly-linked regular file
/// with mode `0600` on Unix (R018).
pub fn verify_private_file_permissions(path: &Path) -> Result<(), FilePermissionViolation> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| FilePermissionViolation::MissingOrUnreadable)?;
    if metadata.file_type().is_symlink() {
        return Err(FilePermissionViolation::SymlinkForbidden);
    }
    if !metadata.is_file() {
        return Err(FilePermissionViolation::WrongFileType);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.nlink() != 1 {
            return Err(FilePermissionViolation::HardLinkForbidden);
        }
        let mode = metadata.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(FilePermissionViolation::InsecureMode {
                expected: 0o600,
                actual: mode,
            });
        }
    }
    Ok(())
}

/// Error returned when a configuration loader attempts to load a global `.env`
/// file or when distributed assets embed authentication credentials (R018).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvironmentHygieneError {
    GlobalEnvFileForbidden,
    EmbeddedAuthMaterialDetected,
}

impl std::fmt::Display for EnvironmentHygieneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::GlobalEnvFileForbidden => {
                f.write_str("loading global .env files is forbidden; use mode-isolated config")
            }
            Self::EmbeddedAuthMaterialDetected => {
                f.write_str("authentication material must not be embedded in distributed assets")
            }
        }
    }
}

impl std::error::Error for EnvironmentHygieneError {}

/// Rejects any path targeting a global or ambient `.env` file (`~/.env`,
/// `.env`, `.env.local`, `.env.*`) so the application never loads global
/// environment files (R018).
pub fn reject_global_env_path(path: &Path) -> Result<(), EnvironmentHygieneError> {
    for component in path.components() {
        if let Component::Normal(name) = component {
            if let Some(name) = name.to_str() {
                let lower = name.to_ascii_lowercase();
                if lower == ".env" || lower.starts_with(".env.") {
                    return Err(EnvironmentHygieneError::GlobalEnvFileForbidden);
                }
            }
        }
    }
    Ok(())
}

/// Verifies that distributed static asset text does not embed authentication
/// tokens, session cookies or provider API secrets (R018).
///
/// Uses credential-format-aware matching so ordinary CSS/JS identifiers such as
/// `mask-image` or `task-list` are not misclassified.
pub fn verify_asset_free_of_auth_tokens(asset_text: &str) -> Result<(), EnvironmentHygieneError> {
    let lower = asset_text.to_ascii_lowercase();
    for marker in ["tq_session=", "bearer ", "api_key=", "apikey="] {
        if lower.contains(marker) {
            return Err(EnvironmentHygieneError::EmbeddedAuthMaterialDetected);
        }
    }
    for &(prefix, min_len) in &[("sk-", 6), ("ghp_", 6), ("xoxb-", 6)] {
        if contains_prefixed_credential_token(&lower, prefix, min_len) {
            return Err(EnvironmentHygieneError::EmbeddedAuthMaterialDetected);
        }
    }
    Ok(())
}

/// Serializes a [`PolicyAuditRecord`] using the single canonical domain
/// serializer and verifies field-level credential hygiene.
pub fn serialize_redacted_audit(record: &PolicyAuditRecord) -> Result<String, StatusCode> {
    if !record.is_free_of_sensitive_markers() {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    Ok(record.to_redacted_json())
}

/// Recursively redacts any JSON diagnostic payload by replacing values under
/// sensitive keys (`secret`, `token`, `holdings`, `conversation_text`, etc.)
/// and any string containing credential markers with `"[redacted]"`.
pub fn redact_diagnostic_value(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (key, val) in map {
                let lower_key = key.to_ascii_lowercase();
                let sensitive_key = SENSITIVE_DIAGNOSTIC_KEYS
                    .iter()
                    .any(|forbidden| lower_key.contains(forbidden));
                if sensitive_key {
                    out.insert(
                        key.clone(),
                        serde_json::Value::String("[redacted]".to_owned()),
                    );
                } else {
                    out.insert(key.clone(), redact_diagnostic_value(val));
                }
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(redact_diagnostic_value).collect())
        }
        serde_json::Value::String(text) => {
            if contains_sensitive_marker(text) {
                serde_json::Value::String("[redacted]".to_owned())
            } else {
                serde_json::Value::String(text.clone())
            }
        }
        other => other.clone(),
    }
}

fn session_to_caller_identity(session: &Session) -> Option<CallerIdentity> {
    if session.principal.kind != "human" {
        return None;
    }
    let principal_id = PrincipalId::parse(session.principal.principal_id.as_str()).ok()?;
    let principal = Principal::new(
        principal_id,
        PrincipalKind::Human,
        session.principal.display_name.as_str(),
    )
    .ok()?;
    let role = match session.principal.role {
        "owner" => PrincipalRole::Owner,
        "member" => PrincipalRole::Member,
        "reader" => PrincipalRole::Reader,
        _ => return None,
    };
    CallerIdentity::authenticated_human(principal, session.session_id.clone(), role).ok()
}

pub(crate) fn normalize_loopback_authority(value: &str) -> Option<String> {
    if value.is_empty()
        || value.bytes().any(|byte| byte.is_ascii_whitespace())
        || value.contains(['/', '?', '#', '@'])
    {
        return None;
    }
    if let Some(rest) = value.strip_prefix('[') {
        let (addr, remainder) = rest.split_once(']')?;
        if addr != "::1" {
            return None;
        }
        if remainder.is_empty() {
            return Some("[::1]".to_owned());
        }
        let port = remainder.strip_prefix(':')?;
        validate_port(port)?;
        return Some(format!("[::1]:{port}"));
    }
    let (host, port) = match value.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => {
            validate_port(port)?;
            (host, Some(port))
        }
        Some(_) => return None,
        None => (value, None),
    };
    let host = host.to_ascii_lowercase();
    if host != "127.0.0.1" && host != "localhost" {
        return None;
    }
    Some(match port {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

fn validate_port(port: &str) -> Option<u16> {
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let parsed = port.parse::<u16>().ok()?;
    (parsed != 0).then_some(parsed)
}
