//! Canonical live-mode opt-in (`TERMINALQ_LIVE_OPT_IN`) and IPv4 loopback
//! endpoint (`http://127.0.0.1:<port>`) validation shared across CLI, health,
//! live portfolio, and live Night Wire services (`TQ-130`).
//!
//! Having a single authoritative implementation guarantees that `tq start`,
//! `tq diagnose`, `/api/v1/health`, `/api/v1/live/providers/status`,
//! `LivePortfolioService`, `LiveNightWireService`, and
//! `terminalq-live-nightwire-smoke` produce 100% identical allow/deny verdicts.

#![forbid(unsafe_code)]

use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use terminalq_runtime::harness::{DestinationGuard, DestinationGuardError, LoopbackEndpoint};

/// Environment variable that must be set to exact `"1"` to enable live mode
/// outbound adapters and local Anvil router execution.
pub const LIVE_OPT_IN_ENV_VAR: &str = "TERMINALQ_LIVE_OPT_IN";

/// Exact opt-in environment value required across all live surfaces.
pub const LIVE_OPT_IN_REQUIRED_VALUE: &str = "1";

/// Default TCP reachability probe timeout for loopback endpoints.
pub const DEFAULT_LOOPBACK_PROBE_TIMEOUT: Duration = Duration::from_millis(100);

/// Parses a `TERMINALQ_LIVE_OPT_IN` value using the canonical default-deny
/// truth table: returns `true` **only** for exact `Some("1")`.
///
/// Rejects `None`, `""`, `"0"`, `"true"`, `"TRUE"`, `"yes"`, `" 1 "`, and any
/// other string identically across CLI, health, live portfolio, smoke, and
/// live adapter surfaces.
pub fn parse_live_opt_in(value: Option<&str>) -> bool {
    value == Some(LIVE_OPT_IN_REQUIRED_VALUE)
}

/// Reads ONLY [`LIVE_OPT_IN_ENV_VAR`] from the process environment and
/// evaluates it via [`parse_live_opt_in`].
///
/// Ambient `*_API_KEY` variables are never inspected for live opt-in.
pub fn live_opt_in_from_env() -> bool {
    let raw = std::env::var(LIVE_OPT_IN_ENV_VAR).ok();
    parse_live_opt_in(raw.as_deref())
}

/// Returns `true` iff `host` is the canonical IPv4 loopback literal `"127.0.0.1"`.
///
/// Rejects `"localhost"`, `"::1"`, `"[::1]"`, `"127.0.0.2"`, whitespace, and
/// any non-loopback host identically across all surfaces.
pub fn is_loopback_host(host: &str) -> bool {
    host == "127.0.0.1"
}

/// Validates a live loopback endpoint URL (`http://127.0.0.1:<nonzero-port>[/path]`)
/// via [`DestinationGuard::validate_loopback_url`].
///
/// Rejects `localhost`, `[::1]`, `127.0.0.2`, external hosts, `https://`,
/// userinfo (`@`), queries (`?`), fragments (`#`), backslashes (`\`), path
/// traversal (`..`), whitespace/control characters, zero ports, and leading-zero
/// ports fail-closed before any socket or DNS operation occurs.
pub fn validate_loopback_endpoint(url: &str) -> Result<LoopbackEndpoint, DestinationGuardError> {
    DestinationGuard::validate_loopback_url(url)
}

/// Validates `url` with [`validate_loopback_endpoint`] and probes TCP
/// reachability to its canonical `127.0.0.1:<port>` socket address within
/// `timeout`.
///
/// Returns `Err(DestinationGuardError)` without opening any socket when `url`
/// violates loopback validation, `Ok(true)` when TCP connect succeeds, and
/// `Ok(false)` when `url` is a valid loopback endpoint that is not listening.
pub fn probe_loopback_endpoint(
    url: &str,
    timeout: Duration,
) -> Result<bool, DestinationGuardError> {
    let endpoint = validate_loopback_endpoint(url)?;
    let addr = SocketAddr::V4(endpoint.socket_addr());
    Ok(TcpStream::connect_timeout(&addr, timeout).is_ok())
}
