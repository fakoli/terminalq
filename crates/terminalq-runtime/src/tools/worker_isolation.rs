//! Core fail-closed container worker isolation contracts, validated execution
//! specifications, sanitized failure receipts, tool availability tracking and
//! the async [`WorkerExecutor`] trait (R010, D006, D010).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use terminalq_domain::bot::{ToolId, ToolVersion};
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::policy::contains_sensitive_marker;
use tokio::sync::Notify;

use crate::tools::broker::{MAX_OUTCOME_SUMMARY_LEN, ToolCallStatus};
use crate::tools::evidence::{EvidenceId, ExecutionMode, ToolCallId};
use crate::tools::manifest::{
    ToolManifestKey, ToolResourceLimits, contains_personal_path_or_userinfo,
    validate_canonical_utc_timestamp,
};
use crate::tools::worker_auth_broker::{WorkerAuthError, WorkerAuthHandle, serde_bot_run_id};

/// Maximum canonical input JSON payload forwarded over worker `stdin` (1 MiB).
pub const MAX_WORKER_INPUT_BYTES: usize = 1_048_576;

/// Maximum number of container entrypoint arguments permitted per invocation.
pub const MAX_WORKER_ENTRYPOINT_ARGS: usize = 64;

/// Maximum byte length of a single container entrypoint argument.
pub const MAX_WORKER_ARG_BYTES: usize = 1_024;

/// Maximum number of extra read-only mounts per invocation.
pub const MAX_EXTRA_READ_ONLY_MOUNTS: usize = 8;

/// Maximum number of explicit non-secret worker environment variables.
pub const MAX_WORKER_ENV_VARS: usize = 32;

/// Maximum number of opaque worker auth handles attached to a single call.
pub const MAX_WORKER_AUTH_HANDLES: usize = 16;

/// Maximum ASCII byte length of a validated container image reference.
pub const MAX_CONTAINER_IMAGE_REF_LEN: usize = 256;

/// Canonical container mount point for the scoped ephemeral working directory.
pub const CONTAINER_WORKDIR_PATH: &str = "/work";

/// Environment variable inside the container listing comma-separated opaque
/// `whd_*` handles (never secret values).
pub const WORKER_AUTH_HANDLES_ENV_VAR: &str = "TERMINALQ_AUTH_HANDLES";

/// Dyn-compatible boxed future type for [`WorkerExecutor`] with zero external
/// macro crates.
pub type WorkerBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Supported host operating system platforms for container worker isolation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostPlatform {
    Linux,
    MacOs,
    Unsupported,
}

impl HostPlatform {
    /// Detects the active host platform at compile time.
    pub const fn current() -> Self {
        if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Unsupported
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::MacOs => "macos",
            Self::Unsupported => "unsupported",
        }
    }
}

impl fmt::Display for HostPlatform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Supported OCI container runtime CLIs on macOS and Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerRuntimeKind {
    Docker,
    Podman,
    AppleContainer,
}

impl ContainerRuntimeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
            Self::AppleContainer => "apple_container",
        }
    }

    /// Default CLI executable name for this runtime.
    pub const fn default_binary(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
            Self::AppleContainer => "container",
        }
    }

    /// Returns true if this container runtime is supported on `platform`.
    pub const fn supported_on(self, platform: HostPlatform) -> bool {
        matches!(
            (self, platform),
            (
                Self::Docker | Self::Podman,
                HostPlatform::Linux | HostPlatform::MacOs
            ) | (Self::AppleContainer, HostPlatform::MacOs)
        )
    }
}

impl fmt::Display for ContainerRuntimeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured, secret-free reason why enforceable container isolation could not
/// be verified or applied on the host platform.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationUnavailableReason {
    UnsupportedPlatform,
    RuntimeNotSupportedOnPlatform,
    RuntimeBinaryMissing,
    RuntimeDaemonUnavailable,
    ReadOnlyRootFsUnsupported,
    NetworkNoneUnsupported,
    ResourceLimitsUnsupported,
    EphemeralWorkdirFailed,
    IsolationRequiredByPolicy,
    RuntimeProbeTimedOut,
    RuntimeProbeFailed { exit_code: Option<i32> },
}

impl IsolationUnavailableReason {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedPlatform => "unsupported_platform",
            Self::RuntimeNotSupportedOnPlatform => "runtime_not_supported_on_platform",
            Self::RuntimeBinaryMissing => "runtime_binary_missing",
            Self::RuntimeDaemonUnavailable => "runtime_daemon_unavailable",
            Self::ReadOnlyRootFsUnsupported => "read_only_root_fs_unsupported",
            Self::NetworkNoneUnsupported => "network_none_unsupported",
            Self::ResourceLimitsUnsupported => "resource_limits_unsupported",
            Self::EphemeralWorkdirFailed => "ephemeral_workdir_failed",
            Self::IsolationRequiredByPolicy => "isolation_required_by_policy",
            Self::RuntimeProbeTimedOut => "runtime_probe_timed_out",
            Self::RuntimeProbeFailed { .. } => "runtime_probe_failed",
        }
    }
}

impl fmt::Display for IsolationUnavailableReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => {
                f.write_str("host platform does not support enforceable container worker isolation")
            }
            Self::RuntimeNotSupportedOnPlatform => {
                f.write_str("configured container runtime is not supported on this host platform")
            }
            Self::RuntimeBinaryMissing => {
                f.write_str("no supported OCI container runtime CLI was found on host PATH")
            }
            Self::RuntimeDaemonUnavailable => {
                f.write_str("container runtime daemon or service is unavailable")
            }
            Self::ReadOnlyRootFsUnsupported => {
                f.write_str("container runtime does not advertise read-only rootfs enforcement")
            }
            Self::NetworkNoneUnsupported => {
                f.write_str("container runtime does not advertise --network=none isolation")
            }
            Self::ResourceLimitsUnsupported => f.write_str(
                "container runtime does not advertise CPU, memory and PID limit enforcement",
            ),
            Self::EphemeralWorkdirFailed => {
                f.write_str("could not provision scoped ephemeral working directory")
            }
            Self::IsolationRequiredByPolicy => {
                f.write_str("container isolation is mandatory and cannot be bypassed")
            }
            Self::RuntimeProbeTimedOut => {
                f.write_str("container runtime verification probe timed out")
            }
            Self::RuntimeProbeFailed { exit_code } => match exit_code {
                Some(code) => {
                    write!(
                        f,
                        "container runtime verification probe exited with status {code}"
                    )
                }
                None => f.write_str("container runtime verification probe terminated by signal"),
            },
        }
    }
}

/// Resource ceiling category breached during worker execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceLimitKind {
    Cpu,
    Memory,
    Pids,
    WallClock,
    OutputBytes,
}

impl ResourceLimitKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Memory => "memory",
            Self::Pids => "pids",
            Self::WallClock => "wall_clock",
            Self::OutputBytes => "output_bytes",
        }
    }
}

impl fmt::Display for ResourceLimitKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Terminal disposition recorded in a sanitized [`WorkerExecutionReceipt`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerTerminationReason {
    Completed,
    NonZeroExit { exit_code: i32 },
    TerminatedBySignal,
    TimedOut,
    Cancelled,
    OutputLimitExceeded,
    MemoryLimitExceeded,
    PidLimitExceeded,
    SpawnFailed,
    InvalidOutput,
}

impl WorkerTerminationReason {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::NonZeroExit { .. } => "non_zero_exit",
            Self::TerminatedBySignal => "terminated_by_signal",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
            Self::OutputLimitExceeded => "output_limit_exceeded",
            Self::MemoryLimitExceeded => "memory_limit_exceeded",
            Self::PidLimitExceeded => "pid_limit_exceeded",
            Self::SpawnFailed => "spawn_failed",
            Self::InvalidOutput => "invalid_output",
        }
    }

    pub const fn to_tool_call_status(&self) -> ToolCallStatus {
        match self {
            Self::Completed => ToolCallStatus::Completed,
            Self::TimedOut => ToolCallStatus::TimedOut,
            Self::Cancelled => ToolCallStatus::Cancelled,
            Self::NonZeroExit { .. }
            | Self::TerminatedBySignal
            | Self::OutputLimitExceeded
            | Self::MemoryLimitExceeded
            | Self::PidLimitExceeded
            | Self::SpawnFailed
            | Self::InvalidOutput => ToolCallStatus::Failed,
        }
    }
}

impl fmt::Display for WorkerTerminationReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

/// Access mode for a container bind mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountAccess {
    ReadOnly,
    ReadWriteScopedWorkdir,
}

/// Validated container bind mount descriptor.
///
/// `Debug` intentionally omits the raw `host_path` so personal home paths never
/// appear in logs or diagnostics.
#[derive(Clone, PartialEq, Eq)]
pub struct ContainerMountSpec {
    pub host_path: PathBuf,
    pub container_path: String,
    pub access: MountAccess,
}

impl fmt::Debug for ContainerMountSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContainerMountSpec")
            .field("host_path", &"[REDACTED_HOST_PATH]")
            .field("container_path", &self.container_path)
            .field("access", &self.access)
            .finish()
    }
}

impl ContainerMountSpec {
    /// Constructs a validated strictly read-only bind mount for container
    /// workers.
    pub fn read_only(
        host_path: impl Into<PathBuf>,
        container_path: impl Into<String>,
    ) -> Result<Self, IsolationError> {
        let mount = Self {
            host_path: host_path.into(),
            container_path: container_path.into(),
            access: MountAccess::ReadOnly,
        };
        mount.validate_extra_read_only()?;
        Ok(mount)
    }

    /// Validates that an extra user/tool mount is strictly read-only and free
    /// of traversal, symlink escape, mount-option injection, `/work` shadowing,
    /// or sensitive host/container paths.
    pub fn validate_extra_read_only(&self) -> Result<(), IsolationError> {
        if self.access != MountAccess::ReadOnly {
            return Err(IsolationError::UnsafeMountConfiguration {
                reason: "extra container mounts must be strictly read-only",
            });
        }
        let _ = validate_host_mount_path(&self.host_path)?;
        let normalized_container = validate_container_mount_path(&self.container_path)?;
        if normalized_container == CONTAINER_WORKDIR_PATH
            || normalized_container.starts_with(&format!("{CONTAINER_WORKDIR_PATH}/"))
        {
            return Err(IsolationError::UnsafeMountConfiguration {
                reason: "extra mounts may not shadow or nest under the scoped /work directory",
            });
        }
        Ok(())
    }

    /// Returns the normalized absolute POSIX container target path after
    /// validation.
    pub fn normalized_container_path(&self) -> Result<String, IsolationError> {
        self.validate_extra_read_only()?;
        validate_container_mount_path(&self.container_path)
    }

    /// Resolves and re-validates the canonical host mount path immediately
    /// before launching the container (fail-closed if missing or symlinked into
    /// a restricted path).
    pub fn resolve_canonical_host_path(&self) -> Result<PathBuf, IsolationError> {
        self.validate_extra_read_only()?;
        let canonical = std::fs::canonicalize(&self.host_path).map_err(|_| {
            IsolationError::UnsafeMountConfiguration {
                reason: "extra read-only host mount path does not exist or cannot be canonicalized",
            }
        })?;
        validate_host_mount_path(&canonical)?;
        Ok(canonical)
    }
}

/// Validated execution specification handed to a [`WorkerExecutor`].
#[derive(Clone, PartialEq, Eq)]
pub struct WorkerExecutionSpec {
    pub call_id: ToolCallId,
    pub evidence_id: EvidenceId,
    pub run_id: BotRunId,
    pub tool_key: ToolManifestKey,
    pub execution_mode: ExecutionMode,
    pub retrieved_at: String,
    pub image: String,
    pub entrypoint_args: Vec<String>,
    pub canonical_input_json: Vec<u8>,
    pub resource_limits: ToolResourceLimits,
    pub container_isolation_required: bool,
    pub extra_read_only_mounts: Vec<ContainerMountSpec>,
    pub worker_env: BTreeMap<String, String>,
    pub auth_handles: Vec<WorkerAuthHandle>,
}

impl fmt::Debug for WorkerExecutionSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerExecutionSpec")
            .field("call_id", &self.call_id)
            .field("evidence_id", &self.evidence_id)
            .field("run_id", &self.run_id)
            .field("tool_key", &self.tool_key)
            .field("execution_mode", &self.execution_mode)
            .field("image", &self.image)
            .field("entrypoint_args_len", &self.entrypoint_args.len())
            .field("canonical_input_bytes", &self.canonical_input_json.len())
            .field("resource_limits", &self.resource_limits)
            .field(
                "container_isolation_required",
                &self.container_isolation_required,
            )
            .field("extra_read_only_mounts", &self.extra_read_only_mounts)
            .field(
                "worker_env_keys",
                &self.worker_env.keys().collect::<Vec<_>>(),
            )
            .field("auth_handles", &self.auth_handles)
            .finish()
    }
}

impl WorkerExecutionSpec {
    /// Validates every isolation, resource limit, mount, environment, argument
    /// and opaque auth-handle invariant before any container is launched.
    pub fn validate(&self, platform: HostPlatform) -> Result<(), IsolationError> {
        if !self.container_isolation_required {
            return Err(IsolationError::IsolationUnavailable {
                platform,
                runtime: None,
                reason: IsolationUnavailableReason::IsolationRequiredByPolicy,
                affected_tools: vec![self.tool_key.clone()],
            });
        }
        self.resource_limits
            .validate()
            .map_err(|err| IsolationError::InvalidResourceLimits {
                reason: err.to_string(),
            })?;
        validate_canonical_utc_timestamp(&self.retrieved_at).map_err(|_| {
            IsolationError::InvalidIsolationRequest {
                reason: "retrieved_at must be a canonical RFC 3339 UTC timestamp",
            }
        })?;
        validate_container_image_ref(&self.image)?;

        if self.canonical_input_json.len() > MAX_WORKER_INPUT_BYTES {
            return Err(IsolationError::InvalidIsolationRequest {
                reason: "canonical_input_json exceeds maximum permitted size",
            });
        }
        if self.entrypoint_args.len() > MAX_WORKER_ENTRYPOINT_ARGS {
            return Err(IsolationError::InvalidIsolationRequest {
                reason: "entrypoint_args exceeds maximum permitted argument count",
            });
        }
        for arg in &self.entrypoint_args {
            if arg.len() > MAX_WORKER_ARG_BYTES
                || arg.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n')
                || contains_sensitive_marker(arg)
                || contains_personal_path_or_userinfo(arg)
            {
                return Err(IsolationError::InvalidIsolationRequest {
                    reason: "entrypoint argument rejected by argv safety policy",
                });
            }
        }

        if self.extra_read_only_mounts.len() > MAX_EXTRA_READ_ONLY_MOUNTS {
            return Err(IsolationError::UnsafeMountConfiguration {
                reason: "extra_read_only_mounts exceeds maximum permitted mount count",
            });
        }
        let mut seen_mount_targets = BTreeSet::new();
        for mount in &self.extra_read_only_mounts {
            let normalized_target = mount.normalized_container_path()?;
            if !seen_mount_targets.insert(normalized_target) {
                return Err(IsolationError::UnsafeMountConfiguration {
                    reason: "duplicate container mount target path",
                });
            }
        }

        if self.worker_env.len() > MAX_WORKER_ENV_VARS {
            return Err(IsolationError::UnsafeEnvironmentVariable {
                key: "<count>".to_owned(),
                reason: "worker_env exceeds maximum permitted variable count",
            });
        }
        for (key, value) in &self.worker_env {
            validate_worker_env_entry(key, value)?;
        }

        if self.auth_handles.len() > MAX_WORKER_AUTH_HANDLES {
            return Err(IsolationError::InvalidIsolationRequest {
                reason: "auth_handles exceeds maximum permitted handle count",
            });
        }
        let mut seen_handles = BTreeSet::new();
        for handle in &self.auth_handles {
            let _ = WorkerAuthHandle::parse(handle.as_str())?;
            if !seen_handles.insert(handle.as_str()) {
                return Err(IsolationError::InvalidIsolationRequest {
                    reason: "duplicate worker auth handle in execution spec",
                });
            }
        }

        Ok(())
    }
}

/// Verified container isolation capabilities attested on the host platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolationCapabilityReport {
    pub platform: HostPlatform,
    pub runtime: ContainerRuntimeKind,
    pub runtime_version: String,
    pub verified_read_only_root_fs: bool,
    pub verified_network_none: bool,
    pub verified_resource_limits: bool,
    pub verified_pid_limit: bool,
}

impl IsolationCapabilityReport {
    /// Returns true only when every required container isolation primitive is
    /// verified on the host runtime.
    pub const fn is_enforceable(&self) -> bool {
        self.verified_read_only_root_fs
            && self.verified_network_none
            && self.verified_resource_limits
            && self.verified_pid_limit
    }
}

/// Sanitized, serializable receipt preserved on both successful execution and
/// limit/failure termination.
///
/// Never contains raw stdout, raw stderr, host filesystem paths, private
/// reasoning, or reusable credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerExecutionReceipt {
    pub call_id: ToolCallId,
    #[serde(with = "serde_bot_run_id")]
    pub run_id: BotRunId,
    #[serde(with = "serde_tool_id")]
    pub tool_id: ToolId,
    #[serde(with = "serde_tool_version")]
    pub tool_version: ToolVersion,
    pub platform: HostPlatform,
    pub runtime: Option<ContainerRuntimeKind>,
    pub status: ToolCallStatus,
    pub termination_reason: WorkerTerminationReason,
    pub limits_applied: ToolResourceLimits,
    pub read_only_root_fs_enforced: bool,
    pub network_none_enforced: bool,
    pub stripped_env_enforced: bool,
    pub scoped_workdir_enforced: bool,
    pub stdout_bytes_captured: usize,
    pub stderr_bytes_captured: usize,
    pub output_truncated: bool,
    pub elapsed_ms: u64,
    pub auth_handles_attached: Vec<WorkerAuthHandle>,
    pub sanitized_summary: String,
}

impl WorkerExecutionReceipt {
    /// Verifies that every textual and quantitative field obeys public-safe
    /// redaction and output-bounding invariants.
    pub fn is_sanitized(&self) -> bool {
        if self.sanitized_summary.trim().is_empty()
            || self.sanitized_summary.chars().count() > MAX_OUTCOME_SUMMARY_LEN
        {
            return false;
        }
        if self.stdout_bytes_captured > self.limits_applied.max_output_bytes
            || self
                .stdout_bytes_captured
                .saturating_add(self.stderr_bytes_captured)
                > self.limits_applied.max_output_bytes
        {
            return false;
        }
        if contains_sensitive_marker(&self.sanitized_summary)
            || contains_personal_path_or_userinfo(&self.sanitized_summary)
        {
            return false;
        }
        let lower = self.sanitized_summary.to_ascii_lowercase();
        for forbidden in [
            "stdout:",
            "stderr:",
            "<think>",
            "</think>",
            "private_reasoning",
            "raw_process_stream",
            "authorization",
            "credential",
        ] {
            if lower.contains(forbidden) {
                return false;
            }
        }
        true
    }
}

/// Bounded output returned on successful container worker execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerExecutionOutput {
    pub stdout: Vec<u8>,
    pub receipt: WorkerExecutionReceipt,
}

/// Availability status of a registered tool with respect to host container
/// worker isolation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolIsolationAvailability {
    Available,
    Unavailable { reason: IsolationUnavailableReason },
}

impl ToolIsolationAvailability {
    pub const fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }
}

/// Thread-safe tracker recording which tools are marked unavailable when
/// enforceable container isolation fails closed on the host platform.
#[derive(Debug, Default)]
pub struct ToolAvailabilityTracker {
    entries: RwLock<BTreeMap<ToolManifestKey, ToolIsolationAvailability>>,
}

impl ToolAvailabilityTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a tool as tracked (defaults to `Available` if not already
    /// tracked; preserves an existing `Unavailable` status until isolation is
    /// verified again).
    pub fn register_tool(&self, key: ToolManifestKey) {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entry(key)
            .or_insert(ToolIsolationAvailability::Available);
    }

    /// Marks the supplied tool keys unavailable with `reason`.
    pub fn mark_unavailable(
        &self,
        tools: &[ToolManifestKey],
        reason: IsolationUnavailableReason,
    ) -> Vec<ToolManifestKey> {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for key in tools {
            guard.insert(
                key.clone(),
                ToolIsolationAvailability::Unavailable {
                    reason: reason.clone(),
                },
            );
        }
        guard
            .iter()
            .filter_map(|(key, status)| (!status.is_available()).then_some(key.clone()))
            .collect()
    }

    /// Marks every tracked tool (plus `extra_tools`) unavailable and returns
    /// the deterministic sorted list of affected tools.
    pub fn mark_all_unavailable(
        &self,
        extra_tools: &[ToolManifestKey],
        reason: IsolationUnavailableReason,
    ) -> Vec<ToolManifestKey> {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for key in extra_tools {
            guard.insert(
                key.clone(),
                ToolIsolationAvailability::Unavailable {
                    reason: reason.clone(),
                },
            );
        }
        for status in guard.values_mut() {
            *status = ToolIsolationAvailability::Unavailable {
                reason: reason.clone(),
            };
        }
        guard.keys().cloned().collect()
    }

    /// Marks all tracked tools available after container isolation verification
    /// succeeds.
    pub fn mark_all_available(&self) {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for status in guard.values_mut() {
            *status = ToolIsolationAvailability::Available;
        }
    }

    /// Returns the isolation availability state of `key` (defaults to
    /// `Available` if never marked unavailable).
    pub fn status_of(&self, key: &ToolManifestKey) -> ToolIsolationAvailability {
        let guard = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(key)
            .cloned()
            .unwrap_or(ToolIsolationAvailability::Available)
    }

    /// Lists all currently unavailable tools with their structured reasons.
    pub fn unavailable_tools(&self) -> Vec<(ToolManifestKey, IsolationUnavailableReason)> {
        let guard = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .iter()
            .filter_map(|(key, status)| match status {
                ToolIsolationAvailability::Unavailable { reason } => {
                    Some((key.clone(), reason.clone()))
                }
                ToolIsolationAvailability::Available => None,
            })
            .collect()
    }
}

/// Cooperative cancellation token shared across async callers and the blocking
/// container process watchdog.
#[derive(Debug, Default, Clone)]
pub struct WorkerCancellationToken {
    cancelled: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl WorkerCancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Signals cancellation and wakes any listeners waiting on this token.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// Returns true once [`Self::cancel`] has been invoked.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Asynchronously waits until [`Self::cancel`] is invoked without missing
    /// concurrent wakeups.
    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }
}

/// Fail-closed, secret-free errors returned by [`WorkerExecutor`] and
/// `ContainerWorkerBackend`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IsolationError {
    /// Enforceable container isolation is unavailable or unverifiable on the
    /// host platform (`contracts/openapi.yaml` `RuntimeConflictProblem.code = "isolation_unavailable"`).
    IsolationUnavailable {
        platform: HostPlatform,
        runtime: Option<ContainerRuntimeKind>,
        reason: IsolationUnavailableReason,
        affected_tools: Vec<ToolManifestKey>,
    },
    InvalidIsolationRequest {
        reason: &'static str,
    },
    InvalidResourceLimits {
        reason: String,
    },
    UnsafeMountConfiguration {
        reason: &'static str,
    },
    UnsafeEnvironmentVariable {
        key: String,
        reason: &'static str,
    },
    UnsafeImageReference {
        reason: &'static str,
    },
    AuthBrokerFailed(WorkerAuthError),
    TimedOut {
        receipt: Box<WorkerExecutionReceipt>,
    },
    Cancelled {
        receipt: Box<WorkerExecutionReceipt>,
    },
    OutputLimitExceeded {
        receipt: Box<WorkerExecutionReceipt>,
    },
    ResourceLimitExceeded {
        kind: ResourceLimitKind,
        receipt: Box<WorkerExecutionReceipt>,
    },
    WorkerProcessFailed {
        receipt: Box<WorkerExecutionReceipt>,
    },
    InvalidWorkerOutput {
        receipt: Box<WorkerExecutionReceipt>,
        reason: &'static str,
    },
}

impl IsolationError {
    /// Returns the OpenAPI-aligned machine-readable error code.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::IsolationUnavailable { .. } => "isolation_unavailable",
            Self::InvalidIsolationRequest { .. } => "invalid_isolation_request",
            Self::InvalidResourceLimits { .. } => "invalid_resource_limits",
            Self::UnsafeMountConfiguration { .. } => "unsafe_mount_configuration",
            Self::UnsafeEnvironmentVariable { .. } => "unsafe_environment_variable",
            Self::UnsafeImageReference { .. } => "unsafe_image_reference",
            Self::AuthBrokerFailed(err) => err.code(),
            Self::TimedOut { .. } => "worker_timed_out",
            Self::Cancelled { .. } => "worker_cancelled",
            Self::OutputLimitExceeded { .. } => "worker_output_limit_exceeded",
            Self::ResourceLimitExceeded { .. } => "worker_resource_limit_exceeded",
            Self::WorkerProcessFailed { .. } => "worker_process_failed",
            Self::InvalidWorkerOutput { .. } => "worker_invalid_output",
        }
    }

    pub const fn is_isolation_unavailable(&self) -> bool {
        matches!(self, Self::IsolationUnavailable { .. })
    }

    /// Returns the preserved sanitized [`WorkerExecutionReceipt`] attached to
    /// execution-phase failures (timeout, cancel, output limit, resource limit,
    /// non-zero exit, invalid output).
    pub fn receipt(&self) -> Option<&WorkerExecutionReceipt> {
        match self {
            Self::TimedOut { receipt }
            | Self::Cancelled { receipt }
            | Self::OutputLimitExceeded { receipt }
            | Self::ResourceLimitExceeded { receipt, .. }
            | Self::WorkerProcessFailed { receipt }
            | Self::InvalidWorkerOutput { receipt, .. } => Some(receipt),
            _ => None,
        }
    }
}

impl From<WorkerAuthError> for IsolationError {
    fn from(value: WorkerAuthError) -> Self {
        Self::AuthBrokerFailed(value)
    }
}

impl fmt::Display for IsolationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IsolationUnavailable {
                platform,
                runtime,
                reason,
                affected_tools,
            } => write!(
                f,
                "isolation_unavailable (platform={platform}, runtime={}, reason={}, affected_tools={})",
                runtime.map_or("none", ContainerRuntimeKind::as_str),
                reason.code(),
                affected_tools.len()
            ),
            Self::InvalidIsolationRequest { reason } => {
                write!(f, "invalid worker isolation request: {reason}")
            }
            Self::InvalidResourceLimits { reason } => {
                write!(f, "invalid worker resource limits: {reason}")
            }
            Self::UnsafeMountConfiguration { reason } => {
                write!(f, "unsafe container mount configuration: {reason}")
            }
            Self::UnsafeEnvironmentVariable { key, reason } => {
                write!(f, "unsafe worker environment variable '{key}': {reason}")
            }
            Self::UnsafeImageReference { reason } => {
                write!(f, "unsafe container image reference: {reason}")
            }
            Self::AuthBrokerFailed(err) => write!(f, "worker auth broker failed: {err}"),
            Self::TimedOut { receipt } => write!(
                f,
                "isolated worker timed out for {}@{} after {}ms",
                receipt.tool_id, receipt.tool_version, receipt.elapsed_ms
            ),
            Self::Cancelled { receipt } => write!(
                f,
                "isolated worker cancelled for {}@{}",
                receipt.tool_id, receipt.tool_version
            ),
            Self::OutputLimitExceeded { receipt } => write!(
                f,
                "isolated worker exceeded output limit ({} bytes) for {}@{}",
                receipt.limits_applied.max_output_bytes, receipt.tool_id, receipt.tool_version
            ),
            Self::ResourceLimitExceeded { kind, receipt } => write!(
                f,
                "isolated worker exceeded {kind} limit for {}@{}",
                receipt.tool_id, receipt.tool_version
            ),
            Self::WorkerProcessFailed { receipt } => write!(
                f,
                "isolated worker failed ({}) for {}@{}",
                receipt.termination_reason.code(),
                receipt.tool_id,
                receipt.tool_version
            ),
            Self::InvalidWorkerOutput { receipt, reason } => write!(
                f,
                "isolated worker emitted invalid output for {}@{}: {reason}",
                receipt.tool_id, receipt.tool_version
            ),
        }
    }
}

impl std::error::Error for IsolationError {}

/// Async worker execution seam enforcing fail-closed container isolation.
pub trait WorkerExecutor: Send + Sync {
    /// Verifies that enforceable container isolation is available on the host
    /// platform without executing any tool payload.
    fn verify_isolation(
        &self,
    ) -> WorkerBoxFuture<'_, Result<IsolationCapabilityReport, IsolationError>>;

    /// Executes `spec` inside an isolated container enforcing every mount,
    /// environment, network, resource, timeout, cancellation and output ceiling.
    fn execute(
        &self,
        spec: WorkerExecutionSpec,
        cancel: WorkerCancellationToken,
    ) -> WorkerBoxFuture<'_, Result<WorkerExecutionOutput, IsolationError>>;

    /// Returns the latest isolation availability state for `key`.
    fn tool_availability(&self, key: &ToolManifestKey) -> ToolIsolationAvailability;
}

/// Validates a container OCI image reference (for example,
/// `ghcr.io/terminalq/readonly-worker@sha256:...` or `terminalq/worker:1.0.0`).
pub fn validate_container_image_ref(image: &str) -> Result<(), IsolationError> {
    if image.is_empty() || image.len() > MAX_CONTAINER_IMAGE_REF_LEN {
        return Err(IsolationError::UnsafeImageReference {
            reason: "container image reference must be 1..=256 ASCII characters",
        });
    }
    if image.starts_with('-') || image.contains("..") || image.contains("://") {
        return Err(IsolationError::UnsafeImageReference {
            reason: "container image reference must not start with '-', contain '..' or embed a URL scheme",
        });
    }
    if !image
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'/' | b':' | b'@'))
    {
        return Err(IsolationError::UnsafeImageReference {
            reason: "container image reference contains disallowed characters",
        });
    }
    if let Some((name, digest)) = image.split_once('@') {
        if name.is_empty() || digest.contains('@') {
            return Err(IsolationError::UnsafeImageReference {
                reason: "container image digest syntax is invalid",
            });
        }
        let Some(hex) = digest.strip_prefix("sha256:") else {
            return Err(IsolationError::UnsafeImageReference {
                reason: "container image digest must use sha256:<64 hex chars>",
            });
        };
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(IsolationError::UnsafeImageReference {
                reason: "container image sha256 digest must be 64 hexadecimal characters",
            });
        }
    }
    if contains_sensitive_marker(image) || contains_personal_path_or_userinfo(image) {
        return Err(IsolationError::UnsafeImageReference {
            reason: "container image reference contains forbidden sensitive markers",
        });
    }
    Ok(())
}

/// Validates a worker environment key/value pair passed into the container.
pub fn validate_worker_env_entry(key: &str, value: &str) -> Result<(), IsolationError> {
    let bytes = key.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return Err(IsolationError::UnsafeEnvironmentVariable {
            key: String::new(),
            reason: "environment variable name must not be empty",
        });
    };
    if bytes.len() > 64
        || !first.is_ascii_uppercase()
        || !rest
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
    {
        return Err(IsolationError::UnsafeEnvironmentVariable {
            key: redact_env_key_for_error(key),
            reason: "environment variable name must match ^[A-Z][A-Z0-9_]{0,63}$",
        });
    }

    if matches!(
        key,
        WORKER_AUTH_HANDLES_ENV_VAR
            | "TZ"
            | "LC_ALL"
            | "NO_COLOR"
            | "TERMINALQ_WORKDIR"
            | "TERMINALQ_CALL_ID"
            | "TERMINALQ_TOOL_ID"
            | "TERMINALQ_TOOL_VERSION"
            | "TERMINALQ_EXECUTION_MODE"
    ) {
        return Err(IsolationError::UnsafeEnvironmentVariable {
            key: key.to_owned(),
            reason: "environment variable key is reserved for runtime-authoritative metadata",
        });
    }

    if matches!(
        key,
        "PATH"
            | "HOME"
            | "TMPDIR"
            | "TEMP"
            | "TMP"
            | "SHELL"
            | "BASH_ENV"
            | "ENV"
            | "IFS"
            | "CDPATH"
            | "PYTHONPATH"
            | "PYTHONSTARTUP"
            | "NODE_OPTIONS"
            | "NODE_PATH"
            | "PERL5OPT"
            | "PERL5LIB"
            | "RUBYOPT"
            | "RUBYLIB"
            | "JAVA_TOOL_OPTIONS"
            | "GCONV_PATH"
            | "LOCPATH"
            | "HOSTALIASES"
            | "RES_OPTIONS"
    ) {
        return Err(IsolationError::UnsafeEnvironmentVariable {
            key: key.to_owned(),
            reason: "environment variable key is disallowed by interpreter/shell safety policy",
        });
    }

    for forbidden_fragment in [
        "TOKEN",
        "SECRET",
        "API_KEY",
        "PASSWORD",
        "PASSWD",
        "CREDENTIAL",
        "PRIVATE_KEY",
        "AUTH",
        "BEARER",
        "COOKIE",
        "PROXY",
        "SSH_",
        "AWS_",
        "OPENAI_",
        "ANTHROPIC_",
        "GEMINI_",
        "OPENROUTER_",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "DYLD_",
        "TERMINALQ_LIVE_",
        "TERMINALQ_HOME",
        "DOCKER_HOST",
    ] {
        if key.contains(forbidden_fragment) {
            return Err(IsolationError::UnsafeEnvironmentVariable {
                key: key.to_owned(),
                reason: "environment variable key is disallowed by stripped-env policy",
            });
        }
    }

    if value.len() > 1024
        || value.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n')
        || contains_sensitive_marker(value)
        || contains_personal_path_or_userinfo(value)
    {
        return Err(IsolationError::UnsafeEnvironmentVariable {
            key: key.to_owned(),
            reason: "environment variable value rejected by secret/path redaction policy",
        });
    }

    Ok(())
}

fn redact_env_key_for_error(key: &str) -> String {
    if key.len() <= 32
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        && !contains_sensitive_marker(key)
    {
        key.to_owned()
    } else {
        "<invalid_key>".to_owned()
    }
}

fn validate_host_mount_path(path: &Path) -> Result<String, IsolationError> {
    let normalized = normalize_and_check_host_lexical(path)?;
    // Resolve symlinks (including ancestor symlinks when the leaf does not yet
    // exist) so a symlink pointing into /etc, /private/etc, or .ssh cannot
    // bypass the lexical blocklist.
    if let Some(resolved) = resolve_existing_or_ancestor_canonical(path) {
        let _ = normalize_and_check_host_lexical(&resolved)?;
    }
    Ok(normalized)
}

fn resolve_existing_or_ancestor_canonical(path: &Path) -> Option<PathBuf> {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return Some(canonical);
    }
    let mut current = path;
    let mut tail = Vec::new();
    while let Some(name) = current.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = current.parent() else {
            break;
        };
        if let Ok(mut canonical_parent) = std::fs::canonicalize(parent) {
            for seg in tail.into_iter().rev() {
                canonical_parent.push(seg);
            }
            return Some(canonical_parent);
        }
        current = parent;
    }
    None
}

fn normalize_and_check_host_lexical(path: &Path) -> Result<String, IsolationError> {
    if !path.is_absolute() {
        return Err(IsolationError::UnsafeMountConfiguration {
            reason: "host mount path must be absolute",
        });
    }
    let Some(raw) = path.to_str() else {
        return Err(IsolationError::UnsafeMountConfiguration {
            reason: "host mount path must be valid UTF-8",
        });
    };
    if raw.is_empty()
        || raw.contains(',')
        || raw.contains(':')
        || raw.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n')
    {
        return Err(IsolationError::UnsafeMountConfiguration {
            reason: "host mount path contains disallowed mount-option delimiter or control character",
        });
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(IsolationError::UnsafeMountConfiguration {
            reason: "host mount path must not contain '..' traversal segments",
        });
    }

    let mut segments = Vec::new();
    for segment in raw.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." {
            return Err(IsolationError::UnsafeMountConfiguration {
                reason: "host mount path must not contain relative '.' or '..' segments",
            });
        }
        segments.push(segment);
    }
    let normalized = if segments.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", segments.join("/"))
    };

    let lower = normalized.to_ascii_lowercase();
    for forbidden_root in [
        "/",
        "/etc",
        "/private/etc",
        "/proc",
        "/sys",
        "/dev",
        "/var/run",
        "/private/var/run",
        "/run",
        "/root",
    ] {
        if lower == forbidden_root
            || (forbidden_root != "/" && lower.starts_with(&format!("{forbidden_root}/")))
        {
            return Err(IsolationError::UnsafeMountConfiguration {
                reason: "host mount path targets a restricted system directory",
            });
        }
    }
    for segment in &segments {
        let seg = segment.to_ascii_lowercase();
        if matches!(
            seg.as_str(),
            ".ssh"
                | ".aws"
                | ".gnupg"
                | ".kube"
                | ".docker"
                | ".env"
                | ".netrc"
                | ".git-credentials"
                | "docker.sock"
                | "podman.sock"
                | "containerd.sock"
                | "crio.sock"
        ) || seg.starts_with(".env.")
            || seg.ends_with(".pem")
            || seg.ends_with(".key")
        {
            return Err(IsolationError::UnsafeMountConfiguration {
                reason: "host mount path references a restricted credential or runtime socket",
            });
        }
    }
    Ok(normalized)
}

fn validate_container_mount_path(path: &str) -> Result<String, IsolationError> {
    if !path.starts_with('/') || path.len() > 256 {
        return Err(IsolationError::UnsafeMountConfiguration {
            reason: "container mount path must be a bounded absolute POSIX path",
        });
    }
    if path.contains(',')
        || path.contains(':')
        || path
            .bytes()
            .any(|b| b == 0 || b == b'\r' || b == b'\n' || b == b'\\')
    {
        return Err(IsolationError::UnsafeMountConfiguration {
            reason: "container mount path contains disallowed characters or traversal",
        });
    }
    let mut segments = Vec::new();
    for segment in path.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." {
            return Err(IsolationError::UnsafeMountConfiguration {
                reason: "container mount path must not contain '.' or '..' segments",
            });
        }
        segments.push(segment);
    }
    if segments.is_empty() {
        return Err(IsolationError::UnsafeMountConfiguration {
            reason: "container mount path must not target container root '/'",
        });
    }
    let normalized = format!("/{}", segments.join("/"));
    let lower = normalized.to_ascii_lowercase();
    for forbidden in [
        "/etc",
        "/private/etc",
        "/proc",
        "/sys",
        "/dev",
        "/root",
        "/var/run",
        "/private/var/run",
        "/run",
        "/tmp",
    ] {
        if lower == forbidden || lower.starts_with(&format!("{forbidden}/")) {
            return Err(IsolationError::UnsafeMountConfiguration {
                reason: "container mount path targets a protected container system path",
            });
        }
    }
    Ok(normalized)
}

mod serde_tool_id {
    use super::*;

    pub fn serialize<S: Serializer>(val: &ToolId, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(val.as_str())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<ToolId, D::Error> {
        let raw = String::deserialize(d)?;
        ToolId::parse(&raw).map_err(serde::de::Error::custom)
    }
}

mod serde_tool_version {
    use super::*;

    pub fn serialize<S: Serializer>(val: &ToolVersion, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(val.as_str())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<ToolVersion, D::Error> {
        let raw = String::deserialize(d)?;
        ToolVersion::parse(&raw).map_err(serde::de::Error::custom)
    }
}
