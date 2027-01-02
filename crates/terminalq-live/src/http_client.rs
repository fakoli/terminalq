//! Shared bounded `rustls`-backed read-only HTTP transport for live financial
//! data adapters (PRD R006 / D004).
//!
//! Guarantees:
//! - Strictly read-only HTTP methods (`GET` and `HEAD` only).
//! - `rustls`-backed TLS (`aws-lc-rs`, zero OpenSSL bindings) and ambient proxy
//!   bypass (`.no_proxy()`).
//! - `https://` required for all non-loopback hosts; `http://` permitted
//!   exclusively for loopback IP literals (`127.0.0.1`, `[::1]`) when enabled.
//! - Rejects URL userinfo (`user:pass@host`) and fragments.
//! - Enforces connect timeout and a single end-to-end total deadline spanning
//!   all retry attempts, backoff sleeps, and streaming body reads.
//! - Enforces strict response UTF-8 byte caps (both via `Content-Length`
//!   preflight and incremental chunk streaming) and strict UTF-8 decoding.
//! - Rejects all HTTP redirects (`Policy::none()`, zero retry on `3xx`, never
//!   echoes `Location` headers).
//! - Bounded exponential retries on transient `5xx` (`500`/`502`/`503`/`504`)
//!   and transient transport errors only; zero retry on `4xx` by default (with
//!   explicit opt-in for bounded `429` retries while `4xx` auth/validation
//!   errors are never retried).
//! - Credential-free diagnostic errors: never echoes query strings, header
//!   values, raw `reqwest::Error` strings, or upstream response bodies.

use std::fmt;
use std::net::IpAddr;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, RETRY_AFTER, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, Url};
use thiserror::Error;
use tokio::time::{Instant as TokioInstant, sleep, timeout_at};

use crate::rate_limit::{
    AcquireSlotError, EgressRateLimiter, SecUserAgent, compute_jittered_backoff,
    effective_retry_delay, is_sec_gov_host, parse_retry_after,
};

/// Default TCP/TLS connect timeout (2 seconds).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Default end-to-end total request deadline across retries and body read (10 seconds).
pub const DEFAULT_TOTAL_DEADLINE: Duration = Duration::from_secs(10);

/// Maximum configurable connect timeout (60 seconds).
pub const MAX_CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

/// Maximum configurable total deadline (120 seconds).
pub const MAX_TOTAL_DEADLINE: Duration = Duration::from_secs(120);

/// Default maximum UTF-8 response body size (1 MiB).
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// Upper bound on configurable response body size (16 MiB).
pub const MAX_ALLOWED_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// Default maximum retry count on transient 5xx / transport failures.
pub const DEFAULT_MAX_RETRIES: u32 = 2;

/// Hard upper bound on retry count.
pub const MAX_RETRIES_LIMIT: u32 = 5;

/// Default initial exponential backoff delay.
pub const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_millis(100);

/// Default maximum exponential backoff delay.
pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(2);

/// Default User-Agent header sent by the read-only transport.
pub const DEFAULT_USER_AGENT: &str = "terminalq-live/0.1 (read-only)";

/// Query parameter tokens (exact or `_`/`-`/`.` delimited) that indicate
/// sensitive credential material.
const SENSITIVE_EXACT_OR_WORD_TOKENS: &[&str] = &["key", "sig", "pwd", "auth"];

/// Unambiguous compound substrings in query parameter names indicating secrets.
const SENSITIVE_PARAM_SUBSTRINGS: &[&str] = &[
    "api_key",
    "apikey",
    "api-key",
    "token",
    "secret",
    "authorization",
    "password",
    "passwd",
    "credential",
    "bearer",
    "session",
    "cookie",
    "signature",
    "jwt",
    "oauth",
    "private_key",
    "passphrase",
];

/// Strictly read-only HTTP methods permitted by [`BoundedHttpClient`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReadOnlyMethod {
    Get,
    Head,
}

impl ReadOnlyMethod {
    fn as_reqwest(self) -> Method {
        match self {
            Self::Get => Method::GET,
            Self::Head => Method::HEAD,
        }
    }

    /// Uppercase HTTP method name for diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
        }
    }
}

/// Configuration for [`BoundedHttpClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpClientConfig {
    /// Maximum duration allowed to establish a TCP/TLS connection per attempt.
    pub connect_timeout: Duration,
    /// Single end-to-end deadline spanning all attempts, backoff sleeps, and
    /// streaming body reads.
    pub total_deadline: Duration,
    /// Strict maximum UTF-8 response body size in bytes.
    pub max_response_bytes: usize,
    /// Maximum number of retries after the initial attempt (0..=5).
    pub max_retries: u32,
    /// Initial exponential backoff delay before the first retry.
    pub initial_backoff: Duration,
    /// Maximum exponential backoff delay between retries.
    pub max_backoff: Duration,
    /// Whether `http://` is allowed for loopback IP literals (`127.0.0.1` / `[::1]`).
    /// Non-loopback hosts always require `https://`.
    pub allow_loopback_http: bool,
    /// Optional bounded retry on HTTP `429 Too Many Requests` (`false` by default
    /// so all `4xx` responses incur zero retries unless explicitly opted in).
    pub retry_rate_limit_429: bool,
    /// Non-empty ASCII User-Agent sent on outbound requests.
    pub user_agent: String,
}

impl Default for HttpClientConfig {
    fn default() -> Self {
        Self {
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            total_deadline: DEFAULT_TOTAL_DEADLINE,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            max_retries: DEFAULT_MAX_RETRIES,
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            allow_loopback_http: true,
            retry_rate_limit_429: false,
            user_agent: DEFAULT_USER_AGENT.to_string(),
        }
    }
}

impl HttpClientConfig {
    /// Validates all bounds and timeouts fail-closed.
    pub fn validate(&self) -> Result<(), HttpConfigError> {
        if self.connect_timeout.is_zero() || self.connect_timeout > MAX_CONNECT_TIMEOUT {
            return Err(HttpConfigError::InvalidTimeout {
                field: "connect_timeout",
            });
        }
        if self.total_deadline.is_zero() || self.total_deadline > MAX_TOTAL_DEADLINE {
            return Err(HttpConfigError::InvalidTimeout {
                field: "total_deadline",
            });
        }
        if self.connect_timeout > self.total_deadline {
            return Err(HttpConfigError::ConnectExceedsTotalDeadline);
        }
        if self.max_response_bytes == 0 || self.max_response_bytes > MAX_ALLOWED_RESPONSE_BYTES {
            return Err(HttpConfigError::InvalidResponseCap {
                max_allowed: MAX_ALLOWED_RESPONSE_BYTES,
            });
        }
        if self.max_retries > MAX_RETRIES_LIMIT {
            return Err(HttpConfigError::InvalidRetryLimit {
                max_allowed: MAX_RETRIES_LIMIT,
            });
        }
        if self.initial_backoff > MAX_TOTAL_DEADLINE || self.max_backoff > MAX_TOTAL_DEADLINE {
            return Err(HttpConfigError::InvalidBackoff);
        }
        if self.max_retries > 0
            && (self.initial_backoff.is_zero()
                || self.max_backoff.is_zero()
                || self.initial_backoff > self.max_backoff)
        {
            return Err(HttpConfigError::InvalidBackoff);
        }
        let ua = self.user_agent.trim();
        if ua.is_empty() || ua.len() > 200 || !ua.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
        {
            return Err(HttpConfigError::InvalidUserAgent);
        }
        Ok(())
    }
}

/// Fail-closed configuration errors for [`BoundedHttpClient`].
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HttpConfigError {
    #[error("invalid HTTP client timeout for {field}")]
    InvalidTimeout { field: &'static str },

    #[error("connect_timeout must not exceed total_deadline")]
    ConnectExceedsTotalDeadline,

    #[error("max_response_bytes must be between 1 and {max_allowed} bytes")]
    InvalidResponseCap { max_allowed: usize },

    #[error("max_retries must be <= {max_allowed}")]
    InvalidRetryLimit { max_allowed: u32 },

    #[error(
        "retry backoff bounds must be positive, initial_backoff <= max_backoff, and <= total deadline cap"
    )]
    InvalidBackoff,

    #[error("user_agent must be non-empty single-line printable ASCII (<= 200 chars)")]
    InvalidUserAgent,

    #[error("failed to initialize rustls HTTP client")]
    ClientBuildFailed,
}

/// Request header entry with redacted `Debug` output so credentials never leak
/// into logs or panic traces.
#[derive(Clone, PartialEq, Eq)]
pub struct RequestHeader {
    name: String,
    value: String,
    sensitive: bool,
}

impl RequestHeader {
    /// Creates a standard non-sensitive request header.
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        let name = name.into();
        let sensitive = is_sensitive_header_name(&name);
        Self {
            name,
            value: value.into(),
            sensitive,
        }
    }

    /// Creates a sensitive request header (for example `Authorization` or `X-Api-Key`).
    pub fn sensitive(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            sensitive: true,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_sensitive(&self) -> bool {
        self.sensitive
    }
}

impl fmt::Debug for RequestHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestHeader")
            .field("name", &self.name)
            .field("value", &"<redacted>")
            .field("sensitive", &self.sensitive)
            .finish()
    }
}

/// Query parameter entry tracking whether the parameter carries credential material.
#[derive(Clone, PartialEq, Eq)]
pub struct QueryParam {
    key: String,
    value: String,
    sensitive: bool,
}

impl QueryParam {
    /// Creates a query parameter; automatically marks credential-shaped keys/values sensitive.
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        let key = key.into();
        let value = value.into();
        let sensitive = is_sensitive_param_name(&key) || looks_like_secret_value(&value);
        Self {
            key,
            value,
            sensitive,
        }
    }

    /// Creates an explicitly sensitive query parameter that will never appear in
    /// locators, canonical cache queries, or diagnostic errors.
    pub fn sensitive(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            sensitive: true,
        }
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn is_sensitive(&self) -> bool {
        self.sensitive
    }
}

impl fmt::Debug for QueryParam {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rendered = if self.sensitive {
            "<redacted>"
        } else {
            self.value.as_str()
        };
        f.debug_struct("QueryParam")
            .field("key", &self.key)
            .field("value", &rendered)
            .field("sensitive", &self.sensitive)
            .finish()
    }
}

/// Strictly read-only HTTP request passed to [`BoundedHttpClient::execute`].
#[derive(Clone)]
pub struct ReadOnlyRequest {
    method: ReadOnlyMethod,
    url: String,
    query_params: Vec<QueryParam>,
    headers: Vec<RequestHeader>,
    max_response_bytes_override: Option<usize>,
    total_deadline_override: Option<Duration>,
}

impl ReadOnlyRequest {
    /// Constructs a read-only `GET` request.
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: ReadOnlyMethod::Get,
            url: url.into(),
            query_params: Vec::new(),
            headers: Vec::new(),
            max_response_bytes_override: None,
            total_deadline_override: None,
        }
    }

    /// Constructs a read-only `HEAD` request.
    pub fn head(url: impl Into<String>) -> Self {
        Self {
            method: ReadOnlyMethod::Head,
            url: url.into(),
            query_params: Vec::new(),
            headers: Vec::new(),
            max_response_bytes_override: None,
            total_deadline_override: None,
        }
    }

    /// Appends a query parameter. Credential-shaped parameters are automatically
    /// scrubbed from locators, diagnostics, and debug output.
    pub fn with_query_param(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.query_params.push(QueryParam::new(key, value));
        self
    }

    /// Appends an explicitly sensitive query parameter (never logged or returned in locators).
    pub fn with_sensitive_query_param(
        mut self,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        self.query_params.push(QueryParam::sensitive(key, value));
        self
    }

    /// Appends a request header.
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push(RequestHeader::new(name, value));
        self
    }

    /// Appends a sensitive request header (for example a brokered auth header).
    pub fn with_sensitive_header(
        mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        self.headers.push(RequestHeader::sensitive(name, value));
        self
    }

    /// Tightens (or overrides within bounds) the response byte cap for this request.
    pub fn with_max_response_bytes(mut self, max_bytes: usize) -> Self {
        self.max_response_bytes_override = Some(max_bytes);
        self
    }

    /// Tightens (or overrides within bounds) the total end-to-end deadline for this request.
    pub fn with_total_deadline(mut self, deadline: Duration) -> Self {
        self.total_deadline_override = Some(deadline);
        self
    }

    pub fn method(&self) -> ReadOnlyMethod {
        self.method
    }

    pub fn query_params(&self) -> &[QueryParam] {
        &self.query_params
    }

    pub fn headers(&self) -> &[RequestHeader] {
        &self.headers
    }
}

impl fmt::Debug for ReadOnlyRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let safe_target = Url::parse(&self.url)
            .map(|u| sanitize_url_locator(&u))
            .unwrap_or_else(|_| "<invalid_url>".to_string());
        f.debug_struct("ReadOnlyRequest")
            .field("method", &self.method)
            .field("safe_target", &safe_target)
            .field("query_params", &self.query_params)
            .field("headers", &self.headers)
            .field(
                "max_response_bytes_override",
                &self.max_response_bytes_override,
            )
            .field("total_deadline_override", &self.total_deadline_override)
            .finish()
    }
}

/// Bounded, UTF-8-validated response returned by [`BoundedHttpClient::execute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedHttpResponse {
    pub status: u16,
    /// Credential-free locator (`scheme://host[:port]/path`, no userinfo/query/fragment).
    pub safe_locator: String,
    /// Sanitized canonical query string excluding all sensitive parameters.
    pub sanitized_query: String,
    /// Validated UTF-8 response body (empty for `HEAD`).
    pub body: String,
    /// Total attempts executed (1 = succeeded on first attempt).
    pub attempts: u32,
    /// Total end-to-end elapsed time in milliseconds.
    pub elapsed_ms: u64,
    /// Safe `Content-Type` media type header if valid ASCII.
    pub content_type: Option<String>,
}

/// Credential-free diagnostic errors produced by [`BoundedHttpClient`].
///
/// Every variant omits query strings, header values, raw `reqwest::Error`
/// details, redirect `Location` headers, and upstream response bodies.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HttpTransportError {
    #[error("invalid request URL: {reason}")]
    InvalidUrl { reason: &'static str },

    #[error("disallowed URL scheme or non-loopback plaintext endpoint for {safe_target}")]
    DisallowedScheme { safe_target: String },

    #[error("invalid request header {header_name:?}")]
    InvalidHeader { header_name: String },

    #[error("SEC EDGAR User-Agent rejected for {safe_target}: {reason}")]
    InvalidSecUserAgent { safe_target: String, reason: String },

    #[error("circuit breaker open for {safe_target} (retry after {retry_after_ms}ms)")]
    CircuitBreakerOpen {
        safe_target: String,
        retry_after_ms: u64,
        attempts: u32,
        elapsed_ms: u64,
    },

    #[error("invalid per-request bound for {field}")]
    InvalidRequestBound { field: &'static str },

    #[error(
        "HTTP redirect ({status}) rejected for {safe_target} after {attempts} attempt(s) ({elapsed_ms}ms)"
    )]
    RedirectRejected {
        safe_target: String,
        status: u16,
        attempts: u32,
        elapsed_ms: u64,
    },

    #[error(
        "total request deadline ({deadline_ms}ms) exceeded for {safe_target} after {attempts} attempt(s) ({elapsed_ms}ms)"
    )]
    TotalDeadlineExceeded {
        safe_target: String,
        deadline_ms: u64,
        attempts: u32,
        elapsed_ms: u64,
    },

    #[error("connect timeout for {safe_target} after {attempts} attempt(s) ({elapsed_ms}ms)")]
    ConnectTimeout {
        safe_target: String,
        attempts: u32,
        elapsed_ms: u64,
    },

    #[error(
        "response exceeded maximum UTF-8 byte cap ({max_bytes} bytes) for {safe_target} after {attempts} attempt(s)"
    )]
    ResponseTooLarge {
        safe_target: String,
        max_bytes: usize,
        observed_bytes: Option<u64>,
        attempts: u32,
        elapsed_ms: u64,
    },

    #[error(
        "response body ({byte_len} bytes) is not valid UTF-8 for {safe_target} after {attempts} attempt(s)"
    )]
    InvalidUtf8 {
        safe_target: String,
        byte_len: usize,
        attempts: u32,
        elapsed_ms: u64,
    },

    #[error(
        "upstream rate limited (HTTP 429) for {safe_target} after {attempts} attempt(s) ({elapsed_ms}ms)"
    )]
    RateLimited {
        safe_target: String,
        attempts: u32,
        elapsed_ms: u64,
    },

    #[error(
        "upstream client error (HTTP {status}) for {safe_target} after {attempts} attempt(s) ({elapsed_ms}ms)"
    )]
    UpstreamClientError {
        safe_target: String,
        status: u16,
        attempts: u32,
        elapsed_ms: u64,
    },

    #[error(
        "upstream server error (HTTP {status}) for {safe_target} after {attempts} attempt(s) ({elapsed_ms}ms)"
    )]
    UpstreamServerError {
        safe_target: String,
        status: u16,
        attempts: u32,
        elapsed_ms: u64,
    },

    #[error(
        "unexpected upstream status (HTTP {status}) for {safe_target} after {attempts} attempt(s) ({elapsed_ms}ms)"
    )]
    UnexpectedStatus {
        safe_target: String,
        status: u16,
        attempts: u32,
        elapsed_ms: u64,
    },

    #[error(
        "transport failure ({category}) for {safe_target} after {attempts} attempt(s) ({elapsed_ms}ms)"
    )]
    Transport {
        safe_target: String,
        category: &'static str,
        attempts: u32,
        elapsed_ms: u64,
    },
}

impl HttpTransportError {
    /// Stable machine-readable diagnostic code matching OpenAPI `^[a-z][a-z0-9_.]*$`.
    pub const fn diagnostic_code(&self) -> &'static str {
        match self {
            Self::InvalidUrl { .. } => "http_invalid_url",
            Self::DisallowedScheme { .. } => "http_disallowed_scheme",
            Self::InvalidHeader { .. } => "http_invalid_header",
            Self::InvalidSecUserAgent { .. } => "http_invalid_sec_user_agent",
            Self::CircuitBreakerOpen { .. } => "http_circuit_breaker_open",
            Self::InvalidRequestBound { .. } => "http_invalid_request_bound",
            Self::RedirectRejected { .. } => "http_redirect_rejected",
            Self::TotalDeadlineExceeded { .. } => "http_total_deadline_exceeded",
            Self::ConnectTimeout { .. } => "http_connect_timeout",
            Self::ResponseTooLarge { .. } => "http_response_too_large",
            Self::InvalidUtf8 { .. } => "http_invalid_utf8",
            Self::RateLimited { .. } => "http_rate_limited",
            Self::UpstreamClientError { .. } => "http_client_error",
            Self::UpstreamServerError { .. } => "http_server_error",
            Self::UnexpectedStatus { .. } => "http_unexpected_status",
            Self::Transport { .. } => "http_transport_error",
        }
    }

    /// True when this failure is a transient upstream availability/network fault
    /// where serving an explicit unrevoked stale cache entry is permissible.
    pub const fn is_transient_outage(&self) -> bool {
        matches!(
            self,
            Self::TotalDeadlineExceeded { .. }
                | Self::ConnectTimeout { .. }
                | Self::CircuitBreakerOpen { .. }
                | Self::RateLimited { .. }
                | Self::UpstreamServerError { .. }
                | Self::Transport { .. }
        )
    }

    /// Number of HTTP attempts made before failing.
    pub const fn attempts(&self) -> u32 {
        match self {
            Self::InvalidUrl { .. }
            | Self::DisallowedScheme { .. }
            | Self::InvalidHeader { .. }
            | Self::InvalidSecUserAgent { .. }
            | Self::InvalidRequestBound { .. } => 0,
            Self::CircuitBreakerOpen { attempts, .. }
            | Self::RedirectRejected { attempts, .. }
            | Self::TotalDeadlineExceeded { attempts, .. }
            | Self::ConnectTimeout { attempts, .. }
            | Self::ResponseTooLarge { attempts, .. }
            | Self::InvalidUtf8 { attempts, .. }
            | Self::RateLimited { attempts, .. }
            | Self::UpstreamClientError { attempts, .. }
            | Self::UpstreamServerError { attempts, .. }
            | Self::UnexpectedStatus { attempts, .. }
            | Self::Transport { attempts, .. } => *attempts,
        }
    }
}

/// Shared bounded `rustls`-backed read-only HTTP client.
#[derive(Clone)]
pub struct BoundedHttpClient {
    client: Client,
    config: HttpClientConfig,
    rate_limiter: Option<EgressRateLimiter>,
    sec_user_agent: Option<SecUserAgent>,
}

impl fmt::Debug for BoundedHttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundedHttpClient")
            .field("config", &self.config)
            .field("has_rate_limiter", &self.rate_limiter.is_some())
            .field("sec_user_agent", &self.sec_user_agent)
            .finish()
    }
}

impl BoundedHttpClient {
    /// Builds a new [`BoundedHttpClient`] using `rustls`, zero redirects, and
    /// ambient proxy bypass.
    pub fn new(config: HttpClientConfig) -> Result<Self, HttpConfigError> {
        config.validate()?;
        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(config.connect_timeout)
            .user_agent(config.user_agent.trim())
            .build()
            .map_err(|_| HttpConfigError::ClientBuildFailed)?;
        Ok(Self {
            client,
            config,
            rate_limiter: None,
            sec_user_agent: None,
        })
    }

    /// Attaches a shared [`EgressRateLimiter`] and per-host circuit breaker.
    pub fn with_rate_limiter(mut self, rate_limiter: EgressRateLimiter) -> Self {
        self.rate_limiter = Some(rate_limiter);
        self
    }

    /// Attaches a validated operator [`SecUserAgent`] sent exclusively to
    /// `*.sec.gov` hosts.
    pub fn with_sec_user_agent(mut self, sec_user_agent: SecUserAgent) -> Self {
        self.sec_user_agent = Some(sec_user_agent);
        self
    }

    /// Returns the attached rate limiter, if configured.
    pub fn rate_limiter(&self) -> Option<&EgressRateLimiter> {
        self.rate_limiter.as_ref()
    }

    /// Returns the attached SEC `User-Agent`, if configured.
    pub fn sec_user_agent(&self) -> Option<&SecUserAgent> {
        self.sec_user_agent.as_ref()
    }

    /// Returns the immutable client configuration.
    pub fn config(&self) -> &HttpClientConfig {
        &self.config
    }

    /// Executes a strictly read-only (`GET`/`HEAD`) request under all transport
    /// deadlines, byte caps, redirect rejection, and retry bounds.
    pub async fn execute(
        &self,
        request: &ReadOnlyRequest,
    ) -> Result<BoundedHttpResponse, HttpTransportError> {
        let mut parsed_url = validate_request_url(&request.url, self.config.allow_loopback_http)?;
        let safe_target = sanitize_url_locator(&parsed_url);

        let max_response_bytes = match request.max_response_bytes_override {
            Some(0) => {
                return Err(HttpTransportError::InvalidRequestBound {
                    field: "max_response_bytes",
                });
            }
            Some(v) if v > MAX_ALLOWED_RESPONSE_BYTES => {
                return Err(HttpTransportError::InvalidRequestBound {
                    field: "max_response_bytes",
                });
            }
            Some(v) => v,
            None => self.config.max_response_bytes,
        };

        let total_deadline = match request.total_deadline_override {
            Some(d) if d.is_zero() || d > MAX_TOTAL_DEADLINE => {
                return Err(HttpTransportError::InvalidRequestBound {
                    field: "total_deadline",
                });
            }
            Some(d) => d,
            None => self.config.total_deadline,
        };

        let mut headers = build_validated_headers(&request.headers)?;
        let target_host = parsed_url.host_str().unwrap_or("").to_string();

        // Fail closed on `*.sec.gov` hosts before checking rate limits or opening any socket.
        if is_sec_gov_host(&target_host) {
            let ua_values: Vec<_> = headers.get_all(USER_AGENT).iter().collect();
            if ua_values.len() > 1 {
                return Err(HttpTransportError::InvalidSecUserAgent {
                    safe_target,
                    reason: "multiple User-Agent headers are not permitted for sec.gov".to_string(),
                });
            }
            if let Some(hdr) = ua_values.first() {
                let raw = hdr
                    .to_str()
                    .map_err(|_| HttpTransportError::InvalidSecUserAgent {
                        safe_target: safe_target.clone(),
                        reason: "User-Agent header must be valid ASCII".to_string(),
                    })?;
                SecUserAgent::parse(raw).map_err(|e| HttpTransportError::InvalidSecUserAgent {
                    safe_target: safe_target.clone(),
                    reason: e.to_string(),
                })?;
            } else if let Some(configured) = &self.sec_user_agent {
                let value = HeaderValue::from_str(configured.as_str()).map_err(|_| {
                    HttpTransportError::InvalidSecUserAgent {
                        safe_target: safe_target.clone(),
                        reason: "configured SEC User-Agent is not a valid header value".to_string(),
                    }
                })?;
                headers.insert(USER_AGENT, value);
            } else {
                SecUserAgent::parse(&self.config.user_agent).map_err(|e| {
                    HttpTransportError::InvalidSecUserAgent {
                        safe_target: safe_target.clone(),
                        reason: e.to_string(),
                    }
                })?;
            }
        }

        let mut combined_params: Vec<QueryParam> = parsed_url
            .query_pairs()
            .map(|(k, v)| QueryParam::new(k.into_owned(), v.into_owned()))
            .collect();
        if !request.query_params.is_empty() {
            let mut pairs = parsed_url.query_pairs_mut();
            for qp in &request.query_params {
                pairs.append_pair(&qp.key, &qp.value);
                combined_params.push(qp.clone());
            }
        }
        let sanitized_query = format_sanitized_query(&combined_params);

        let start = Instant::now();
        let deadline_ms = duration_ms_u64(total_deadline);
        let deadline = TokioInstant::now().checked_add(total_deadline).ok_or(
            HttpTransportError::InvalidRequestBound {
                field: "total_deadline",
            },
        )?;
        let max_attempts = self.config.max_retries.saturating_add(1);

        let mut attempt_idx = 0u32;
        loop {
            if let Some(limiter) = &self.rate_limiter {
                if let Err(slot_err) = limiter.acquire(&target_host, deadline).await {
                    return Err(match slot_err {
                        AcquireSlotError::CircuitOpen { retry_after_ms, .. } => {
                            HttpTransportError::CircuitBreakerOpen {
                                safe_target,
                                retry_after_ms,
                                attempts: attempt_idx,
                                elapsed_ms: elapsed_ms_u64(start),
                            }
                        }
                        AcquireSlotError::DeadlineExceeded { .. } => {
                            HttpTransportError::TotalDeadlineExceeded {
                                safe_target,
                                deadline_ms,
                                attempts: attempt_idx,
                                elapsed_ms: elapsed_ms_u64(start),
                            }
                        }
                    });
                }
            }

            let now = TokioInstant::now();
            if now >= deadline {
                if let Some(limiter) = &self.rate_limiter {
                    limiter.cancel_half_open_probe(&target_host);
                }
                return Err(HttpTransportError::TotalDeadlineExceeded {
                    safe_target,
                    deadline_ms,
                    attempts: attempt_idx,
                    elapsed_ms: elapsed_ms_u64(start),
                });
            }

            let attempts = attempt_idx + 1;
            let remaining = deadline.saturating_duration_since(now);
            let req_builder = self
                .client
                .request(request.method.as_reqwest(), parsed_url.clone())
                .headers(headers.clone())
                .timeout(remaining);

            let response = match timeout_at(deadline, req_builder.send()).await {
                Err(_) => {
                    if let Some(limiter) = &self.rate_limiter {
                        limiter.cancel_half_open_probe(&target_host);
                    }
                    return Err(HttpTransportError::TotalDeadlineExceeded {
                        safe_target,
                        deadline_ms,
                        attempts,
                        elapsed_ms: elapsed_ms_u64(start),
                    });
                }
                Ok(Err(err)) => {
                    let elapsed_ms = elapsed_ms_u64(start);
                    if TokioInstant::now() >= deadline {
                        if let Some(limiter) = &self.rate_limiter {
                            limiter.cancel_half_open_probe(&target_host);
                        }
                        return Err(HttpTransportError::TotalDeadlineExceeded {
                            safe_target,
                            deadline_ms,
                            attempts,
                            elapsed_ms,
                        });
                    }
                    if let Some(limiter) = &self.rate_limiter {
                        limiter.record_failure(&target_host, None, None, TokioInstant::now());
                    }
                    let transport_err =
                        classify_reqwest_error(&err, &safe_target, attempts, elapsed_ms);
                    self.sleep_or_fail_retry(
                        transport_err,
                        attempt_idx,
                        max_attempts,
                        deadline,
                        &safe_target,
                        deadline_ms,
                        start,
                        None,
                    )
                    .await?;
                    attempt_idx += 1;
                    continue;
                }
                Ok(Ok(resp)) => resp,
            };

            let status = response.status().as_u16();
            let retry_after = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| parse_retry_after(raw, DateTime::<Utc>::from(SystemTime::now())));

            if (300..=399).contains(&status) {
                if let Some(limiter) = &self.rate_limiter {
                    limiter.record_success(&target_host);
                }
                return Err(HttpTransportError::RedirectRejected {
                    safe_target,
                    status,
                    attempts,
                    elapsed_ms: elapsed_ms_u64(start),
                });
            }

            if (400..=499).contains(&status) {
                if status == 429 {
                    if let Some(limiter) = &self.rate_limiter {
                        limiter.record_failure(
                            &target_host,
                            Some(429),
                            retry_after,
                            TokioInstant::now(),
                        );
                    }
                    let err = HttpTransportError::RateLimited {
                        safe_target: safe_target.clone(),
                        attempts,
                        elapsed_ms: elapsed_ms_u64(start),
                    };
                    if self.config.retry_rate_limit_429 {
                        self.sleep_or_fail_retry(
                            err,
                            attempt_idx,
                            max_attempts,
                            deadline,
                            &safe_target,
                            deadline_ms,
                            start,
                            retry_after,
                        )
                        .await?;
                        attempt_idx += 1;
                        continue;
                    }
                    return Err(err);
                }
                if let Some(limiter) = &self.rate_limiter {
                    limiter.record_success(&target_host);
                }
                return Err(HttpTransportError::UpstreamClientError {
                    safe_target,
                    status,
                    attempts,
                    elapsed_ms: elapsed_ms_u64(start),
                });
            }

            if (500..=599).contains(&status) {
                if let Some(limiter) = &self.rate_limiter {
                    limiter.record_failure(
                        &target_host,
                        Some(status),
                        retry_after,
                        TokioInstant::now(),
                    );
                }
                let err = HttpTransportError::UpstreamServerError {
                    safe_target: safe_target.clone(),
                    status,
                    attempts,
                    elapsed_ms: elapsed_ms_u64(start),
                };
                if matches!(status, 500 | 502 | 503 | 504) {
                    self.sleep_or_fail_retry(
                        err,
                        attempt_idx,
                        max_attempts,
                        deadline,
                        &safe_target,
                        deadline_ms,
                        start,
                        if status == 503 { retry_after } else { None },
                    )
                    .await?;
                    attempt_idx += 1;
                    continue;
                }
                return Err(err);
            }

            if !(200..=299).contains(&status) {
                if let Some(limiter) = &self.rate_limiter {
                    limiter.record_success(&target_host);
                }
                return Err(HttpTransportError::UnexpectedStatus {
                    safe_target,
                    status,
                    attempts,
                    elapsed_ms: elapsed_ms_u64(start),
                });
            }

            let content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                .map(|s| s.chars().take(128).collect::<String>());

            if request.method == ReadOnlyMethod::Head {
                if let Some(limiter) = &self.rate_limiter {
                    limiter.record_success(&target_host);
                }
                return Ok(BoundedHttpResponse {
                    status,
                    safe_locator: safe_target,
                    sanitized_query,
                    body: String::new(),
                    attempts,
                    elapsed_ms: elapsed_ms_u64(start),
                    content_type,
                });
            }

            if let Some(cl) = response.content_length() {
                if cl > max_response_bytes as u64 {
                    if let Some(limiter) = &self.rate_limiter {
                        limiter.record_success(&target_host);
                    }
                    return Err(HttpTransportError::ResponseTooLarge {
                        safe_target,
                        max_bytes: max_response_bytes,
                        observed_bytes: Some(cl),
                        attempts,
                        elapsed_ms: elapsed_ms_u64(start),
                    });
                }
            }

            let body_bytes = match read_bounded_body(
                response,
                max_response_bytes,
                deadline,
                &safe_target,
                deadline_ms,
                attempts,
                start,
            )
            .await
            {
                Ok(bytes) => bytes,
                Err(BodyReadError::Fatal(err)) => {
                    if let Some(limiter) = &self.rate_limiter {
                        if matches!(err, HttpTransportError::TotalDeadlineExceeded { .. }) {
                            limiter.cancel_half_open_probe(&target_host);
                        } else {
                            limiter.record_success(&target_host);
                        }
                    }
                    return Err(err);
                }
                Err(BodyReadError::Transient(err)) => {
                    if let Some(limiter) = &self.rate_limiter {
                        limiter.record_failure(&target_host, None, None, TokioInstant::now());
                    }
                    self.sleep_or_fail_retry(
                        err,
                        attempt_idx,
                        max_attempts,
                        deadline,
                        &safe_target,
                        deadline_ms,
                        start,
                        None,
                    )
                    .await?;
                    attempt_idx += 1;
                    continue;
                }
            };

            let byte_len = body_bytes.len();
            let body = String::from_utf8(body_bytes).map_err(|_| {
                if let Some(limiter) = &self.rate_limiter {
                    limiter.record_success(&target_host);
                }
                HttpTransportError::InvalidUtf8 {
                    safe_target: safe_target.clone(),
                    byte_len,
                    attempts,
                    elapsed_ms: elapsed_ms_u64(start),
                }
            })?;

            if let Some(limiter) = &self.rate_limiter {
                limiter.record_success(&target_host);
            }

            return Ok(BoundedHttpResponse {
                status,
                safe_locator: safe_target,
                sanitized_query,
                body,
                attempts,
                elapsed_ms: elapsed_ms_u64(start),
                content_type,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn sleep_or_fail_retry(
        &self,
        err: HttpTransportError,
        attempt_idx: u32,
        max_attempts: u32,
        deadline: TokioInstant,
        safe_target: &str,
        deadline_ms: u64,
        start: Instant,
        retry_after: Option<Duration>,
    ) -> Result<(), HttpTransportError> {
        if attempt_idx + 1 >= max_attempts {
            return Err(err);
        }
        let jittered = self.compute_backoff(attempt_idx, start);
        let delay = effective_retry_delay(jittered, retry_after);
        if !sleep_within_deadline(delay, deadline).await {
            return Err(HttpTransportError::TotalDeadlineExceeded {
                safe_target: safe_target.to_string(),
                deadline_ms,
                attempts: attempt_idx + 1,
                elapsed_ms: elapsed_ms_u64(start),
            });
        }
        Ok(())
    }

    fn compute_backoff(&self, retry_index: u32, start: Instant) -> Duration {
        let entropy = (start.elapsed().as_nanos() as u64)
            ^ u64::from(retry_index).wrapping_mul(0x517c_c1b7_2722_0a95);
        compute_jittered_backoff(
            self.config.initial_backoff,
            self.config.max_backoff,
            retry_index,
            entropy,
        )
    }
}

enum BodyReadError {
    Fatal(HttpTransportError),
    Transient(HttpTransportError),
}

async fn read_bounded_body(
    mut response: reqwest::Response,
    max_response_bytes: usize,
    deadline: TokioInstant,
    safe_target: &str,
    deadline_ms: u64,
    attempts: u32,
    start: Instant,
) -> Result<Vec<u8>, BodyReadError> {
    let mut buf = Vec::new();
    loop {
        match timeout_at(deadline, response.chunk()).await {
            Err(_) => {
                return Err(BodyReadError::Fatal(
                    HttpTransportError::TotalDeadlineExceeded {
                        safe_target: safe_target.to_string(),
                        deadline_ms,
                        attempts,
                        elapsed_ms: elapsed_ms_u64(start),
                    },
                ));
            }
            Ok(Err(err)) => {
                let elapsed_ms = elapsed_ms_u64(start);
                if TokioInstant::now() >= deadline {
                    return Err(BodyReadError::Fatal(
                        HttpTransportError::TotalDeadlineExceeded {
                            safe_target: safe_target.to_string(),
                            deadline_ms,
                            attempts,
                            elapsed_ms,
                        },
                    ));
                }
                return Err(BodyReadError::Transient(classify_body_reqwest_error(
                    &err,
                    safe_target,
                    attempts,
                    elapsed_ms,
                )));
            }
            Ok(Ok(None)) => return Ok(buf),
            Ok(Ok(Some(chunk))) => {
                let next_len = buf.len().saturating_add(chunk.len());
                if next_len > max_response_bytes {
                    return Err(BodyReadError::Fatal(HttpTransportError::ResponseTooLarge {
                        safe_target: safe_target.to_string(),
                        max_bytes: max_response_bytes,
                        observed_bytes: Some(next_len as u64),
                        attempts,
                        elapsed_ms: elapsed_ms_u64(start),
                    }));
                }
                buf.extend_from_slice(&chunk);
            }
        }
    }
}

async fn sleep_within_deadline(backoff: Duration, deadline: TokioInstant) -> bool {
    let now = TokioInstant::now();
    let Some(target) = now.checked_add(backoff) else {
        return false;
    };
    if target >= deadline {
        return false;
    }
    sleep(backoff).await;
    TokioInstant::now() < deadline
}

fn classify_reqwest_error(
    err: &reqwest::Error,
    safe_target: &str,
    attempts: u32,
    elapsed_ms: u64,
) -> HttpTransportError {
    if err.is_timeout() && err.is_connect() {
        return HttpTransportError::ConnectTimeout {
            safe_target: safe_target.to_string(),
            attempts,
            elapsed_ms,
        };
    }
    let category = if err.is_timeout() {
        "request_timeout"
    } else if err.is_connect() {
        "connect_failed"
    } else if err.is_body() {
        "body_read_failed"
    } else if err.is_decode() {
        "decode_failed"
    } else if err.is_request() {
        "request_failed"
    } else {
        "transport_error"
    };
    HttpTransportError::Transport {
        safe_target: safe_target.to_string(),
        category,
        attempts,
        elapsed_ms,
    }
}

fn classify_body_reqwest_error(
    err: &reqwest::Error,
    safe_target: &str,
    attempts: u32,
    elapsed_ms: u64,
) -> HttpTransportError {
    let category = if err.is_timeout() {
        "body_timeout"
    } else if err.is_decode() {
        "decode_failed"
    } else {
        "body_read_failed"
    };
    HttpTransportError::Transport {
        safe_target: safe_target.to_string(),
        category,
        attempts,
        elapsed_ms,
    }
}

/// Validates a target URL against read-only scheme, authority, and userinfo rules.
pub fn validate_request_url(
    raw_url: &str,
    allow_loopback_http: bool,
) -> Result<Url, HttpTransportError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(HttpTransportError::InvalidUrl {
            reason: "url must not be empty",
        });
    }
    let url = Url::parse(trimmed).map_err(|_| HttpTransportError::InvalidUrl {
        reason: "malformed URL",
    })?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(HttpTransportError::InvalidUrl {
            reason: "URL userinfo credentials are forbidden",
        });
    }
    if url.fragment().is_some() {
        return Err(HttpTransportError::InvalidUrl {
            reason: "URL fragments are forbidden",
        });
    }
    let is_https = match url.scheme() {
        "https" => true,
        "http" => false,
        other => {
            return Err(HttpTransportError::DisallowedScheme {
                safe_target: format!("{other}://<redacted>"),
            });
        }
    };
    if url.host().is_none() {
        return Err(HttpTransportError::InvalidUrl {
            reason: "URL host is required",
        });
    }
    if is_https || (allow_loopback_http && is_loopback_host(&url)) {
        Ok(url)
    } else {
        Err(HttpTransportError::DisallowedScheme {
            safe_target: sanitize_url_locator(&url),
        })
    }
}

fn is_loopback_host(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        let stripped = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        stripped.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    })
}

fn build_validated_headers(headers: &[RequestHeader]) -> Result<HeaderMap, HttpTransportError> {
    let mut map = HeaderMap::new();
    for entry in headers {
        let name = HeaderName::from_bytes(entry.name.trim().as_bytes()).map_err(|_| {
            HttpTransportError::InvalidHeader {
                header_name: entry.name.chars().take(64).collect(),
            }
        })?;
        if entry.value.contains('\r') || entry.value.contains('\n') {
            return Err(HttpTransportError::InvalidHeader {
                header_name: name.as_str().to_string(),
            });
        }
        let mut value =
            HeaderValue::from_str(&entry.value).map_err(|_| HttpTransportError::InvalidHeader {
                header_name: name.as_str().to_string(),
            })?;
        if entry.sensitive {
            value.set_sensitive(true);
        }
        map.append(name, value);
    }
    Ok(map)
}

/// Produces a strictly credential-free locator (`scheme://host[:port]/path`)
/// with zero userinfo, query parameters, or fragments.
pub fn sanitize_url_locator(url: &Url) -> String {
    let scheme = url.scheme();
    let host = url.host_str().unwrap_or("unknown");
    let path = if url.path().is_empty() {
        "/"
    } else {
        url.path()
    };
    match url.port() {
        Some(port) => format!("{scheme}://{host}:{port}{path}"),
        None => format!("{scheme}://{host}{path}"),
    }
}

/// True when a header name carries authentication/session material.
pub fn is_sensitive_header_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "authorization"
        || lower == "proxy-authorization"
        || lower == "cookie"
        || lower == "set-cookie"
        || lower.contains("api-key")
        || lower.contains("apikey")
        || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("credential")
}

/// True when a query parameter name indicates credential material.
pub fn is_sensitive_param_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if SENSITIVE_PARAM_SUBSTRINGS
        .iter()
        .any(|token| lower.contains(token))
    {
        return true;
    }
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| SENSITIVE_EXACT_OR_WORD_TOKENS.contains(&part))
}

/// Heuristic check for credential-shaped query parameter values.
pub fn looks_like_secret_value(value: &str) -> bool {
    let trimmed = value.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("bearer ")
        || lower.starts_with("basic ")
        || trimmed.starts_with("sk-")
        || trimmed.starts_with("sk_")
        || trimmed.starts_with("pk_live_")
        || trimmed.starts_with("ghp_")
        || trimmed.starts_with("gho_")
        || trimmed.starts_with("xoxb-")
        || trimmed.starts_with("eyJ")
}

/// Percent-encodes reserved query delimiter bytes (`&`, `=`, `%`, `#`, `+`, whitespace,
/// and non-unreserved bytes) so values cannot smuggle extra query parameters.
fn percent_encode_query_component(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

/// Formats query parameters in deterministic sorted order while stripping every
/// sensitive or credential-shaped parameter and percent-encoding reserved delimiters.
pub fn format_sanitized_query(params: &[QueryParam]) -> String {
    let mut safe: Vec<(String, String)> = params
        .iter()
        .filter(|p| {
            !p.sensitive && !is_sensitive_param_name(&p.key) && !looks_like_secret_value(&p.value)
        })
        .map(|p| {
            (
                percent_encode_query_component(p.key.trim()),
                percent_encode_query_component(p.value.trim()),
            )
        })
        .filter(|(k, _)| !k.is_empty())
        .collect();
    safe.sort();
    safe.into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// Canonicalizes and sanitizes plain `(key, value)` pairs into a deterministic
/// credential-free query string suitable for cache keys and evidence envelopes.
pub fn canonicalize_sanitized_query(pairs: &[(&str, &str)]) -> String {
    let params: Vec<QueryParam> = pairs.iter().map(|(k, v)| QueryParam::new(*k, *v)).collect();
    format_sanitized_query(&params)
}

fn duration_ms_u64(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn elapsed_ms_u64(start: Instant) -> u64 {
    duration_ms_u64(start.elapsed())
}
