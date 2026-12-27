//! SSRF-hardened per-bot internet egress policy and URL/DNS validation.
//!
//! Enforces two layers on every outbound bot web/tool/MCP request:
//! 1. **Mandatory SSRF baseline** (always enforced for public internet requests):
//!    - Only `https://` on port 443 (or `http://` strictly on `127.0.0.1`/`[::1]`
//!      when an operator-configured local MCP explicitly opts into `allow_loopback`).
//!    - Rejects URL userinfo (`user:pass@`), bare hostnames, internal suffixes
//!      (`.ts.net`, `.local`, `.internal`, `.lan`, `.home.arpa`, `.localhost`),
//!      cloud metadata hosts, private/loopback/link-local/CGNAT/Tailscale/reserved
//!      IPv4 and IPv6 addresses (including IPv4-mapped IPv6 bypasses).
//!    - Resolves DNS once and verifies **every** returned A/AAAA record is public
//!      unicast before dialing the validated IP literal directly (preventing DNS
//!      rebinding).
//! 2. **Per-bot domain policy**:
//!    - `internet_enabled = false` fails closed on every public request.
//!    - `EgressMode::Allowlist`: host must match at least one configured domain or
//!      subdomain pattern (fail-closed if the allowlist is empty).
//!    - `EgressMode::Denylist`: host is allowed unless it matches a configured
//!      denied domain or subdomain pattern.
//!    - `EgressMode::Unrestricted`: any public HTTPS host passes the domain check
//!      (while the mandatory SSRF baseline still blocks all private/internal targets).
//!
//! Optionally honors an explicit operator-configured `TERMINALQ_EGRESS_PROXY_URL`
//! (e.g., an operator-configured HTTP/HTTPS egress proxy) without reading ambient
//! `HTTP_PROXY`/`HTTPS_PROXY` environment variables.

#![forbid(unsafe_code)]

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::redirect::Policy as RedirectPolicy;
use reqwest::{Client, Proxy, Url};
use serde::{Deserialize, Serialize};
use tokio::net::lookup_host;

/// Default connect timeout for outbound bot tool/web requests.
pub const DEFAULT_EGRESS_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
/// Default total timeout for outbound bot tool/web requests.
pub const DEFAULT_EGRESS_TOTAL_TIMEOUT: Duration = Duration::from_secs(12);
/// Default User-Agent sent by TerminalQ live bot tools.
pub const DEFAULT_BOT_TOOL_USER_AGENT: &str =
    "TerminalQ-Bot/0.1 (read-only research; +https://github.com/fakoli/terminalq)";

const BLOCKED_HOST_SUFFIXES: &[&str] = &[
    ".ts.net",
    ".local",
    ".internal",
    ".lan",
    ".home.arpa",
    ".localhost",
];

const BLOCKED_HOST_EXACT: &[&str] = &[
    "localhost",
    "metadata.google.internal",
    "metadata.goog",
    "instance-data",
    "host.docker.internal",
    "host.openshell.internal",
    "gateway.docker.internal",
];

/// Per-bot domain filtering strategy when `internet_enabled` is true.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EgressMode {
    /// Only domains (and their subdomains) explicitly listed in `domains` are permitted.
    Allowlist,
    /// Public internet is permitted except domains (and subdomains) listed in `domains`.
    #[default]
    Denylist,
    /// Any public HTTPS domain is permitted (mandatory SSRF baseline still applies).
    Unrestricted,
}

impl EgressMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allowlist => "allowlist",
            Self::Denylist => "denylist",
            Self::Unrestricted => "unrestricted",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allowlist" => Some(Self::Allowlist),
            "denylist" => Some(Self::Denylist),
            "unrestricted" => Some(Self::Unrestricted),
            _ => None,
        }
    }
}

/// Per-bot internet egress configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotEgressPolicy {
    pub internet_enabled: bool,
    pub mode: EgressMode,
    pub domains: Vec<String>,
}

impl Default for BotEgressPolicy {
    fn default() -> Self {
        Self {
            internet_enabled: false,
            mode: EgressMode::Denylist,
            domains: Vec::new(),
        }
    }
}

impl BotEgressPolicy {
    /// Local-only default (internet disabled).
    pub fn local_only() -> Self {
        Self::default()
    }

    /// Public internet enabled with an optional denylist (default empty = open public web).
    pub fn denylist(domains: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            internet_enabled: true,
            mode: EgressMode::Denylist,
            domains: normalize_domain_list(domains),
        }
    }

    /// Public internet enabled strictly for the specified allowlisted domains.
    pub fn allowlist(domains: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            internet_enabled: true,
            mode: EgressMode::Allowlist,
            domains: normalize_domain_list(domains),
        }
    }

    /// Public internet enabled for any public HTTPS domain (SSRF baseline always enforced).
    pub fn unrestricted() -> Self {
        Self {
            internet_enabled: true,
            mode: EgressMode::Unrestricted,
            domains: Vec::new(),
        }
    }
}

/// Structured fail-closed denial returned when a URL violates SSRF or bot egress policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressDenial {
    pub code: &'static str,
    pub message: String,
}

impl EgressDenial {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for EgressDenial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for EgressDenial {}

/// Validated target URL after syntactic, scheme, host, and per-bot domain checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedTargetUrl {
    pub url: Url,
    pub host: String,
    pub port: u16,
    pub is_loopback: bool,
}

/// Normalizes a domain pattern such as `sec.gov`, `*.sec.gov`, or `https://data.sec.gov/path`.
/// Returns `None` if blank, malformed, or targeting a blocked internal host.
pub fn normalize_domain_pattern(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 253 {
        return None;
    }

    // Extract hostname if the user pasted a full URL.
    let without_scheme = if trimmed.contains("://") {
        Url::parse(&trimmed)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))?
    } else {
        trimmed
            .split('/')
            .next()
            .unwrap_or("")
            .split(':')
            .next()
            .unwrap_or("")
            .to_owned()
    };

    let stripped = without_scheme
        .trim_start_matches("*.")
        .trim_start_matches('.')
        .trim_end_matches('.');

    if stripped.is_empty() || !stripped.contains('.') || stripped.len() > 253 {
        return None;
    }
    if stripped.parse::<IpAddr>().is_ok() {
        return None;
    }
    if is_blocked_internal_host(stripped) {
        return None;
    }
    for label in stripped.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return None;
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
    }
    Some(stripped.to_owned())
}

/// Normalizes and deduplicates a list of domain patterns, preserving stable order.
pub fn normalize_domain_list(domains: impl IntoIterator<Item = impl Into<String>>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in domains {
        if let Some(norm) = normalize_domain_pattern(&raw.into()) {
            if !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    out
}

/// Returns true when `host` equals `pattern` or is a subdomain of `pattern`.
pub fn domain_matches(host: &str, pattern: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let pattern = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || pattern.is_empty() {
        return false;
    }
    if host == pattern {
        return true;
    }
    host.len() > pattern.len()
        && host.ends_with(&pattern)
        && host.as_bytes()[host.len() - pattern.len() - 1] == b'.'
}

/// Returns true if the hostname is an internal, local, tailnet, or metadata name.
pub fn is_blocked_internal_host(raw: &str) -> bool {
    let host = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return true;
    }
    if BLOCKED_HOST_EXACT.contains(&host.as_str()) {
        return true;
    }
    if BLOCKED_HOST_SUFFIXES
        .iter()
        .any(|suffix| host.ends_with(suffix))
    {
        return true;
    }
    // Reject bare hostnames (no dot) unless parsed as an IP literal elsewhere.
    if host.parse::<IpAddr>().is_err() && !host.contains('.') {
        return true;
    }
    false
}

/// Returns true strictly for globally routable public unicast IPv4 and IPv6 addresses.
///
/// Mirrors the SSRF invariants of the Anvil egress proxy: blocks loopback,
/// RFC 1918 private ranges, RFC 6598 CGNAT/Tailscale (`100.64.0.0/10`),
/// link-local/cloud metadata (`169.254.0.0/16`), benchmark/synthetic ranges
/// (`198.18.0.0/15`), documentation/test nets, multicast, broadcast, non-global
/// IPv6, and IPv4-mapped IPv6 bypasses.
pub fn is_public_unicast_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_unicast_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_unicast_ipv4(mapped);
            }
            is_public_unicast_ipv6(v6)
        }
    }
}

fn is_public_unicast_ipv4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _d] = v4.octets();
    // 0.0.0.0/8 ("this" network)
    if a == 0 {
        return false;
    }
    // 10.0.0.0/8 (RFC 1918)
    if a == 10 {
        return false;
    }
    // 100.64.0.0/10 (RFC 6598 CGNAT / Tailscale)
    if a == 100 && (64..=127).contains(&b) {
        return false;
    }
    // 127.0.0.0/8 (loopback)
    if a == 127 {
        return false;
    }
    // 169.254.0.0/16 (link-local / cloud metadata)
    if a == 169 && b == 254 {
        return false;
    }
    // 172.16.0.0/12 (RFC 1918 / Docker bridges)
    if a == 172 && (16..=31).contains(&b) {
        return false;
    }
    // 192.0.0.0/24 (IETF protocol assignments)
    if a == 192 && b == 0 && c == 0 {
        return false;
    }
    // 192.0.2.0/24 (TEST-NET-1)
    if a == 192 && b == 0 && c == 2 {
        return false;
    }
    // 192.88.99.0/24 (deprecated 6to4 relay)
    if a == 192 && b == 88 && c == 99 {
        return false;
    }
    // 192.168.0.0/16 (RFC 1918)
    if a == 192 && b == 168 {
        return false;
    }
    // 198.18.0.0/15 (benchmarking / sandbox synthetic DNS)
    if a == 198 && (b == 18 || b == 19) {
        return false;
    }
    // 198.51.100.0/24 (TEST-NET-2)
    if a == 198 && b == 51 && c == 100 {
        return false;
    }
    // 203.0.113.0/24 (TEST-NET-3)
    if a == 203 && b == 0 && c == 113 {
        return false;
    }
    // 224.0.0.0/4 (multicast) and 240.0.0.0/4 (reserved / broadcast)
    if a >= 224 {
        return false;
    }
    true
}

fn is_public_unicast_ipv6(v6: Ipv6Addr) -> bool {
    let segments = v6.segments();
    let g0 = segments[0];
    let g1 = segments[1];
    // Allow ONLY global unicast 2000::/3 (blocks ::, ::1, fc00::/7, fe80::/10, ff00::/8, ::ffff:0:0/96).
    if (g0 & 0xe000) != 0x2000 {
        return false;
    }
    // Block Teredo (2001::/32)
    if g0 == 0x2001 && g1 == 0x0000 {
        return false;
    }
    // Block ORCHID / ORCHIDv2 (2001:10::/28, 2001:20::/28)
    if g0 == 0x2001 && ((g1 & 0xfff0) == 0x0010 || (g1 & 0xfff0) == 0x0020) {
        return false;
    }
    // Block documentation (2001:db8::/32)
    if g0 == 0x2001 && g1 == 0x0db8 {
        return false;
    }
    // Block 6to4 (2002::/16)
    if g0 == 0x2002 {
        return false;
    }
    true
}

fn is_exact_loopback_literal(host: &str) -> bool {
    let trimmed = host.trim_start_matches('[').trim_end_matches(']');
    matches!(trimmed.parse::<IpAddr>(), Ok(ip) if ip.is_loopback())
}

/// Validates a URL syntactically and against the bot's egress policy.
pub fn evaluate_url_against_policy(
    raw_url: &str,
    policy: &BotEgressPolicy,
    allow_loopback: bool,
) -> Result<ValidatedTargetUrl, EgressDenial> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err(EgressDenial::new(
            "invalid_url",
            "URL must be non-empty and at most 2048 characters.",
        ));
    }

    let url = Url::parse(trimmed)
        .map_err(|_| EgressDenial::new("invalid_url", "URL could not be parsed."))?;

    if !url.username().is_empty() || url.password().is_some() {
        return Err(EgressDenial::new(
            "userinfo_forbidden",
            "URLs with embedded credentials are forbidden.",
        ));
    }

    let host_raw = url
        .host_str()
        .ok_or_else(|| EgressDenial::new("missing_host", "URL must include a hostname."))?;
    let host = host_raw.trim_end_matches('.').to_ascii_lowercase();

    let is_loopback = is_exact_loopback_literal(&host);
    if is_loopback {
        if !allow_loopback {
            return Err(EgressDenial::new(
                "ssrf_blocked",
                "Loopback targets are blocked for public internet requests.",
            ));
        }
        if !matches!(url.scheme(), "http" | "https") {
            return Err(EgressDenial::new(
                "invalid_scheme",
                "Loopback MCP endpoints must use http:// or https://.",
            ));
        }
        let port = url.port_or_known_default().unwrap_or(80);
        return Ok(ValidatedTargetUrl {
            url,
            host,
            port,
            is_loopback: true,
        });
    }

    if !policy.internet_enabled {
        return Err(EgressDenial::new(
            "internet_disabled",
            "Internet access is disabled for this bot. Enable Internet Access in bot settings to allow web requests.",
        ));
    }

    if url.scheme() != "https" {
        return Err(EgressDenial::new(
            "https_required",
            "Public internet requests require https://.",
        ));
    }

    let port = url.port_or_known_default().unwrap_or(443);
    if port != 443 {
        return Err(EgressDenial::new(
            "port_blocked",
            "Public internet requests are restricted to standard HTTPS port 443.",
        ));
    }

    // Check literal IP targets directly against SSRF rules.
    let stripped_ip = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = stripped_ip.parse::<IpAddr>() {
        if !is_public_unicast_ip(ip) {
            return Err(EgressDenial::new(
                "ssrf_blocked",
                "Target IP address is in a blocked private, loopback, tailnet, or reserved range.",
            ));
        }
        // Raw IP literals cannot satisfy domain allowlists.
        if policy.mode == EgressMode::Allowlist {
            return Err(EgressDenial::new(
                "domain_not_allowlisted",
                "Raw IP literals are not permitted under a domain allowlist policy.",
            ));
        }
    } else if is_blocked_internal_host(&host) {
        return Err(EgressDenial::new(
            "ssrf_blocked",
            format!("Host '{host}' is blocked by internal network protection."),
        ));
    }

    match policy.mode {
        EgressMode::Allowlist => {
            let allowed = policy
                .domains
                .iter()
                .any(|pattern| domain_matches(&host, pattern));
            if !allowed {
                return Err(EgressDenial::new(
                    "domain_not_allowlisted",
                    format!("Host '{host}' is not in this bot's allowed domains list."),
                ));
            }
        }
        EgressMode::Denylist => {
            if policy
                .domains
                .iter()
                .any(|pattern| domain_matches(&host, pattern))
            {
                return Err(EgressDenial::new(
                    "domain_denylisted",
                    format!("Host '{host}' is blocked by this bot's denylist."),
                ));
            }
        }
        EgressMode::Unrestricted => {}
    }

    Ok(ValidatedTargetUrl {
        url,
        host,
        port,
        is_loopback: false,
    })
}

/// Optional operator-configured upstream egress proxy URL (e.g., a local
/// HTTP CONNECT egress proxy), read strictly from `TERMINALQ_EGRESS_PROXY_URL`.
pub fn configured_egress_proxy_url() -> Option<String> {
    std::env::var("TERMINALQ_EGRESS_PROXY_URL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Builds a `reqwest::Client` hardened against SSRF and DNS rebinding for the
/// given validated target URL.
///
/// - Never reads ambient `HTTP_PROXY` / `HTTPS_PROXY` variables.
/// - Disables automatic redirects (`RedirectPolicy::none()`) so callers must
///   re-validate every redirect hop against `evaluate_url_against_policy`.
/// - For direct public requests (when no explicit `TERMINALQ_EGRESS_PROXY_URL`
///   is set), resolves DNS upfront, checks **every** returned IP via
///   `is_public_unicast_ip`, and pins the validated `SocketAddr` via `.resolve`.
pub async fn build_hardened_client_for_target(
    target: &ValidatedTargetUrl,
    timeout: Duration,
    user_agent: Option<&str>,
) -> Result<Client, EgressDenial> {
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(RedirectPolicy::none())
        .connect_timeout(DEFAULT_EGRESS_CONNECT_TIMEOUT.min(timeout))
        .timeout(timeout)
        .user_agent(user_agent.unwrap_or(DEFAULT_BOT_TOOL_USER_AGENT));

    if !target.is_loopback {
        if let Some(proxy_url) = configured_egress_proxy_url() {
            let proxy = Proxy::all(&proxy_url).map_err(|_| {
                EgressDenial::new(
                    "invalid_egress_proxy",
                    "Configured TERMINALQ_EGRESS_PROXY_URL is invalid.",
                )
            })?;
            builder = builder.proxy(proxy);
        } else {
            let resolved_addrs: Vec<SocketAddr> = lookup_host((target.host.as_str(), target.port))
                .await
                .map_err(|_| {
                    EgressDenial::new(
                        "dns_resolution_failed",
                        format!("Could not resolve host '{}'.", target.host),
                    )
                })?
                .collect();
            if resolved_addrs.is_empty() {
                return Err(EgressDenial::new(
                    "dns_resolution_failed",
                    format!("Host '{}' returned no IP addresses.", target.host),
                ));
            }
            for addr in &resolved_addrs {
                if !is_public_unicast_ip(addr.ip()) {
                    return Err(EgressDenial::new(
                        "ssrf_dns_blocked",
                        format!(
                            "Host '{}' resolved to a blocked non-public IP address.",
                            target.host
                        ),
                    ));
                }
            }
            builder = builder.resolve_to_addrs(&target.host, &resolved_addrs);
        }
    }

    builder.build().map_err(|_| {
        EgressDenial::new(
            "http_client_error",
            "Failed to initialize hardened HTTP client.",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssrf_blocks_private_tailnet_metadata_and_mapped_ipv6() {
        let blocked = [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.5",
            "192.168.1.10",
            "100.64.0.10",
            "100.127.255.254",
            "169.254.169.254",
            "198.18.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:100.64.0.10",
            "::ffff:169.254.169.254",
            "2001:db8::1",
        ];
        for raw in blocked {
            let ip: IpAddr = raw.parse().expect("valid ip");
            assert!(!is_public_unicast_ip(ip), "{raw} must be blocked");
        }

        let allowed = [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "2606:4700:4700::1111",
        ];
        for raw in allowed {
            let ip: IpAddr = raw.parse().expect("valid ip");
            assert!(is_public_unicast_ip(ip), "{raw} must be allowed");
        }
    }

    #[test]
    fn internal_host_suffixes_are_blocked() {
        assert!(is_blocked_internal_host("localhost"));
        assert!(is_blocked_internal_host("node.example.ts.net"));
        assert!(is_blocked_internal_host("router.local"));
        assert!(is_blocked_internal_host("metadata.google.internal"));
        assert!(is_blocked_internal_host("printer.lan"));
        assert!(is_blocked_internal_host("barehost"));
        assert!(!is_blocked_internal_host("data.sec.gov"));
        assert!(!is_blocked_internal_host("fred.stlouisfed.org"));
    }

    #[test]
    fn allowlist_and_denylist_match_exact_and_subdomains() {
        let allow = BotEgressPolicy::allowlist(["sec.gov", "https://fred.stlouisfed.org/graph"]);
        assert!(
            evaluate_url_against_policy(
                "https://data.sec.gov/submissions/CIK0000320193.json",
                &allow,
                false
            )
            .is_ok()
        );
        assert!(evaluate_url_against_policy("https://sec.gov/edgar", &allow, false).is_ok());
        assert!(evaluate_url_against_policy("https://evilsec.gov/edgar", &allow, false).is_err());
        assert!(evaluate_url_against_policy("https://example.com/", &allow, false).is_err());

        let deny = BotEgressPolicy::denylist(["reddit.com", "x.com"]);
        assert!(evaluate_url_against_policy("https://reuters.com/markets", &deny, false).is_ok());
        assert!(
            evaluate_url_against_policy("https://old.reddit.com/r/investing", &deny, false)
                .is_err()
        );
        assert!(evaluate_url_against_policy("https://x.com/user", &deny, false).is_err());
        assert!(evaluate_url_against_policy("https://node.example.ts.net/", &deny, false).is_err());
        assert!(evaluate_url_against_policy("http://reuters.com/markets", &deny, false).is_err());
    }

    #[test]
    fn internet_disabled_fails_closed_unless_loopback_mcp_allowed() {
        let local_only = BotEgressPolicy::local_only();
        let err = evaluate_url_against_policy("https://reuters.com/", &local_only, false)
            .expect_err("must block public web when internet disabled");
        assert_eq!(err.code, "internet_disabled");

        assert!(
            evaluate_url_against_policy("http://127.0.0.1:8787/mcp", &local_only, true).is_ok()
        );
        assert!(
            evaluate_url_against_policy("http://127.0.0.1:8787/mcp", &local_only, false).is_err()
        );
    }
}
