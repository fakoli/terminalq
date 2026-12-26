//! Fail-closed OCI container worker backend for macOS and Linux
//! (`docker`, `podman`, or Apple `container`) executed via
//! `std::process::Command` inside `tokio::task::spawn_blocking` with
//! `env_clear()`, scoped ephemeral working directories, read-only root
//! filesystems, `--network=none`, enforced CPU/memory/PID/timeout/output
//! limits, kill-on-timeout/cancellation, and zero host-subprocess fallback
//! (R010, D006, D010).

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::BuildHasher;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, mpsc};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;
use terminalq_domain::approval::CanonicalArgsDigest;
use terminalq_domain::bot::ToolVersion;

use crate::credential_broker::VaultRef;
use crate::tools::authority::EffectiveAuthority;
use crate::tools::broker::ToolWorkerDispatcher;
use crate::tools::evidence::{
    CacheStatus, CalculationId, CalculationLineage, ConfidenceInfo, EvidenceEnvelope, EvidenceId,
    EvidenceVisibility, SourceReference, ToolCallId,
};
use crate::tools::manifest::{
    ToolManifest, ToolManifestKey, contains_personal_path_or_userinfo, validate_json_against_schema,
};
use crate::tools::readonly::{ToolExecutionError, ToolInvocationRequest, ToolProviderError};
use crate::tools::worker_auth_broker::{
    DEFAULT_WORKER_AUTH_TTL_MS, MAX_WORKER_AUTH_TTL_MS, WorkerAuthBroker, WorkerAuthHandle,
    WorkerAuthHandleGuard, WorkerAuthLeaseRequest,
};
use crate::tools::worker_isolation::{
    CONTAINER_WORKDIR_PATH, ContainerRuntimeKind, HostPlatform, IsolationCapabilityReport,
    IsolationError, IsolationUnavailableReason, ResourceLimitKind, ToolAvailabilityTracker,
    ToolIsolationAvailability, WORKER_AUTH_HANDLES_ENV_VAR, WorkerBoxFuture,
    WorkerCancellationToken, WorkerExecutionOutput, WorkerExecutionReceipt, WorkerExecutionSpec,
    WorkerExecutor, WorkerTerminationReason,
};

/// Allowlisted host environment variables forwarded strictly to the host
/// container runtime CLI (never passed into the container itself).
///
/// Ambient API keys, tokens, secrets, proxies and live-mode overrides are
/// unconditionally stripped via `Command::env_clear()`.
pub const ALLOWED_CONTAINER_CLI_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "XDG_RUNTIME_DIR",
    "DOCKER_HOST",
    "DOCKER_CONTEXT",
    "CONTAINER_HOST",
    "PODMAN_CONNECTIONS_CONF",
    "CONTAINERS_CONF",
];

/// Default wall-clock timeout for container runtime verification probes (5s).
pub const DEFAULT_PROBE_TIMEOUT_MS: u64 = 5_000;

/// Default wall-clock timeout for forced container cleanup on kill (3s).
pub const DEFAULT_CLEANUP_TIMEOUT_MS: u64 = 3_000;

/// Maximum internal stderr bytes retained strictly for local exit-code/probe
/// classification (never emitted in receipts or error diagnostics).
const MAX_INTERNAL_STDERR_TAIL_BYTES: usize = 4_096;

/// Bounded output size cap used for container runtime verification probes.
const PROBE_MAX_OUTPUT_BYTES: usize = 65_536;

/// Bounded preparation margin added on top of `manifest.resource_limits().timeout_ms`
/// when minting per-call worker auth handles so launch overhead does not starve
/// a valid long-running worker near its execution deadline.
const AUTH_LEASE_LAUNCH_MARGIN_MS: u64 = 5_000;

/// Bounded drain window after a child exits cleanly before assuming an orphaned
/// descendant retained stdout/stderr pipe FDs and terminating the process group.
const POST_EXIT_PIPE_GRACE_WINDOW: Duration = Duration::from_millis(250);

/// Non-root unprivileged UID:GID used inside Docker/Podman worker containers.
const CONTAINER_NON_ROOT_USER: &str = "65532:65532";

/// Monotonic sequence counter ensuring unique container names and ephemeral
/// workdir paths across concurrent invocations.
static INVOCATION_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Filters an environment iterator down to non-empty allowlisted host container
/// CLI discovery variables.
pub fn filter_container_cli_env<I, K, V>(vars: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut env = BTreeMap::new();
    for (key, value) in vars {
        let key_str = key.as_ref();
        let val_str = value.as_ref();
        if !val_str.is_empty() && ALLOWED_CONTAINER_CLI_ENV_VARS.contains(&key_str) {
            env.insert(key_str.to_owned(), val_str.to_owned());
        }
    }
    env
}

/// Collects only the safe allowlisted host container CLI environment variables
/// from the current host process environment.
pub fn sanitized_container_cli_env() -> BTreeMap<String, String> {
    filter_container_cli_env(std::env::vars())
}

/// Sanitized host container CLI invocation specification passed to
/// [`ContainerCommandRunner`].
///
/// `Debug` intentionally redacts `host_cli_env` values, `current_dir`, and
/// `stdin_payload` bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct ContainerCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub host_cli_env: BTreeMap<String, String>,
    pub current_dir: Option<PathBuf>,
    pub stdin_payload: Option<Vec<u8>>,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
}

impl fmt::Debug for ContainerCommandSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContainerCommandSpec")
            .field("program", &self.program)
            .field("args", &self.args)
            .field(
                "host_cli_env_keys",
                &self.host_cli_env.keys().collect::<Vec<_>>(),
            )
            .field(
                "current_dir",
                &self.current_dir.as_ref().map(|_| "[REDACTED_WORKDIR]"),
            )
            .field(
                "stdin_bytes",
                &self.stdin_payload.as_ref().map_or(0, Vec::len),
            )
            .field("timeout_ms", &self.timeout_ms)
            .field("max_output_bytes", &self.max_output_bytes)
            .finish()
    }
}

/// Bounded process execution outcome returned by [`ContainerCommandRunner`].
///
/// `Debug` intentionally omits raw `stdout` and `stderr_tail` contents.
#[derive(Clone, PartialEq, Eq)]
pub struct ContainerProcessOutcome {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stdout_bytes_captured: usize,
    pub stderr_bytes_captured: usize,
    pub stderr_tail: Vec<u8>,
    pub output_truncated: bool,
    pub timed_out: bool,
    pub cancelled: bool,
    pub elapsed_ms: u64,
}

impl fmt::Debug for ContainerProcessOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContainerProcessOutcome")
            .field("exit_code", &self.exit_code)
            .field("stdout_bytes_captured", &self.stdout_bytes_captured)
            .field("stderr_bytes_captured", &self.stderr_bytes_captured)
            .field("output_truncated", &self.output_truncated)
            .field("timed_out", &self.timed_out)
            .field("cancelled", &self.cancelled)
            .field("elapsed_ms", &self.elapsed_ms)
            .finish()
    }
}

/// Transport error raised when spawning the host container CLI fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerSpawnError {
    NotFound,
    PermissionDenied,
    Io,
}

/// Abstraction over host OCI container CLI process execution enabling
/// deterministic cross-platform tests alongside real process confinement.
pub trait ContainerCommandRunner: Send + Sync {
    fn run(
        &self,
        spec: &ContainerCommandSpec,
        cancel: &WorkerCancellationToken,
    ) -> Result<ContainerProcessOutcome, ContainerSpawnError>;
}

/// Production [`ContainerCommandRunner`] invoking `std::process::Command` with
/// `.env_clear()`, allowlisted CLI env vars, streaming bounded stdout/stderr
/// readers, and kill-on-timeout/cancellation/output-limit enforcement.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessContainerCommandRunner;

impl ContainerCommandRunner for ProcessContainerCommandRunner {
    fn run(
        &self,
        spec: &ContainerCommandSpec,
        cancel: &WorkerCancellationToken,
    ) -> Result<ContainerProcessOutcome, ContainerSpawnError> {
        let started = Instant::now();
        if cancel.is_cancelled() {
            return Ok(ContainerProcessOutcome {
                exit_code: None,
                stdout: Vec::new(),
                stdout_bytes_captured: 0,
                stderr_bytes_captured: 0,
                stderr_tail: Vec::new(),
                output_truncated: false,
                timed_out: false,
                cancelled: true,
                elapsed_ms: 0,
            });
        }

        let mut command = Command::new(&spec.program);
        command
            .args(&spec.args)
            .env_clear()
            .envs(&spec.host_cli_env)
            .stdin(if spec.stdin_payload.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = &spec.current_dir {
            command.current_dir(dir);
        }
        // Isolate the spawned host CLI into its own process group (safe Rust
        // `CommandExt::process_group(0)`) so forced termination can kill both
        // the CLI and any descendants holding inherited pipe descriptors.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
        }

        let mut child = command.spawn().map_err(map_spawn_io_error)?;
        let child_pid = child.id();
        let stdin_handle = child.stdin.take();
        let stdout_handle = child.stdout.take();
        let stderr_handle = child.stderr.take();

        let max_output_bytes = spec.max_output_bytes;
        let output_exceeded = Arc::new(AtomicBool::new(false));
        let total_captured = Arc::new(AtomicUsize::new(0));
        let shared_stdout = Arc::new(Mutex::new(Vec::<u8>::new()));
        let shared_stderr_bytes = Arc::new(AtomicUsize::new(0));
        let shared_stderr_tail = Arc::new(Mutex::new(Vec::<u8>::new()));
        let deadline = started + Duration::from_millis(spec.timeout_ms.max(1));

        let (stdin_tx, stdin_rx) = mpsc::channel();
        let stdin_join = if let Some(payload) = spec.stdin_payload.clone() {
            Some(std::thread::spawn(move || {
                if let Some(mut stdin) = stdin_handle {
                    let _ = stdin.write_all(&payload);
                    let _ = stdin.flush();
                }
                let _ = stdin_tx.send(());
            }))
        } else {
            drop(stdin_handle);
            let _ = stdin_tx.send(());
            None
        };

        let (stdout_tx, stdout_rx) = mpsc::channel();
        let stdout_join = {
            let stdout_exceeded = Arc::clone(&output_exceeded);
            let stdout_total = Arc::clone(&total_captured);
            let stdout_buf = Arc::clone(&shared_stdout);
            std::thread::spawn(move || {
                if let Some(mut reader) = stdout_handle {
                    let mut chunk = [0u8; 4_096];
                    loop {
                        match reader.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(n) => {
                                let allowed = reserve_output_budget(
                                    &stdout_total,
                                    max_output_bytes,
                                    n,
                                    &stdout_exceeded,
                                );
                                if allowed > 0 {
                                    if let Ok(mut buf) = stdout_buf.lock() {
                                        buf.extend_from_slice(&chunk[..allowed]);
                                    }
                                }
                                if allowed < n {
                                    break;
                                }
                            }
                            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        }
                    }
                }
                let _ = stdout_tx.send(());
            })
        };

        let (stderr_tx, stderr_rx) = mpsc::channel();
        let stderr_join = {
            let stderr_exceeded = Arc::clone(&output_exceeded);
            let stderr_total = Arc::clone(&total_captured);
            let stderr_count = Arc::clone(&shared_stderr_bytes);
            let stderr_tail_buf = Arc::clone(&shared_stderr_tail);
            std::thread::spawn(move || {
                if let Some(mut reader) = stderr_handle {
                    let mut chunk = [0u8; 4_096];
                    loop {
                        match reader.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(n) => {
                                let allowed = reserve_output_budget(
                                    &stderr_total,
                                    max_output_bytes,
                                    n,
                                    &stderr_exceeded,
                                );
                                if allowed > 0 {
                                    stderr_count.fetch_add(allowed, Ordering::AcqRel);
                                    if let Ok(mut tail) = stderr_tail_buf.lock() {
                                        append_bounded_tail(
                                            &mut tail,
                                            &chunk[..allowed],
                                            MAX_INTERNAL_STDERR_TAIL_BYTES,
                                        );
                                    }
                                }
                                if allowed < n {
                                    break;
                                }
                            }
                            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        }
                    }
                }
                let _ = stderr_tx.send(());
            })
        };

        let mut exit_code = None;
        let mut timed_out = false;
        let mut cancelled = false;
        let mut forced_termination = false;

        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_code = status.code();
                    break;
                }
                Ok(None) => {}
                Err(_) => {
                    forced_termination = true;
                    terminate_process_group_and_child(child_pid, &mut child);
                    break;
                }
            }

            if cancel.is_cancelled() {
                cancelled = true;
                forced_termination = true;
                terminate_process_group_and_child(child_pid, &mut child);
                break;
            }

            if output_exceeded.load(Ordering::Acquire) {
                forced_termination = true;
                terminate_process_group_and_child(child_pid, &mut child);
                break;
            }

            let now = Instant::now();
            if now >= deadline {
                timed_out = true;
                forced_termination = true;
                terminate_process_group_and_child(child_pid, &mut child);
                break;
            }

            let remaining = deadline.saturating_duration_since(now);
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }

        // Wait for stdio threads to finish; if the child exited normally while
        // an orphaned descendant still retained pipe descriptors past the
        // grace window, terminate the process group so EOF arrives and every
        // thread is reclaimed cleanly with zero leaked threads or FDs.
        if !forced_termination {
            let grace_deadline = Instant::now() + POST_EXIT_PIPE_GRACE_WINDOW;
            let stdout_done = stdout_rx
                .recv_timeout(grace_deadline.saturating_duration_since(Instant::now()))
                .is_ok();
            let stderr_done = stderr_rx
                .recv_timeout(grace_deadline.saturating_duration_since(Instant::now()))
                .is_ok();
            let stdin_done = stdin_rx
                .recv_timeout(grace_deadline.saturating_duration_since(Instant::now()))
                .is_ok();
            if !(stdout_done && stderr_done && stdin_done) {
                kill_process_group(child_pid);
            }
        }

        // Join all stdio threads so zero host threads or pipe FDs leak across
        // repeated timeouts, cancellations, or output-limit terminations.
        if let Some(handle) = stdin_join {
            let _ = handle.join();
        }
        let _ = stdout_join.join();
        let _ = stderr_join.join();

        let mut stdout = shared_stdout
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        if stdout.len() > max_output_bytes {
            stdout.truncate(max_output_bytes);
        }
        let stderr_bytes = shared_stderr_bytes
            .load(Ordering::Acquire)
            .min(max_output_bytes.saturating_sub(stdout.len()));
        let stderr_tail = shared_stderr_tail
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();

        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let stdout_bytes_captured = stdout.len();
        let output_truncated = output_exceeded.load(Ordering::Acquire);

        Ok(ContainerProcessOutcome {
            exit_code,
            stdout,
            stdout_bytes_captured,
            stderr_bytes_captured: stderr_bytes,
            stderr_tail,
            output_truncated,
            timed_out,
            cancelled,
            elapsed_ms,
        })
    }
}

fn reserve_output_budget(
    total: &AtomicUsize,
    max_bytes: usize,
    requested: usize,
    exceeded_flag: &AtomicBool,
) -> usize {
    let mut current = total.load(Ordering::Acquire);
    loop {
        if current >= max_bytes {
            exceeded_flag.store(true, Ordering::Release);
            return 0;
        }
        let remaining = max_bytes - current;
        let grant = requested.min(remaining);
        let next = current + grant;
        match total.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {
                if grant < requested {
                    exceeded_flag.store(true, Ordering::Release);
                }
                return grant;
            }
            Err(observed) => current = observed,
        }
    }
}

fn append_bounded_tail(tail: &mut Vec<u8>, chunk: &[u8], limit: usize) {
    if limit == 0 || chunk.is_empty() {
        return;
    }
    if chunk.len() >= limit {
        tail.clear();
        tail.extend_from_slice(&chunk[chunk.len() - limit..]);
        return;
    }
    let overflow = (tail.len() + chunk.len()).saturating_sub(limit);
    if overflow > 0 {
        tail.drain(..overflow);
    }
    tail.extend_from_slice(chunk);
}

fn map_spawn_io_error(err: io::Error) -> ContainerSpawnError {
    match err.kind() {
        io::ErrorKind::NotFound => ContainerSpawnError::NotFound,
        io::ErrorKind::PermissionDenied => ContainerSpawnError::PermissionDenied,
        _ => ContainerSpawnError::Io,
    }
}

fn terminate_process_group_and_child(child_pid: u32, child: &mut std::process::Child) {
    kill_process_group(child_pid);
    let _ = child.kill();
    let _ = child.wait();
}

/// Sends `SIGKILL` to the entire Unix process group `-child_pid` (created via
/// `CommandExt::process_group(0)`) in safe Rust so surviving descendants cannot
/// retain inherited stdout/stderr pipe descriptors.
fn kill_process_group(child_pid: u32) {
    #[cfg(unix)]
    {
        if child_pid == 0 {
            return;
        }
        let pgid_arg = format!("-{child_pid}");
        for kill_bin in ["/bin/kill", "/usr/bin/kill", "kill"] {
            match Command::new(kill_bin)
                .args(["-KILL", &pgid_arg])
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                Ok(_) => break,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => break,
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = child_pid;
    }
}

/// RAII guard owning a freshly created, invocation-scoped ephemeral working
/// directory removed automatically on `Drop`.
///
/// Enforces private `0o700` operator-owned custody on both the worker root
/// directory and each invocation parent directory (refusing symlinks, foreign
/// UID ownership, and group/world permission bits fail-closed), while creating
/// a nested `work/` child directory (`0o777` inside the `0o700` parent on Unix)
/// so other host users cannot traverse into the sandbox while the unprivileged
/// container UID (`65532:65532`) can still read/write `/work` without root `chown`.
struct EphemeralWorkdir {
    parent_path: PathBuf,
    work_path: PathBuf,
}

#[derive(Debug, Clone)]
struct VerifiedWorkdirRoot {
    canonical_root: PathBuf,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    expected_uid: u32,
}

#[cfg(unix)]
fn current_effective_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;

    // On Linux, `/proc/self` metadata exposes the process effective UID directly
    // without spawning a subprocess or using unsafe code.
    if let Ok(meta) = std::fs::metadata("/proc/self") {
        return Some(meta.uid());
    }

    static CACHED_UID: OnceLock<Option<u32>> = OnceLock::new();
    *CACHED_UID.get_or_init(|| {
        for id_bin in ["/usr/bin/id", "/bin/id"] {
            let output = match Command::new(id_bin)
                .arg("-u")
                .env_clear()
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
            {
                Ok(out) if out.status.success() => out,
                _ => continue,
            };
            if let Ok(text) = std::str::from_utf8(&output.stdout) {
                if let Ok(uid) = text.trim().parse::<u32>() {
                    return Some(uid);
                }
            }
        }
        None
    })
}

#[cfg(unix)]
fn verify_unix_dir_custody_values(
    is_symlink: bool,
    is_dir: bool,
    owner_uid: u32,
    expected_uid: u32,
    mode: u32,
) -> Result<(), IsolationUnavailableReason> {
    if is_symlink || !is_dir {
        return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
    }
    if owner_uid != expected_uid {
        return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
    }
    // Reject any group/world permissions (e.g. 0o777, 0o755, 0o750) and setuid/setgid bits.
    if (mode & 0o777) != 0o700 || (mode & 0o6000) != 0 {
        return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
    }
    Ok(())
}

#[cfg(unix)]
fn verify_unix_dir_custody(
    meta: &std::fs::Metadata,
    expected_uid: u32,
) -> Result<(), IsolationUnavailableReason> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    verify_unix_dir_custody_values(
        meta.file_type().is_symlink(),
        meta.is_dir(),
        meta.uid(),
        expected_uid,
        meta.permissions().mode(),
    )
}

#[cfg(unix)]
fn verify_unix_ancestor_custody_values(
    is_dir: bool,
    owner_uid: u32,
    expected_uid: u32,
    mode: u32,
) -> Result<(), IsolationUnavailableReason> {
    if !is_dir {
        return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
    }
    let no_group_or_world_write = (mode & 0o022) == 0;
    if owner_uid == expected_uid && no_group_or_world_write {
        return Ok(());
    }
    let sticky = (mode & 0o1000) != 0;
    if owner_uid == 0 && (no_group_or_world_write || sticky) {
        return Ok(());
    }
    Err(IsolationUnavailableReason::EphemeralWorkdirFailed)
}

#[cfg(unix)]
fn verify_unix_ancestor_custody(
    meta: &std::fs::Metadata,
    expected_uid: u32,
) -> Result<(), IsolationUnavailableReason> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    verify_unix_ancestor_custody_values(
        meta.is_dir(),
        meta.uid(),
        expected_uid,
        meta.permissions().mode(),
    )
}

fn is_shared_os_temp_root(path: &Path) -> bool {
    if path == std::env::temp_dir() {
        return true;
    }
    #[cfg(unix)]
    {
        if matches!(
            path.to_str(),
            Some("/tmp" | "/var/tmp" | "/private/tmp" | "/private/var/tmp")
        ) {
            return true;
        }
    }
    false
}

fn is_allowed_os_symlink_ancestor(path: &Path) -> bool {
    if path == std::env::temp_dir() {
        return true;
    }
    #[cfg(unix)]
    {
        if matches!(path.to_str(), Some("/tmp" | "/var" | "/var/tmp")) {
            return true;
        }
    }
    false
}

fn validate_workdir_root_path(root: &Path) -> Result<(), IsolationUnavailableReason> {
    validate_workdir_mount_safe(root)?;
    if is_shared_os_temp_root(root) {
        return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
    }
    Ok(())
}

fn default_private_workdir_root() -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let uid_opt = current_effective_uid();
        let leaf = match uid_opt {
            Some(uid) => format!("terminalq-workers-uid-{uid}"),
            None => format!("terminalq-workers-pid-{}", std::process::id()),
        };

        if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
            let xdg_path = PathBuf::from(xdg);
            if !xdg_path.as_os_str().is_empty() && validate_workdir_mount_safe(&xdg_path).is_ok() {
                if let Ok(meta) = std::fs::symlink_metadata(&xdg_path) {
                    let owner_ok = match uid_opt {
                        Some(uid) => meta.uid() == uid,
                        None => false,
                    };
                    if !meta.file_type().is_symlink()
                        && meta.is_dir()
                        && owner_ok
                        && (meta.permissions().mode() & 0o077) == 0
                    {
                        let candidate = xdg_path.join(&leaf);
                        if validate_workdir_root_path(&candidate).is_ok() {
                            return candidate;
                        }
                    }
                }
            }
        }

        std::env::temp_dir().join(leaf)
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join(format!("terminalq-workers-pid-{}", std::process::id()))
    }
}

/// Read-only preflight check run before probing or launching any container-runtime
/// subprocess so symlinked, foreign-owned, or permissive worker roots (and any
/// symlinked or unsafe existing ancestor directory up to `/`) fail closed
/// immediately without touching pre-existing directories.
///
/// On Linux, effective UID discovery reads `/proc/self` without spawning any
/// process; on non-`/proc` Unix hosts, UID discovery falls back to `/usr/bin/id -u`
/// once (cached for process lifetime).
fn preflight_workdir_root(root: &Path) -> Result<(), IsolationUnavailableReason> {
    validate_workdir_root_path(root)?;

    let existing_root_meta = match std::fs::symlink_metadata(root) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
            }
            Some(meta)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return Err(IsolationUnavailableReason::EphemeralWorkdirFailed),
    };

    #[cfg(unix)]
    let expected_uid =
        current_effective_uid().ok_or(IsolationUnavailableReason::EphemeralWorkdirFailed)?;

    if let Some(meta) = existing_root_meta {
        #[cfg(unix)]
        verify_unix_dir_custody(&meta, expected_uid)?;
        #[cfg(not(unix))]
        let _ = meta;
    }

    // Walk EVERY existing ancestor up to `/` for BOTH existing and non-existing
    // roots, refusing intermediate symlinks (except OS-level `/tmp` or `/var`)
    // and rejecting foreign-owned or group/world-writable non-sticky ancestors.
    let mut found_existing_ancestor = false;
    let mut cursor = root.parent();
    while let Some(ancestor) = cursor {
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                found_existing_ancestor = true;
                let dir_meta = if meta.file_type().is_symlink() {
                    if !is_allowed_os_symlink_ancestor(ancestor) {
                        return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
                    }
                    std::fs::metadata(ancestor)
                        .map_err(|_| IsolationUnavailableReason::EphemeralWorkdirFailed)?
                } else {
                    meta
                };
                if !dir_meta.is_dir() {
                    return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
                }
                #[cfg(unix)]
                verify_unix_ancestor_custody(&dir_meta, expected_uid)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(IsolationUnavailableReason::EphemeralWorkdirFailed),
        }
        cursor = ancestor.parent();
    }

    if !found_existing_ancestor {
        return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
    }

    Ok(())
}

fn create_private_dir_atomic(
    path: &Path,
    #[cfg(unix)] expected_uid: u32,
) -> Result<(), IsolationUnavailableReason> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        let created = match builder.create(path) {
            Ok(()) => true,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => false,
            Err(_) => return Err(IsolationUnavailableReason::EphemeralWorkdirFailed),
        };
        let meta = std::fs::symlink_metadata(path)
            .map_err(|_| IsolationUnavailableReason::EphemeralWorkdirFailed)?;
        if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != expected_uid {
            return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
        }
        if created && (meta.permissions().mode() & 0o777) != 0o700 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                .map_err(|_| IsolationUnavailableReason::EphemeralWorkdirFailed)?;
            let post_meta = std::fs::symlink_metadata(path)
                .map_err(|_| IsolationUnavailableReason::EphemeralWorkdirFailed)?;
            return verify_unix_dir_custody(&post_meta, expected_uid);
        }
        verify_unix_dir_custody(&meta, expected_uid)
    }
    #[cfg(not(unix))]
    {
        match std::fs::create_dir(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                let meta = std::fs::symlink_metadata(path)
                    .map_err(|_| IsolationUnavailableReason::EphemeralWorkdirFailed)?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
                }
                Ok(())
            }
            Err(_) => Err(IsolationUnavailableReason::EphemeralWorkdirFailed),
        }
    }
}

fn ensure_private_workdir_root(
    root: &Path,
) -> Result<VerifiedWorkdirRoot, IsolationUnavailableReason> {
    preflight_workdir_root(root)?;

    #[cfg(unix)]
    let expected_uid =
        current_effective_uid().ok_or(IsolationUnavailableReason::EphemeralWorkdirFailed)?;

    match std::fs::symlink_metadata(root) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            // Collect only the non-existent suffix so we NEVER chmod pre-existing
            // parent directories such as `/tmp`.
            let mut missing: Vec<PathBuf> = Vec::new();
            let mut cursor = Some(root);
            while let Some(path) = cursor {
                match std::fs::symlink_metadata(path) {
                    Ok(_) => break,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        missing.push(path.to_path_buf());
                        cursor = path.parent();
                    }
                    Err(_) => return Err(IsolationUnavailableReason::EphemeralWorkdirFailed),
                }
            }
            for dir in missing.iter().rev() {
                #[cfg(unix)]
                create_private_dir_atomic(dir, expected_uid)?;
                #[cfg(not(unix))]
                create_private_dir_atomic(dir)?;
            }
        }
        Err(_) => return Err(IsolationUnavailableReason::EphemeralWorkdirFailed),
    }

    let root_meta = std::fs::symlink_metadata(root)
        .map_err(|_| IsolationUnavailableReason::EphemeralWorkdirFailed)?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
    }
    #[cfg(unix)]
    verify_unix_dir_custody(&root_meta, expected_uid)?;

    let canonical_root = std::fs::canonicalize(root)
        .map_err(|_| IsolationUnavailableReason::EphemeralWorkdirFailed)?;
    validate_workdir_root_path(&canonical_root)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(VerifiedWorkdirRoot {
            canonical_root,
            dev: root_meta.dev(),
            ino: root_meta.ino(),
            expected_uid,
        })
    }
    #[cfg(not(unix))]
    {
        Ok(VerifiedWorkdirRoot { canonical_root })
    }
}

impl EphemeralWorkdir {
    fn create(root: &Path, call_id: &ToolCallId) -> Result<Self, IsolationUnavailableReason> {
        let verified_root = ensure_private_workdir_root(root)?;

        let safe_prefix: String = call_id
            .as_str()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(24)
            .collect();
        let pid = std::process::id();

        for _ in 0..8 {
            let seq = INVOCATION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let parent = root.join(format!("tq-sandbox-{safe_prefix}-{pid}-{seq}"));

            let create_parent_res = {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    let mut builder = std::fs::DirBuilder::new();
                    builder.mode(0o700).create(&parent)
                }
                #[cfg(not(unix))]
                {
                    std::fs::create_dir(&parent)
                }
            };

            match create_parent_res {
                Ok(()) => {
                    // Re-verify root custody and identity (dev/ino) to catch TOCTOU swaps.
                    let post_root_meta = std::fs::symlink_metadata(root).map_err(|_| {
                        let _ = std::fs::remove_dir_all(&parent);
                        IsolationUnavailableReason::EphemeralWorkdirFailed
                    })?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::{MetadataExt, PermissionsExt};
                        if verify_unix_dir_custody(&post_root_meta, verified_root.expected_uid)
                            .is_err()
                            || post_root_meta.dev() != verified_root.dev
                            || post_root_meta.ino() != verified_root.ino
                        {
                            let _ = std::fs::remove_dir_all(&parent);
                            return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
                        }
                        let parent_meta = std::fs::symlink_metadata(&parent).map_err(|_| {
                            let _ = std::fs::remove_dir_all(&parent);
                            IsolationUnavailableReason::EphemeralWorkdirFailed
                        })?;
                        if parent_meta.file_type().is_symlink()
                            || !parent_meta.is_dir()
                            || parent_meta.uid() != verified_root.expected_uid
                        {
                            let _ = std::fs::remove_dir_all(&parent);
                            return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
                        }
                        if (parent_meta.permissions().mode() & 0o777) != 0o700 {
                            if std::fs::set_permissions(
                                &parent,
                                std::fs::Permissions::from_mode(0o700),
                            )
                            .is_err()
                            {
                                let _ = std::fs::remove_dir_all(&parent);
                                return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
                            }
                            let rechecked_parent_meta = std::fs::symlink_metadata(&parent)
                                .map_err(|_| {
                                    let _ = std::fs::remove_dir_all(&parent);
                                    IsolationUnavailableReason::EphemeralWorkdirFailed
                                })?;
                            if verify_unix_dir_custody(
                                &rechecked_parent_meta,
                                verified_root.expected_uid,
                            )
                            .is_err()
                            {
                                let _ = std::fs::remove_dir_all(&parent);
                                return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
                            }
                        } else if verify_unix_dir_custody(&parent_meta, verified_root.expected_uid)
                            .is_err()
                        {
                            let _ = std::fs::remove_dir_all(&parent);
                            return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
                        }
                    }

                    let work = parent.join("work");
                    let create_work_res = {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::DirBuilderExt;
                            let mut builder = std::fs::DirBuilder::new();
                            builder.mode(0o777).create(&work)
                        }
                        #[cfg(not(unix))]
                        {
                            std::fs::create_dir(&work)
                        }
                    };
                    if create_work_res.is_err() {
                        let _ = std::fs::remove_dir_all(&parent);
                        return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
                    }
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::{MetadataExt, PermissionsExt};
                        let work_meta = std::fs::symlink_metadata(&work).map_err(|_| {
                            let _ = std::fs::remove_dir_all(&parent);
                            IsolationUnavailableReason::EphemeralWorkdirFailed
                        })?;
                        if work_meta.file_type().is_symlink()
                            || !work_meta.is_dir()
                            || work_meta.uid() != verified_root.expected_uid
                        {
                            let _ = std::fs::remove_dir_all(&parent);
                            return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
                        }
                        if (work_meta.permissions().mode() & 0o777) != 0o777 {
                            if std::fs::set_permissions(
                                &work,
                                std::fs::Permissions::from_mode(0o777),
                            )
                            .is_err()
                            {
                                let _ = std::fs::remove_dir_all(&parent);
                                return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
                            }
                            let post_work_meta =
                                std::fs::symlink_metadata(&work).map_err(|_| {
                                    let _ = std::fs::remove_dir_all(&parent);
                                    IsolationUnavailableReason::EphemeralWorkdirFailed
                                })?;
                            if post_work_meta.file_type().is_symlink()
                                || !post_work_meta.is_dir()
                                || post_work_meta.uid() != verified_root.expected_uid
                            {
                                let _ = std::fs::remove_dir_all(&parent);
                                return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
                            }
                        }
                    }

                    let canonical_parent = std::fs::canonicalize(&parent).map_err(|_| {
                        let _ = std::fs::remove_dir_all(&parent);
                        IsolationUnavailableReason::EphemeralWorkdirFailed
                    })?;
                    let canonical_work = std::fs::canonicalize(&work).map_err(|_| {
                        let _ = std::fs::remove_dir_all(&parent);
                        IsolationUnavailableReason::EphemeralWorkdirFailed
                    })?;
                    if canonical_parent.parent() != Some(verified_root.canonical_root.as_path())
                        || canonical_work.parent() != Some(canonical_parent.as_path())
                        || validate_workdir_mount_safe(&canonical_work).is_err()
                    {
                        let _ = std::fs::remove_dir_all(&parent);
                        return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
                    }
                    return Ok(Self {
                        parent_path: parent,
                        work_path: canonical_work,
                    });
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err(IsolationUnavailableReason::EphemeralWorkdirFailed),
            }
        }
        Err(IsolationUnavailableReason::EphemeralWorkdirFailed)
    }

    fn path(&self) -> &Path {
        &self.work_path
    }
}

impl Drop for EphemeralWorkdir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.parent_path);
    }
}

fn validate_workdir_mount_safe(path: &Path) -> Result<(), IsolationUnavailableReason> {
    if !path.is_absolute() || path.parent().is_none() {
        return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
    }
    let Some(raw) = path.to_str() else {
        return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
    };
    if raw.is_empty()
        || raw.contains(',')
        || raw.contains(':')
        || raw.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n')
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(IsolationUnavailableReason::EphemeralWorkdirFailed);
    }
    Ok(())
}

/// Configuration for [`ContainerWorkerBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerWorkerBackendConfig {
    pub platform: HostPlatform,
    pub preferred_runtimes: Vec<ContainerRuntimeKind>,
    pub binary_overrides: BTreeMap<ContainerRuntimeKind, String>,
    pub workdir_root: PathBuf,
    pub probe_timeout_ms: u64,
    pub cleanup_timeout_ms: u64,
    pub host_cli_env_override: Option<BTreeMap<String, String>>,
}

impl ContainerWorkerBackendConfig {
    /// Builds the default configuration for the active host platform.
    pub fn for_current_platform() -> Self {
        Self::for_platform(HostPlatform::current())
    }

    /// Builds the default configuration for an explicit [`HostPlatform`]
    /// (supporting deterministic macOS, Linux and unsupported-platform tests).
    pub fn for_platform(platform: HostPlatform) -> Self {
        let preferred_runtimes = match platform {
            HostPlatform::Linux => vec![ContainerRuntimeKind::Docker, ContainerRuntimeKind::Podman],
            HostPlatform::MacOs => vec![
                ContainerRuntimeKind::AppleContainer,
                ContainerRuntimeKind::Docker,
                ContainerRuntimeKind::Podman,
            ],
            HostPlatform::Unsupported => Vec::new(),
        };
        Self {
            platform,
            preferred_runtimes,
            binary_overrides: BTreeMap::new(),
            workdir_root: default_private_workdir_root(),
            probe_timeout_ms: DEFAULT_PROBE_TIMEOUT_MS,
            cleanup_timeout_ms: DEFAULT_CLEANUP_TIMEOUT_MS,
            host_cli_env_override: None,
        }
    }

    pub fn with_preferred_runtimes(mut self, runtimes: Vec<ContainerRuntimeKind>) -> Self {
        self.preferred_runtimes = runtimes;
        self
    }

    pub fn with_binary_override(
        mut self,
        runtime: ContainerRuntimeKind,
        binary: impl Into<String>,
    ) -> Self {
        self.binary_overrides.insert(runtime, binary.into());
        self
    }

    pub fn with_workdir_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.workdir_root = root.into();
        self
    }

    pub fn with_host_cli_env(mut self, env: BTreeMap<String, String>) -> Self {
        self.host_cli_env_override = Some(filter_container_cli_env(env));
        self
    }

    fn binary_for(&self, runtime: ContainerRuntimeKind) -> String {
        self.binary_overrides
            .get(&runtime)
            .cloned()
            .unwrap_or_else(|| runtime.default_binary().to_owned())
    }

    fn host_cli_env(&self) -> BTreeMap<String, String> {
        self.host_cli_env_override
            .clone()
            .unwrap_or_else(sanitized_container_cli_env)
    }
}

/// Fail-closed OCI container worker backend enforcing macOS and Linux
/// container isolation with zero fallback to unisolated host subprocesses.
pub struct ContainerWorkerBackend {
    config: ContainerWorkerBackendConfig,
    runner: Arc<dyn ContainerCommandRunner>,
    availability: Arc<ToolAvailabilityTracker>,
    verified_report: Arc<RwLock<Option<IsolationCapabilityReport>>>,
    receipts: Arc<RwLock<BTreeMap<ToolCallId, WorkerExecutionReceipt>>>,
}

impl fmt::Debug for ContainerWorkerBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContainerWorkerBackend")
            .field("platform", &self.config.platform)
            .field("preferred_runtimes", &self.config.preferred_runtimes)
            .finish()
    }
}

impl ContainerWorkerBackend {
    /// Creates a production backend using [`ProcessContainerCommandRunner`] on
    /// the current host platform.
    pub fn system_default() -> Self {
        Self::new(
            ContainerWorkerBackendConfig::for_current_platform(),
            Arc::new(ProcessContainerCommandRunner),
        )
    }

    /// Creates a backend with explicit configuration and injectable
    /// [`ContainerCommandRunner`].
    pub fn new(
        config: ContainerWorkerBackendConfig,
        runner: Arc<dyn ContainerCommandRunner>,
    ) -> Self {
        Self {
            config,
            runner,
            availability: Arc::new(ToolAvailabilityTracker::new()),
            verified_report: Arc::new(RwLock::new(None)),
            receipts: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    fn clone_shared(&self) -> Self {
        Self {
            config: self.config.clone(),
            runner: Arc::clone(&self.runner),
            availability: Arc::clone(&self.availability),
            verified_report: Arc::clone(&self.verified_report),
            receipts: Arc::clone(&self.receipts),
        }
    }

    /// Returns the shared [`ToolAvailabilityTracker`] updated whenever
    /// isolation verification fails closed or recovers.
    pub fn availability_tracker(&self) -> &Arc<ToolAvailabilityTracker> {
        &self.availability
    }

    /// Registers a tool manifest key so it is marked unavailable if host
    /// container isolation fails closed.
    pub fn register_tool(&self, key: ToolManifestKey) {
        self.availability.register_tool(key);
    }

    /// Clears the cached runtime verification report, forcing the next probe
    /// or execution to re-verify host container isolation.
    pub fn invalidate_verified_runtime(&self) {
        let mut guard = self
            .verified_report
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }

    /// Returns the last recorded sanitized [`WorkerExecutionReceipt`] for
    /// `call_id`, if any (preserved on both success and failure).
    pub fn recorded_receipt(&self, call_id: &ToolCallId) -> Option<WorkerExecutionReceipt> {
        let guard = self
            .receipts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(call_id).cloned()
    }

    /// Synchronously verifies that an enforceable OCI container runtime is
    /// available on the configured host platform.
    ///
    /// Fails closed with [`IsolationError::IsolationUnavailable`] and marks all
    /// tracked tools unavailable whenever enforceable isolation cannot be
    /// proven.
    pub fn verify_isolation_blocking(
        &self,
        extra_affected_tool: Option<&ToolManifestKey>,
    ) -> Result<IsolationCapabilityReport, IsolationError> {
        if self.config.platform == HostPlatform::Unsupported {
            return Err(self.fail_closed_unavailable(
                None,
                IsolationUnavailableReason::UnsupportedPlatform,
                extra_affected_tool,
            ));
        }

        if self.config.preferred_runtimes.is_empty() {
            return Err(self.fail_closed_unavailable(
                None,
                IsolationUnavailableReason::RuntimeBinaryMissing,
                extra_affected_tool,
            ));
        }

        let mut last_failure: Option<(ContainerRuntimeKind, IsolationUnavailableReason)> = None;

        for &runtime in &self.config.preferred_runtimes {
            if !runtime.supported_on(self.config.platform) {
                last_failure = Some((
                    runtime,
                    IsolationUnavailableReason::RuntimeNotSupportedOnPlatform,
                ));
                continue;
            }

            match self.probe_runtime(runtime) {
                Ok(report) if report.is_enforceable() => {
                    {
                        let mut guard = self
                            .verified_report
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        *guard = Some(report.clone());
                    }
                    self.availability.mark_all_available();
                    return Ok(report);
                }
                Ok(_) => {
                    last_failure = Some((
                        runtime,
                        IsolationUnavailableReason::ResourceLimitsUnsupported,
                    ));
                }
                Err(reason) => {
                    last_failure = Some((runtime, reason));
                }
            }
        }

        let (runtime, reason) = last_failure
            .map(|(rt, r)| (Some(rt), r))
            .unwrap_or((None, IsolationUnavailableReason::RuntimeBinaryMissing));

        Err(self.fail_closed_unavailable(runtime, reason, extra_affected_tool))
    }

    /// Synchronously executes `spec` inside an enforceable OCI container with
    /// scoped ephemeral workdir, stripped env, read-only rootfs,
    /// `--network=none`, and enforced CPU/memory/PID/timeout/output ceilings.
    ///
    /// Never falls back to an unisolated host subprocess.
    pub fn execute_blocking(
        &self,
        spec: WorkerExecutionSpec,
        cancel: WorkerCancellationToken,
    ) -> Result<WorkerExecutionOutput, IsolationError> {
        self.availability.register_tool(spec.tool_key.clone());

        if let Err(err) = spec.validate(self.config.platform) {
            if let IsolationError::IsolationUnavailable { ref reason, .. } = err {
                let affected = self
                    .availability
                    .mark_unavailable(std::slice::from_ref(&spec.tool_key), reason.clone());
                return Err(IsolationError::IsolationUnavailable {
                    platform: self.config.platform,
                    runtime: None,
                    reason: reason.clone(),
                    affected_tools: affected,
                });
            }
            return Err(err);
        }

        // Verify worker root directory custody BEFORE probing or spawning any
        // subprocess so symlinked, foreign-owned, or permissive roots fail closed.
        if let Err(reason) = preflight_workdir_root(&self.config.workdir_root) {
            return Err(self.fail_closed_unavailable(None, reason, Some(&spec.tool_key)));
        }

        let report = match self.cached_verified_report() {
            Some(report) => report,
            None => self.verify_isolation_blocking(Some(&spec.tool_key))?,
        };

        // Canonicalize every extra read-only mount immediately before launch so
        // dangling symlinks or post-validation symlink swaps fail closed.
        let mut resolved_spec = spec;
        for mount in &mut resolved_spec.extra_read_only_mounts {
            mount.host_path = mount.resolve_canonical_host_path()?;
            mount.container_path = mount.normalized_container_path()?;
        }

        let workdir =
            match EphemeralWorkdir::create(&self.config.workdir_root, &resolved_spec.call_id) {
                Ok(dir) => dir,
                Err(reason) => {
                    return Err(self.fail_closed_unavailable(
                        Some(report.runtime),
                        reason,
                        Some(&resolved_spec.tool_key),
                    ));
                }
            };

        let spec = resolved_spec;
        let container_name = build_container_name(&spec.call_id);
        let run_args =
            build_container_run_args(report.runtime, &container_name, workdir.path(), &spec);

        let command_spec = ContainerCommandSpec {
            program: self.config.binary_for(report.runtime),
            args: run_args,
            host_cli_env: self.config.host_cli_env(),
            current_dir: Some(workdir.path().to_path_buf()),
            stdin_payload: Some(spec.canonical_input_json.clone()),
            timeout_ms: spec.resource_limits.timeout_ms,
            max_output_bytes: spec.resource_limits.max_output_bytes,
        };

        let outcome = match self.runner.run(&command_spec, &cancel) {
            Ok(outcome) => outcome,
            Err(ContainerSpawnError::NotFound) => {
                self.invalidate_verified_runtime();
                return Err(self.fail_closed_unavailable(
                    Some(report.runtime),
                    IsolationUnavailableReason::RuntimeBinaryMissing,
                    Some(&spec.tool_key),
                ));
            }
            Err(ContainerSpawnError::PermissionDenied | ContainerSpawnError::Io) => {
                self.invalidate_verified_runtime();
                return Err(self.fail_closed_unavailable(
                    Some(report.runtime),
                    IsolationUnavailableReason::RuntimeDaemonUnavailable,
                    Some(&spec.tool_key),
                ));
            }
        };

        // Ensure no detached container survives after timeout, cancellation or
        // output-limit termination.
        if outcome.timed_out || outcome.cancelled || outcome.output_truncated {
            self.force_cleanup_container(report.runtime, &container_name);
        }

        // Ephemeral working directory is explicitly dropped right after process
        // exit and container cleanup.
        drop(workdir);

        if outcome.cancelled {
            let receipt = build_execution_receipt(
                &spec,
                self.config.platform,
                Some(report.runtime),
                &outcome,
                WorkerTerminationReason::Cancelled,
                "isolated container worker cancelled and terminated",
            );
            self.record_receipt(receipt.clone());
            return Err(IsolationError::Cancelled {
                receipt: Box::new(receipt),
            });
        }

        if outcome.output_truncated {
            let receipt = build_execution_receipt(
                &spec,
                self.config.platform,
                Some(report.runtime),
                &outcome,
                WorkerTerminationReason::OutputLimitExceeded,
                "isolated container worker terminated after exceeding output byte limit",
            );
            self.record_receipt(receipt.clone());
            return Err(IsolationError::OutputLimitExceeded {
                receipt: Box::new(receipt),
            });
        }

        if outcome.timed_out {
            let receipt = build_execution_receipt(
                &spec,
                self.config.platform,
                Some(report.runtime),
                &outcome,
                WorkerTerminationReason::TimedOut,
                "isolated container worker terminated after exceeding wall-clock timeout",
            );
            self.record_receipt(receipt.clone());
            return Err(IsolationError::TimedOut {
                receipt: Box::new(receipt),
            });
        }

        match outcome.exit_code {
            Some(0) => {
                let receipt = build_execution_receipt(
                    &spec,
                    self.config.platform,
                    Some(report.runtime),
                    &outcome,
                    WorkerTerminationReason::Completed,
                    "isolated container worker completed within policy limits",
                );
                self.record_receipt(receipt.clone());
                Ok(WorkerExecutionOutput {
                    stdout: outcome.stdout,
                    receipt,
                })
            }
            // Heuristic: `--rm` removes containers immediately on exit, so exit
            // 137 (SIGKILL) is classified as a memory ceiling breach (noting
            // external SIGKILL also exits 137).
            Some(137) => {
                let receipt = build_execution_receipt(
                    &spec,
                    self.config.platform,
                    Some(report.runtime),
                    &outcome,
                    WorkerTerminationReason::MemoryLimitExceeded,
                    "isolated container worker terminated with exit 137 (heuristic: memory ceiling or SIGKILL)",
                );
                self.record_receipt(receipt.clone());
                Err(IsolationError::ResourceLimitExceeded {
                    kind: ResourceLimitKind::Memory,
                    receipt: Box::new(receipt),
                })
            }
            Some(code) if stderr_indicates_pid_limit(&outcome.stderr_tail) => {
                let receipt = build_execution_receipt(
                    &spec,
                    self.config.platform,
                    Some(report.runtime),
                    &outcome,
                    WorkerTerminationReason::PidLimitExceeded,
                    &format!(
                        "isolated container worker terminated after hitting PID limit (exit {code})"
                    ),
                );
                self.record_receipt(receipt.clone());
                Err(IsolationError::ResourceLimitExceeded {
                    kind: ResourceLimitKind::Pids,
                    receipt: Box::new(receipt),
                })
            }
            Some(code) => {
                let receipt = build_execution_receipt(
                    &spec,
                    self.config.platform,
                    Some(report.runtime),
                    &outcome,
                    WorkerTerminationReason::NonZeroExit { exit_code: code },
                    &format!("isolated container worker exited with status {code}"),
                );
                self.record_receipt(receipt.clone());
                Err(IsolationError::WorkerProcessFailed {
                    receipt: Box::new(receipt),
                })
            }
            None => {
                let receipt = build_execution_receipt(
                    &spec,
                    self.config.platform,
                    Some(report.runtime),
                    &outcome,
                    WorkerTerminationReason::TerminatedBySignal,
                    "isolated container worker terminated by signal",
                );
                self.record_receipt(receipt.clone());
                Err(IsolationError::WorkerProcessFailed {
                    receipt: Box::new(receipt),
                })
            }
        }
    }

    fn cached_verified_report(&self) -> Option<IsolationCapabilityReport> {
        let guard = self
            .verified_report
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clone()
    }

    fn record_receipt(&self, receipt: WorkerExecutionReceipt) {
        let mut guard = self
            .receipts
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(receipt.call_id.clone(), receipt);
    }

    fn fail_closed_unavailable(
        &self,
        runtime: Option<ContainerRuntimeKind>,
        reason: IsolationUnavailableReason,
        extra_affected_tool: Option<&ToolManifestKey>,
    ) -> IsolationError {
        self.invalidate_verified_runtime();
        let extra = extra_affected_tool.into_iter().cloned().collect::<Vec<_>>();
        let affected_tools = self
            .availability
            .mark_all_unavailable(&extra, reason.clone());
        IsolationError::IsolationUnavailable {
            platform: self.config.platform,
            runtime,
            reason,
            affected_tools,
        }
    }

    fn probe_runtime(
        &self,
        runtime: ContainerRuntimeKind,
    ) -> Result<IsolationCapabilityReport, IsolationUnavailableReason> {
        let program = self.config.binary_for(runtime);
        let host_cli_env = self.config.host_cli_env();
        let no_cancel = WorkerCancellationToken::new();

        // Step 1: Verify CLI exists and container runtime daemon/service is responsive.
        let (info_args, daemon_check_args): (Vec<&str>, Option<Vec<&str>>) = match runtime {
            ContainerRuntimeKind::Docker => (vec!["info", "--format", "{{.ServerVersion}}"], None),
            ContainerRuntimeKind::Podman => {
                (vec!["info", "--format", "{{.Version.Version}}"], None)
            }
            ContainerRuntimeKind::AppleContainer => {
                (vec!["--version"], Some(vec!["system", "status"]))
            }
        };

        let info_spec = ContainerCommandSpec {
            program: program.clone(),
            args: info_args.into_iter().map(str::to_owned).collect(),
            host_cli_env: host_cli_env.clone(),
            current_dir: None,
            stdin_payload: None,
            timeout_ms: self.config.probe_timeout_ms,
            max_output_bytes: PROBE_MAX_OUTPUT_BYTES,
        };
        let info_outcome = self
            .runner
            .run(&info_spec, &no_cancel)
            .map_err(map_probe_spawn_error)?;
        if info_outcome.timed_out {
            return Err(IsolationUnavailableReason::RuntimeProbeTimedOut);
        }
        if info_outcome.exit_code != Some(0) {
            return Err(IsolationUnavailableReason::RuntimeDaemonUnavailable);
        }
        let runtime_version = sanitize_runtime_version(&info_outcome.stdout);

        if let Some(status_args) = daemon_check_args {
            let status_spec = ContainerCommandSpec {
                program: program.clone(),
                args: status_args.into_iter().map(str::to_owned).collect(),
                host_cli_env: host_cli_env.clone(),
                current_dir: None,
                stdin_payload: None,
                timeout_ms: self.config.probe_timeout_ms,
                max_output_bytes: PROBE_MAX_OUTPUT_BYTES,
            };
            let status_outcome = self
                .runner
                .run(&status_spec, &no_cancel)
                .map_err(map_probe_spawn_error)?;
            if status_outcome.timed_out {
                return Err(IsolationUnavailableReason::RuntimeProbeTimedOut);
            }
            if status_outcome.exit_code != Some(0) {
                return Err(IsolationUnavailableReason::RuntimeDaemonUnavailable);
            }
        }

        // Step 2: Verify `run --help` advertises required isolation flags.
        let help_spec = ContainerCommandSpec {
            program,
            args: vec!["run".to_owned(), "--help".to_owned()],
            host_cli_env,
            current_dir: None,
            stdin_payload: None,
            timeout_ms: self.config.probe_timeout_ms,
            max_output_bytes: PROBE_MAX_OUTPUT_BYTES,
        };
        let help_outcome = self
            .runner
            .run(&help_spec, &no_cancel)
            .map_err(map_probe_spawn_error)?;
        if help_outcome.timed_out {
            return Err(IsolationUnavailableReason::RuntimeProbeTimedOut);
        }
        if help_outcome.exit_code != Some(0) {
            return Err(IsolationUnavailableReason::RuntimeProbeFailed {
                exit_code: help_outcome.exit_code,
            });
        }

        let mut help_text = String::from_utf8_lossy(&help_outcome.stdout).into_owned();
        if !help_outcome.stderr_tail.is_empty() {
            help_text.push('\n');
            help_text.push_str(&String::from_utf8_lossy(&help_outcome.stderr_tail));
        }

        let verified_read_only_root_fs = help_text.contains("--read-only");
        if !verified_read_only_root_fs {
            return Err(IsolationUnavailableReason::ReadOnlyRootFsUnsupported);
        }
        let verified_network_none = help_text.contains("--network");
        if !verified_network_none {
            return Err(IsolationUnavailableReason::NetworkNoneUnsupported);
        }
        let verified_cpu_and_mem = help_text.contains("--cpus") && help_text.contains("--memory");
        let verified_pid_limit = help_text.contains("--pids-limit");
        if !verified_cpu_and_mem || !verified_pid_limit {
            return Err(IsolationUnavailableReason::ResourceLimitsUnsupported);
        }

        Ok(IsolationCapabilityReport {
            platform: self.config.platform,
            runtime,
            runtime_version,
            verified_read_only_root_fs,
            verified_network_none,
            verified_resource_limits: verified_cpu_and_mem,
            verified_pid_limit,
        })
    }

    fn force_cleanup_container(&self, runtime: ContainerRuntimeKind, container_name: &str) {
        let cleanup_spec = ContainerCommandSpec {
            program: self.config.binary_for(runtime),
            args: build_container_cleanup_args(runtime, container_name),
            host_cli_env: self.config.host_cli_env(),
            current_dir: None,
            stdin_payload: None,
            timeout_ms: self.config.cleanup_timeout_ms,
            max_output_bytes: 8_192,
        };
        let no_cancel = WorkerCancellationToken::new();
        let _ = self.runner.run(&cleanup_spec, &no_cancel);
    }
}

impl WorkerExecutor for ContainerWorkerBackend {
    fn verify_isolation(
        &self,
    ) -> WorkerBoxFuture<'_, Result<IsolationCapabilityReport, IsolationError>> {
        let shared = self.clone_shared();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || shared.verify_isolation_blocking(None))
                .await
                .map_err(|_| IsolationError::IsolationUnavailable {
                    platform: self.config.platform,
                    runtime: None,
                    reason: IsolationUnavailableReason::RuntimeProbeFailed { exit_code: None },
                    affected_tools: self.availability.mark_all_unavailable(
                        &[],
                        IsolationUnavailableReason::RuntimeProbeFailed { exit_code: None },
                    ),
                })?
        })
    }

    fn execute(
        &self,
        spec: WorkerExecutionSpec,
        cancel: WorkerCancellationToken,
    ) -> WorkerBoxFuture<'_, Result<WorkerExecutionOutput, IsolationError>> {
        let shared = self.clone_shared();
        let tool_key = spec.tool_key.clone();

        Box::pin(async move {
            tokio::task::spawn_blocking(move || shared.execute_blocking(spec, cancel))
                .await
                .map_err(|_| IsolationError::IsolationUnavailable {
                    platform: self.config.platform,
                    runtime: None,
                    reason: IsolationUnavailableReason::RuntimeProbeFailed { exit_code: None },
                    affected_tools: self.availability.mark_all_unavailable(
                        &[tool_key],
                        IsolationUnavailableReason::RuntimeProbeFailed { exit_code: None },
                    ),
                })?
        })
    }

    fn tool_availability(&self, key: &ToolManifestKey) -> ToolIsolationAvailability {
        self.availability.status_of(key)
    }
}

/// Builds the exact OCI container `run` arguments enforcing read-only rootfs,
/// `--network=none`, stripped environment, scoped ephemeral `/work` mount,
/// read-only extra mounts, and CPU/memory/PID ceilings.
pub fn build_container_run_args(
    runtime: ContainerRuntimeKind,
    container_name: &str,
    ephemeral_workdir: &Path,
    spec: &WorkerExecutionSpec,
) -> Vec<String> {
    let cpus = format_cpu_millis(spec.resource_limits.max_cpu_millis);
    let workdir_str = ephemeral_workdir.to_string_lossy();
    let container_env = build_container_worker_env(spec);

    let mut args = Vec::new();
    match runtime {
        ContainerRuntimeKind::Docker | ContainerRuntimeKind::Podman => {
            args.push("run".to_owned());
            args.push("--rm".to_owned());
            args.push("--name".to_owned());
            args.push(container_name.to_owned());
            args.push("--init".to_owned());
            args.push("--interactive".to_owned());
            args.push("--read-only".to_owned());
            args.push("--cap-drop=ALL".to_owned());
            args.push("--security-opt=no-new-privileges:true".to_owned());
            args.push("--network=none".to_owned());
            args.push(format!("--cpus={cpus}"));
            args.push(format!("--memory={}m", spec.resource_limits.max_memory_mib));
            args.push(format!(
                "--memory-swap={}m",
                spec.resource_limits.max_memory_mib
            ));
            args.push(format!("--pids-limit={}", spec.resource_limits.max_pids));
            args.push("--tmpfs=/tmp:rw,noexec,nosuid,nodev,size=16m".to_owned());
            args.push(format!("--user={CONTAINER_NON_ROOT_USER}"));
            args.push(format!(
                "--mount=type=bind,src={workdir_str},dst={CONTAINER_WORKDIR_PATH}"
            ));
            for mount in &spec.extra_read_only_mounts {
                args.push(format!(
                    "--mount=type=bind,src={},dst={},readonly",
                    mount.host_path.to_string_lossy(),
                    mount.container_path
                ));
            }
            args.push(format!("--workdir={CONTAINER_WORKDIR_PATH}"));
            for (key, value) in &container_env {
                args.push("--env".to_owned());
                args.push(format!("{key}={value}"));
            }
            args.push(spec.image.clone());
            args.extend(spec.entrypoint_args.iter().cloned());
        }
        ContainerRuntimeKind::AppleContainer => {
            args.push("run".to_owned());
            args.push("--rm".to_owned());
            args.push("--name".to_owned());
            args.push(container_name.to_owned());
            args.push("--interactive".to_owned());
            args.push("--read-only".to_owned());
            args.push("--network".to_owned());
            args.push("none".to_owned());
            args.push("--cpus".to_owned());
            args.push(cpus);
            args.push("--memory".to_owned());
            args.push(format!("{}M", spec.resource_limits.max_memory_mib));
            args.push("--pids-limit".to_owned());
            args.push(spec.resource_limits.max_pids.to_string());
            args.push("--mount".to_owned());
            args.push(format!(
                "type=bind,source={workdir_str},target={CONTAINER_WORKDIR_PATH}"
            ));
            for mount in &spec.extra_read_only_mounts {
                args.push("--mount".to_owned());
                args.push(format!(
                    "type=bind,source={},target={},readonly",
                    mount.host_path.to_string_lossy(),
                    mount.container_path
                ));
            }
            args.push("--workdir".to_owned());
            args.push(CONTAINER_WORKDIR_PATH.to_owned());
            for (key, value) in &container_env {
                args.push("--env".to_owned());
                args.push(format!("{key}={value}"));
            }
            args.push(spec.image.clone());
            args.extend(spec.entrypoint_args.iter().cloned());
        }
    }
    args
}

/// Builds the forced container teardown command invoked when a worker hits a
/// wall-clock timeout, cancellation, or output byte limit.
pub fn build_container_cleanup_args(
    runtime: ContainerRuntimeKind,
    container_name: &str,
) -> Vec<String> {
    match runtime {
        ContainerRuntimeKind::Docker | ContainerRuntimeKind::Podman => {
            vec!["rm".to_owned(), "-f".to_owned(), container_name.to_owned()]
        }
        ContainerRuntimeKind::AppleContainer => vec![
            "delete".to_owned(),
            "--force".to_owned(),
            container_name.to_owned(),
        ],
    }
}

/// Builds the stripped, non-secret environment passed inside the worker
/// container.
///
/// Caller-supplied `spec.worker_env` entries are applied first; runtime-owned
/// baseline variables and `TERMINALQ_AUTH_HANDLES` are written last so they can
/// never be shadowed or spoofed.
pub fn build_container_worker_env(spec: &WorkerExecutionSpec) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for (key, value) in &spec.worker_env {
        env.insert(key.clone(), value.clone());
    }
    env.insert("TZ".to_owned(), "UTC".to_owned());
    env.insert("LC_ALL".to_owned(), "C.UTF-8".to_owned());
    env.insert("NO_COLOR".to_owned(), "1".to_owned());
    env.insert(
        "TERMINALQ_WORKDIR".to_owned(),
        CONTAINER_WORKDIR_PATH.to_owned(),
    );
    env.insert(
        "TERMINALQ_CALL_ID".to_owned(),
        spec.call_id.as_str().to_owned(),
    );
    env.insert(
        "TERMINALQ_TOOL_ID".to_owned(),
        spec.tool_key.tool_id.as_str().to_owned(),
    );
    env.insert(
        "TERMINALQ_TOOL_VERSION".to_owned(),
        spec.tool_key.version.as_str().to_owned(),
    );
    env.insert(
        "TERMINALQ_EXECUTION_MODE".to_owned(),
        spec.execution_mode.as_str().to_owned(),
    );
    if !spec.auth_handles.is_empty() {
        let joined = spec
            .auth_handles
            .iter()
            .map(WorkerAuthHandle::as_str)
            .collect::<Vec<_>>()
            .join(",");
        env.insert(WORKER_AUTH_HANDLES_ENV_VAR.to_owned(), joined);
    } else {
        env.remove(WORKER_AUTH_HANDLES_ENV_VAR);
    }
    env
}

fn format_cpu_millis(cpu_millis: u32) -> String {
    let whole = cpu_millis / 1_000;
    let frac = cpu_millis % 1_000;
    format!("{whole}.{frac:03}")
}

fn build_container_name(call_id: &ToolCallId) -> String {
    let sanitized: String = call_id
        .as_str()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(20)
        .collect();
    let seq = INVOCATION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let rand_suffix = (RandomState::new().hash_one((pid, seq)) & 0xffff) as u16;
    format!("tq-worker-{sanitized}-{pid}-{seq}-{rand_suffix:04x}")
}

fn build_execution_receipt(
    spec: &WorkerExecutionSpec,
    platform: HostPlatform,
    runtime: Option<ContainerRuntimeKind>,
    outcome: &ContainerProcessOutcome,
    termination_reason: WorkerTerminationReason,
    sanitized_summary: &str,
) -> WorkerExecutionReceipt {
    WorkerExecutionReceipt {
        call_id: spec.call_id.clone(),
        run_id: spec.run_id.clone(),
        tool_id: spec.tool_key.tool_id.clone(),
        tool_version: spec.tool_key.version.clone(),
        platform,
        runtime,
        status: termination_reason.to_tool_call_status(),
        termination_reason,
        limits_applied: spec.resource_limits.clone(),
        read_only_root_fs_enforced: true,
        network_none_enforced: true,
        stripped_env_enforced: true,
        scoped_workdir_enforced: true,
        stdout_bytes_captured: outcome
            .stdout_bytes_captured
            .min(spec.resource_limits.max_output_bytes),
        stderr_bytes_captured: outcome.stderr_bytes_captured,
        output_truncated: outcome.output_truncated,
        elapsed_ms: outcome.elapsed_ms,
        auth_handles_attached: spec.auth_handles.clone(),
        sanitized_summary: sanitized_summary.to_owned(),
    }
}

fn map_probe_spawn_error(err: ContainerSpawnError) -> IsolationUnavailableReason {
    match err {
        ContainerSpawnError::NotFound => IsolationUnavailableReason::RuntimeBinaryMissing,
        ContainerSpawnError::PermissionDenied | ContainerSpawnError::Io => {
            IsolationUnavailableReason::RuntimeDaemonUnavailable
        }
    }
}

fn sanitize_runtime_version(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let line = text.lines().next().unwrap_or("unknown").trim();
    if line.is_empty() || contains_personal_path_or_userinfo(line) {
        return "verified".to_owned();
    }
    let clean: String = line.chars().filter(|c| !c.is_control()).take(120).collect();
    if clean.is_empty() {
        "verified".to_owned()
    } else {
        clean
    }
}

fn stderr_indicates_pid_limit(stderr_tail: &[u8]) -> bool {
    let lower = String::from_utf8_lossy(stderr_tail).to_ascii_lowercase();
    lower.contains("resource temporarily unavailable")
        || lower.contains("cannot fork")
        || lower.contains("pids.max")
        || lower.contains("pids limit")
        || lower.contains("fork: retry")
}

// ---------------------------------------------------------------------------
// ToolBroker bridge: ContainerToolWorker implementing ToolWorkerDispatcher
// ---------------------------------------------------------------------------

/// Wire-format calculation lineage emitted by a derived-calculation container
/// worker and validated into [`CalculationLineage`] on the host.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerCalculationLineagePayload {
    pub calculation_id: CalculationId,
    pub calculation_name: String,
    pub calculation_version: String,
    pub input_evidence_ids: Vec<EvidenceId>,
    pub formula_summary: String,
    pub inputs_digest: String,
    pub computed_at: String,
}

impl WorkerCalculationLineagePayload {
    fn into_validated(
        self,
        key: &ToolManifestKey,
    ) -> Result<CalculationLineage, ToolExecutionError> {
        let version = ToolVersion::parse(&self.calculation_version).map_err(|_| {
            ToolExecutionError::EnvelopeInvalid {
                key: key.clone(),
                reason: "invalid calculation_lineage.calculation_version".to_owned(),
            }
        })?;
        let digest = CanonicalArgsDigest::parse(&self.inputs_digest).map_err(|_| {
            ToolExecutionError::EnvelopeInvalid {
                key: key.clone(),
                reason: "invalid calculation_lineage.inputs_digest".to_owned(),
            }
        })?;
        CalculationLineage::new(
            self.calculation_id,
            self.calculation_name,
            version,
            self.input_evidence_ids,
            self.formula_summary,
            digest,
            self.computed_at,
        )
        .map_err(|err| ToolExecutionError::EnvelopeInvalid {
            key: key.clone(),
            reason: err.to_string(),
        })
    }
}

/// Untrusted JSON payload emitted by a container worker on `stdout`.
///
/// Authoritative provenance identity (`call_id`, `evidence_id`, `run_id`,
/// `tool_id`, `tool_version`, `effect_class`, `retrieved_at`, `execution_mode`)
/// is bound exclusively on the host from the verified [`ToolManifest`] and
/// [`ToolInvocationRequest`].
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerEnvelopePayload {
    pub source_refs: Vec<SourceReference>,
    pub observation_time: String,
    pub cache_status: CacheStatus,
    #[serde(default)]
    pub warnings: Vec<String>,
    pub visibility: EvidenceVisibility,
    #[serde(default)]
    pub confidence: Option<ConfidenceInfo>,
    #[serde(default)]
    pub calculation_lineage: Option<WorkerCalculationLineagePayload>,
    pub output: Value,
}

/// [`ToolWorkerDispatcher`] adapter bridging [`ContainerWorkerBackend`] and
/// [`WorkerAuthBroker`] into [`crate::tools::broker::ToolBroker`].
pub struct ContainerToolWorker {
    backend: Arc<ContainerWorkerBackend>,
    tool_images: BTreeMap<ToolManifestKey, String>,
    default_image: Option<String>,
    auth_broker: Option<Arc<dyn WorkerAuthBroker>>,
    service_vaults: BTreeMap<String, VaultRef>,
    auth_lease_ttl_ms: u64,
}

impl fmt::Debug for ContainerToolWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContainerToolWorker")
            .field("backend", &self.backend)
            .field("tool_images_count", &self.tool_images.len())
            .field("has_default_image", &self.default_image.is_some())
            .field("has_auth_broker", &self.auth_broker.is_some())
            .field("service_vaults_count", &self.service_vaults.len())
            .finish()
    }
}

impl ContainerToolWorker {
    pub fn new(backend: Arc<ContainerWorkerBackend>) -> Self {
        Self {
            backend,
            tool_images: BTreeMap::new(),
            default_image: None,
            auth_broker: None,
            service_vaults: BTreeMap::new(),
            auth_lease_ttl_ms: DEFAULT_WORKER_AUTH_TTL_MS,
        }
    }

    pub fn with_tool_image(mut self, key: ToolManifestKey, image: impl Into<String>) -> Self {
        self.backend.register_tool(key.clone());
        self.tool_images.insert(key, image.into());
        self
    }

    pub fn with_default_image(mut self, image: impl Into<String>) -> Self {
        self.default_image = Some(image.into());
        self
    }

    pub fn with_auth_broker(
        mut self,
        broker: Arc<dyn WorkerAuthBroker>,
        service_vaults: BTreeMap<String, VaultRef>,
    ) -> Self {
        self.auth_broker = Some(broker);
        self.service_vaults = service_vaults;
        self
    }

    pub fn with_auth_lease_ttl_ms(mut self, ttl_ms: u64) -> Self {
        self.auth_lease_ttl_ms = ttl_ms.clamp(1, MAX_WORKER_AUTH_TTL_MS);
        self
    }

    pub fn backend(&self) -> &Arc<ContainerWorkerBackend> {
        &self.backend
    }
}

impl ToolWorkerDispatcher for ContainerToolWorker {
    fn dispatch(
        &self,
        manifest: &ToolManifest,
        request: &ToolInvocationRequest,
        effective_authority: &EffectiveAuthority,
    ) -> Result<EvidenceEnvelope, ToolExecutionError> {
        let key = manifest.key();
        self.backend.register_tool(key.clone());

        let image = self
            .tool_images
            .get(&key)
            .or(self.default_image.as_ref())
            .cloned()
            .ok_or_else(|| ToolExecutionError::MissingHandler { key: key.clone() })?;

        // Verify enforceable host container isolation BEFORE issuing any
        // scoped auth leases so cold runtime probes never burn the worker's
        // auth TTL and isolation-unavailable hosts never mint handles.
        let prep_started = Instant::now();
        if self.backend.cached_verified_report().is_none() {
            self.backend
                .verify_isolation_blocking(Some(&key))
                .map_err(|err| map_isolation_error_to_tool_error(&key, manifest, err))?;
        }
        let prep_elapsed_ms = u64::try_from(prep_started.elapsed().as_millis()).unwrap_or(0);

        let mut auth_handles = Vec::new();
        let _auth_guard = if !manifest.service_dependencies().is_empty() {
            let Some(broker) = &self.auth_broker else {
                return Err(ToolExecutionError::ProviderFailed {
                    tool_id: manifest.tool_id().clone(),
                    error: ToolProviderError::Unavailable {
                        reason: "worker_auth_broker_unavailable".to_owned(),
                    },
                });
            };
            let issued_at_epoch_ms = chrono::DateTime::parse_from_rfc3339(&request.retrieved_at)
                .ok()
                .and_then(|dt| u64::try_from(dt.timestamp_millis()).ok())
                .filter(|&ms| ms > 0)
                .ok_or_else(|| ToolExecutionError::InvalidTimestamp {
                    reason: "retrieved_at must be a valid positive RFC 3339 UTC timestamp"
                        .to_owned(),
                })?;

            let guard = WorkerAuthHandleGuard::new(Arc::clone(broker), request.call_id.clone());
            for service_id in manifest.service_dependencies() {
                let Some(vault_ref) = self.service_vaults.get(service_id) else {
                    return Err(ToolExecutionError::ProviderFailed {
                        tool_id: manifest.tool_id().clone(),
                        error: ToolProviderError::Unavailable {
                            reason: "service_vault_binding_missing".to_owned(),
                        },
                    });
                };
                // Account for the full manifest timeout plus cold preparation
                // and launch overhead so the handle remains valid across the
                // entire permitted worker execution window.
                let effective_ttl_ms = manifest
                    .resource_limits()
                    .timeout_ms
                    .saturating_add(prep_elapsed_ms)
                    .saturating_add(AUTH_LEASE_LAUNCH_MARGIN_MS)
                    .max(self.auth_lease_ttl_ms)
                    .min(MAX_WORKER_AUTH_TTL_MS);
                let (lease, _receipt) = broker
                    .issue_scoped_handle(WorkerAuthLeaseRequest {
                        call_id: request.call_id.clone(),
                        run_id: request.run_id.clone(),
                        tool_key: key.clone(),
                        service_id: service_id.clone(),
                        owner_principal_id: effective_authority.initiating_user_id.clone(),
                        vault_ref: vault_ref.clone(),
                        required_scopes: manifest.required_scopes().clone(),
                        granted_scopes: effective_authority.effective_scopes.clone(),
                        issued_at_epoch_ms,
                        ttl_ms: effective_ttl_ms,
                        max_uses: 1,
                    })
                    .map_err(|err| ToolExecutionError::ProviderFailed {
                        tool_id: manifest.tool_id().clone(),
                        error: ToolProviderError::Unavailable {
                            reason: err.code().to_owned(),
                        },
                    })?;
                auth_handles.push(lease.handle);
            }
            Some(guard)
        } else {
            None
        };

        let canonical_input_json = serde_json::to_vec(&request.input).map_err(|_| {
            ToolExecutionError::EnvelopeInvalid {
                key: key.clone(),
                reason: "failed to serialize canonical tool input".to_owned(),
            }
        })?;

        let spec = WorkerExecutionSpec {
            call_id: request.call_id.clone(),
            evidence_id: request.evidence_id.clone(),
            run_id: request.run_id.clone(),
            tool_key: key.clone(),
            execution_mode: request.execution_mode,
            retrieved_at: request.retrieved_at.clone(),
            image,
            entrypoint_args: Vec::new(),
            canonical_input_json,
            resource_limits: manifest.resource_limits().clone(),
            container_isolation_required: manifest.container_isolation_required(),
            extra_read_only_mounts: Vec::new(),
            worker_env: BTreeMap::new(),
            auth_handles,
        };

        let output = self
            .backend
            .execute_blocking(spec, WorkerCancellationToken::new())
            .map_err(|err| map_isolation_error_to_tool_error(&key, manifest, err))?;

        let payload: WorkerEnvelopePayload =
            serde_json::from_slice(&output.stdout).map_err(|_| {
                ToolExecutionError::EnvelopeInvalid {
                    key: key.clone(),
                    reason: "container worker emitted malformed JSON envelope payload".to_owned(),
                }
            })?;

        validate_json_against_schema(manifest.output_schema(), &payload.output).map_err(
            |error| ToolExecutionError::OutputSchemaViolation {
                key: key.clone(),
                error,
            },
        )?;

        let calculation_lineage = match payload.calculation_lineage {
            Some(wire) => Some(wire.into_validated(&key)?),
            None => None,
        };

        let envelope = EvidenceEnvelope {
            call_id: request.call_id.clone(),
            evidence_id: request.evidence_id.clone(),
            run_id: request.run_id.clone(),
            tool_id: manifest.tool_id().clone(),
            tool_version: manifest.version().clone(),
            effect_class: manifest.effect_class(),
            source_refs: payload.source_refs,
            observation_time: payload.observation_time,
            retrieved_at: request.retrieved_at.clone(),
            execution_mode: request.execution_mode,
            cache_status: payload.cache_status,
            warnings: payload.warnings,
            visibility: payload.visibility,
            confidence: payload.confidence,
            revoked: false,
            redacted_reason: None,
            calculation_lineage,
            output: payload.output,
        };

        envelope
            .validate()
            .map_err(|err| ToolExecutionError::EnvelopeInvalid {
                key: key.clone(),
                reason: err.to_string(),
            })?;

        Ok(envelope)
    }
}

fn map_isolation_error_to_tool_error(
    key: &ToolManifestKey,
    manifest: &ToolManifest,
    err: IsolationError,
) -> ToolExecutionError {
    match err {
        IsolationError::OutputLimitExceeded { receipt } => {
            ToolExecutionError::OutputLimitExceeded {
                key: key.clone(),
                actual_bytes: receipt
                    .stdout_bytes_captured
                    .saturating_add(receipt.stderr_bytes_captured)
                    .saturating_add(1)
                    .max(receipt.limits_applied.max_output_bytes.saturating_add(1)),
                max_bytes: receipt.limits_applied.max_output_bytes,
            }
        }
        IsolationError::IsolationUnavailable { reason, .. } => ToolExecutionError::ProviderFailed {
            tool_id: manifest.tool_id().clone(),
            error: ToolProviderError::Unavailable {
                reason: format!("isolation_unavailable: {}", reason.code()),
            },
        },
        other => ToolExecutionError::ProviderFailed {
            tool_id: manifest.tool_id().clone(),
            error: ToolProviderError::Unavailable {
                reason: other.code().to_owned(),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn unix_dir_custody_rejects_symlinks_foreign_uid_and_permissive_modes() {
        assert_eq!(
            verify_unix_dir_custody_values(false, true, 1000, 1000, 0o40700),
            Ok(())
        );
        // Symlink rejected even if UID and mode look fine.
        assert_eq!(
            verify_unix_dir_custody_values(true, true, 1000, 1000, 0o120700),
            Err(IsolationUnavailableReason::EphemeralWorkdirFailed)
        );
        // Non-directory rejected.
        assert_eq!(
            verify_unix_dir_custody_values(false, false, 1000, 1000, 0o100700),
            Err(IsolationUnavailableReason::EphemeralWorkdirFailed)
        );
        // Foreign UID rejected.
        assert_eq!(
            verify_unix_dir_custody_values(false, true, 0, 1000, 0o40700),
            Err(IsolationUnavailableReason::EphemeralWorkdirFailed)
        );
        // Group/world readable or writable modes rejected.
        for bad_mode in [
            0o40777, 0o40775, 0o40755, 0o40750, 0o40705, 0o42700, 0o44700,
        ] {
            assert_eq!(
                verify_unix_dir_custody_values(false, true, 1000, 1000, bad_mode),
                Err(IsolationUnavailableReason::EphemeralWorkdirFailed),
                "mode {bad_mode:o} must be rejected"
            );
        }
    }

    #[test]
    fn default_private_workdir_root_is_scoped_away_from_shared_tmp_root() {
        let root = default_private_workdir_root();
        assert_ne!(root, std::env::temp_dir().join("terminalq-workers"));
        assert!(validate_workdir_root_path(&root).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn unix_ancestor_custody_accepts_private_or_sticky_root_and_rejects_writable_non_sticky() {
        // Owned by current user with no group/world write bits.
        assert_eq!(
            verify_unix_ancestor_custody_values(true, 1000, 1000, 0o40700),
            Ok(())
        );
        assert_eq!(
            verify_unix_ancestor_custody_values(true, 1000, 1000, 0o40755),
            Ok(())
        );
        // Owned by root without group/world write (`/`, `/var`) or with sticky bit (`/tmp`).
        assert_eq!(
            verify_unix_ancestor_custody_values(true, 0, 1000, 0o40755),
            Ok(())
        );
        assert_eq!(
            verify_unix_ancestor_custody_values(true, 0, 1000, 0o41777),
            Ok(())
        );
        // Non-directory, foreign non-root owner, or group/world-writable non-sticky rejected.
        assert_eq!(
            verify_unix_ancestor_custody_values(false, 1000, 1000, 0o100700),
            Err(IsolationUnavailableReason::EphemeralWorkdirFailed)
        );
        assert_eq!(
            verify_unix_ancestor_custody_values(true, 2000, 1000, 0o40755),
            Err(IsolationUnavailableReason::EphemeralWorkdirFailed)
        );
        for bad_mode in [0o40777, 0o40775, 0o40770, 0o40702, 0o41777] {
            assert_eq!(
                verify_unix_ancestor_custody_values(true, 1000, 1000, bad_mode),
                Err(IsolationUnavailableReason::EphemeralWorkdirFailed),
                "user-owned writable ancestor mode {bad_mode:o} must be rejected"
            );
        }
        assert_eq!(
            verify_unix_ancestor_custody_values(true, 0, 1000, 0o40777),
            Err(IsolationUnavailableReason::EphemeralWorkdirFailed)
        );
    }

    #[test]
    fn shared_temp_root_is_rejected_without_modification() {
        assert_eq!(
            preflight_workdir_root(&std::env::temp_dir()),
            Err(IsolationUnavailableReason::EphemeralWorkdirFailed)
        );
    }
}
