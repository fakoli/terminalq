# TQ-120: Predictable `/tmp/terminalq-workers` Root Ignores `set_permissions` Errors & Skips Symlink/Ownership Checks

- **Severity:** `High`
- **Category:** `Security`
- **Status:** `Open`
- **Area:** `crates/terminalq-runtime`
- **Discovered By:** `Runtime, Tools & Isolation Auditor` (`9642a84e-9f34-46f0-93d8-1d7c91f153d5`)
- **Related:** PRD-03 isolated tool workers (`docs/worker-isolation.md`)

## 1. Bottom Line

`ContainerWorkerBackendConfig::for_platform` defaults `workdir_root` to the predictable shared path `/tmp/terminalq-workers`. `EphemeralWorkdir::create` validates only lexical path characters (no `symlink_metadata`, symlink rejection, or owner-UID verification), runs `create_dir_all`, and silently discards `set_permissions(..., 0o700)` errors with `let _ =`. On multi-user Unix hosts, a pre-created symlink or world-accessible directory bypasses host-side isolation before the container launches.

## 2. Verified Evidence

- `crates/terminalq-runtime/src/tools/container_backend.rs:696`:
  ```rust
  workdir_root: std::env::temp_dir().join("terminalq-workers"),
  ```
- `crates/terminalq-runtime/src/tools/container_backend.rs:571-618`:
  ```rust
  validate_workdir_mount_safe(root)?;
  std::fs::create_dir_all(root).map_err(|_| IsolationUnavailableReason::EphemeralWorkdirFailed)?;
  #[cfg(unix)]
  {
      use std::os::unix::fs::PermissionsExt;
      let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700));
  }
  ```
- `crates/terminalq-runtime/src/tools/container_backend.rs:644-662` (`validate_workdir_mount_safe`) performs lexical checks only.
- `parent` is created with default umask before tightening to `0o700`, and child `work` is `chmod 0o777`.

## 3. Root Cause & Impact

Shared `/tmp` staging without `O_NOFOLLOW` / `symlink_metadata` / owner UID checks and error propagation allows symlink redirection or permission weakening on multi-user systems.

## 4. Where to Adjust Code

- `crates/terminalq-runtime/src/tools/container_backend.rs` -> `ContainerWorkerBackendConfig::for_platform` -> prefer a private user-owned runtime directory (e.g., `$XDG_RUNTIME_DIR/terminalq-workers` or app-private data dir) instead of shared `/tmp/terminalq-workers`.
- `crates/terminalq-runtime/src/tools/container_backend.rs` -> `EphemeralWorkdir::create` -> inspect `symlink_metadata(root)` to reject symlinks and foreign-UID directories, propagate `set_permissions` errors, and use `std::os::unix::fs::DirBuilderExt::mode(0o700)` for atomic creation without a umask race window.

## 5. Acceptance Criteria & Verification

- [ ] Test pre-creating a symlink at `workdir_root` and a `0o777` non-symlink dir: assert `EphemeralWorkdir::create` fails closed with `IsolationUnavailableReason::EphemeralWorkdirFailed`.
- [ ] Normal creation produces non-symlink `0o700` `root` and `parent` directories.
