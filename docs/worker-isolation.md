# Container-Based Worker Isolation and Opaque Auth Brokering

TerminalQ executes brokered tool workers inside fail-closed OCI containers on
both macOS and Linux. A bare host subprocess is never used as a sandbox or as a
fallback when container isolation is unavailable.

This document describes the platform prerequisites, isolation guarantees,
opaque credential-brokering boundary and verification suite implemented in:

- `crates/terminalq-runtime/src/tools/worker_isolation.rs`
- `crates/terminalq-runtime/src/tools/container_backend.rs`
- `crates/terminalq-runtime/src/tools/worker_auth_broker.rs`

## Supported Platforms and Runtime Prerequisites

Container isolation is verified before any tool invocation executes.

### Linux

Install and start one of the supported OCI runtimes:

- **Docker Engine** (`docker` on `PATH` with an active daemon responding to
  `docker info --format '{{.ServerVersion}}'`), or
- **Podman** (`podman` on `PATH` with an active local or rootless runtime
  responding to `podman info --format '{{.Version.Version}}'`).

Default runtime preference order on Linux: `docker`, then `podman`.

### macOS

Install and start one of the supported OCI runtimes:

- **Apple `container` CLI** (`container` on `PATH` with its local runtime
  service healthy via `container --version` and `container system status`), or
- **Docker** (`docker` on `PATH` with an active Linux VM/daemon), or
- **Podman** (`podman` on `PATH` with an active Podman machine).

Default runtime preference order on macOS: `container` (Apple `container`),
then `docker`, then `podman`.

### Unsupported Platforms

Platforms other than macOS and Linux (or hosts where no supported runtime CLI
and daemon are reachable) fail closed with
`IsolationError::IsolationUnavailable` (`code = "isolation_unavailable"`).

## Required Enforcement Verification

Before accepting a runtime for tool execution, `ContainerWorkerBackend` probes
the host CLI (`<runtime> run --help` plus daemon readiness) to confirm support
for every mandatory isolation flag:

- `--read-only` (read-only root filesystem)
- `--network` (enforced with `--network=none` / `--network none`)
- `--cpus`, `--memory`, and `--pids-limit` (resource ceilings)

If any check fails, times out, or encounters a missing binary or unreachable
daemon:

1. Execution fails closed with `IsolationError::IsolationUnavailable`.
2. Every affected tool registered with `ToolAvailabilityTracker` is marked
   `ToolIsolationAvailability::Unavailable { reason }`.
3. No unisolated host subprocess is ever spawned.

## Per-Invocation Container Isolation Guarantees

Every invocation executed through `ContainerWorkerBackend` enforces:

- **Scoped ephemeral working directory:** Created atomically per invocation
  inside a host-private `0o700` parent sandbox directory (on Unix) with a nested
  `work/` directory mounted exclusively at `/work` (allowing container UID
  `65532:65532` access without exposing the directory to other host users),
  validated against mount-option delimiters (`,` and `:`), and recursively
  deleted on completion, timeout, cancellation, or failure.
- **Read-only root filesystem and restricted mounts:** `--read-only` is always
  set. Any extra bind mounts are lexically normalized and canonicalized
  (preventing `//etc/passwd`, macOS `/private/etc` or `/private/var/run`, and
  symlink escapes), deduplicated by normalized target, and must be strictly
  `MountAccess::ReadOnly`, never shadowing or nesting under `/work`, free of
  `..` and comma/colon option injection. Prohibited **host source** roots are
  `/`, `/etc`, `/private/etc`, `/proc`, `/sys`, `/dev`, `/root`, `/var/run`,
  `/private/var/run`, and `/run`, plus host credential/runtime socket paths
  (`.ssh`, `.aws`, `.gnupg`, `.kube`, `.docker`, `.env`, `*.pem`, `*.key`,
  `docker.sock`, `podman.sock`, `containerd.sock`, `crio.sock`); temporary host
  fixture directories under `/tmp` remain permitted as host sources subject to
  all validation rules. Prohibited **container mount destinations** additionally
  include `/tmp` (reserved for the bounded non-executable tmpfs) and `/work`.
- **Hardened Linux container privileges (Docker/Podman):** `--cap-drop=ALL`,
  `--security-opt=no-new-privileges:true`, `--init`, non-root `--user=65532:65532`,
  and a bounded non-executable `--tmpfs=/tmp:rw,noexec,nosuid,nodev,size=16m`.
- **Deny-by-default network egress:** `--network=none` (Docker/Podman) or
  `--network none` (Apple `container`) is always applied so containers have no
  direct outbound sockets.
- **Stripped environment:** The host CLI is spawned inside
  `tokio::task::spawn_blocking` via `std::process::Command::env_clear()` with
  only minimal host CLI discovery variables (`PATH`, `HOME`, `TMPDIR`,
  `XDG_RUNTIME_DIR`, `DOCKER_HOST`, `DOCKER_CONTEXT`, `CONTAINER_HOST`,
  `PODMAN_CONNECTIONS_CONF`, `CONTAINERS_CONF`). Inside the container, only
  explicit non-secret baseline variables (`TZ`, `LC_ALL`, `NO_COLOR`,
  `TERMINALQ_WORKDIR`, `TERMINALQ_CALL_ID`, `TERMINALQ_TOOL_ID`,
  `TERMINALQ_TOOL_VERSION`, `TERMINALQ_EXECUTION_MODE`) plus validated
  non-secret variables and opaque `TERMINALQ_AUTH_HANDLES` (`whd_*`) are set.
  Ambient API keys, tokens, proxies, and live-mode overrides are stripped.
- **Resource, wall-clock, cancellation and output limits:** CPU
  (`max_cpu_millis`), memory (`max_memory_mib`, with `--memory-swap` pinned to
  disable swap bypass on Docker/Podman), PIDs (`max_pids`), wall-clock timeout
  (`timeout_ms`), cooperative cancellation (`WorkerCancellationToken`), and
  combined stdout/stderr byte budgets (`max_output_bytes`) are strictly
  enforced.
- **Kill-on-limit and sanitized receipts:** The host CLI is placed in its own
  process group (`CommandExt::process_group(0)` on Unix). Exceeding the
  timeout, cancelling, or exceeding `max_output_bytes` immediately terminates
  the entire subprocess group (`SIGKILL` to `-pgid` and child) so surviving
  descendants cannot retain inherited pipe descriptors, joins and reclaims all
  stdio reader threads, triggers forced container teardown (`rm -f` /
  `delete --force`), truncates captured output to at most `max_output_bytes`,
  removes the ephemeral workdir, and preserves a redacted
  `WorkerExecutionReceipt` with zero raw stdout, raw stderr, host paths, or
  credentials. Because `--rm` removes containers immediately on exit, exit code
  `137` is classified as `MemoryLimitExceeded` as a heuristic (external
  `SIGKILL` also produces exit `137`).

## Opaque Worker Auth Brokering (`worker_auth_broker`)

Tools that depend on external services never receive raw credentials, OS
keychain access, or plaintext secret files inside the container:

1. The host control plane calls `WorkerAuthBroker::issue_scoped_handle` using
   the initiating principal's opaque `VaultRef` (`vlt_*`) backed by
   `CredentialBroker`.
2. `WorkerAuthBroker` verifies store health, principal ownership, revocation
   state, and scope intersection (`required_scopes ⊆ granted_scopes`), then
   mints a short-lived, call-bound opaque `WorkerAuthHandle` (`whd_*`) seeded
   directly from OS CSPRNG entropy (`/dev/urandom` on macOS/Linux; failing
   closed with `WorkerAuthError::EntropyUnavailable` if unavailable).
3. Only the opaque `whd_*` identifier is passed via `TERMINALQ_AUTH_HANDLES`
   and recorded in receipts. In `ContainerToolWorker`, host container isolation
   verification completes before handle issuance so cold runtime probes never
   consume the worker's auth lease TTL.
4. Authorized service calls are mediated exclusively on the host via the
   host-side Rust seam `WorkerAuthBroker::mediate_service_call` (containers run
   with `--network=none` and have no direct outbound sockets; a future
   container-to-host IPC bridge will call into this same host-side seam). It
   checks call binding, service ID, scope, expiry, revocation, and atomic
   single/bounded use counts before resolving `SecretValue` just-in-time for
   the injected `AuthorizedServiceTransport`.
5. As defense-in-depth, `json_contains_secret` scans serialized JSON keys and
   string values for exact case-sensitive UTF-8 occurrences of the secret value
   and fails closed with `WorkerAuthError::SecretLeakPrevented` if an upstream
   response echoes it (it does not attempt to decode transformed/encoded
   encodings).
6. `SecretValue` is zeroized on `Drop`, and `WorkerAuthHandleGuard` revokes
   all handles bound to the `tool_call_id` automatically when execution ends
   (revoking only the ephemeral worker handle while querying `CredentialBroker`
   live for the backing binding's current `VaultStatus`).

## Verification

Run the dedicated TDD verification suite:

```bash
cargo test --locked -p terminalq-runtime --test worker_isolation_tdd
```
