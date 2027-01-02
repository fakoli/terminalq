//! Polite outbound transport governance for live financial data adapters
//! (PRD-12 R001 / D002).
//!
//! Guarantees:
//! - Domain-family token-bucket / GCRA pacing: all `*.sec.gov` subdomains
//!   (`data.sec.gov`, `www.sec.gov`, `efts.sec.gov`, and `sec.gov`) share ONE
//!   bucket defaulting to [`DEFAULT_SEC_MAX_RPS`] (`4 req/s`) and strictly
//!   hard-capped at [`HARD_CAP_SEC_MAX_RPS`] (`8 req/s`) even if configured
//!   higher — strictly below SEC's `10 req/s` fair-access rule.
//! - Separate per-host buckets for non-SEC domains.
//! - Strict `Retry-After` parsing supporting delta-seconds and HTTP-date
//!   (RFC 2822 / IMF-fixdate) values.
//! - Equal-jitter exponential backoff combined with `Retry-After` floors.
//! - Per-host circuit breakers (`Closed` -> `Open` -> `HalfOpen`) preventing
//!   repeated hammering of degraded upstreams.
//! - Fail-closed [`SecUserAgent`] validation rejecting blank, malformed,
//!   control-character, localhost, or placeholder (`example.test`, etc.) values.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::time::{Instant as TokioInstant, sleep};

/// Environment variable supplying the operator's real SEC EDGAR User-Agent.
pub const SEC_USER_AGENT_ENV_VAR: &str = "TERMINALQ_SEC_USER_AGENT";

/// Conservative default pacing ceiling shared across all `*.sec.gov` hosts.
pub const DEFAULT_SEC_MAX_RPS: u32 = 4;

/// Hard ceiling shared across all `*.sec.gov` hosts regardless of config.
pub const HARD_CAP_SEC_MAX_RPS: u32 = 8;

/// Conservative default pacing ceiling for non-SEC hosts.
pub const DEFAULT_HOST_MAX_RPS: u32 = 5;

/// Default consecutive fault count before opening a host circuit breaker.
pub const DEFAULT_CIRCUIT_FAILURE_THRESHOLD: u32 = 3;

/// Default cooldown while a host circuit breaker stays open.
pub const DEFAULT_CIRCUIT_OPEN_COOLDOWN: Duration = Duration::from_secs(30);

/// Maximum allowed `Retry-After` wait accepted from an upstream response (1 hour).
pub const MAX_RETRY_AFTER_CAP: Duration = Duration::from_secs(3600);

/// Maximum allowed length for a SEC `User-Agent` header value.
pub const MAX_SEC_USER_AGENT_LEN: usize = 200;

/// Disallowed placeholder host/contact substrings (case-insensitive) rejected
/// fail-closed in [`SecUserAgent::parse`].
const DISALLOWED_UA_TOKENS: &[&str] = &[
    "example.test",
    "example.com",
    "example.org",
    "example.net",
    ".invalid",
    ".local",
    "localhost",
    "127.0.0.1",
    "::1",
    "placeholder",
    "changeme",
    "nobody@",
];

/// Fail-closed configuration errors for [`SecUserAgent`] and [`EgressRateLimiter`].
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RateLimitConfigError {
    #[error("{SEC_USER_AGENT_ENV_VAR} is missing or empty")]
    MissingSecUserAgent,

    #[error("invalid {SEC_USER_AGENT_ENV_VAR}: {reason}")]
    InvalidSecUserAgent { reason: &'static str },

    #[error("invalid rate-limiter configuration for {field}: {reason}")]
    InvalidLimiterConfig {
        field: &'static str,
        reason: &'static str,
    },
}

/// Validated operator-configured SEC EDGAR `User-Agent` header value.
///
/// `Debug` redacts the contact string so operator email addresses do not leak
/// into logs, panic traces, or diagnostics.
#[derive(Clone, PartialEq, Eq)]
pub struct SecUserAgent(String);

impl SecUserAgent {
    /// Parses and validates an operator SEC `User-Agent` string fail-closed.
    ///
    /// Requires:
    /// - non-empty, `<= 200` ASCII printable bytes (single-line, no CR/LF/control chars)
    /// - at least one application identifier token AND at least one real contact
    ///   token (email `local@domain.tld` or `https://domain.tld/...`)
    /// - zero placeholder domains/tokens (`example.test`, `example.com`,
    ///   `localhost`, `placeholder`, `changeme`, `nobody@`, etc.)
    pub fn parse(raw: &str) -> Result<Self, RateLimitConfigError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(RateLimitConfigError::MissingSecUserAgent);
        }
        if trimmed.len() > MAX_SEC_USER_AGENT_LEN {
            return Err(RateLimitConfigError::InvalidSecUserAgent {
                reason: "must be <= 200 characters",
            });
        }
        if !trimmed.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
            return Err(RateLimitConfigError::InvalidSecUserAgent {
                reason: "must be single-line printable ASCII without control characters",
            });
        }

        let lower = trimmed.to_ascii_lowercase();
        for forbidden in DISALLOWED_UA_TOKENS {
            if lower.contains(forbidden) {
                return Err(RateLimitConfigError::InvalidSecUserAgent {
                    reason: "must not contain placeholder, example, or loopback contact values",
                });
            }
        }

        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if tokens.len() < 2 {
            return Err(RateLimitConfigError::InvalidSecUserAgent {
                reason: "must include both an application name and a contact email or URL",
            });
        }

        let has_contact = tokens.iter().any(|tok| is_valid_contact_token(tok));
        let has_app_name = tokens.iter().any(|tok| is_valid_app_token(tok));
        if !has_app_name {
            return Err(RateLimitConfigError::InvalidSecUserAgent {
                reason: "must include an application identifier token",
            });
        }
        if !has_contact {
            return Err(RateLimitConfigError::InvalidSecUserAgent {
                reason: "must include a valid contact email or https:// URL",
            });
        }

        Ok(Self(trimmed.to_string()))
    }

    /// Loads and validates `TERMINALQ_SEC_USER_AGENT` from the process environment.
    pub fn from_env() -> Result<Self, RateLimitConfigError> {
        match std::env::var(SEC_USER_AGENT_ENV_VAR) {
            Ok(raw) => Self::parse(&raw),
            Err(_) => Err(RateLimitConfigError::MissingSecUserAgent),
        }
    }

    /// Returns the validated header value for outbound `sec.gov` HTTP requests.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecUserAgent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecUserAgent(\"<configured>\")")
    }
}

fn strip_enclosing_delimiters(token: &str) -> &str {
    token.trim_matches(|c: char| matches!(c, '(' | ')' | '<' | '>' | '[' | ']' | ',' | ';'))
}

fn is_valid_app_token(token: &str) -> bool {
    let cleaned = strip_enclosing_delimiters(token);
    !cleaned.is_empty()
        && !is_valid_contact_token(token)
        && cleaned.chars().any(|c| c.is_ascii_alphabetic())
}

fn is_valid_contact_token(token: &str) -> bool {
    let cleaned = strip_enclosing_delimiters(token);
    if let Some(rest) = cleaned.strip_prefix("mailto:") {
        return is_valid_email(rest);
    }
    if is_valid_email(cleaned) {
        return true;
    }
    if let Some(rest) = cleaned.strip_prefix("https://") {
        let authority = rest.split('/').next().unwrap_or("");
        let host = authority.split(':').next().unwrap_or("");
        return is_valid_domain_name(host);
    }
    false
}

fn is_valid_email(candidate: &str) -> bool {
    if candidate.contains(char::is_whitespace) || !candidate.contains('@') {
        return false;
    }
    let mut parts = candidate.split('@');
    let Some(local) = parts.next() else {
        return false;
    };
    let Some(domain) = parts.next() else {
        return false;
    };
    if parts.next().is_some() || local.is_empty() || !local.bytes().all(|b| b.is_ascii_graphic()) {
        return false;
    }
    is_valid_domain_name(domain)
}

fn is_valid_domain_name(domain: &str) -> bool {
    let trimmed = domain.trim_end_matches('.');
    if trimmed.is_empty() || !trimmed.contains('.') {
        return false;
    }
    let labels: Vec<&str> = trimmed.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty()
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    let tld = labels[labels.len() - 1];
    if !tld.bytes().all(|b| b.is_ascii_alphabetic()) || tld.len() < 2 {
        return false;
    }
    let tld_lower = tld.to_ascii_lowercase();
    !matches!(
        tld_lower.as_str(),
        "test" | "example" | "invalid" | "local" | "localhost"
    )
}

/// Normalizes a hostname for rate-limiter and circuit-breaker keying.
pub fn normalize_host_key(host: &str) -> String {
    let trimmed = host.trim().trim_end_matches('.');
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    unbracketed.to_ascii_lowercase()
}

/// Returns `true` when `host` is `sec.gov` or any `*.sec.gov` subdomain.
pub fn is_sec_gov_host(host: &str) -> bool {
    let normalized = normalize_host_key(host);
    normalized == "sec.gov" || normalized.ends_with(".sec.gov")
}

/// Resolves the shared domain-family bucket key for `host`.
///
/// All `*.sec.gov` subdomains (`data.sec.gov`, `www.sec.gov`, `efts.sec.gov`)
/// map to the single `"sec.gov"` bucket so concurrent requests never sum past
/// SEC's fair-access limit. Other domains receive independent per-host buckets.
pub fn domain_family_for_host(host: &str) -> String {
    if is_sec_gov_host(host) {
        "sec.gov".to_string()
    } else {
        normalize_host_key(host)
    }
}

/// Configuration for [`EgressRateLimiter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitConfig {
    /// Configured `*.sec.gov` shared requests-per-second ceiling. Values above
    /// [`HARD_CAP_SEC_MAX_RPS`] (`8`) are clamped to `8` automatically.
    pub sec_max_rps: u32,
    /// Default requests-per-second ceiling for non-SEC hosts.
    pub default_host_max_rps: u32,
    /// Optional per-host or domain-family overrides. Overrides for `sec.gov`
    /// or `*.sec.gov` remain clamped to `<= HARD_CAP_SEC_MAX_RPS`.
    pub host_overrides: BTreeMap<String, u32>,
    /// Consecutive transient faults required to open a host circuit breaker.
    pub circuit_failure_threshold: u32,
    /// Minimum cooldown duration after opening a host circuit breaker.
    pub circuit_open_cooldown: Duration,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            sec_max_rps: DEFAULT_SEC_MAX_RPS,
            default_host_max_rps: DEFAULT_HOST_MAX_RPS,
            host_overrides: BTreeMap::new(),
            circuit_failure_threshold: DEFAULT_CIRCUIT_FAILURE_THRESHOLD,
            circuit_open_cooldown: DEFAULT_CIRCUIT_OPEN_COOLDOWN,
        }
    }
}

impl RateLimitConfig {
    /// Validates limiter bounds fail-closed.
    pub fn validate(&self) -> Result<(), RateLimitConfigError> {
        if self.sec_max_rps == 0 {
            return Err(RateLimitConfigError::InvalidLimiterConfig {
                field: "sec_max_rps",
                reason: "must be >= 1",
            });
        }
        if self.default_host_max_rps == 0 {
            return Err(RateLimitConfigError::InvalidLimiterConfig {
                field: "default_host_max_rps",
                reason: "must be >= 1",
            });
        }
        for (host, rps) in &self.host_overrides {
            if host.trim().is_empty() || *rps == 0 {
                return Err(RateLimitConfigError::InvalidLimiterConfig {
                    field: "host_overrides",
                    reason: "override hosts must be non-empty and rps >= 1",
                });
            }
        }
        if self.circuit_failure_threshold == 0 {
            return Err(RateLimitConfigError::InvalidLimiterConfig {
                field: "circuit_failure_threshold",
                reason: "must be >= 1",
            });
        }
        if self.circuit_open_cooldown.is_zero() {
            return Err(RateLimitConfigError::InvalidLimiterConfig {
                field: "circuit_open_cooldown",
                reason: "must be > 0",
            });
        }
        Ok(())
    }

    /// Returns the effective `*.sec.gov` shared ceiling, hard-capped at `8 req/s`.
    pub fn effective_sec_rps(&self) -> u32 {
        self.sec_max_rps.min(HARD_CAP_SEC_MAX_RPS)
    }

    /// Computes the effective requests-per-second limit for a bucket family.
    pub fn effective_rps_for_family(&self, family: &str, host: &str) -> u32 {
        let norm_host = normalize_host_key(host);
        let lookup_normalized = |key: &str| -> Option<u32> {
            self.host_overrides.get(key).copied().or_else(|| {
                self.host_overrides
                    .iter()
                    .filter(|(k, _)| normalize_host_key(k) == key)
                    .map(|(_, v)| *v)
                    .min()
            })
        };
        if family == "sec.gov" || is_sec_gov_host(host) {
            let requested = lookup_normalized(&norm_host)
                .or_else(|| lookup_normalized("sec.gov"))
                .unwrap_or(self.sec_max_rps);
            return requested.clamp(1, HARD_CAP_SEC_MAX_RPS);
        }
        lookup_normalized(&norm_host)
            .unwrap_or(self.default_host_max_rps)
            .max(1)
    }
}

/// Circuit breaker state exposed for telemetry and provider status APIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CircuitState {
    Closed,
    Open,
    HalfOpen,
}

/// Error returned when a host circuit breaker refuses an outbound request.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CircuitBreakerError {
    #[error("circuit breaker open for host (retry after {retry_after_ms}ms)")]
    Open {
        retry_after: Duration,
        retry_after_ms: u64,
    },
}

/// Error returned when acquiring a rate-limiter slot would exceed the request deadline.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AcquireSlotError {
    #[error("circuit breaker open for host (retry after {retry_after_ms}ms)")]
    CircuitOpen {
        retry_after: Duration,
        retry_after_ms: u64,
    },

    #[error("rate-limit wait ({wait_ms}ms) exceeds remaining request deadline")]
    DeadlineExceeded { wait_ms: u64 },
}

/// Read-only per-host egress telemetry snapshot for diagnostics and status APIs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEgressTelemetry {
    pub host: String,
    pub domain_family: String,
    pub effective_max_rps: u32,
    pub total_requests: u64,
    pub delayed_requests: u64,
    pub rate_limited_429_count: u64,
    pub unavailable_503_count: u64,
    pub circuit_state: CircuitState,
    pub consecutive_failures: u32,
}

#[derive(Debug, Clone)]
struct BucketState {
    next_available_at: TokioInstant,
    retry_after_until: Option<TokioInstant>,
}

#[derive(Debug, Clone)]
struct HostState {
    domain_family: String,
    total_requests: u64,
    delayed_requests: u64,
    rate_limited_429_count: u64,
    unavailable_503_count: u64,
    consecutive_failures: u32,
    circuit_state: CircuitState,
    open_until: Option<TokioInstant>,
    half_open_probe_in_flight: bool,
}

#[derive(Debug, Default)]
struct LimiterInner {
    buckets: BTreeMap<String, BucketState>,
    hosts: BTreeMap<String, HostState>,
}

/// Shared, thread-safe domain-family GCRA rate limiter and per-host circuit breaker.
#[derive(Clone, Debug)]
pub struct EgressRateLimiter {
    config: RateLimitConfig,
    inner: Arc<Mutex<LimiterInner>>,
}

impl EgressRateLimiter {
    /// Creates a new [`EgressRateLimiter`] with validated configuration.
    ///
    /// Normalizes `host_overrides` keys (preserving the stricter lower RPS if
    /// two unnormalized keys collide).
    pub fn new(mut config: RateLimitConfig) -> Result<Self, RateLimitConfigError> {
        config.validate()?;
        let mut normalized_overrides: BTreeMap<String, u32> = BTreeMap::new();
        for (raw_host, rps) in std::mem::take(&mut config.host_overrides) {
            let key = normalize_host_key(&raw_host);
            normalized_overrides
                .entry(key)
                .and_modify(|existing| *existing = (*existing).min(rps))
                .or_insert(rps);
        }
        config.host_overrides = normalized_overrides;
        Ok(Self {
            config,
            inner: Arc::new(Mutex::new(LimiterInner::default())),
        })
    }

    /// Creates a limiter using conservative PRD-12 defaults.
    pub fn default_polite() -> Self {
        Self {
            config: RateLimitConfig::default(),
            inner: Arc::new(Mutex::new(LimiterInner::default())),
        }
    }

    /// Returns the immutable limiter configuration.
    pub fn config(&self) -> &RateLimitConfig {
        &self.config
    }

    /// Checks whether `host` is currently allowed to send an outbound request.
    pub fn before_request(&self, host: &str, now: TokioInstant) -> Result<(), CircuitBreakerError> {
        let norm_host = normalize_host_key(host);
        let family = domain_family_for_host(&norm_host);
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        check_and_transition_breaker(&mut inner, &norm_host, &family, now)
    }

    /// Checks the per-host circuit breaker and reserves a domain-family pacing
    /// slot, sleeping until permitted (strictly bounded by `deadline`).
    ///
    /// Guarantees:
    /// - Checks `earliest < deadline` BEFORE transitioning an expired `Open`
    ///   breaker to `HalfOpen` so deadline failures never leak probe slots.
    /// - Uses an RAII drop guard so cancelled futures release half-open probe slots.
    /// - Rechecks circuit state and updated domain-family `Retry-After` cooldowns
    ///   after waking from sleep before permitting the outbound request.
    pub async fn acquire(
        &self,
        host: &str,
        deadline: TokioInstant,
    ) -> Result<(), AcquireSlotError> {
        let norm_host = normalize_host_key(host);
        let family = domain_family_for_host(&norm_host);
        let effective_rps = self.config.effective_rps_for_family(&family, &norm_host);
        let interval = interval_for_rps(effective_rps);

        struct HalfOpenProbeGuard<'a> {
            limiter: &'a EgressRateLimiter,
            norm_host: &'a str,
            armed: bool,
        }
        impl Drop for HalfOpenProbeGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    self.limiter.cancel_half_open_probe(self.norm_host);
                }
            }
        }

        let mut probe_guard = HalfOpenProbeGuard {
            limiter: self,
            norm_host: &norm_host,
            armed: false,
        };
        let mut slot_reserved = false;
        let mut counted_request = false;
        let mut counted_delayed = false;

        loop {
            let wait_duration = {
                let now = TokioInstant::now();
                let mut inner = self
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());

                if !slot_reserved {
                    // Always disarm if a concurrent failure reopened the breaker while waiting.
                    if probe_guard.armed {
                        if let Some(entry) = inner.hosts.get(&norm_host) {
                            if entry.circuit_state == CircuitState::Open {
                                probe_guard.armed = false;
                            }
                        }
                    }

                    // Check circuit state read-only first when this caller does
                    // not already hold the half-open probe slot, then check
                    // bucket/retry_after deadline BEFORE mutating HalfOpen.
                    if !probe_guard.armed {
                        if let Some(entry) = inner.hosts.get(&norm_host) {
                            if entry.circuit_state == CircuitState::Open {
                                if let Some(until) = entry.open_until {
                                    if now < until {
                                        let retry_after = until.saturating_duration_since(now);
                                        let retry_after_ms = u64::try_from(retry_after.as_millis())
                                            .unwrap_or(u64::MAX);
                                        return Err(AcquireSlotError::CircuitOpen {
                                            retry_after,
                                            retry_after_ms,
                                        });
                                    }
                                }
                            } else if entry.circuit_state == CircuitState::HalfOpen
                                && entry.half_open_probe_in_flight
                            {
                                return Err(AcquireSlotError::CircuitOpen {
                                    retry_after: Duration::from_secs(1),
                                    retry_after_ms: 1000,
                                });
                            }
                        }
                    }

                    let mut earliest = now;
                    if let Some(bucket) = inner.buckets.get(&family) {
                        if bucket.next_available_at > earliest {
                            earliest = bucket.next_available_at;
                        }
                        if let Some(ra_until) = bucket.retry_after_until {
                            if ra_until > earliest {
                                earliest = ra_until;
                            }
                        }
                    }

                    if earliest >= deadline {
                        let wait_ms =
                            u64::try_from(earliest.saturating_duration_since(now).as_millis())
                                .unwrap_or(u64::MAX);
                        return Err(AcquireSlotError::DeadlineExceeded { wait_ms });
                    }

                    if !probe_guard.armed {
                        let transitioned =
                            check_and_transition_breaker(&mut inner, &norm_host, &family, now);
                        if let Err(CircuitBreakerError::Open {
                            retry_after,
                            retry_after_ms,
                        }) = transitioned
                        {
                            return Err(AcquireSlotError::CircuitOpen {
                                retry_after,
                                retry_after_ms,
                            });
                        }
                        if let Some(entry) = inner.hosts.get(&norm_host) {
                            if entry.circuit_state == CircuitState::HalfOpen {
                                probe_guard.armed = true;
                            }
                        }
                    }

                    let bucket =
                        inner
                            .buckets
                            .entry(family.clone())
                            .or_insert_with(|| BucketState {
                                next_available_at: now,
                                retry_after_until: None,
                            });
                    let next_after = earliest.checked_add(interval).unwrap_or(earliest);
                    bucket.next_available_at = next_after;

                    let host_entry =
                        inner
                            .hosts
                            .entry(norm_host.clone())
                            .or_insert_with(|| HostState {
                                domain_family: family.clone(),
                                total_requests: 0,
                                delayed_requests: 0,
                                rate_limited_429_count: 0,
                                unavailable_503_count: 0,
                                consecutive_failures: 0,
                                circuit_state: CircuitState::Closed,
                                open_until: None,
                                half_open_probe_in_flight: false,
                            });
                    if !counted_request {
                        host_entry.total_requests = host_entry.total_requests.saturating_add(1);
                        counted_request = true;
                    }
                    let wait = earliest.saturating_duration_since(now);
                    if !wait.is_zero() && !counted_delayed {
                        host_entry.delayed_requests = host_entry.delayed_requests.saturating_add(1);
                        counted_delayed = true;
                    }
                    slot_reserved = true;
                    wait
                } else {
                    // Always disarm if a concurrent failure reopened the breaker while sleeping.
                    if probe_guard.armed {
                        if let Some(entry) = inner.hosts.get(&norm_host) {
                            if entry.circuit_state == CircuitState::Open {
                                probe_guard.armed = false;
                            }
                        }
                    }
                    // Re-check circuit breaker and updated family Retry-After after waking.
                    let extra_until = inner
                        .buckets
                        .get(&family)
                        .and_then(|b| b.retry_after_until)
                        .filter(|&ra| ra > now);
                    if extra_until.is_some() {
                        // Re-enter the reservation path so all woken waiters receive
                        // spaced GCRA slots instead of releasing in a post-cooldown burst.
                        slot_reserved = false;
                        continue;
                    }
                    if !probe_guard.armed {
                        if let Err(CircuitBreakerError::Open {
                            retry_after,
                            retry_after_ms,
                        }) = check_and_transition_breaker(&mut inner, &norm_host, &family, now)
                        {
                            return Err(AcquireSlotError::CircuitOpen {
                                retry_after,
                                retry_after_ms,
                            });
                        }
                    }
                    probe_guard.armed = false;
                    return Ok(());
                }
            };

            if wait_duration.is_zero() {
                probe_guard.armed = false;
                return Ok(());
            }
            sleep(wait_duration).await;
        }
    }

    /// Records a successful HTTP response (`2xx`), resetting failures and closing
    /// any half-open circuit breaker.
    pub fn record_success(&self, host: &str) {
        let norm_host = normalize_host_key(host);
        let family = domain_family_for_host(&norm_host);
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = inner.hosts.entry(norm_host).or_insert_with(|| HostState {
            domain_family: family,
            total_requests: 0,
            delayed_requests: 0,
            rate_limited_429_count: 0,
            unavailable_503_count: 0,
            consecutive_failures: 0,
            circuit_state: CircuitState::Closed,
            open_until: None,
            half_open_probe_in_flight: false,
        });
        entry.consecutive_failures = 0;
        entry.circuit_state = CircuitState::Closed;
        entry.open_until = None;
        entry.half_open_probe_in_flight = false;
    }

    /// Records a failed attempt or retryable upstream fault (`429`/`503`/`5xx`/transport).
    ///
    /// Applies any parsed `retry_after` cooldown to the domain-family bucket
    /// and opens the per-host circuit breaker once consecutive faults reach
    /// `circuit_failure_threshold` (or immediately if a half-open probe fails).
    pub fn record_failure(
        &self,
        host: &str,
        status: Option<u16>,
        retry_after: Option<Duration>,
        now: TokioInstant,
    ) {
        let norm_host = normalize_host_key(host);
        let family = domain_family_for_host(&norm_host);
        let capped_ra = retry_after.map(|d| d.min(MAX_RETRY_AFTER_CAP));

        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some(ra) = capped_ra {
            if !ra.is_zero() {
                let until = now.checked_add(ra).unwrap_or(now);
                let bucket = inner
                    .buckets
                    .entry(family.clone())
                    .or_insert_with(|| BucketState {
                        next_available_at: now,
                        retry_after_until: None,
                    });
                let existing = bucket.retry_after_until.unwrap_or(now);
                if until > existing {
                    bucket.retry_after_until = Some(until);
                }
            }
        }

        let entry = inner.hosts.entry(norm_host).or_insert_with(|| HostState {
            domain_family: family,
            total_requests: 0,
            delayed_requests: 0,
            rate_limited_429_count: 0,
            unavailable_503_count: 0,
            consecutive_failures: 0,
            circuit_state: CircuitState::Closed,
            open_until: None,
            half_open_probe_in_flight: false,
        });

        if status == Some(429) {
            entry.rate_limited_429_count = entry.rate_limited_429_count.saturating_add(1);
        } else if status == Some(503) {
            entry.unavailable_503_count = entry.unavailable_503_count.saturating_add(1);
        }

        let was_half_open = entry.circuit_state == CircuitState::HalfOpen;
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        entry.half_open_probe_in_flight = false;

        if was_half_open || entry.consecutive_failures >= self.config.circuit_failure_threshold {
            let cooldown = self
                .config
                .circuit_open_cooldown
                .max(capped_ra.unwrap_or(Duration::ZERO));
            entry.circuit_state = CircuitState::Open;
            entry.open_until = Some(now.checked_add(cooldown).unwrap_or(now));
        }
    }

    /// Releases a half-open probe slot without recording a failure when a
    /// caller aborts locally (for example due to local deadline expiration).
    pub fn cancel_half_open_probe(&self, host: &str) {
        let norm_host = normalize_host_key(host);
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = inner.hosts.get_mut(&norm_host) {
            entry.half_open_probe_in_flight = false;
        }
    }

    /// Returns a deterministic snapshot of per-host egress telemetry.
    pub fn snapshot(&self) -> Vec<HostEgressTelemetry> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner
            .hosts
            .iter()
            .map(|(host, state)| {
                let effective_max_rps = self
                    .config
                    .effective_rps_for_family(&state.domain_family, host);
                HostEgressTelemetry {
                    host: host.clone(),
                    domain_family: state.domain_family.clone(),
                    effective_max_rps,
                    total_requests: state.total_requests,
                    delayed_requests: state.delayed_requests,
                    rate_limited_429_count: state.rate_limited_429_count,
                    unavailable_503_count: state.unavailable_503_count,
                    circuit_state: state.circuit_state,
                    consecutive_failures: state.consecutive_failures,
                }
            })
            .collect()
    }
}

fn check_and_transition_breaker(
    inner: &mut LimiterInner,
    norm_host: &str,
    family: &str,
    now: TokioInstant,
) -> Result<(), CircuitBreakerError> {
    let Some(entry) = inner.hosts.get_mut(norm_host) else {
        return Ok(());
    };
    entry.domain_family = family.to_string();
    match entry.circuit_state {
        CircuitState::Closed => Ok(()),
        CircuitState::Open => {
            if let Some(until) = entry.open_until {
                if now < until {
                    let retry_after = until.saturating_duration_since(now);
                    let retry_after_ms = u64::try_from(retry_after.as_millis()).unwrap_or(u64::MAX);
                    return Err(CircuitBreakerError::Open {
                        retry_after,
                        retry_after_ms,
                    });
                }
            }
            entry.circuit_state = CircuitState::HalfOpen;
            entry.half_open_probe_in_flight = true;
            entry.open_until = None;
            Ok(())
        }
        CircuitState::HalfOpen => {
            if entry.half_open_probe_in_flight {
                return Err(CircuitBreakerError::Open {
                    retry_after: Duration::from_secs(1),
                    retry_after_ms: 1000,
                });
            }
            entry.half_open_probe_in_flight = true;
            Ok(())
        }
    }
}

fn interval_for_rps(rps: u32) -> Duration {
    let denom = u64::from(rps.max(1));
    Duration::from_nanos(1_000_000_000u64.div_ceil(denom).max(1))
}

/// Parses an HTTP `Retry-After` header value in either delta-seconds or
/// HTTP-date (RFC 2822 / IMF-fixdate) format.
///
/// Past HTTP-dates clamp to `Duration::ZERO`. Large values cap at
/// [`MAX_RETRY_AFTER_CAP`]. Malformed values return `None`.
pub fn parse_retry_after(raw: &str, now: DateTime<Utc>) -> Option<Duration> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let secs = trimmed.parse::<u64>().unwrap_or(u64::MAX);
        return Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER_CAP));
    }
    let parsed = DateTime::parse_from_rfc2822(trimmed)
        .ok()?
        .with_timezone(&Utc);
    let delta = parsed.signed_duration_since(now);
    if delta.num_milliseconds() <= 0 {
        return Some(Duration::ZERO);
    }
    let ms = u64::try_from(delta.num_milliseconds()).unwrap_or(u64::MAX);
    Some(Duration::from_millis(ms).min(MAX_RETRY_AFTER_CAP))
}

/// Computes deterministic equal-jitter exponential backoff in `[base / 2, base]`,
/// capped at `max`, using splitmix64 mixing (zero external dependencies).
pub fn compute_jittered_backoff(
    initial: Duration,
    max: Duration,
    retry_index: u32,
    entropy: u64,
) -> Duration {
    let initial_ms = u64::try_from(initial.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let max_ms = u64::try_from(max.as_millis())
        .unwrap_or(u64::MAX)
        .max(initial_ms);
    let factor = 1u64.checked_shl(retry_index.min(16)).unwrap_or(u64::MAX);
    let base_ms = initial_ms.saturating_mul(factor).min(max_ms);
    let half_ms = base_ms / 2;
    let span_ms = base_ms.saturating_sub(half_ms);
    if span_ms == 0 {
        return Duration::from_millis(base_ms);
    }
    let mixed = splitmix64(entropy ^ (u64::from(retry_index).wrapping_mul(0x9e37_79b9_7f4a_7c15)));
    let jitter_ms = mixed % (span_ms + 1);
    Duration::from_millis(half_ms.saturating_add(jitter_ms))
}

/// Returns the effective retry delay honoring an upstream `Retry-After` floor.
pub fn effective_retry_delay(jittered: Duration, retry_after: Option<Duration>) -> Duration {
    match retry_after {
        Some(ra) => jittered.max(ra.min(MAX_RETRY_AFTER_CAP)),
        None => jittered,
    }
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_client::{
        BoundedHttpClient, HttpClientConfig, HttpTransportError, ReadOnlyRequest,
    };
    use chrono::TimeZone;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn sec_user_agent_rejects_missing_malformed_and_placeholders() {
        let bad = [
            "",
            "   ",
            "TerminalQ/1.0",
            "TerminalQ/1.0 (read-only)",
            "TerminalQ/1.0 (ops@example.test)",
            "TerminalQ/1.0 (ops@EXAMPLE.COM)",
            "TerminalQ/1.0 (ops@example.org)",
            "TerminalQ/1.0 (ops@localhost)",
            "TerminalQ/1.0 (http://127.0.0.1/info)",
            "TerminalQ/1.0 (nobody@domain.org)",
            "TerminalQ/1.0 (placeholder@domain.org)",
            "TerminalQ/1.0 (ops@domain.org)\r\nX-Injected: 1",
            "TerminalQ/1.0 (ops@domain.invalid)",
        ];
        for raw in bad {
            assert!(
                SecUserAgent::parse(raw).is_err(),
                "expected rejection for UA: {raw:?}"
            );
        }

        let valid_email =
            SecUserAgent::parse("TerminalQ-Research/1.0 (research-desk@acme-capital.org)")
                .expect("valid email UA");
        assert!(!format!("{valid_email:?}").contains("acme-capital.org"));
        assert!(valid_email.as_str().contains("TerminalQ-Research/1.0"));

        let valid_url =
            SecUserAgent::parse("TerminalQ-Research/1.0 https://acme-capital.org/contact")
                .expect("valid https URL UA");
        assert!(
            valid_url
                .as_str()
                .contains("https://acme-capital.org/contact")
        );
    }

    #[test]
    fn domain_family_groups_all_sec_gov_subdomains_and_clamps_hard_cap() {
        assert_eq!(domain_family_for_host("data.sec.gov"), "sec.gov");
        assert_eq!(domain_family_for_host("WWW.SEC.GOV."), "sec.gov");
        assert_eq!(domain_family_for_host("efts.sec.gov"), "sec.gov");
        assert_eq!(domain_family_for_host("sec.gov"), "sec.gov");
        assert_eq!(domain_family_for_host("api.bls.gov"), "api.bls.gov");
        assert_eq!(domain_family_for_host("notsec.gov"), "notsec.gov");

        let mut overrides = BTreeMap::new();
        overrides.insert("data.sec.gov".to_string(), 50);
        overrides.insert("api.bls.gov".to_string(), 12);
        let cfg = RateLimitConfig {
            sec_max_rps: 20,
            default_host_max_rps: 5,
            host_overrides: overrides,
            circuit_failure_threshold: 3,
            circuit_open_cooldown: Duration::from_secs(30),
        };
        cfg.validate().expect("valid config");
        assert_eq!(cfg.effective_sec_rps(), HARD_CAP_SEC_MAX_RPS);
        assert_eq!(
            cfg.effective_rps_for_family("sec.gov", "data.sec.gov"),
            HARD_CAP_SEC_MAX_RPS
        );
        assert_eq!(
            cfg.effective_rps_for_family("sec.gov", "www.sec.gov"),
            HARD_CAP_SEC_MAX_RPS
        );
        assert_eq!(
            cfg.effective_rps_for_family("api.bls.gov", "api.bls.gov"),
            12
        );
    }

    #[test]
    fn retry_after_parses_seconds_http_date_and_rejects_malformed() {
        let now = Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap();
        assert_eq!(parse_retry_after("12", now), Some(Duration::from_secs(12)));
        assert_eq!(parse_retry_after("0", now), Some(Duration::from_secs(0)));
        assert_eq!(
            parse_retry_after("Fri, 01 Jan 2027 12:00:05 GMT", now),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            parse_retry_after("Fri, 01 Jan 2027 11:59:00 GMT", now),
            Some(Duration::ZERO)
        );
        assert_eq!(parse_retry_after("", now), None);
        assert_eq!(parse_retry_after("-3", now), None);
        assert_eq!(parse_retry_after("not-a-date", now), None);
    }

    #[test]
    fn jittered_backoff_stays_in_equal_jitter_bounds_and_honors_retry_after() {
        let initial = Duration::from_millis(100);
        let max = Duration::from_secs(2);
        for retry_idx in 0..6 {
            let expected_base = (100u64.saturating_mul(1u64 << retry_idx)).min(2000);
            let sample =
                compute_jittered_backoff(initial, max, retry_idx, 42 + u64::from(retry_idx));
            let ms = u64::try_from(sample.as_millis()).unwrap();
            assert!(ms >= expected_base / 2 && ms <= expected_base);
        }
        assert_eq!(
            effective_retry_delay(Duration::from_millis(150), Some(Duration::from_secs(2))),
            Duration::from_secs(2)
        );
        assert_eq!(
            effective_retry_delay(Duration::from_millis(500), Some(Duration::from_millis(100))),
            Duration::from_millis(500)
        );
    }

    #[tokio::test]
    async fn concurrent_sec_subdomains_share_single_bucket_default_4_and_hard_cap_8() {
        let limiter_default = EgressRateLimiter::default_polite();
        let start = TokioInstant::now();
        let deadline = start + Duration::from_secs(10);
        let mut handles = Vec::new();
        for i in 0..5 {
            let lim = limiter_default.clone();
            let host = if i % 2 == 0 {
                "data.sec.gov"
            } else {
                "www.sec.gov"
            };
            handles.push(tokio::spawn(async move {
                lim.acquire(host, deadline).await.expect("acquire");
                TokioInstant::now().saturating_duration_since(start)
            }));
        }
        let mut timestamps = Vec::new();
        for h in handles {
            timestamps.push(h.await.expect("join"));
        }
        timestamps.sort();
        // 5 requests at 4 req/s => slots at 0ms, 250ms, 500ms, 750ms, 1000ms.
        assert!(
            timestamps[4] >= Duration::from_millis(950),
            "5th request should be paced to >= ~1000ms across shared sec.gov bucket, got {:?}",
            timestamps[4]
        );

        // Even when configured to 20 req/s, hard cap enforces <= 8 req/s (125ms spacing).
        let limiter_capped = EgressRateLimiter::new(RateLimitConfig {
            sec_max_rps: 20,
            ..RateLimitConfig::default()
        })
        .expect("limiter");
        let cap_start = TokioInstant::now();
        let cap_deadline = cap_start + Duration::from_secs(10);
        let mut cap_handles = Vec::new();
        for i in 0..9 {
            let lim = limiter_capped.clone();
            let host = match i % 3 {
                0 => "data.sec.gov",
                1 => "www.sec.gov",
                _ => "efts.sec.gov",
            };
            cap_handles.push(tokio::spawn(async move {
                lim.acquire(host, cap_deadline).await.expect("acquire");
                TokioInstant::now().saturating_duration_since(cap_start)
            }));
        }
        let mut cap_times = Vec::new();
        for h in cap_handles {
            cap_times.push(h.await.expect("join"));
        }
        cap_times.sort();
        assert!(
            cap_times[8] >= Duration::from_millis(950),
            "9th request must be paced to >= ~1000ms under 8 req/s hard cap, got {:?}",
            cap_times[8]
        );
    }

    #[tokio::test]
    async fn sec_request_without_valid_user_agent_fails_closed_before_socket() {
        let client = BoundedHttpClient::new(HttpClientConfig::default()).expect("client");
        let err = client
            .execute(&ReadOnlyRequest::get(
                "https://data.sec.gov/api/xbrl/companyfacts/CIK0000320193.json",
            ))
            .await
            .expect_err("must fail closed");
        assert!(matches!(
            err,
            HttpTransportError::InvalidSecUserAgent { .. }
        ));
        assert_eq!(err.attempts(), 0);
        assert_eq!(err.diagnostic_code(), "http_invalid_sec_user_agent");

        let client_bad_ua = client.with_sec_user_agent(
            SecUserAgent::parse("TerminalQ/1.0 (desk@acme-research.org)").expect("ua"),
        );
        let err2 = client_bad_ua
            .execute(
                &ReadOnlyRequest::get("https://data.sec.gov/submissions/CIK0000320193.json")
                    .with_header("User-Agent", "TerminalQ/1.0 (ops@example.test)"),
            )
            .await
            .expect_err("placeholder header override must fail closed");
        assert!(matches!(
            err2,
            HttpTransportError::InvalidSecUserAgent { .. }
        ));
        assert_eq!(err2.attempts(), 0);
    }

    #[tokio::test]
    async fn retry_after_429_and_503_honored_and_opens_circuit_breaker() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let responses = [
                "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ];
            let mut served = 0usize;
            for resp in responses {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                sock.write_all(resp.as_bytes()).await.expect("write");
                served += 1;
            }
            served
        });

        let limiter = EgressRateLimiter::new(RateLimitConfig {
            sec_max_rps: 4,
            default_host_max_rps: 100,
            host_overrides: BTreeMap::new(),
            circuit_failure_threshold: 2,
            circuit_open_cooldown: Duration::from_secs(30),
        })
        .expect("limiter");
        let client = BoundedHttpClient::new(HttpClientConfig {
            max_retries: 1,
            retry_rate_limit_429: true,
            initial_backoff: Duration::from_millis(20),
            max_backoff: Duration::from_millis(80),
            total_deadline: Duration::from_secs(5),
            ..HttpClientConfig::default()
        })
        .expect("client")
        .with_rate_limiter(limiter.clone());

        let url = format!("http://{addr}/test");
        let err1 = client
            .execute(&ReadOnlyRequest::get(&url))
            .await
            .expect_err("should fail after 429 then 503");
        assert!(matches!(
            err1,
            HttpTransportError::UpstreamServerError {
                status: 503,
                attempts: 2,
                ..
            }
        ));

        // Circuit breaker must now be Open and short-circuit with 0 network attempts.
        let err2 = client
            .execute(&ReadOnlyRequest::get(&url))
            .await
            .expect_err("circuit breaker should be open");
        assert!(matches!(
            err2,
            HttpTransportError::CircuitBreakerOpen { .. }
        ));
        assert_eq!(err2.attempts(), 0);
        assert_eq!(err2.diagnostic_code(), "http_circuit_breaker_open");

        let telemetry = limiter.snapshot();
        assert_eq!(telemetry.len(), 1);
        assert_eq!(telemetry[0].circuit_state, CircuitState::Open);
        assert_eq!(telemetry[0].rate_limited_429_count, 1);
        assert_eq!(telemetry[0].unavailable_503_count, 1);
        assert_eq!(server.await.expect("server"), 2);
    }

    #[tokio::test]
    async fn retry_after_delay_is_respected_before_retry() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let responses = [
                "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
            ];
            for resp in responses {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                sock.write_all(resp.as_bytes()).await.expect("write");
            }
        });

        let limiter = EgressRateLimiter::new(RateLimitConfig {
            default_host_max_rps: 50,
            circuit_failure_threshold: 3,
            ..RateLimitConfig::default()
        })
        .expect("limiter");
        let client = BoundedHttpClient::new(HttpClientConfig {
            max_retries: 1,
            retry_rate_limit_429: true,
            initial_backoff: Duration::from_millis(20),
            max_backoff: Duration::from_millis(50),
            total_deadline: Duration::from_secs(5),
            ..HttpClientConfig::default()
        })
        .expect("client")
        .with_rate_limiter(limiter.clone());

        let start = std::time::Instant::now();
        let resp = client
            .execute(&ReadOnlyRequest::get(format!("http://{addr}/data")))
            .await
            .expect("retry succeeds after Retry-After");
        let elapsed = start.elapsed();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.attempts, 2);
        assert!(
            elapsed >= Duration::from_millis(950),
            "expected Retry-After >= 1s delay, got {elapsed:?}"
        );
        server.await.expect("server");
    }

    #[tokio::test]
    async fn deadline_exceeded_does_not_wedge_half_open_breaker_and_4xx_closes_it() {
        let limiter = EgressRateLimiter::new(RateLimitConfig {
            circuit_failure_threshold: 1,
            circuit_open_cooldown: Duration::from_millis(10),
            sec_max_rps: 4,
            ..RateLimitConfig::default()
        })
        .expect("limiter");
        let now = TokioInstant::now();
        // Open `data.sec.gov` breaker with 10ms cooldown, while sibling `www.sec.gov`
        // imposes a 200ms shared `*.sec.gov` Retry-After cooldown.
        limiter.record_failure("data.sec.gov", Some(503), None, now);
        limiter.record_failure(
            "www.sec.gov",
            Some(429),
            Some(Duration::from_millis(200)),
            now,
        );
        // Wait past data.sec.gov's 10ms breaker cooldown while Retry-After (~175ms) remains active.
        sleep(Duration::from_millis(25)).await;

        // Acquire with a short deadline (20ms < remaining ~175ms Retry-After) must fail
        // with DeadlineExceeded WITHOUT wedging data.sec.gov in HalfOpen.
        let short_deadline = TokioInstant::now() + Duration::from_millis(20);
        let err = limiter
            .acquire("data.sec.gov", short_deadline)
            .await
            .expect_err("must hit DeadlineExceeded");
        assert!(matches!(err, AcquireSlotError::DeadlineExceeded { .. }));

        // Subsequent acquire with sufficient deadline succeeds as the half-open probe.
        let long_deadline = TokioInstant::now() + Duration::from_secs(2);
        limiter
            .acquire("data.sec.gov", long_deadline)
            .await
            .expect("probe must not be wedged");
        // Verify non-429 4xx path via record_success closes HalfOpen back to Closed.
        limiter.record_success("data.sec.gov");
        let snap = limiter.snapshot();
        let data = snap
            .iter()
            .find(|s| s.host == "data.sec.gov")
            .expect("data");
        assert_eq!(data.circuit_state, CircuitState::Closed);
    }

    #[test]
    fn regression_interval_ceil_retry_after_overflow_overrides_rfc2606_and_snapshot() {
        // F002: ceiling division ensures 3 req/s cannot place 4 requests inside 1 second.
        assert!(interval_for_rps(3) * 3 >= Duration::from_secs(1));
        assert!(interval_for_rps(7) * 7 >= Duration::from_secs(1));
        assert!(interval_for_rps(u32::MAX) >= Duration::from_nanos(1));

        // F005: huge numeric Retry-After caps cleanly instead of returning None.
        let now = Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap();
        assert_eq!(
            parse_retry_after("99999999999999999999999999999999", now),
            Some(MAX_RETRY_AFTER_CAP)
        );

        // F006 + F009: unnormalized host_overrides normalize on construct (stricter wins)
        // and snapshot reports per-host effective_max_rps across shared sec.gov family.
        let mut overrides = BTreeMap::new();
        overrides.insert("DATA.SEC.GOV.".to_string(), 3);
        overrides.insert("data.sec.gov".to_string(), 2);
        overrides.insert("WWW.SEC.GOV".to_string(), 6);
        let lim = EgressRateLimiter::new(RateLimitConfig {
            host_overrides: overrides,
            ..RateLimitConfig::default()
        })
        .expect("limiter");
        assert_eq!(
            lim.config()
                .effective_rps_for_family("sec.gov", "data.sec.gov"),
            2
        );
        assert_eq!(
            lim.config()
                .effective_rps_for_family("sec.gov", "www.sec.gov"),
            6
        );
        lim.record_success("data.sec.gov");
        lim.record_success("www.sec.gov");
        let snap = lim.snapshot();
        let data_row = snap
            .iter()
            .find(|r| r.host == "data.sec.gov")
            .expect("data");
        let www_row = snap.iter().find(|r| r.host == "www.sec.gov").expect("www");
        assert_eq!(data_row.effective_max_rps, 2);
        assert_eq!(www_row.effective_max_rps, 6);

        // F007: RFC 2606 reserved .test and .example TLDs are rejected fail-closed.
        assert!(SecUserAgent::parse("TerminalQ/1.0 (ops@acme.test)").is_err());
        assert!(SecUserAgent::parse("TerminalQ/1.0 (ops@acme.example)").is_err());
        assert!(SecUserAgent::parse("TerminalQ/1.0 https://acme.test/contact").is_err());
    }

    #[tokio::test]
    async fn woken_waiters_after_retry_after_remain_paced_without_burst() {
        let limiter = EgressRateLimiter::new(RateLimitConfig {
            sec_max_rps: 4, // 250ms spacing
            ..RateLimitConfig::default()
        })
        .expect("limiter");
        let start = TokioInstant::now();
        let deadline = start + Duration::from_secs(5);
        // Queue 3 concurrent waiters sharing the sec.gov bucket.
        let mut handles = Vec::new();
        for host in ["data.sec.gov", "www.sec.gov", "efts.sec.gov"] {
            let lim = limiter.clone();
            handles.push(tokio::spawn(async move {
                lim.acquire(host, deadline).await.expect("acquire");
                TokioInstant::now()
            }));
        }
        // Immediately inject a sibling 429 Retry-After of 300ms.
        sleep(Duration::from_millis(20)).await;
        limiter.record_failure(
            "data.sec.gov",
            Some(429),
            Some(Duration::from_millis(300)),
            TokioInstant::now(),
        );
        let mut times = Vec::new();
        for h in handles {
            times.push(h.await.expect("join"));
        }
        times.sort();
        // Waiters that re-enter after Retry-After must still be spaced by >= ~200ms.
        assert!(
            times[2].saturating_duration_since(times[1]) >= Duration::from_millis(200),
            "expected paced gap after Retry-After wake, got {:?}",
            times[2].saturating_duration_since(times[1])
        );
    }

    #[tokio::test]
    async fn truncated_200_body_does_not_close_half_open_breaker() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            // Request 1: 503 to trip breaker (threshold = 1).
            {
                let (mut sock, _) = listener.accept().await.expect("accept 1");
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                sock.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await
                    .expect("write 1");
            }
            // Request 2 (half-open probe): 200 headers promising 50 bytes, then abrupt close.
            {
                let (mut sock, _) = listener.accept().await.expect("accept 2");
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\nConnection: close\r\n\r\nhi",
                )
                .await
                .expect("write 2");
            }
        });

        let limiter = EgressRateLimiter::new(RateLimitConfig {
            default_host_max_rps: 50,
            circuit_failure_threshold: 1,
            circuit_open_cooldown: Duration::from_millis(20),
            ..RateLimitConfig::default()
        })
        .expect("limiter");
        let client = BoundedHttpClient::new(HttpClientConfig {
            max_retries: 0,
            total_deadline: Duration::from_secs(2),
            ..HttpClientConfig::default()
        })
        .expect("client")
        .with_rate_limiter(limiter.clone());

        let url = format!("http://{addr}/stream");
        let _ = client.execute(&ReadOnlyRequest::get(&url)).await;
        assert_eq!(limiter.snapshot()[0].circuit_state, CircuitState::Open);

        sleep(Duration::from_millis(30)).await;
        let err = client
            .execute(&ReadOnlyRequest::get(&url))
            .await
            .expect_err("truncated 200 body must fail");
        assert!(matches!(err, HttpTransportError::Transport { .. }));
        assert_eq!(
            limiter.snapshot()[0].circuit_state,
            CircuitState::Open,
            "mid-body failure must reopen half-open breaker instead of closing it"
        );
        server.await.expect("server");
    }
}
