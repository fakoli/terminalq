# TQ-130: `TERMINALQ_LIVE_OPT_IN` & Loopback Endpoint Validation Disagree Across CLI, Health & Live Services

- **Severity:** `Medium`
- **Category:** `Defect` / `Consistency`
- **Status:** `Open`
- **Area:** `crates/terminalq-cli`, `crates/terminalq-api`, `crates/terminalq-live`
- **Discovered By:** `Finance & Live Intelligence Auditor` (`f8eb7377-e121-4345-8c2d-17ccbc32fa2d`)
- **Related:** `--mode live` startup diagnostics & `DestinationGuard`

## 1. Bottom Line

Two live-mode configuration checks contradict each other across crates:
1. `TERMINALQ_LIVE_OPT_IN`: CLI `config.rs` accepts `"1"`, `"true"`, or `"TRUE"`, while `terminalq-live/src/live_smoke.rs` accepts strictly `"1"`.
2. `TERMINALQ_LIVE_ENDPOINT`: `health.rs::live_endpoint_available` accepts `localhost`, `[::1]`, `127.0.0.2`, and does not reject `@` userinfo, whereas `live_portfolio.rs::probe_loopback_endpoint` accepts **only** `http://127.0.0.1:<nonzero-port>` without `@`.

A single `/api/v1/health` response can therefore report top-level `status: "ready"` while `live_providers` inside the same response reports `local_anvil: unconfigured` (`local_anvil_non_loopback`) and every submission returns `503`.

## 2. Verified Evidence

- `crates/terminalq-cli/src/config.rs:70-76`: accepts `Ok("1") | Ok("true") | Ok("TRUE")`.
- `crates/terminalq-live/src/live_smoke.rs:186-190`: `value == Some(LIVE_OPT_IN_REQUIRED_VALUE)` (`"1"` only).
- `crates/terminalq-api/src/health.rs:80-99`: resolves any loopback IP (`localhost`, `[::1]`, `127.0.0.2`) and omits userinfo `@` rejection.
- `crates/terminalq-api/src/live_portfolio.rs:1062-1095`: strictly enforces `http://127.0.0.1:<nonzero-port>` with no userinfo.

## 3. Where to Adjust Code

- `crates/terminalq-api/src/health.rs` -> `live_endpoint_available` -> reuse `probe_loopback_endpoint` (or one shared canonical loopback validator across `health.rs`, `live_portfolio.rs`, and `DestinationGuard::validate_loopback_url`).
- `crates/terminalq-cli/src/config.rs` -> `resolve_common` -> align `TERMINALQ_LIVE_OPT_IN` parsing with `LiveNightWireOptIn::from_process_env()`.

## 4. Acceptance Criteria & Verification

- [ ] `HealthReport::for_config` with `http://localhost:39362` or `http://[::1]:39362` agrees 100% with `live_providers` (`local_anvil`).
- [ ] `TERMINALQ_LIVE_OPT_IN` behaves identically across `tq start --mode live` and `terminalq-live-nightwire-smoke`.
