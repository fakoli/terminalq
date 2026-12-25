# Synthetic qualification network and credential isolation

TerminalQ synthetic qualification exercises the real production storage,
migrations, authentication, authorization, scheduling, tool brokerage, REST and
SSE paths while enforcing a strict fail-closed boundary against external
networking, real credentials and live-integration fallthrough.

This document describes the isolation contract implemented in
`crates/terminalq-qualification/src/isolation.rs` for PRD
`terminalq-05-qualification` (`R005`, `R006`, `R007`, task `T504`).

## Network isolation boundary

`NetworkIsolationPolicy` and `IsolationGuard` start in **strict deny-all** mode
with zero allowed outbound sockets.

- **Permitted traffic:** Only concrete canonical loopback endpoints
  (`127.0.0.1:<port>` or `[::1]:<port>`, non-zero port) explicitly registered
  for the active local application or test-harness listener (for example,
  `guard.allow_loopback_server(&server)`).
- **Blocked traffic:**
  - All external public, private, tailnet (`100.64.0.0/10`), wildcard
    (`0.0.0.0`, `::`), non-canonical loopback (`127.0.0.2`), and IPv4-mapped
    IPv6 (`::ffff:127.0.0.1`) addresses.
  - All unregistered loopback ports, including any local live service running on
    another `127.0.0.1` port during tests.
  - All DNS hostnames (including `localhost`) — the guard parses literal socket
    addresses only and never performs DNS resolution.
  - Non-`http://` schemes (`https://`, `ws://`, `wss://`, `ftp://`, etc.),
    embedded URL userinfo (`user:pass@`), secret query or fragment parameters
    (including percent-encoded forms), and backslash or control-character URL
    smuggling.
  - Real credential HTTP headers (`Authorization`, `Proxy-Authorization`,
    `X-API-Key`, `Api-Key`, `X-Auth-Token`, `X-Access-Token`, `X-Secret-Key`,
    `X-Amz-Security-Token`, `X-Goog-Api-Key`), non-synthetic `Cookie` headers,
    `Connection` values other than `close`, mismatched or duplicate framing
    headers, and spoofed `Host` or `Origin` headers.

All network checks execute **before** any socket is opened.

## Credential, environment and filesystem isolation

Synthetic qualification must never read real operator credentials, ambient
provider tokens, proxy overrides or live application state.

- **Default-deny environment allowlist (`IsolatedEnvSnapshot`):**
  - Only explicitly safe non-secret variables (`PATH`, `LANG`, `LC_ALL`,
    `LC_CTYPE`, `TZ`, `TERM`, `TMPDIR`, `TEMP`, `TMP`, `RUST_LOG`,
    `RUST_BACKTRACE`, `NO_COLOR`) are readable through `IsolationGuard::read_env`.
  - Live-mode overrides (`TERMINALQ_LIVE_*`, `TERMINALQ_MODE`, `TERMINALQ_HOME`,
    `TERMINALQ_BROWSER`), proxy variables (`HTTP_PROXY`, `HTTPS_PROXY`,
    `ALL_PROXY`, `FTP_PROXY`, `NO_PROXY`, `SOCKS_PROXY`), provider/cloud/broker
    credential variables (`*_API_KEY`, `*_SECRET*`, `*_TOKEN*`, `*_PASSWORD*`,
    `SSH_AUTH_SOCK`, `AWS_*`, `GOOGLE_APPLICATION_CREDENTIALS`, etc.), and any
    unlisted ambient variables fail closed.
  - Subprocess launchers built via `IsolatedEnvSnapshot::configure_command` clear
    the inherited environment (`env_clear()`), strip all credentials, proxies,
    and inherited `TMPDIR`/`TEMP`/`TMP`, pin `TERMINALQ_MODE=synthetic`,
    `TERMINALQ_HOME` to the isolated temp home, `HOME` to an isolated private
    directory, `TMPDIR` to `<isolated_home>/synthetic/runtime`, and both
    `NO_PROXY` and lowercase `no_proxy` to `127.0.0.1,::1`.
- **Filesystem containment (`IsolatedPathPolicy`):**
  - Confines reads strictly to the canonical isolated synthetic state root of
    the active qualification harness.
  - Rejects any access to `live/` state storage, operator `TERMINALQ_HOME`,
    parent-directory traversal (`..`), symlinks and multi-link hard links, real
    credential directories (`.ssh`, `.aws`, `.gnupg`, `.kube`, `.docker`,
    `.config`), and credential file patterns (`.env`, `.env.*`, `*.pem`,
    `*.key`, `credentials.*`, `secrets.*`, `.netrc`, `.git-credentials`).
- **Live gate separation:**
  - `IsolationGuard::verify_live_gate_blocked` proves that
    `LiveVerificationGate::default()` remains disabled (`NotOptedIn`) during
    synthetic qualification even when hostile ambient `TERMINALQ_LIVE_*`
    variables exist. See [`docs/live-verification.md`](live-verification.md) for
    the separate, explicitly authorized release smoke policy.

## Explicit fail-closed scripted adapters (no live fallthrough)

Every external integration boundary in synthetic qualification is strictly
scripted and fails closed when a requested response is absent:

- `IsolatedAdapterGateway` registers only offline-validated in-memory responses
  (rejecting credential fields and external URLs at registration time). When an
  operation has no scripted response, `invoke` and
  `invoke_without_live_fallthrough` return
  `IsolationError::MissingScriptedResponse` without invoking any live fallback
  or opening any socket.
- `SyntheticRuntime` with `ScriptedAdapter` fails explicitly with
  `SyntheticError::Script` and persists zero SQLite mutations if any planned job
  lacks a scripted response.
- `ScriptedToolBroker` fails explicitly with
  `ToolBrokerError::MissingScriptedResponse` and records zero invocations if a
  requested tool is unscripted.

## Private-data redaction guarantee

`IsolationError`, `NetworkBlockReason`, `CredentialBlockReason`,
`IsolatedEnvSnapshot` (via manual `Debug`), `IsolationGuard`, and
`IsolationAuditEvent` carry only fixed reason codes, counts and sanitized
lowercase identifiers (`[a-z][a-z0-9._-]*[a-z0-9]` or single `[a-z]`, bounded
to 64 ASCII bytes, rejecting secret-shaped prefixes or fragments; invalid
strings become `<redacted>`). Raw URLs, query strings, headers, request bodies,
environment variable values, filesystem paths and file contents are never echoed
in `Display`, `Debug` or serialized audit summaries.

## Verification

Run the dedicated TDD verification suite:

```bash
cargo test --locked -p terminalq-qualification --test network_guard_tdd
```

The test suite verifies:

1. Permitted local application communication against a registered harness
   loopback listener succeeds while external IPs, DNS hostnames, disallowed
   schemes, embedded credentials, credential headers, spoofed `Host`/`Origin`
   headers and unregistered local loopback listeners fail closed with zero
   outbound TCP connections.
2. Ambient credential, live-mode, proxy and unlisted environment variables are
   blocked and stripped from subprocesses; live storage, real credential paths,
   parent traversal and symlink escapes fail closed without leaking file or
   secret contents.
3. Missing scripted responses in `IsolatedAdapterGateway`, `ScriptedAdapter`
   (`SyntheticRuntime`), and `ScriptedToolBroker` fail explicitly with zero live
   fallthrough and zero private-data leakage.
4. Full single-harness isolated qualification runs
   (`execute_isolated_qualification_run`) exercise the production stack under
   hostile ambient environment variables, match the canonical `T503` outcome
   while attesting post-run `live_store_absent` on the exact qualification
   harness, and produce identical canonical outcomes and SHA-256 digests across
   repeated clean runs.
