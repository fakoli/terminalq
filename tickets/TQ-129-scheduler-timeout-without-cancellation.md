# TQ-129: Runtime Hardening — `TurnScheduler` Timeout Cancellation, `os_keyring` Deadlock Timeout & `container_backend` Probe TTL

- **Severity:** `Medium`
- **Category:** `Bug` / `Security`
- **Status:** `Open`
- **Area:** `crates/terminalq-runtime`
- **Discovered By:** `Runtime, Tools & Isolation Auditor` (`9642a84e-9f34-46f0-93d8-1d7c91f153d5`)
- **Related:** PRD-03 runtime cancellation, worker isolation, credential broker

## 1. Bottom Line

Three related lifecycle/isolation hardening defects in `terminalq-runtime`:
1. **`TurnScheduler` drops timed-out futures without cancelling:** `tokio::time::timeout` drops the future without signaling a cancellation token, leaving detached `tokio::spawn` (`local_anvil.rs:696`) or `spawn_blocking` (`container_backend.rs:1305`) workers running after the run is marked `TimedOut`.
2. **`ProcessKeychainRunner::run` has no timeout while holding `CredentialBroker::op_gate`:** A hung macOS Keychain dialog or wedged Linux `secret-tool` D-Bus daemon blocks `child.wait_with_output()` indefinitely, deadlocking all `CredentialBroker` calls process-wide including `revoke_binding`.
3. **`ContainerWorkerBackend::probe_runtime` checks `run --help` substrings & caches forever:** Checking `help_text.contains("--network")` / `"--cpus"` / `"--memory"` / `"--pids-limit"` does not verify `--network=none` or actual cgroup delegation, and `verified_report` has no TTL to detect dropped daemon privileges.

## 2. Verified Evidence

- `crates/terminalq-runtime/src/scheduler.rs:1148-1170` (`tokio::time::timeout` with no cancel signal), `crates/terminalq-runtime/src/harness/local_anvil.rs:696`, `crates/terminalq-runtime/src/harness/mod.rs:540-565` (no `Drop` cancel), `crates/terminalq-runtime/src/tools/container_backend.rs:1305`.
- `crates/terminalq-runtime/src/os_keyring.rs:236-278` (`child.wait_with_output()` with no deadline) & `crates/terminalq-runtime/src/credential_broker.rs:389, 561, 597, 638, 677, 730` (`op_gate: Mutex<()>` held across synchronous calls; note also line `783-790`: single `store`/`resolve` resets `store_unavailable = false` across all bindings).
- `crates/terminalq-runtime/src/tools/container_backend.rs:850-870, 1244-1255` (`run --help` substring checks, indefinite cache).

## 3. Where to Adjust Code

- `crates/terminalq-runtime/src/scheduler.rs` -> timeout branch -> trigger an explicit cancellation token/handle before transitioning the run to `TimedOut`; consider cancel-on-drop safety in `crates/terminalq-runtime/src/harness/mod.rs`.
- `crates/terminalq-runtime/src/os_keyring.rs` -> `ProcessKeychainRunner::run` -> enforce a bounded deadline via `try_wait()` + `kill()`/`wait()` returning `StoreUnavailableReason::CommandTimedOut` (mirroring `ProcessContainerCommandRunner`).
- `crates/terminalq-runtime/src/tools/container_backend.rs` -> `probe_runtime` -> verify daemon capability fields (`info --format ...` for cgroup/memory/PID limits and explicit `--network=none` support) and add a bounded cache TTL (e.g., 5 minutes) to `verified_report`.

## 4. Acceptance Criteria & Verification

- [ ] Short-timeout `TurnScheduler` test verifies cancellation fires immediately and upstream socket/worker terminates.
- [ ] Hung-script test against `ProcessKeychainRunner` times out promptly, zeros buffers, and unblocks concurrent `revoke_binding`.
- [ ] Fake container runner reporting `MemoryLimit: false` / `PidsLimit: false` fails closed; advancing past TTL re-runs `probe_runtime`.
