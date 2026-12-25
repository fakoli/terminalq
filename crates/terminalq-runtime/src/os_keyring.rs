//! Native OS credential-store CLI adapter for live mode (`security -i` on macOS
//! Keychain and `secret-tool` on Linux Secret Service).
//!
//! Secret material is transmitted exclusively over child-process `stdin` and
//! never placed in `argv`, process environment variables, error messages, logs
//! or plaintext fallback files. Any missing, locked or failing OS store fails
//! closed with [`StoreUnavailableReason`].

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use terminalq_domain::identity::PrincipalId;

use crate::credential_broker::{BrokerError, SecretValue, VaultRef};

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
            Self::IoError => "io_error",
            Self::InvalidOutput => "invalid_output",
            Self::UnsupportedPlatform => "unsupported_platform",
            Self::SyntheticStoreLocked => "synthetic_store_locked",
        }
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
            payload.fill(0);
            std::hint::black_box(&*payload);
            payload.clear();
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
        self.stdout.fill(0);
        std::hint::black_box(&self.stdout);
        self.stdout.clear();
        self.stderr.fill(0);
        std::hint::black_box(&self.stderr);
        self.stderr.clear();
    }
}

/// Transport error raised when spawning or communicating with the OS keychain CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandSpawnError {
    NotFound,
    PermissionDenied,
    Io,
}

/// Abstraction over OS process execution for native keychain CLIs.
pub trait KeychainCommandRunner: Send + Sync {
    fn run(&self, spec: &KeychainCommandSpec) -> Result<KeychainCommandOutput, CommandSpawnError>;
}

/// Production runner that spawns native OS keychain CLIs with a strict
/// allowlisted environment and stdin piping.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessKeychainRunner;

impl KeychainCommandRunner for ProcessKeychainRunner {
    fn run(&self, spec: &KeychainCommandSpec) -> Result<KeychainCommandOutput, CommandSpawnError> {
        let mut command = Command::new(&spec.program);
        command
            .args(&spec.args)
            .env_clear()
            .envs(&spec.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = command.spawn().map_err(map_spawn_io_error)?;

        if let Some(payload) = spec.stdin_payload.as_deref()
            && let Some(mut stdin) = child.stdin.take()
        {
            stdin.write_all(payload).map_err(map_spawn_io_error)?;
            stdin.flush().map_err(map_spawn_io_error)?;
        }

        let output = child.wait_with_output().map_err(map_spawn_io_error)?;
        Ok(KeychainCommandOutput {
            exit_code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

fn map_spawn_io_error(err: io::Error) -> CommandSpawnError {
    match err.kind() {
        io::ErrorKind::NotFound => CommandSpawnError::NotFound,
        io::ErrorKind::PermissionDenied => CommandSpawnError::PermissionDenied,
        _ => CommandSpawnError::Io,
    }
}

/// Collects only the safe, non-secret OS keychain environment variables from the
/// current process environment.
pub fn sanitized_keychain_env() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in ALLOWED_KEYCHAIN_ENV_VARS {
        if let Ok(value) = std::env::var(key)
            && !value.is_empty()
        {
            env.insert((*key).to_string(), value);
        }
    }
    env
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

    /// Probes whether the native OS credential store CLI is reachable and unlocked.
    pub fn health_check(&self) -> Result<(), BrokerError> {
        let spec = self.build_health_spec()?;
        let output = self.exec(&spec)?;
        if output.exit_code == Some(0) {
            return Ok(());
        }
        // `secret-tool lookup` for a sentinel probe returns exit 1 with empty stderr
        // when the keyring daemon is reachable and unlocked, just missing the probe item.
        if self.backend == KeychainBackendKind::LinuxSecretTool
            && output.exit_code == Some(1)
            && output.stderr.is_empty()
        {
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

    fn build_store_spec(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
        secret: &SecretValue,
    ) -> Result<KeychainCommandSpec, BrokerError> {
        match self.backend {
            KeychainBackendKind::MacOsKeychain => {
                // Pass secret exclusively on stdin as hex (`-X`) so arbitrary characters
                // cannot inject extra commands into `security -i`.
                let account = Self::account_key(owner, vault_ref);
                let hex_secret = encode_hex(secret.as_bytes());
                let stdin_line = format!(
                    "add-generic-password -U -s {KEYCHAIN_SERVICE_NAME} -a {account} -X {hex_secret}\n"
                );
                Ok(KeychainCommandSpec {
                    program: MACOS_SECURITY_CLI_PATH.to_string(),
                    args: vec!["-i".to_string()],
                    env: self.effective_env(),
                    stdin_payload: Some(stdin_line.into_bytes()),
                })
            }
            KeychainBackendKind::LinuxSecretTool => Ok(KeychainCommandSpec {
                program: LINUX_SECRET_TOOL_CLI.to_string(),
                args: vec![
                    "store".to_string(),
                    "--label".to_string(),
                    SECRET_TOOL_LABEL.to_string(),
                    "application".to_string(),
                    SECRET_TOOL_APPLICATION.to_string(),
                    "service".to_string(),
                    KEYCHAIN_SERVICE_NAME.to_string(),
                    "principal".to_string(),
                    owner.as_str().to_string(),
                    "vault_ref".to_string(),
                    vault_ref.as_str().to_string(),
                ],
                env: self.effective_env(),
                stdin_payload: Some(secret.as_bytes().to_vec()),
            }),
            KeychainBackendKind::SyntheticVault | KeychainBackendKind::Unsupported => {
                Err(BrokerError::store_unavailable(
                    self.backend,
                    StoreUnavailableReason::UnsupportedPlatform,
                    Vec::new(),
                ))
            }
        }
    }

    fn build_lookup_spec(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
    ) -> Result<KeychainCommandSpec, BrokerError> {
        match self.backend {
            KeychainBackendKind::MacOsKeychain => {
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
            KeychainBackendKind::LinuxSecretTool => Ok(KeychainCommandSpec {
                program: LINUX_SECRET_TOOL_CLI.to_string(),
                args: vec![
                    "lookup".to_string(),
                    "application".to_string(),
                    SECRET_TOOL_APPLICATION.to_string(),
                    "service".to_string(),
                    KEYCHAIN_SERVICE_NAME.to_string(),
                    "principal".to_string(),
                    owner.as_str().to_string(),
                    "vault_ref".to_string(),
                    vault_ref.as_str().to_string(),
                ],
                env: self.effective_env(),
                stdin_payload: None,
            }),
            KeychainBackendKind::SyntheticVault | KeychainBackendKind::Unsupported => {
                Err(BrokerError::store_unavailable(
                    self.backend,
                    StoreUnavailableReason::UnsupportedPlatform,
                    Vec::new(),
                ))
            }
        }
    }

    fn build_delete_spec(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
    ) -> Result<KeychainCommandSpec, BrokerError> {
        match self.backend {
            KeychainBackendKind::MacOsKeychain => {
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
            KeychainBackendKind::LinuxSecretTool => Ok(KeychainCommandSpec {
                program: LINUX_SECRET_TOOL_CLI.to_string(),
                args: vec![
                    "clear".to_string(),
                    "application".to_string(),
                    SECRET_TOOL_APPLICATION.to_string(),
                    "service".to_string(),
                    KEYCHAIN_SERVICE_NAME.to_string(),
                    "principal".to_string(),
                    owner.as_str().to_string(),
                    "vault_ref".to_string(),
                    vault_ref.as_str().to_string(),
                ],
                env: self.effective_env(),
                stdin_payload: None,
            }),
            KeychainBackendKind::SyntheticVault | KeychainBackendKind::Unsupported => {
                Err(BrokerError::store_unavailable(
                    self.backend,
                    StoreUnavailableReason::UnsupportedPlatform,
                    Vec::new(),
                ))
            }
        }
    }

    fn build_health_spec(&self) -> Result<KeychainCommandSpec, BrokerError> {
        match self.backend {
            KeychainBackendKind::MacOsKeychain => Ok(KeychainCommandSpec {
                program: MACOS_SECURITY_CLI_PATH.to_string(),
                args: vec!["-i".to_string()],
                env: self.effective_env(),
                stdin_payload: Some(b"default-keychain\n".to_vec()),
            }),
            KeychainBackendKind::LinuxSecretTool => Ok(KeychainCommandSpec {
                program: LINUX_SECRET_TOOL_CLI.to_string(),
                args: vec![
                    "lookup".to_string(),
                    "application".to_string(),
                    SECRET_TOOL_APPLICATION.to_string(),
                    "service".to_string(),
                    KEYCHAIN_SERVICE_NAME.to_string(),
                    "vault_ref".to_string(),
                    "vlt_health_probe".to_string(),
                ],
                env: self.effective_env(),
                stdin_payload: None,
            }),
            KeychainBackendKind::SyntheticVault | KeychainBackendKind::Unsupported => {
                Err(BrokerError::store_unavailable(
                    self.backend,
                    StoreUnavailableReason::UnsupportedPlatform,
                    Vec::new(),
                ))
            }
        }
    }

    fn exec(&self, spec: &KeychainCommandSpec) -> Result<KeychainCommandOutput, BrokerError> {
        self.runner.run(spec).map_err(|err| {
            let reason = match err {
                CommandSpawnError::NotFound => StoreUnavailableReason::CliMissing,
                CommandSpawnError::PermissionDenied => StoreUnavailableReason::PermissionDenied,
                CommandSpawnError::Io => StoreUnavailableReason::IoError,
            };
            BrokerError::store_unavailable(self.backend, reason, Vec::new())
        })
    }

    fn parse_lookup_stdout(
        &self,
        stdout: &[u8],
        vault_ref: &VaultRef,
    ) -> Result<SecretValue, BrokerError> {
        let mut raw = std::str::from_utf8(stdout).map_err(|_| {
            BrokerError::store_unavailable(
                self.backend,
                StoreUnavailableReason::InvalidOutput,
                Vec::new(),
            )
        })?;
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
        // macOS `security find-generic-password -w` may emit raw UTF-8 or a
        // `0x`-prefixed hex payload when non-ASCII bytes were stored via `-X`.
        if self.backend == KeychainBackendKind::MacOsKeychain
            && let Some(hex_body) = raw.strip_prefix("0x")
            && let Some(decoded) = decode_hex(hex_body)
            && let Ok(text) = String::from_utf8(decoded)
        {
            return SecretValue::new(text);
        }
        SecretValue::new(raw.to_string())
    }

    fn is_not_found(&self, output: &KeychainCommandOutput) -> bool {
        let stderr_lower = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        match self.backend {
            KeychainBackendKind::MacOsKeychain => {
                output.exit_code == Some(44)
                    || stderr_lower.contains("could not be found")
                    || stderr_lower.contains("item could not be found")
            }
            KeychainBackendKind::LinuxSecretTool => {
                output.exit_code == Some(1) && output.stderr.is_empty()
            }
            KeychainBackendKind::SyntheticVault | KeychainBackendKind::Unsupported => false,
        }
    }

    fn classify_failure(&self, output: &KeychainCommandOutput) -> BrokerError {
        let stderr_lower = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        let reason = if stderr_lower.contains("locked")
            || stderr_lower.contains("user interaction is not allowed")
            || output.exit_code == Some(36)
        {
            StoreUnavailableReason::KeychainLocked
        } else if stderr_lower.contains("permission denied")
            || stderr_lower.contains("denied")
            || stderr_lower.contains("dismissed")
        {
            StoreUnavailableReason::PermissionDenied
        } else if stderr_lower.contains("d-bus")
            || stderr_lower.contains("dbus")
            || stderr_lower.contains("no such interface")
            || stderr_lower.contains("cannot autolaunch")
        {
            StoreUnavailableReason::SessionBusUnavailable
        } else {
            StoreUnavailableReason::CommandFailed {
                exit_code: output.exit_code,
            }
        };
        BrokerError::store_unavailable(self.backend, reason, Vec::new())
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if hex.is_empty() || hex.len() % 2 != 0 {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = from_hex_nibble(pair[0])?;
        let lo = from_hex_nibble(pair[1])?;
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
