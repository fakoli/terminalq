//! Native OS credential-store CLI adapter for live mode (`security -i` on macOS
//! Keychain and `secret-tool` on Linux Secret Service).
//!
//! Secret material is transmitted exclusively over child-process `stdin` and
//! never placed in `argv`, process environment variables, error messages, logs
//! or plaintext fallback files. Any missing, locked or failing OS store fails
//! closed with [`StoreUnavailableReason`].

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use terminalq_domain::identity::PrincipalId;

use crate::credential_broker::{BrokerError, SecretValue, VaultRef, zeroize_bytes};

/// Default bounded timeout enforced on native OS keychain CLI subprocesses so a
/// hung keychain prompt or wedged D-Bus Secret Service daemon fails closed
/// instead of deadlocking `CredentialBroker`.
pub const DEFAULT_KEYCHAIN_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum stdout/stderr bytes buffered from a native OS keychain CLI child.
pub const MAX_KEYCHAIN_OUTPUT_BYTES: usize = 1024 * 1024;

/// Grace window for stdio reader/writer threads after the child exits normally.
const KEYCHAIN_POST_EXIT_PIPE_GRACE: Duration = Duration::from_millis(200);

/// Short bounded wait for stdio threads to observe EOF after forced kill.
const KEYCHAIN_POST_KILL_PIPE_GRACE: Duration = Duration::from_millis(100);

/// Keychain service identifier scoping all live TerminalQ credential entries.
pub const KEYCHAIN_SERVICE_NAME: &str = "terminalq.credential-broker";

/// Application attribute recorded in Linux Secret Service entries.
pub const SECRET_TOOL_APPLICATION: &str = "terminalq";

/// Human-readable label recorded in Linux Secret Service entries.
pub const SECRET_TOOL_LABEL: &str = "TerminalQ Service Credential";

/// macOS Keychain CLI path invoked in interactive stdin batch mode (`-i`).
pub const MACOS_SECURITY_CLI_PATH: &str = "/usr/bin/security";

/// Linux Secret Service CLI executable name.
pub const LINUX_SECRET_TOOL_CLI: &str = "secret-tool";

/// Versioned envelope prefix written to macOS Keychain so arbitrary secrets
/// (including literal `0x...` or `tqv1:...` strings) round-trip unambiguously.
const MACOS_SECRET_ENVELOPE_PREFIX: &str = "tqv1:";

/// Allowlisted environment variables forwarded to native OS keychain CLIs.
///
/// Only non-secret session/bus discovery variables required for the OS keychain
/// daemon are forwarded; ambient API keys, tokens and `.env` values are never
/// inherited by the child process.
pub const ALLOWED_KEYCHAIN_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_RUNTIME_DIR",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "KEYCHAIN_PATH",
];

/// Concrete backing store used by [`crate::credential_broker::CredentialBroker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeychainBackendKind {
    #[serde(rename = "macos_keychain")]
    MacOsKeychain,
    LinuxSecretTool,
    SyntheticVault,
    Unsupported,
}

impl KeychainBackendKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MacOsKeychain => "macos_keychain",
            Self::LinuxSecretTool => "linux_secret_tool",
            Self::SyntheticVault => "synthetic_vault",
            Self::Unsupported => "unsupported",
        }
    }

    /// Detects the native live OS keychain backend for the current target OS.
    pub const fn detect_live_platform() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOsKeychain
        } else if cfg!(target_os = "linux") {
            Self::LinuxSecretTool
        } else {
            Self::Unsupported
        }
    }
}

impl fmt::Display for KeychainBackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured, secret-free reason why the OS credential store is unavailable.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreUnavailableReason {
    CliMissing,
    KeychainLocked,
    PermissionDenied,
    SessionBusUnavailable,
    CommandFailed { exit_code: Option<i32> },
    CommandTimedOut,
    IoError,
    InvalidOutput,
    UnsupportedPlatform,
    SyntheticStoreLocked,
}

impl StoreUnavailableReason {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::CliMissing => "cli_missing",
            Self::KeychainLocked => "keychain_locked",
            Self::PermissionDenied => "permission_denied",
            Self::SessionBusUnavailable => "session_bus_unavailable",
            Self::CommandFailed { .. } => "command_failed",
            Self::CommandTimedOut => "command_timed_out",
            Self::IoError => "io_error",
            Self::InvalidOutput => "invalid_output",
            Self::UnsupportedPlatform => "unsupported_platform",
            Self::SyntheticStoreLocked => "synthetic_store_locked",
        }
    }

    /// Returns true if this unavailability affects the entire credential store
    /// (as opposed to a single entry failure such as `InvalidOutput` or an
    /// entry-scoped `CommandFailed`).
    pub const fn is_store_wide(&self) -> bool {
        !matches!(self, Self::InvalidOutput | Self::CommandFailed { .. })
    }
}

impl fmt::Display for StoreUnavailableReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CliMissing => f.write_str("OS credential store CLI is missing"),
            Self::KeychainLocked => f.write_str("OS credential store is locked"),
            Self::PermissionDenied => f.write_str("OS credential store denied access"),
            Self::SessionBusUnavailable => {
                f.write_str("OS credential store session bus is unavailable")
            }
            Self::CommandFailed { exit_code } => match exit_code {
                Some(code) => write!(f, "OS credential store CLI exited with status {code}"),
                None => f.write_str("OS credential store CLI terminated by signal"),
            },
            Self::CommandTimedOut => f.write_str("OS credential store CLI timed out"),
            Self::IoError => f.write_str("OS credential store CLI I/O failure"),
            Self::InvalidOutput => f.write_str("OS credential store returned invalid output"),
            Self::UnsupportedPlatform => {
                f.write_str("no native OS credential store backend is supported on this platform")
            }
            Self::SyntheticStoreLocked => f.write_str("synthetic credential vault is locked"),
        }
    }
}

/// Sanitized invocation descriptor passed to a [`KeychainCommandRunner`].
///
/// `Debug` intentionally redacts `stdin_payload` so secret bytes can never be
/// formatted into logs or error diagnostics.
#[derive(Clone, PartialEq, Eq)]
pub struct KeychainCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub stdin_payload: Option<Vec<u8>>,
}

impl fmt::Debug for KeychainCommandSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeychainCommandSpec")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .field(
                "stdin_payload",
                &self.stdin_payload.as_ref().map(|_| "[REDACTED_STDIN]"),
            )
            .finish()
    }
}

impl Drop for KeychainCommandSpec {
    fn drop(&mut self) {
        if let Some(payload) = self.stdin_payload.as_mut() {
            zeroize_bytes(payload);
        }
    }
}

/// Raw process result returned by a [`KeychainCommandRunner`].
///
/// `Debug` redacts both `stdout` and `stderr` because lookup responses contain
/// secret material and stderr from third-party tools must not be trusted.
#[derive(Clone, PartialEq, Eq)]
pub struct KeychainCommandOutput {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl fmt::Debug for KeychainCommandOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeychainCommandOutput")
            .field("exit_code", &self.exit_code)
            .field("stdout_len", &self.stdout.len())
            .field("stderr_len", &self.stderr.len())
            .finish()
    }
}

impl Drop for KeychainCommandOutput {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.stdout);
        zeroize_bytes(&mut self.stderr);
    }
}

/// Transport error raised when spawning or communicating with the OS keychain CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandSpawnError {
    NotFound,
    PermissionDenied,
    TimedOut,
    OutputTruncated,
    Io,
}

/// Abstraction over OS process execution for native keychain CLIs.
pub trait KeychainCommandRunner: Send + Sync {
    fn run(&self, spec: &KeychainCommandSpec) -> Result<KeychainCommandOutput, CommandSpawnError>;
}

/// Production runner that spawns native OS keychain CLIs with a strict
/// allowlisted environment, stdin piping, and the default bounded timeout
/// ([`DEFAULT_KEYCHAIN_COMMAND_TIMEOUT`]).
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessKeychainRunner;

impl ProcessKeychainRunner {
    /// Creates a bounded process runner using an explicit per-command deadline.
    pub const fn with_timeout(timeout: Duration) -> BoundedProcessKeychainRunner {
        BoundedProcessKeychainRunner::new(timeout)
    }
}

impl KeychainCommandRunner for ProcessKeychainRunner {
    fn run(&self, spec: &KeychainCommandSpec) -> Result<KeychainCommandOutput, CommandSpawnError> {
        BoundedProcessKeychainRunner::default().run(spec)
    }
}

/// Process runner that enforces an explicit bounded wall-clock timeout on
/// native OS keychain CLI subprocesses, killing the process group and zeroing
/// captured buffers if the deadline expires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundedProcessKeychainRunner {
    timeout: Duration,
}

impl BoundedProcessKeychainRunner {
    pub const fn new(timeout: Duration) -> Self {
        Self { timeout }
    }

    pub const fn timeout(self) -> Duration {
        self.timeout
    }
}

impl Default for BoundedProcessKeychainRunner {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_KEYCHAIN_COMMAND_TIMEOUT,
        }
    }
}

struct ZeroizingBuffer(Vec<u8>);

impl Drop for ZeroizingBuffer {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.0);
    }
}

struct PipeReadOutcome {
    buf: ZeroizingBuffer,
    truncated: bool,
    io_error: bool,
}

impl KeychainCommandRunner for BoundedProcessKeychainRunner {
    fn run(&self, spec: &KeychainCommandSpec) -> Result<KeychainCommandOutput, CommandSpawnError> {
        let mut command = Command::new(&spec.program);
        command
            .args(&spec.args)
            .env_clear()
            .envs(&spec.env)
            .stdin(if spec.stdin_payload.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // Isolate the child into its own process group on Unix so forced
        // timeout termination reaps both the CLI and any descendants holding
        // inherited pipe descriptors.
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

        let effective_timeout = if self.timeout.is_zero() {
            Duration::from_millis(1)
        } else {
            self.timeout
        };
        let deadline = Instant::now() + effective_timeout;

        let (stdin_tx, stdin_rx) = mpsc::channel::<io::Result<()>>();
        let (stdout_tx, stdout_rx) = mpsc::channel::<PipeReadOutcome>();
        let (stderr_tx, stderr_rx) = mpsc::channel::<PipeReadOutcome>();

        let stdin_join = if let Some(payload) = spec.stdin_payload.as_deref() {
            let owned_payload = ZeroizingBuffer(payload.to_vec());
            Some(std::thread::spawn(move || {
                let mut result = Ok(());
                if let Some(mut stdin) = stdin_handle {
                    if let Err(err) = stdin.write_all(&owned_payload.0) {
                        if err.kind() != io::ErrorKind::BrokenPipe {
                            result = Err(err);
                        }
                    }
                    let _ = stdin.flush();
                }
                drop(owned_payload);
                let _ = stdin_tx.send(result);
            }))
        } else {
            drop(stdin_handle);
            let _ = stdin_tx.send(Ok(()));
            None
        };

        let stdout_join = std::thread::spawn(move || {
            let outcome = read_bounded_pipe(stdout_handle, MAX_KEYCHAIN_OUTPUT_BYTES);
            let _ = stdout_tx.send(outcome);
        });

        let stderr_join = std::thread::spawn(move || {
            let outcome = read_bounded_pipe(stderr_handle, MAX_KEYCHAIN_OUTPUT_BYTES);
            let _ = stderr_tx.send(outcome);
        });

        let mut exit_code = None;
        let mut timed_out = false;
        let mut wait_error: Option<io::Error> = None;

        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_code = status.code();
                    break;
                }
                Ok(None) => {}
                Err(err) => {
                    wait_error = Some(err);
                    terminate_keychain_child(child_pid, &mut child);
                    break;
                }
            }

            let now = Instant::now();
            if now >= deadline {
                timed_out = true;
                terminate_keychain_child(child_pid, &mut child);
                break;
            }

            let remaining = deadline.saturating_duration_since(now);
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }

        // Wait for stdio completion strictly within a bounded window so an
        // orphaned descendant outside the child's process group holding pipe
        // write descriptors open can never hang the caller indefinitely.
        let pipe_grace = if timed_out || wait_error.is_some() {
            KEYCHAIN_POST_KILL_PIPE_GRACE
        } else {
            KEYCHAIN_POST_EXIT_PIPE_GRACE
        };
        let pipe_deadline = Instant::now() + pipe_grace;

        let mut stdout_outcome = recv_until(&stdout_rx, pipe_deadline);
        let mut stderr_outcome = recv_until(&stderr_rx, pipe_deadline);
        let mut stdin_outcome = recv_until(&stdin_rx, pipe_deadline);

        if stdout_outcome.is_none() || stderr_outcome.is_none() || stdin_outcome.is_none() {
            // An orphaned descendant still holds inherited pipe descriptors;
            // signal the process group again and give one short final drain.
            let _ = kill_keychain_process_group(child_pid);
            let final_deadline = Instant::now() + Duration::from_millis(50);
            if stdout_outcome.is_none() {
                stdout_outcome = recv_until(&stdout_rx, final_deadline);
            }
            if stderr_outcome.is_none() {
                stderr_outcome = recv_until(&stderr_rx, final_deadline);
            }
            if stdin_outcome.is_none() {
                stdin_outcome = recv_until(&stdin_rx, final_deadline);
            }
        }

        // Only join threads that have already completed their send so an
        // external descendant keeping a pipe open never deadlocks `run`.
        // Any still-blocked reader thread owns a `ZeroizingBuffer` that zeroes
        // captured bytes automatically when EOF eventually arrives.
        if stdout_outcome.is_some() {
            let _ = stdout_join.join();
        }
        if stderr_outcome.is_some() {
            let _ = stderr_join.join();
        }
        if stdin_outcome.is_some() {
            if let Some(handle) = stdin_join {
                let _ = handle.join();
            }
        }

        if timed_out {
            drop(stdout_outcome);
            drop(stderr_outcome);
            return Err(CommandSpawnError::TimedOut);
        }
        if let Some(err) = wait_error {
            drop(stdout_outcome);
            drop(stderr_outcome);
            return Err(map_spawn_io_error(err));
        }

        // If any pipe thread failed to drain within the bounded grace window,
        // fail closed as TimedOut without returning partial secret bytes.
        let (Some(mut stdout_res), Some(mut stderr_res), Some(write_res)) =
            (stdout_outcome, stderr_outcome, stdin_outcome)
        else {
            return Err(CommandSpawnError::TimedOut);
        };

        // Fail closed on truncated output or pipe I/O errors so truncated
        // stdout can never be accepted as a valid secret value.
        if stdout_res.truncated || stderr_res.truncated {
            drop(stdout_res);
            drop(stderr_res);
            return Err(CommandSpawnError::OutputTruncated);
        }
        if stdout_res.io_error || stderr_res.io_error {
            drop(stdout_res);
            drop(stderr_res);
            return Err(CommandSpawnError::Io);
        }

        let wrapped_output = KeychainCommandOutput {
            exit_code,
            stdout: std::mem::take(&mut stdout_res.buf.0),
            stderr: std::mem::take(&mut stderr_res.buf.0),
        };
        drop(stdout_res);
        drop(stderr_res);

        if let Err(err) = write_res {
            drop(wrapped_output);
            return Err(map_spawn_io_error(err));
        }

        Ok(wrapped_output)
    }
}

fn recv_until<T>(rx: &mpsc::Receiver<T>, deadline: Instant) -> Option<T> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        rx.try_recv().ok()
    } else {
        rx.recv_timeout(remaining).ok()
    }
}

fn read_bounded_pipe<R: Read>(mut reader: Option<R>, max_bytes: usize) -> PipeReadOutcome {
    let mut out = ZeroizingBuffer(Vec::new());
    let Some(mut pipe) = reader.take() else {
        return PipeReadOutcome {
            buf: out,
            truncated: false,
            io_error: false,
        };
    };
    let mut chunk = ZeroizingBuffer(vec![0u8; 4_096]);
    let mut truncated = false;
    let mut io_error = false;
    loop {
        match pipe.read(&mut chunk.0) {
            Ok(0) => break,
            Ok(n) => {
                let remaining = max_bytes.saturating_sub(out.0.len());
                if n > remaining {
                    truncated = true;
                    chunk.0[..n].fill(0);
                    zeroize_bytes(&mut out.0);
                    out.0.clear();
                    break;
                }
                out.0.extend_from_slice(&chunk.0[..n]);
                chunk.0[..n].fill(0);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                io_error = true;
                zeroize_bytes(&mut out.0);
                out.0.clear();
                break;
            }
        }
    }
    drop(chunk);
    PipeReadOutcome {
        buf: out,
        truncated,
        io_error,
    }
}

fn terminate_keychain_child(child_pid: u32, child: &mut std::process::Child) {
    let _ = kill_keychain_process_group(child_pid);
    let _ = child.kill();
    let _ = child.wait();
}

fn kill_keychain_process_group(child_pid: u32) -> bool {
    #[cfg(unix)]
    {
        if child_pid == 0 {
            return false;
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
                Ok(status) if status.success() => return true,
                Ok(_) => return false,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return false,
            }
        }
        false
    }
    #[cfg(not(unix))]
    {
        let _ = child_pid;
        false
    }
}

fn map_spawn_io_error(err: io::Error) -> CommandSpawnError {
    match err.kind() {
        io::ErrorKind::NotFound => CommandSpawnError::NotFound,
        io::ErrorKind::PermissionDenied => CommandSpawnError::PermissionDenied,
        _ => CommandSpawnError::Io,
    }
}

/// Pure allowlist filter retaining only non-empty variables in
/// [`ALLOWED_KEYCHAIN_ENV_VARS`].
pub fn filter_keychain_env<I, K, V>(vars: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut env = BTreeMap::new();
    for (key, value) in vars {
        let key_str = key.as_ref();
        let val_str = value.as_ref();
        if !val_str.is_empty() && ALLOWED_KEYCHAIN_ENV_VARS.contains(&key_str) {
            env.insert(key_str.to_string(), val_str.to_string());
        }
    }
    env
}

/// Collects only the safe, non-secret OS keychain environment variables from the
/// current process environment.
pub fn sanitized_keychain_env() -> BTreeMap<String, String> {
    filter_keychain_env(std::env::vars())
}

/// Native OS credential-store client executing `security -i` on macOS or
/// `secret-tool` on Linux with secrets passed strictly on `stdin`.
#[derive(Clone)]
pub struct OsKeyringClient {
    backend: KeychainBackendKind,
    runner: Arc<dyn KeychainCommandRunner>,
    env_override: Option<BTreeMap<String, String>>,
}

impl fmt::Debug for OsKeyringClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OsKeyringClient")
            .field("backend", &self.backend)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveBackend {
    MacOsKeychain,
    LinuxSecretTool,
}

impl OsKeyringClient {
    /// Creates an OS keyring client for the current host operating system.
    pub fn system_default() -> Self {
        Self {
            backend: KeychainBackendKind::detect_live_platform(),
            runner: Arc::new(ProcessKeychainRunner),
            env_override: None,
        }
    }

    /// Creates an OS keyring client targeting an explicit backend and runner
    /// (used for deterministic cross-platform testing).
    pub fn with_runner(
        backend: KeychainBackendKind,
        runner: Arc<dyn KeychainCommandRunner>,
    ) -> Self {
        Self {
            backend,
            runner,
            env_override: Some(BTreeMap::new()),
        }
    }

    pub const fn backend(&self) -> KeychainBackendKind {
        self.backend
    }

    /// Stores or updates a secret behind `(owner, vault_ref)` exclusively over stdin.
    pub fn store(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
        secret: &SecretValue,
    ) -> Result<(), BrokerError> {
        let spec = self.build_store_spec(owner, vault_ref, secret)?;
        let output = self.exec(&spec)?;
        if output.exit_code == Some(0) {
            return Ok(());
        }
        Err(self.classify_failure(&output))
    }

    /// Resolves a secret for `(owner, vault_ref)` from the native OS store.
    pub fn resolve(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
    ) -> Result<SecretValue, BrokerError> {
        let spec = self.build_lookup_spec(owner, vault_ref)?;
        let output = self.exec(&spec)?;
        if output.exit_code == Some(0) {
            return self.parse_lookup_stdout(&output.stdout, vault_ref);
        }
        if self.is_not_found(&output) {
            return Err(BrokerError::NotFound {
                vault_ref: vault_ref.clone(),
            });
        }
        Err(self.classify_failure(&output))
    }

    /// Deletes a secret for `(owner, vault_ref)` from the native OS store.
    pub fn delete(&self, owner: &PrincipalId, vault_ref: &VaultRef) -> Result<(), BrokerError> {
        let spec = self.build_delete_spec(owner, vault_ref)?;
        let output = self.exec(&spec)?;
        if output.exit_code == Some(0) {
            return Ok(());
        }
        if self.is_not_found(&output) {
            return Err(BrokerError::NotFound {
                vault_ref: vault_ref.clone(),
            });
        }
        Err(self.classify_failure(&output))
    }

    /// Probes whether the native OS credential store CLI is reachable (on Linux
    /// `secret-tool`, this also verifies the Secret Service session daemon is
    /// unlocked; on macOS, `security default-keychain` checks CLI and default
    /// keychain reachability while unlock enforcement occurs on item access).
    pub fn health_check(&self) -> Result<(), BrokerError> {
        let spec = self.build_health_spec()?;
        let output = self.exec(&spec)?;
        if output.exit_code == Some(0) {
            return Ok(());
        }
        // `secret-tool lookup` for the sentinel probe returns not-found when the
        // keyring daemon is reachable and unlocked, just missing the probe item.
        if self.backend == KeychainBackendKind::LinuxSecretTool && self.is_not_found(&output) {
            return Ok(());
        }
        Err(self.classify_failure(&output))
    }

    fn effective_env(&self) -> BTreeMap<String, String> {
        match &self.env_override {
            Some(env) => env.clone(),
            None => sanitized_keychain_env(),
        }
    }

    fn account_key(owner: &PrincipalId, vault_ref: &VaultRef) -> String {
        format!("{}:{}", owner.as_str(), vault_ref.as_str())
    }

    fn live_backend(&self) -> Result<LiveBackend, BrokerError> {
        match self.backend {
            KeychainBackendKind::MacOsKeychain => Ok(LiveBackend::MacOsKeychain),
            KeychainBackendKind::LinuxSecretTool => Ok(LiveBackend::LinuxSecretTool),
            KeychainBackendKind::SyntheticVault | KeychainBackendKind::Unsupported => {
                Err(BrokerError::store_unavailable(
                    self.backend,
                    StoreUnavailableReason::UnsupportedPlatform,
                ))
            }
        }
    }

    fn push_secret_tool_attrs(args: &mut Vec<String>, owner: &PrincipalId, vault_ref: &VaultRef) {
        args.extend([
            "application".to_string(),
            SECRET_TOOL_APPLICATION.to_string(),
            "service".to_string(),
            KEYCHAIN_SERVICE_NAME.to_string(),
            "principal".to_string(),
            owner.as_str().to_string(),
            "vault_ref".to_string(),
            vault_ref.as_str().to_string(),
        ]);
    }

    fn build_store_spec(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
        secret: &SecretValue,
    ) -> Result<KeychainCommandSpec, BrokerError> {
        match self.live_backend()? {
            LiveBackend::MacOsKeychain => {
                // Pass a versioned hex envelope (`tqv1:<hex>`) directly into the
                // zeroed `stdin_payload` buffer so arbitrary characters cannot
                // inject commands into `security -i` and literal `0x...` secrets
                // round-trip unambiguously without intermediate heap copies.
                let account = Self::account_key(owner, vault_ref);
                let secret_bytes = secret.as_bytes();
                let mut stdin_payload = Vec::with_capacity(
                    64 + KEYCHAIN_SERVICE_NAME.len()
                        + account.len()
                        + MACOS_SECRET_ENVELOPE_PREFIX.len()
                        + secret_bytes.len() * 2,
                );
                stdin_payload.extend_from_slice(b"add-generic-password -U -s ");
                stdin_payload.extend_from_slice(KEYCHAIN_SERVICE_NAME.as_bytes());
                stdin_payload.extend_from_slice(b" -a ");
                stdin_payload.extend_from_slice(account.as_bytes());
                stdin_payload.extend_from_slice(b" -w ");
                stdin_payload.extend_from_slice(MACOS_SECRET_ENVELOPE_PREFIX.as_bytes());
                append_hex(&mut stdin_payload, secret_bytes);
                stdin_payload.push(b'\n');

                Ok(KeychainCommandSpec {
                    program: MACOS_SECURITY_CLI_PATH.to_string(),
                    args: vec!["-i".to_string()],
                    env: self.effective_env(),
                    stdin_payload: Some(stdin_payload),
                })
            }
            LiveBackend::LinuxSecretTool => {
                let mut args = vec![
                    "store".to_string(),
                    "--label".to_string(),
                    SECRET_TOOL_LABEL.to_string(),
                ];
                Self::push_secret_tool_attrs(&mut args, owner, vault_ref);
                Ok(KeychainCommandSpec {
                    program: LINUX_SECRET_TOOL_CLI.to_string(),
                    args,
                    env: self.effective_env(),
                    stdin_payload: Some(secret.as_bytes().to_vec()),
                })
            }
        }
    }

    fn build_lookup_spec(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
    ) -> Result<KeychainCommandSpec, BrokerError> {
        match self.live_backend()? {
            LiveBackend::MacOsKeychain => {
                let account = Self::account_key(owner, vault_ref);
                let stdin_line =
                    format!("find-generic-password -w -s {KEYCHAIN_SERVICE_NAME} -a {account}\n");
                Ok(KeychainCommandSpec {
                    program: MACOS_SECURITY_CLI_PATH.to_string(),
                    args: vec!["-i".to_string()],
                    env: self.effective_env(),
                    stdin_payload: Some(stdin_line.into_bytes()),
                })
            }
            LiveBackend::LinuxSecretTool => {
                let mut args = vec!["lookup".to_string()];
                Self::push_secret_tool_attrs(&mut args, owner, vault_ref);
                Ok(KeychainCommandSpec {
                    program: LINUX_SECRET_TOOL_CLI.to_string(),
                    args,
                    env: self.effective_env(),
                    stdin_payload: None,
                })
            }
        }
    }

    fn build_delete_spec(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
    ) -> Result<KeychainCommandSpec, BrokerError> {
        match self.live_backend()? {
            LiveBackend::MacOsKeychain => {
                let account = Self::account_key(owner, vault_ref);
                let stdin_line =
                    format!("delete-generic-password -s {KEYCHAIN_SERVICE_NAME} -a {account}\n");
                Ok(KeychainCommandSpec {
                    program: MACOS_SECURITY_CLI_PATH.to_string(),
                    args: vec!["-i".to_string()],
                    env: self.effective_env(),
                    stdin_payload: Some(stdin_line.into_bytes()),
                })
            }
            LiveBackend::LinuxSecretTool => {
                let mut args = vec!["clear".to_string()];
                Self::push_secret_tool_attrs(&mut args, owner, vault_ref);
                Ok(KeychainCommandSpec {
                    program: LINUX_SECRET_TOOL_CLI.to_string(),
                    args,
                    env: self.effective_env(),
                    stdin_payload: None,
                })
            }
        }
    }

    fn build_health_spec(&self) -> Result<KeychainCommandSpec, BrokerError> {
        match self.live_backend()? {
            LiveBackend::MacOsKeychain => Ok(KeychainCommandSpec {
                program: MACOS_SECURITY_CLI_PATH.to_string(),
                args: vec!["-i".to_string()],
                env: self.effective_env(),
                stdin_payload: Some(b"default-keychain\n".to_vec()),
            }),
            LiveBackend::LinuxSecretTool => Ok(KeychainCommandSpec {
                program: LINUX_SECRET_TOOL_CLI.to_string(),
                args: vec![
                    "lookup".to_string(),
                    "application".to_string(),
                    SECRET_TOOL_APPLICATION.to_string(),
                    "service".to_string(),
                    KEYCHAIN_SERVICE_NAME.to_string(),
                    "principal".to_string(),
                    "__health_probe__".to_string(),
                    "vault_ref".to_string(),
                    "__health_probe__".to_string(),
                ],
                env: self.effective_env(),
                stdin_payload: None,
            }),
        }
    }

    fn exec(&self, spec: &KeychainCommandSpec) -> Result<KeychainCommandOutput, BrokerError> {
        self.runner.run(spec).map_err(|err| {
            let reason = match err {
                CommandSpawnError::NotFound => StoreUnavailableReason::CliMissing,
                CommandSpawnError::PermissionDenied => StoreUnavailableReason::PermissionDenied,
                CommandSpawnError::TimedOut => StoreUnavailableReason::CommandTimedOut,
                CommandSpawnError::OutputTruncated => StoreUnavailableReason::InvalidOutput,
                CommandSpawnError::Io => StoreUnavailableReason::IoError,
            };
            BrokerError::store_unavailable(self.backend, reason)
        })
    }

    fn parse_lookup_stdout(
        &self,
        stdout: &[u8],
        vault_ref: &VaultRef,
    ) -> Result<SecretValue, BrokerError> {
        let invalid_output =
            || BrokerError::store_unavailable(self.backend, StoreUnavailableReason::InvalidOutput);
        let mut raw = std::str::from_utf8(stdout).map_err(|_| invalid_output())?;
        if let Some(stripped) = raw.strip_suffix('\n') {
            raw = stripped;
        }
        if let Some(stripped) = raw.strip_suffix('\r') {
            raw = stripped;
        }
        if raw.is_empty() {
            return Err(BrokerError::NotFound {
                vault_ref: vault_ref.clone(),
            });
        }
        if self.backend == KeychainBackendKind::MacOsKeychain {
            if let Some(hex_body) = raw.strip_prefix(MACOS_SECRET_ENVELOPE_PREFIX) {
                let mut decoded = decode_hex(hex_body).ok_or_else(invalid_output)?;
                return match String::from_utf8(decoded) {
                    Ok(text) => SecretValue::new(text).map_err(|_| invalid_output()),
                    Err(err) => {
                        decoded = err.into_bytes();
                        zeroize_bytes(&mut decoded);
                        Err(invalid_output())
                    }
                };
            }
        }
        SecretValue::new(raw.to_string()).map_err(|_| invalid_output())
    }

    fn is_not_found(&self, output: &KeychainCommandOutput) -> bool {
        match self.backend {
            KeychainBackendKind::MacOsKeychain => {
                output.exit_code == Some(44)
                    || contains_ascii_ignore_case(&output.stderr, b"could not be found")
            }
            KeychainBackendKind::LinuxSecretTool => {
                output.exit_code == Some(1) && output.stderr.is_empty()
            }
            KeychainBackendKind::SyntheticVault | KeychainBackendKind::Unsupported => false,
        }
    }

    fn classify_failure(&self, output: &KeychainCommandOutput) -> BrokerError {
        let stderr = output.stderr.as_slice();
        let reason = if contains_ascii_ignore_case(stderr, b"locked")
            || contains_ascii_ignore_case(stderr, b"user interaction is not allowed")
            || (self.backend == KeychainBackendKind::MacOsKeychain && output.exit_code == Some(36))
        {
            StoreUnavailableReason::KeychainLocked
        } else if contains_ascii_ignore_case(stderr, b"denied")
            || contains_ascii_ignore_case(stderr, b"dismissed")
        {
            StoreUnavailableReason::PermissionDenied
        } else if contains_ascii_ignore_case(stderr, b"d-bus")
            || contains_ascii_ignore_case(stderr, b"dbus")
            || contains_ascii_ignore_case(stderr, b"no such interface")
            || contains_ascii_ignore_case(stderr, b"cannot autolaunch")
        {
            StoreUnavailableReason::SessionBusUnavailable
        } else {
            StoreUnavailableReason::CommandFailed {
                exit_code: output.exit_code,
            }
        };
        BrokerError::store_unavailable(self.backend, reason)
    }
}

fn contains_ascii_ignore_case(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn append_hex(out: &mut Vec<u8>, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize]);
        out.push(HEX[(b & 0x0f) as usize]);
    }
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if hex.is_empty() || hex.len() % 2 != 0 {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let Some(hi) = from_hex_nibble(pair[0]) else {
            zeroize_bytes(&mut out);
            return None;
        };
        let Some(lo) = from_hex_nibble(pair[1]) else {
            zeroize_bytes(&mut out);
            return None;
        };
        out.push((hi << 4) | lo);
    }
    Some(out)
}

const fn from_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
