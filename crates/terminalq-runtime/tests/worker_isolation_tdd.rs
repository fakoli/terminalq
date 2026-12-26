//! TDD suite for fail-closed OCI container-based worker isolation on macOS and
//! Linux (`worker_isolation`, `container_backend`) and opaque worker-boundary
//! authorization brokering (`worker_auth_broker`) (R010, D006, D010, T310).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde_json::{Value, json};
use terminalq_domain::approval::{
    ApprovalBinding, ApprovalBindingSpec, ApprovalDecisionKind, ApprovalId, ApprovalRequest,
    DisclosureAudience, SINGLE_USE_MAX_USES,
};
use terminalq_domain::bot::{
    BotCapability, BotDefinition, BotDefinitionSpec, BotId, BotOutputType, BotVersion, HarnessId,
    ModelSelection, ProcessingDestination, ProcessingPolicy, RoomBotGrants, ToolId, ToolVersion,
};
use terminalq_domain::bot_run::{BotRunId, ExecutionGeneration, TurnId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::{PrincipalRole, ServiceScope};
use terminalq_domain::room::{ResourceId, Room, RoomId};
use terminalq_domain::room_policy::RoomStatus;
use terminalq_runtime::credential_broker::{CredentialBroker, SecretValue, VaultRef, VaultStatus};
use terminalq_runtime::synthetic_vault::SyntheticVault;
use terminalq_runtime::tools::{
    ApprovalVerifier, AuthoritySnapshot, AuthorizedServiceCall, AuthorizedServiceTransport,
    BotAuthority, CONTAINER_WORKDIR_PATH, ContainerCommandRunner, ContainerCommandSpec,
    ContainerMountSpec, ContainerProcessOutcome, ContainerRuntimeKind, ContainerSpawnError,
    ContainerToolWorker, ContainerWorkerBackend, ContainerWorkerBackendConfig,
    CredentialBackedWorkerAuthBroker, DEFAULT_WORKER_AUTH_TTL_MS, DispatchOutcome, EvidenceId,
    ExecutionMode, HostPlatform, INITIAL_READONLY_TOOL_VERSION, InMemoryApprovalVerifier,
    InitiatingDelegation, InitiatingDelegationSpec, IsolationError, IsolationUnavailableReason,
    MediatedServiceResponse, MountAccess, NetworkEgressPolicy, ProcessContainerCommandRunner,
    ProposedToolInvocation, QueueOutcome, ResourceLimitKind, RoomAuthority, ServiceAuthority,
    ServiceBindingGrant, ServiceTransportFailure, ServiceTransportOutput,
    TOOL_ID_DETERMINISTIC_CALCULATE, TOOL_ID_DOCUMENT_RETRIEVE, TOOL_ID_PORTFOLIO_INSPECT,
    ToolBroker, ToolCallId, ToolCallStatus, ToolGrant, ToolGrantSet, ToolIsolationAvailability,
    ToolManifestKey, ToolManifestRegistry, ToolResourceLimits, ToolWorkerDispatcher,
    WORKER_AUTH_HANDLES_ENV_VAR, WorkerAuthBroker, WorkerAuthError, WorkerAuthHandle,
    WorkerAuthHandleGuard, WorkerAuthLeaseRequest, WorkerCancellationToken, WorkerExecutionSpec,
    WorkerExecutor, WorkerTerminationReason, build_container_worker_env,
    compute_canonical_args_digest, filter_container_cli_env, register_initial_readonly_manifests,
};

const T0_RFC3339: &str = "2026-01-10T09:00:00Z";
const T1_RFC3339: &str = "2026-01-10T09:00:05Z";
const T0_MS: u64 = 1_768_035_600_000;
const T1_MS: u64 = 1_768_035_605_000;
const EXPIRES_MS: u64 = 1_768_036_500_000;
const TEST_IMAGE: &str = "ghcr.io/terminalq/readonly-worker@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

const FULL_HELP_OUTPUT: &str = "\
Usage: runtime run [OPTIONS] IMAGE [COMMAND] [ARG...]\n\
  --read-only        Mount the container's root filesystem as read only\n\
  --network string   Connect a container to a network\n\
  --cpus decimal     Number of CPUs\n\
  --memory bytes     Memory limit\n\
  --pids-limit int   Tune container pids limit\n";

fn unique_test_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "tq-worker-isolation-tdd-{tag}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create test temp dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("chmod 0700 test temp dir");
    }
    dir
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sample_key(tool: &str) -> ToolManifestKey {
    ToolManifestKey::parse(tool, INITIAL_READONLY_TOOL_VERSION).unwrap()
}

fn sample_spec(tool: &str, call_id: &str) -> WorkerExecutionSpec {
    WorkerExecutionSpec {
        call_id: ToolCallId::parse(call_id).unwrap(),
        evidence_id: EvidenceId::parse("ev_t310_01").unwrap(),
        run_id: BotRunId::parse("run_t310_01").unwrap(),
        tool_key: sample_key(tool),
        execution_mode: ExecutionMode::Synthetic,
        retrieved_at: T0_RFC3339.to_owned(),
        image: TEST_IMAGE.to_owned(),
        entrypoint_args: vec!["--mode".to_owned(), "readonly".to_owned()],
        canonical_input_json: br#"{"query":"sector memo"}"#.to_vec(),
        resource_limits: ToolResourceLimits {
            max_cpu_millis: 500,
            max_memory_mib: 128,
            max_pids: 8,
            timeout_ms: 5_000,
            max_output_bytes: 16_384,
            network_egress: NetworkEgressPolicy::None,
            read_only_root_fs: true,
        },
        container_isolation_required: true,
        extra_read_only_mounts: Vec::new(),
        worker_env: BTreeMap::from([("TERMINALQ_LOCALE".to_owned(), "en_US".to_owned())]),
        auth_handles: Vec::new(),
    }
}

type MockRunFn = Box<
    dyn Fn(
            &ContainerCommandSpec,
            &WorkerCancellationToken,
        ) -> Result<ContainerProcessOutcome, ContainerSpawnError>
        + Send
        + Sync,
>;

struct MockContainerRunner {
    recorded: Mutex<Vec<ContainerCommandSpec>>,
    handler: MockRunFn,
}

impl MockContainerRunner {
    fn new(handler: MockRunFn) -> Self {
        Self {
            recorded: Mutex::new(Vec::new()),
            handler,
        }
    }

    fn recorded(&self) -> Vec<ContainerCommandSpec> {
        self.recorded.lock().unwrap().clone()
    }
}

impl ContainerCommandRunner for MockContainerRunner {
    fn run(
        &self,
        spec: &ContainerCommandSpec,
        cancel: &WorkerCancellationToken,
    ) -> Result<ContainerProcessOutcome, ContainerSpawnError> {
        self.recorded.lock().unwrap().push(spec.clone());
        (self.handler)(spec, cancel)
    }
}

fn ok_outcome(stdout: &[u8]) -> ContainerProcessOutcome {
    ContainerProcessOutcome {
        exit_code: Some(0),
        stdout: stdout.to_vec(),
        stdout_bytes_captured: stdout.len(),
        stderr_bytes_captured: 0,
        stderr_tail: Vec::new(),
        output_truncated: false,
        timed_out: false,
        cancelled: false,
        elapsed_ms: 12,
    }
}

fn write_fake_cli_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).expect("write fake cli script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod +x fake cli");
    }
    path
}

// ===========================================================================
// 1. Linux & macOS OCI isolation command construction and enforcement
// ===========================================================================

#[tokio::test]
async fn linux_docker_enforces_workdir_stripped_env_readonly_rootfs_network_none_and_resource_limits()
 {
    let workdir_root = TempDirGuard(unique_test_dir("linux-docker"));
    let ro_data_dir = TempDirGuard(unique_test_dir("ro-fixtures"));

    let workdir_observed = Arc::new(Mutex::new(None::<PathBuf>));
    let workdir_observed_clone = Arc::clone(&workdir_observed);

    let runner = Arc::new(MockContainerRunner::new(Box::new(move |spec, _cancel| {
        if spec.args.first().map(String::as_str) == Some("info") {
            return Ok(ok_outcome(b"27.3.1\n"));
        }
        if spec.args == ["run", "--help"] {
            return Ok(ok_outcome(FULL_HELP_OUTPUT.as_bytes()));
        }
        if spec.args.first().map(String::as_str) == Some("run") {
            let cwd = spec.current_dir.clone().expect("ephemeral workdir set");
            assert!(
                cwd.is_dir(),
                "ephemeral workdir must exist during container invocation"
            );
            *workdir_observed_clone.lock().unwrap() = Some(cwd);
            return Ok(ok_outcome(br#"{"ok":true}"#));
        }
        panic!("unexpected command args: {:?}", spec.args);
    })));

    let host_env = BTreeMap::from([
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        (
            "OPENAI_API_KEY".to_owned(),
            "sk-should-be-stripped-12345".to_owned(),
        ),
        (
            "ANTHROPIC_API_KEY".to_owned(),
            "sk-ant-should-be-stripped".to_owned(),
        ),
        (
            "AWS_SECRET_ACCESS_KEY".to_owned(),
            "aws-secret-stripped".to_owned(),
        ),
        (
            "HTTP_PROXY".to_owned(),
            "http://proxy.example.test:8080".to_owned(),
        ),
    ]);

    let config = ContainerWorkerBackendConfig::for_platform(HostPlatform::Linux)
        .with_workdir_root(&workdir_root.0)
        .with_host_cli_env(host_env);

    let backend = ContainerWorkerBackend::new(
        config,
        Arc::clone(&runner) as Arc<dyn ContainerCommandRunner>,
    );

    let mut spec = sample_spec(TOOL_ID_DOCUMENT_RETRIEVE, "tc_linux_docker_01");
    spec.extra_read_only_mounts
        .push(ContainerMountSpec::read_only(&ro_data_dir.0, "/fixtures").expect("valid ro mount"));
    spec.auth_handles
        .push(WorkerAuthHandle::parse("whd_abcdef0123456789").unwrap());

    let output = backend
        .execute(spec, WorkerCancellationToken::new())
        .await
        .expect("linux docker execution should succeed");

    assert_eq!(output.stdout, br#"{"ok":true}"#);
    assert_eq!(output.receipt.platform, HostPlatform::Linux);
    assert_eq!(output.receipt.runtime, Some(ContainerRuntimeKind::Docker));
    assert_eq!(output.receipt.status, ToolCallStatus::Completed);
    assert!(output.receipt.read_only_root_fs_enforced);
    assert!(output.receipt.network_none_enforced);
    assert!(output.receipt.stripped_env_enforced);
    assert!(output.receipt.scoped_workdir_enforced);
    assert!(output.receipt.is_sanitized());

    // Ephemeral workdir must be cleaned up immediately after invocation exits.
    let created_workdir = workdir_observed
        .lock()
        .unwrap()
        .clone()
        .expect("workdir recorded");
    assert!(
        !created_workdir.exists(),
        "ephemeral workdir must be removed on completion"
    );

    let recorded = runner.recorded();
    let run_cmd = recorded
        .iter()
        .find(|cmd| cmd.args.first().map(String::as_str) == Some("run") && cmd.args.len() > 2)
        .expect("run command captured");

    assert_eq!(run_cmd.program, "docker");
    // Host CLI env must strip all API keys and proxy variables.
    assert!(run_cmd.host_cli_env.contains_key("PATH"));
    assert!(!run_cmd.host_cli_env.contains_key("OPENAI_API_KEY"));
    assert!(!run_cmd.host_cli_env.contains_key("ANTHROPIC_API_KEY"));
    assert!(!run_cmd.host_cli_env.contains_key("AWS_SECRET_ACCESS_KEY"));
    assert!(!run_cmd.host_cli_env.contains_key("HTTP_PROXY"));

    // Mandatory OCI isolation flags.
    assert!(run_cmd.args.contains(&"--rm".to_owned()));
    assert!(run_cmd.args.contains(&"--init".to_owned()));
    assert!(run_cmd.args.contains(&"--interactive".to_owned()));
    assert!(run_cmd.args.contains(&"--read-only".to_owned()));
    assert!(run_cmd.args.contains(&"--cap-drop=ALL".to_owned()));
    assert!(
        run_cmd
            .args
            .contains(&"--security-opt=no-new-privileges:true".to_owned())
    );
    assert!(run_cmd.args.contains(&"--network=none".to_owned()));
    assert!(run_cmd.args.contains(&"--cpus=0.500".to_owned()));
    assert!(run_cmd.args.contains(&"--memory=128m".to_owned()));
    assert!(run_cmd.args.contains(&"--memory-swap=128m".to_owned()));
    assert!(run_cmd.args.contains(&"--pids-limit=8".to_owned()));
    assert!(run_cmd.args.contains(&"--user=65532:65532".to_owned()));
    assert!(
        run_cmd
            .args
            .contains(&format!("--workdir={CONTAINER_WORKDIR_PATH}"))
    );
    assert!(
        run_cmd.args.iter().any(|arg| {
            arg.starts_with("--mount=type=bind,src=") && arg.ends_with(",dst=/work")
        })
    );
    assert!(run_cmd.args.iter().any(|arg| {
        arg.starts_with("--mount=type=bind,src=") && arg.ends_with(",dst=/fixtures,readonly")
    }));
    assert!(run_cmd.args.contains(&format!(
        "{WORKER_AUTH_HANDLES_ENV_VAR}=whd_abcdef0123456789"
    )));
    // Canonical input is piped via stdin, never argv.
    assert_eq!(
        run_cmd.stdin_payload.as_deref(),
        Some(br#"{"query":"sector memo"}"#.as_slice())
    );
    assert!(!run_cmd.args.iter().any(|arg| arg.contains("sector memo")));
}

#[tokio::test]
async fn macos_apple_container_and_podman_fallback_enforce_full_oci_isolation() {
    let workdir_root = TempDirGuard(unique_test_dir("macos-apple"));

    // Case 1: Apple `container` CLI available on macOS.
    let apple_runner = Arc::new(MockContainerRunner::new(Box::new(|spec, _cancel| {
        if spec.program != "container" {
            return Err(ContainerSpawnError::NotFound);
        }
        match spec.args.as_slice() {
            [a] if a == "--version" => Ok(ok_outcome(b"container 0.3.0\n")),
            [a, b] if a == "system" && b == "status" => Ok(ok_outcome(b"running\n")),
            [a, b] if a == "run" && b == "--help" => Ok(ok_outcome(FULL_HELP_OUTPUT.as_bytes())),
            _ if spec.args.first().map(String::as_str) == Some("run") => {
                Ok(ok_outcome(br#"{"platform":"macos"}"#))
            }
            _ => panic!("unexpected apple container args: {:?}", spec.args),
        }
    })));

    let config = ContainerWorkerBackendConfig::for_platform(HostPlatform::MacOs)
        .with_workdir_root(&workdir_root.0);
    let backend = ContainerWorkerBackend::new(
        config,
        Arc::clone(&apple_runner) as Arc<dyn ContainerCommandRunner>,
    );

    let report = backend
        .verify_isolation()
        .await
        .expect("apple container probe should pass on macOS");
    assert_eq!(report.runtime, ContainerRuntimeKind::AppleContainer);
    assert!(report.is_enforceable());

    let out = backend
        .execute(
            sample_spec(TOOL_ID_DETERMINISTIC_CALCULATE, "tc_macos_apple_01"),
            WorkerCancellationToken::new(),
        )
        .await
        .expect("apple container run should succeed");
    assert_eq!(
        out.receipt.runtime,
        Some(ContainerRuntimeKind::AppleContainer)
    );
    assert_eq!(out.receipt.platform, HostPlatform::MacOs);

    let recorded = apple_runner.recorded();
    let run_cmd = recorded
        .iter()
        .find(|cmd| cmd.args.first().map(String::as_str) == Some("run") && cmd.args.len() > 2)
        .expect("apple container run command");
    assert!(run_cmd.args.windows(2).any(|w| w == ["--network", "none"]));
    assert!(run_cmd.args.contains(&"--read-only".to_owned()));
    assert!(run_cmd.args.windows(2).any(|w| w == ["--cpus", "0.500"]));
    assert!(run_cmd.args.windows(2).any(|w| w == ["--memory", "128M"]));
    assert!(run_cmd.args.windows(2).any(|w| w == ["--pids-limit", "8"]));

    // Case 2: Apple `container` and `docker` missing on macOS -> selects `podman`.
    let podman_runner = Arc::new(MockContainerRunner::new(Box::new(|spec, _cancel| {
        if spec.program != "podman" {
            return Err(ContainerSpawnError::NotFound);
        }
        if spec.args.first().map(String::as_str) == Some("info") {
            return Ok(ok_outcome(b"5.4.0\n"));
        }
        if spec.args == ["run", "--help"] {
            return Ok(ok_outcome(FULL_HELP_OUTPUT.as_bytes()));
        }
        Ok(ok_outcome(br#"{"runtime":"podman"}"#))
    })));
    let macos_podman_backend = ContainerWorkerBackend::new(
        ContainerWorkerBackendConfig::for_platform(HostPlatform::MacOs)
            .with_workdir_root(&workdir_root.0),
        podman_runner,
    );
    let podman_report = macos_podman_backend
        .verify_isolation()
        .await
        .expect("macOS should select podman when container/docker are absent");
    assert_eq!(podman_report.runtime, ContainerRuntimeKind::Podman);
}

#[tokio::test]
async fn linux_rejects_apple_container_runtime_fail_closed() {
    let workdir_root = TempDirGuard(unique_test_dir("linux-rejects-apple"));
    let runner = Arc::new(MockContainerRunner::new(Box::new(|_spec, _cancel| {
        panic!("runner must not be called for unsupported runtime on platform");
    })));
    let config = ContainerWorkerBackendConfig::for_platform(HostPlatform::Linux)
        .with_preferred_runtimes(vec![ContainerRuntimeKind::AppleContainer])
        .with_workdir_root(&workdir_root.0);
    let backend = ContainerWorkerBackend::new(config, runner);
    let key = sample_key(TOOL_ID_DOCUMENT_RETRIEVE);
    backend.register_tool(key.clone());

    let err = backend
        .verify_isolation()
        .await
        .expect_err("AppleContainer must fail closed on Linux");
    assert_eq!(err.code(), "isolation_unavailable");
    assert!(matches!(
        err,
        IsolationError::IsolationUnavailable {
            platform: HostPlatform::Linux,
            runtime: Some(ContainerRuntimeKind::AppleContainer),
            reason: IsolationUnavailableReason::RuntimeNotSupportedOnPlatform,
            ..
        }
    ));
    assert_eq!(
        backend.tool_availability(&key),
        ToolIsolationAvailability::Unavailable {
            reason: IsolationUnavailableReason::RuntimeNotSupportedOnPlatform
        }
    );
}

// ===========================================================================
// 2. Real OS subprocess enforcement via ProcessContainerCommandRunner
//    (env_clear, timeout kill, cancellation kill, output limit kill, cleanup)
// ===========================================================================

#[cfg(unix)]
#[tokio::test]
async fn real_process_runner_enforces_env_clear_timeout_cancel_and_output_limits_with_cleanup() {
    let script_dir = TempDirGuard(unique_test_dir("real-proc-cli"));
    let workdir_root = TempDirGuard(unique_test_dir("real-proc-work"));
    let cleanup_log = script_dir.0.join("cleanup.log");

    // Fake container CLI exercised via the REAL ProcessContainerCommandRunner
    // (std::process::Command + env_clear() + spawn_blocking + watchdog).
    let fake_cli = write_fake_cli_script(
        &script_dir.0,
        "fake-docker.sh",
        &format!(
            r#"#!/bin/sh
set -eu
case "${{1:-}}" in
  info)
    echo "27.4.0-test"
    exit 0
    ;;
  rm)
    echo "rm:$*" >> "{cleanup_log}"
    exit 0
    ;;
  run)
    if [ "${{2:-}}" = "--help" ]; then
      echo "--read-only --network --cpus --memory --pids-limit"
      exit 0
    fi
    # Verify ambient secrets were stripped by env_clear().
    if [ -n "${{ANTHROPIC_API_KEY:-}}" ] || [ -n "${{OPENAI_API_KEY:-}}" ] || [ -n "${{FAKE_SECRET_LEAK:-}}" ]; then
      echo "LEAKED_ENV" >&2
      exit 99
    fi
    # Read mode from final arg.
    mode=""
    for a in "$@"; do
      mode="$a"
    done
    case "$mode" in
      echo_stdin)
        cat
        exit 0
        ;;
      sleep_forever)
        # Exec sleep so SIGKILL kills the process immediately without leaking pipe FDs.
        exec sleep 30
        ;;
      spam_output)
        # Emit > 4 KiB of stdout to exceed 512-byte limit.
        i=0
        while [ "$i" -lt 64 ]; do
          printf "SECRET_RAW_STREAM_PAYLOAD_0123456789ABCDEF0123456789ABCDEF0123456789\n"
          i=$((i + 1))
        done
        exit 0
        ;;
      oom_exit)
        exit 137
        ;;
      pid_limit_exit)
        echo "fork: retry: Resource temporarily unavailable" >&2
        exit 128
        ;;
      *)
        exit 2
        ;;
    esac
    ;;
esac
exit 1
"#,
            cleanup_log = cleanup_log.display()
        ),
    );

    let config = ContainerWorkerBackendConfig::for_platform(HostPlatform::current())
        .with_preferred_runtimes(vec![ContainerRuntimeKind::Docker])
        .with_binary_override(ContainerRuntimeKind::Docker, fake_cli.to_string_lossy())
        .with_workdir_root(&workdir_root.0);
    let backend = ContainerWorkerBackend::new(config, Arc::new(ProcessContainerCommandRunner));

    // A. Successful execution with env_clear + stdin passthrough + workdir cleanup.
    let mut ok_spec = sample_spec(TOOL_ID_DETERMINISTIC_CALCULATE, "tc_real_ok");
    ok_spec.entrypoint_args = vec!["echo_stdin".to_owned()];
    let ok_out = backend
        .execute(ok_spec, WorkerCancellationToken::new())
        .await
        .expect("real process runner ok execution");
    assert_eq!(ok_out.stdout, br#"{"query":"sector memo"}"#);
    assert!(ok_out.receipt.is_sanitized());
    assert_eq!(
        std::fs::read_dir(&workdir_root.0).unwrap().count(),
        0,
        "no leftover ephemeral workdirs after completion"
    );

    // B. Wall-clock timeout terminates worker, triggers container rm -f, preserves receipt.
    let mut timeout_spec = sample_spec(TOOL_ID_DETERMINISTIC_CALCULATE, "tc_real_timeout");
    timeout_spec.resource_limits.timeout_ms = 150;
    timeout_spec.entrypoint_args = vec!["sleep_forever".to_owned()];
    let timeout_err = backend
        .execute(timeout_spec, WorkerCancellationToken::new())
        .await
        .expect_err("sleeping worker must time out");
    match &timeout_err {
        IsolationError::TimedOut { receipt } => {
            assert_eq!(receipt.status, ToolCallStatus::TimedOut);
            assert_eq!(
                receipt.termination_reason,
                WorkerTerminationReason::TimedOut
            );
            assert!(receipt.is_sanitized());
        }
        other => panic!("expected TimedOut, got {other:?}"),
    }
    assert!(
        backend
            .recorded_receipt(&ToolCallId::parse("tc_real_timeout").unwrap())
            .is_some()
    );
    let cleanups = std::fs::read_to_string(&cleanup_log).expect("cleanup log written");
    assert!(
        cleanups.contains("rm:rm -f tq-worker-tc-real-timeout-"),
        "timeout must force-remove container, got: {cleanups}"
    );
    assert_eq!(
        std::fs::read_dir(&workdir_root.0).unwrap().count(),
        0,
        "no leftover ephemeral workdirs after timeout"
    );

    // C. Cooperative cancellation kills worker and triggers container cleanup.
    let cancel_token = WorkerCancellationToken::new();
    let cancel_clone = cancel_token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        cancel_clone.cancel();
    });
    let mut cancel_spec = sample_spec(TOOL_ID_DETERMINISTIC_CALCULATE, "tc_real_cancel");
    cancel_spec.resource_limits.timeout_ms = 10_000;
    cancel_spec.entrypoint_args = vec!["sleep_forever".to_owned()];
    let cancel_err = backend
        .execute(cancel_spec, cancel_token)
        .await
        .expect_err("cancelled worker must terminate");
    match &cancel_err {
        IsolationError::Cancelled { receipt } => {
            assert_eq!(receipt.status, ToolCallStatus::Cancelled);
            assert_eq!(
                receipt.termination_reason,
                WorkerTerminationReason::Cancelled
            );
            assert!(receipt.is_sanitized());
        }
        other => panic!("expected Cancelled, got {other:?}"),
    }
    let cleanups = std::fs::read_to_string(&cleanup_log).expect("cleanup log updated");
    assert!(cleanups.contains("rm:rm -f tq-worker-tc-real-cancel-"));

    // D. Output byte limit kills worker, constrains output, invokes cleanup, preserves receipt.
    let mut spam_spec = sample_spec(TOOL_ID_DETERMINISTIC_CALCULATE, "tc_real_spam");
    spam_spec.resource_limits.max_output_bytes = 512;
    spam_spec.entrypoint_args = vec!["spam_output".to_owned()];
    let spam_err = backend
        .execute(spam_spec, WorkerCancellationToken::new())
        .await
        .expect_err("excessive output must fail closed");
    match &spam_err {
        IsolationError::OutputLimitExceeded { receipt } => {
            assert_eq!(receipt.status, ToolCallStatus::Failed);
            assert_eq!(
                receipt.termination_reason,
                WorkerTerminationReason::OutputLimitExceeded
            );
            assert!(receipt.output_truncated);
            assert!(receipt.stdout_bytes_captured <= 512);
            assert!(receipt.is_sanitized());
            let formatted = format!("{spam_err} {spam_err:?} {receipt:?}");
            assert!(
                !formatted.contains("SECRET_RAW_STREAM_PAYLOAD"),
                "raw worker stdout must never leak into error or receipt diagnostics"
            );
        }
        other => panic!("expected OutputLimitExceeded, got {other:?}"),
    }

    // E. OOM kill (exit 137) and PID limit exhaustion classify cleanly with sanitized receipts.
    let mut oom_spec = sample_spec(TOOL_ID_DETERMINISTIC_CALCULATE, "tc_real_oom");
    oom_spec.entrypoint_args = vec!["oom_exit".to_owned()];
    let oom_err = backend
        .execute(oom_spec, WorkerCancellationToken::new())
        .await
        .expect_err("exit 137 must classify as memory limit exceeded");
    match &oom_err {
        IsolationError::ResourceLimitExceeded { kind, receipt } => {
            assert_eq!(*kind, ResourceLimitKind::Memory);
            assert_eq!(
                receipt.termination_reason,
                WorkerTerminationReason::MemoryLimitExceeded
            );
            assert!(receipt.is_sanitized());
        }
        other => panic!("expected ResourceLimitExceeded(Memory), got {other:?}"),
    }

    let mut pid_spec = sample_spec(TOOL_ID_DETERMINISTIC_CALCULATE, "tc_real_pids");
    pid_spec.entrypoint_args = vec!["pid_limit_exit".to_owned()];
    let pid_err = backend
        .execute(pid_spec, WorkerCancellationToken::new())
        .await
        .expect_err("fork exhaustion must classify as PID limit exceeded");
    match &pid_err {
        IsolationError::ResourceLimitExceeded { kind, receipt } => {
            assert_eq!(*kind, ResourceLimitKind::Pids);
            assert_eq!(
                receipt.termination_reason,
                WorkerTerminationReason::PidLimitExceeded
            );
            assert!(receipt.is_sanitized());
            assert!(!receipt.sanitized_summary.contains("fork: retry"));
        }
        other => panic!("expected ResourceLimitExceeded(Pids), got {other:?}"),
    }
}

// ===========================================================================
// 3. Fail-closed IsolationUnavailable and unsafe spec rejection
// ===========================================================================

#[tokio::test]
async fn fail_closed_on_unsupported_platform_missing_cli_unreachable_daemon_and_missing_flags() {
    let workdir_root = TempDirGuard(unique_test_dir("fail-closed"));
    let doc_key = sample_key(TOOL_ID_DOCUMENT_RETRIEVE);
    let calc_key = sample_key(TOOL_ID_DETERMINISTIC_CALCULATE);

    // Case 1: Unsupported platform -> IsolationUnavailable, zero runner calls, all tools marked unavailable.
    let zero_calls = Arc::new(AtomicUsize::new(0));
    let zero_calls_clone = Arc::clone(&zero_calls);
    let runner = Arc::new(MockContainerRunner::new(Box::new(move |_spec, _cancel| {
        zero_calls_clone.fetch_add(1, Ordering::SeqCst);
        Ok(ok_outcome(b""))
    })));
    let unsupported_backend = ContainerWorkerBackend::new(
        ContainerWorkerBackendConfig::for_platform(HostPlatform::Unsupported)
            .with_workdir_root(&workdir_root.0),
        runner,
    );
    unsupported_backend.register_tool(doc_key.clone());
    unsupported_backend.register_tool(calc_key.clone());

    let err = unsupported_backend
        .execute(
            sample_spec(TOOL_ID_DOCUMENT_RETRIEVE, "tc_unsup_01"),
            WorkerCancellationToken::new(),
        )
        .await
        .expect_err("unsupported platform must fail closed");
    assert_eq!(zero_calls.load(Ordering::SeqCst), 0);
    assert_eq!(err.code(), "isolation_unavailable");
    assert!(matches!(
        err,
        IsolationError::IsolationUnavailable {
            platform: HostPlatform::Unsupported,
            reason: IsolationUnavailableReason::UnsupportedPlatform,
            ref affected_tools,
            ..
        } if affected_tools.contains(&doc_key) && affected_tools.contains(&calc_key)
    ));
    assert!(
        !unsupported_backend
            .tool_availability(&doc_key)
            .is_available()
    );
    assert!(
        !unsupported_backend
            .tool_availability(&calc_key)
            .is_available()
    );

    // Case 2: Missing runtime binaries -> IsolationUnavailable, never runs tool subprocess.
    let run_invocations = Arc::new(AtomicUsize::new(0));
    let run_invocations_clone = Arc::clone(&run_invocations);
    let missing_runner = Arc::new(MockContainerRunner::new(Box::new(move |spec, _cancel| {
        if spec.args.first().map(String::as_str) == Some("run") && spec.args.len() > 2 {
            run_invocations_clone.fetch_add(1, Ordering::SeqCst);
        }
        Err(ContainerSpawnError::NotFound)
    })));
    let missing_backend = ContainerWorkerBackend::new(
        ContainerWorkerBackendConfig::for_platform(HostPlatform::Linux)
            .with_workdir_root(&workdir_root.0),
        missing_runner,
    );
    missing_backend.register_tool(doc_key.clone());
    let missing_err = missing_backend
        .execute(
            sample_spec(TOOL_ID_DOCUMENT_RETRIEVE, "tc_missing_01"),
            WorkerCancellationToken::new(),
        )
        .await
        .expect_err("missing container binaries must fail closed");
    assert_eq!(run_invocations.load(Ordering::SeqCst), 0);
    assert!(matches!(
        missing_err,
        IsolationError::IsolationUnavailable {
            reason: IsolationUnavailableReason::RuntimeBinaryMissing,
            ..
        }
    ));
    assert_eq!(
        missing_backend.tool_availability(&doc_key),
        ToolIsolationAvailability::Unavailable {
            reason: IsolationUnavailableReason::RuntimeBinaryMissing
        }
    );

    // Case 3: Runtime missing --read-only / --network / --pids-limit fails closed.
    for (help_output, expected_reason) in [
        (
            "--network --cpus --memory --pids-limit",
            IsolationUnavailableReason::ReadOnlyRootFsUnsupported,
        ),
        (
            "--read-only --cpus --memory --pids-limit",
            IsolationUnavailableReason::NetworkNoneUnsupported,
        ),
        (
            "--read-only --network --cpus --memory",
            IsolationUnavailableReason::ResourceLimitsUnsupported,
        ),
    ] {
        let help_owned = help_output.to_owned();
        let partial_runner = Arc::new(MockContainerRunner::new(Box::new(move |spec, _cancel| {
            if spec.args.first().map(String::as_str) == Some("info") {
                return Ok(ok_outcome(b"27.0.0\n"));
            }
            if spec.args == ["run", "--help"] {
                return Ok(ok_outcome(help_owned.as_bytes()));
            }
            panic!("container run must never execute when isolation capability check fails");
        })));
        let backend = ContainerWorkerBackend::new(
            ContainerWorkerBackendConfig::for_platform(HostPlatform::Linux)
                .with_preferred_runtimes(vec![ContainerRuntimeKind::Docker])
                .with_workdir_root(&workdir_root.0),
            partial_runner,
        );
        let flag_err = backend
            .execute(
                sample_spec(TOOL_ID_DOCUMENT_RETRIEVE, "tc_flag_check"),
                WorkerCancellationToken::new(),
            )
            .await
            .expect_err("incomplete runtime flags must fail closed");
        assert!(matches!(
            flag_err,
            IsolationError::IsolationUnavailable { ref reason, .. } if *reason == expected_reason
        ));
    }

    // Case 4: Unreachable daemon (non-zero `info` / Apple `system status`) and probe timeout fail closed.
    let daemon_down_runner = Arc::new(MockContainerRunner::new(Box::new(|_spec, _cancel| {
        Ok(ContainerProcessOutcome {
            exit_code: Some(1),
            stdout: Vec::new(),
            stdout_bytes_captured: 0,
            stderr_bytes_captured: 24,
            stderr_tail: b"Cannot connect to daemon".to_vec(),
            output_truncated: false,
            timed_out: false,
            cancelled: false,
            elapsed_ms: 5,
        })
    })));
    let daemon_down_backend = ContainerWorkerBackend::new(
        ContainerWorkerBackendConfig::for_platform(HostPlatform::Linux)
            .with_preferred_runtimes(vec![ContainerRuntimeKind::Docker])
            .with_workdir_root(&workdir_root.0),
        daemon_down_runner,
    );
    daemon_down_backend.register_tool(doc_key.clone());
    let daemon_err = daemon_down_backend
        .execute(
            sample_spec(TOOL_ID_DOCUMENT_RETRIEVE, "tc_daemon_down"),
            WorkerCancellationToken::new(),
        )
        .await
        .expect_err("unreachable daemon must fail closed");
    assert!(matches!(
        daemon_err,
        IsolationError::IsolationUnavailable {
            reason: IsolationUnavailableReason::RuntimeDaemonUnavailable,
            ..
        }
    ));
    assert_eq!(
        daemon_down_backend.tool_availability(&doc_key),
        ToolIsolationAvailability::Unavailable {
            reason: IsolationUnavailableReason::RuntimeDaemonUnavailable
        }
    );

    let apple_daemon_down_runner = Arc::new(MockContainerRunner::new(Box::new(|spec, _cancel| {
        if spec.args == ["--version"] {
            return Ok(ok_outcome(b"container 0.3.0\n"));
        }
        Ok(ContainerProcessOutcome {
            exit_code: Some(1),
            stdout: Vec::new(),
            stdout_bytes_captured: 0,
            stderr_bytes_captured: 15,
            stderr_tail: b"service stopped".to_vec(),
            output_truncated: false,
            timed_out: false,
            cancelled: false,
            elapsed_ms: 4,
        })
    })));
    let apple_down_backend = ContainerWorkerBackend::new(
        ContainerWorkerBackendConfig::for_platform(HostPlatform::MacOs)
            .with_preferred_runtimes(vec![ContainerRuntimeKind::AppleContainer])
            .with_workdir_root(&workdir_root.0),
        apple_daemon_down_runner,
    );
    let apple_down_err = apple_down_backend
        .verify_isolation()
        .await
        .expect_err("stopped Apple container service must fail closed");
    assert!(matches!(
        apple_down_err,
        IsolationError::IsolationUnavailable {
            reason: IsolationUnavailableReason::RuntimeDaemonUnavailable,
            ..
        }
    ));

    let probe_timeout_runner = Arc::new(MockContainerRunner::new(Box::new(|_spec, _cancel| {
        Ok(ContainerProcessOutcome {
            exit_code: None,
            stdout: Vec::new(),
            stdout_bytes_captured: 0,
            stderr_bytes_captured: 0,
            stderr_tail: Vec::new(),
            output_truncated: false,
            timed_out: true,
            cancelled: false,
            elapsed_ms: 5_000,
        })
    })));
    let probe_timeout_backend = ContainerWorkerBackend::new(
        ContainerWorkerBackendConfig::for_platform(HostPlatform::Linux)
            .with_preferred_runtimes(vec![ContainerRuntimeKind::Docker])
            .with_workdir_root(&workdir_root.0),
        probe_timeout_runner,
    );
    let probe_timeout_err = probe_timeout_backend
        .verify_isolation()
        .await
        .expect_err("probe timeout must fail closed");
    assert!(matches!(
        probe_timeout_err,
        IsolationError::IsolationUnavailable {
            reason: IsolationUnavailableReason::RuntimeProbeTimedOut,
            ..
        }
    ));

    // Case 5: Attempting to opt out of container isolation fails closed with IsolationRequiredByPolicy.
    let mut opt_out_spec = sample_spec(TOOL_ID_DOCUMENT_RETRIEVE, "tc_opt_out");
    opt_out_spec.container_isolation_required = false;
    let never_called = Arc::new(MockContainerRunner::new(Box::new(|_spec, _cancel| {
        panic!("runner must not execute when container_isolation_required=false");
    })));
    let strict_backend = ContainerWorkerBackend::new(
        ContainerWorkerBackendConfig::for_platform(HostPlatform::Linux)
            .with_workdir_root(&workdir_root.0),
        never_called,
    );
    let opt_out_err = strict_backend
        .execute(opt_out_spec, WorkerCancellationToken::new())
        .await
        .expect_err("container_isolation_required=false must fail closed");
    assert!(matches!(
        opt_out_err,
        IsolationError::IsolationUnavailable {
            reason: IsolationUnavailableReason::IsolationRequiredByPolicy,
            ..
        }
    ));
}

#[tokio::test]
async fn unsafe_mounts_env_vars_argv_and_images_fail_closed_before_launch() {
    let workdir_root = TempDirGuard(unique_test_dir("unsafe-spec"));
    let never_called = Arc::new(MockContainerRunner::new(Box::new(|_spec, _cancel| {
        panic!("runner must not be called for invalid isolation spec");
    })));
    let backend = ContainerWorkerBackend::new(
        ContainerWorkerBackendConfig::for_platform(HostPlatform::Linux)
            .with_workdir_root(&workdir_root.0),
        never_called,
    );

    // Writable extra mount rejected.
    let mut bad_mount_spec = sample_spec(TOOL_ID_DOCUMENT_RETRIEVE, "tc_bad_mount");
    bad_mount_spec
        .extra_read_only_mounts
        .push(ContainerMountSpec {
            host_path: PathBuf::from("/tmp/safe"),
            container_path: "/data".to_owned(),
            access: MountAccess::ReadWriteScopedWorkdir,
        });
    assert!(matches!(
        backend
            .execute(bad_mount_spec, WorkerCancellationToken::new())
            .await,
        Err(IsolationError::UnsafeMountConfiguration { .. })
    ));

    // Sensitive host paths (.ssh, .env, docker.sock, non-normalized //etc, macOS /private/etc)
    // and comma/work-shadowing/duplicate normalized targets rejected.
    assert!(ContainerMountSpec::read_only("/var/run/docker.sock", "/sock").is_err());
    assert!(ContainerMountSpec::read_only("/private/var/run/docker.sock", "/sock").is_err());
    assert!(ContainerMountSpec::read_only("/run/containerd/containerd.sock", "/sock").is_err());
    assert!(ContainerMountSpec::read_only("//etc/passwd", "/cfg").is_err());
    assert!(ContainerMountSpec::read_only("/private/etc/hosts", "/cfg").is_err());
    assert!(ContainerMountSpec::read_only("/tmp/workspace/.ssh", "/keys").is_err());
    assert!(ContainerMountSpec::read_only("/tmp/workspace/.env", "/cfg").is_err());
    assert!(ContainerMountSpec::read_only("/tmp/dir,readonly=false", "/cfg").is_err());
    assert!(ContainerMountSpec::read_only("/tmp/safe", "/etc/override").is_err());
    assert!(ContainerMountSpec::read_only("/tmp/safe", "//etc/override").is_err());
    assert!(ContainerMountSpec::read_only("/tmp/safe", "/work").is_err());
    assert!(ContainerMountSpec::read_only("/tmp/safe", "/work/").is_err());
    assert!(ContainerMountSpec::read_only("/tmp/safe", "//work").is_err());
    assert!(ContainerMountSpec::read_only("/tmp/safe", "/work/sub").is_err());

    // Symlink pointing into /etc must fail closed on validation and before launch.
    #[cfg(unix)]
    {
        let symlink_dir = TempDirGuard(unique_test_dir("symlink-escape"));
        let evil_link = symlink_dir.0.join("etc_link");
        std::os::unix::fs::symlink("/etc", &evil_link).expect("create symlink to /etc");
        assert!(
            ContainerMountSpec::read_only(&evil_link, "/fixtures").is_err(),
            "symlink to /etc must be rejected via canonicalization"
        );
        assert!(
            ContainerMountSpec::read_only(evil_link.join("hosts"), "/fixtures").is_err(),
            "ancestor symlink into /etc must be rejected via canonicalization"
        );
    }

    // Duplicate container mount targets differing only by trailing/repeated slashes rejected.
    let ro_a = TempDirGuard(unique_test_dir("dup-mount-a"));
    let ro_b = TempDirGuard(unique_test_dir("dup-mount-b"));
    let mut dup_mount_spec = sample_spec(TOOL_ID_DOCUMENT_RETRIEVE, "tc_dup_mount");
    dup_mount_spec
        .extra_read_only_mounts
        .push(ContainerMountSpec::read_only(&ro_a.0, "/fixtures").unwrap());
    dup_mount_spec
        .extra_read_only_mounts
        .push(ContainerMountSpec::read_only(&ro_b.0, "/fixtures/").unwrap());
    assert!(matches!(
        backend
            .execute(dup_mount_spec, WorkerCancellationToken::new())
            .await,
        Err(IsolationError::UnsafeMountConfiguration { .. })
    ));

    // Runtime-owned baseline env keys and shell/interpreter injection keys rejected.
    for forbidden_key in [
        "TERMINALQ_EXECUTION_MODE",
        "TERMINALQ_WORKDIR",
        "TERMINALQ_CALL_ID",
        "TZ",
        "PATH",
        "HOME",
        "BASH_ENV",
        "PYTHONPATH",
        "NODE_OPTIONS",
    ] {
        let mut spoof_env_spec = sample_spec(TOOL_ID_DOCUMENT_RETRIEVE, "tc_spoof_base_env");
        spoof_env_spec
            .worker_env
            .insert(forbidden_key.to_owned(), "override".to_owned());
        assert!(
            matches!(
                backend
                    .execute(spoof_env_spec, WorkerCancellationToken::new())
                    .await,
                Err(IsolationError::UnsafeEnvironmentVariable { .. })
            ),
            "key {forbidden_key} must be rejected in worker_env"
        );
    }

    // Defense-in-depth: build_container_worker_env preserves authoritative baseline keys even if called directly.
    let mut direct_spec = sample_spec(TOOL_ID_DOCUMENT_RETRIEVE, "tc_direct_env");
    direct_spec
        .worker_env
        .insert("TERMINALQ_EXECUTION_MODE".to_owned(), "live".to_owned());
    let built_env = build_container_worker_env(&direct_spec);
    assert_eq!(
        built_env
            .get("TERMINALQ_EXECUTION_MODE")
            .map(String::as_str),
        Some("synthetic")
    );

    // workdir_root containing mount option delimiters (',' or ':') fails closed.
    let ok_probe_runner = Arc::new(MockContainerRunner::new(Box::new(|spec, _cancel| {
        if spec.args.first().map(String::as_str) == Some("info") {
            return Ok(ok_outcome(b"27.3.1\n"));
        }
        if spec.args == ["run", "--help"] {
            return Ok(ok_outcome(FULL_HELP_OUTPUT.as_bytes()));
        }
        panic!("run must not execute when workdir_root contains mount delimiters");
    })));
    let bad_workdir_backend = ContainerWorkerBackend::new(
        ContainerWorkerBackendConfig::for_platform(HostPlatform::Linux)
            .with_preferred_runtimes(vec![ContainerRuntimeKind::Docker])
            .with_workdir_root(PathBuf::from("/tmp/tq-bad,readonly=false")),
        ok_probe_runner,
    );
    let bad_workdir_err = bad_workdir_backend
        .execute(
            sample_spec(TOOL_ID_DOCUMENT_RETRIEVE, "tc_bad_workdir"),
            WorkerCancellationToken::new(),
        )
        .await
        .expect_err("comma in workdir_root must fail closed");
    assert!(matches!(
        bad_workdir_err,
        IsolationError::IsolationUnavailable {
            reason: IsolationUnavailableReason::EphemeralWorkdirFailed,
            ..
        }
    ));

    // Secret-shaped worker env key or value rejected.
    let mut secret_env_spec = sample_spec(TOOL_ID_DOCUMENT_RETRIEVE, "tc_bad_env");
    secret_env_spec
        .worker_env
        .insert("OPENAI_API_KEY".to_owned(), "placeholder".to_owned());
    assert!(matches!(
        backend
            .execute(secret_env_spec, WorkerCancellationToken::new())
            .await,
        Err(IsolationError::UnsafeEnvironmentVariable { .. })
    ));

    // Manual override of broker-owned TERMINALQ_AUTH_HANDLES rejected.
    let mut spoof_handles_spec = sample_spec(TOOL_ID_DOCUMENT_RETRIEVE, "tc_spoof_handles");
    spoof_handles_spec.worker_env.insert(
        WORKER_AUTH_HANDLES_ENV_VAR.to_owned(),
        "whd_spoofed".to_owned(),
    );
    assert!(matches!(
        backend
            .execute(spoof_handles_spec, WorkerCancellationToken::new())
            .await,
        Err(IsolationError::UnsafeEnvironmentVariable { .. })
    ));

    // Flag-like image reference rejected.
    let mut bad_image_spec = sample_spec(TOOL_ID_DOCUMENT_RETRIEVE, "tc_bad_image");
    bad_image_spec.image = "--privileged".to_owned();
    assert!(matches!(
        backend
            .execute(bad_image_spec, WorkerCancellationToken::new())
            .await,
        Err(IsolationError::UnsafeImageReference { .. })
    ));

    // Host CLI env filter strips ambient credentials and proxy overrides.
    let filtered = filter_container_cli_env([
        ("PATH", "/usr/bin"),
        ("OPENAI_API_KEY", "sk-1234567890abcdef"),
        ("GITHUB_TOKEN", "ghp_1234567890abcdef"),
        ("HTTPS_PROXY", "http://127.0.0.1:9999"),
        ("TERMINALQ_LIVE_OPT_IN", "1"),
    ]);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered.get("PATH").map(String::as_str), Some("/usr/bin"));
}

// ===========================================================================
// 4. Opaque auth brokering seam (worker_auth_broker) & secret non-leakage
// ===========================================================================

struct RecordingServiceTransport {
    observed_secret: Mutex<Option<String>>,
    echo_secret_in_body: bool,
}

impl AuthorizedServiceTransport for RecordingServiceTransport {
    fn execute_authorized(
        &self,
        service_id: &str,
        operation: &str,
        scope: &ServiceScope,
        _payload: &Value,
        secret: &SecretValue,
    ) -> Result<ServiceTransportOutput, ServiceTransportFailure> {
        *self.observed_secret.lock().unwrap() = Some(secret.expose_secret().to_owned());
        let body = if self.echo_secret_in_body {
            json!({
                "service": service_id,
                "leaked": format!("upstream echoed {}", secret.expose_secret())
            })
        } else {
            json!({
                "service": service_id,
                "operation": operation,
                "scope": scope.as_str(),
                "accounts": [{ "account_id": "acct_01", "balance_usd": 125_000 }]
            })
        };
        Ok(ServiceTransportOutput {
            status_code: 200,
            body,
        })
    }
}

#[test]
fn worker_auth_broker_mediates_scoped_handles_without_exposing_reusable_secrets() {
    let raw_secret = "sk-synthetic-reusable-secret-998877665544332211";
    let owner = PrincipalId::parse("prn_owner").unwrap();
    let other_user = PrincipalId::parse("prn_other").unwrap();
    let vault_ref = VaultRef::parse("vlt_local_portfolio").unwrap();
    let read_scope = ServiceScope::parse("portfolio.read").unwrap();
    let write_scope = ServiceScope::parse("documents.read").unwrap();

    let vault = SyntheticVault::new();
    let cred_broker = Arc::new(CredentialBroker::synthetic(vault));
    cred_broker
        .register_binding("bind_local_portfolio", &owner, &vault_ref)
        .unwrap();
    cred_broker
        .store(&owner, &vault_ref, &SecretValue::new(raw_secret).unwrap())
        .unwrap();

    let transport = Arc::new(RecordingServiceTransport {
        observed_secret: Mutex::new(None),
        echo_secret_in_body: false,
    });
    let auth_broker = CredentialBackedWorkerAuthBroker::new(
        Arc::clone(&cred_broker),
        Arc::clone(&transport) as Arc<dyn AuthorizedServiceTransport>,
    );

    let call_id = ToolCallId::parse("tc_auth_01").unwrap();
    let run_id = BotRunId::parse("run_auth_01").unwrap();
    let tool_key = sample_key(TOOL_ID_PORTFOLIO_INSPECT);

    // Cross-principal issuance must fail closed without revealing secret.
    let cross_err = auth_broker
        .issue_scoped_handle(WorkerAuthLeaseRequest {
            call_id: call_id.clone(),
            run_id: run_id.clone(),
            tool_key: tool_key.clone(),
            service_id: "local_portfolio".to_owned(),
            owner_principal_id: other_user,
            vault_ref: vault_ref.clone(),
            required_scopes: BTreeSet::from([read_scope.clone()]),
            granted_scopes: BTreeSet::from([read_scope.clone()]),
            issued_at_epoch_ms: T0_MS,
            ttl_ms: DEFAULT_WORKER_AUTH_TTL_MS,
            max_uses: 1,
        })
        .expect_err("cross-principal handle issuance must fail closed");
    assert!(matches!(
        cross_err,
        WorkerAuthError::CredentialDenied { .. }
    ));
    assert!(!format!("{cross_err} {cross_err:?}").contains(raw_secret));

    // Legitimate owner issuance produces an opaque handle and sanitized lease/receipt.
    let (lease, issue_receipt) = auth_broker
        .issue_scoped_handle(WorkerAuthLeaseRequest {
            call_id: call_id.clone(),
            run_id: run_id.clone(),
            tool_key: tool_key.clone(),
            service_id: "local_portfolio".to_owned(),
            owner_principal_id: owner.clone(),
            vault_ref: vault_ref.clone(),
            required_scopes: BTreeSet::from([read_scope.clone()]),
            granted_scopes: BTreeSet::from([read_scope.clone()]),
            issued_at_epoch_ms: T0_MS,
            ttl_ms: 10_000,
            max_uses: 1,
        })
        .expect("owner handle issuance should succeed");

    assert!(lease.handle.as_str().starts_with("whd_"));
    assert!(lease.is_safe_for_transcript());
    assert!(issue_receipt.is_sanitized());
    assert_eq!(issue_receipt.vault_status, VaultStatus::Available);

    // Reusable secret must NEVER appear in handle, lease JSON, receipt JSON, or Debug/Display.
    let serialized_artifacts = format!(
        "{} {:?} {} {}",
        lease.handle,
        lease,
        serde_json::to_string(&lease).unwrap(),
        serde_json::to_string(&issue_receipt).unwrap()
    );
    assert!(!serialized_artifacts.contains(raw_secret));

    // Wrong call_id, wrong service_id, unapproved scope, and expired timestamp all fail closed.
    assert!(matches!(
        auth_broker.mediate_service_call(&AuthorizedServiceCall {
            handle: lease.handle.clone(),
            call_id: ToolCallId::parse("tc_other_call").unwrap(),
            service_id: "local_portfolio".to_owned(),
            required_scope: read_scope.clone(),
            operation: "fetch_snapshot".to_owned(),
            payload: json!({}),
            now_epoch_ms: T0_MS + 1_000,
        }),
        Err(WorkerAuthError::CallBindingMismatch { .. })
    ));
    assert!(matches!(
        auth_broker.mediate_service_call(&AuthorizedServiceCall {
            handle: lease.handle.clone(),
            call_id: call_id.clone(),
            service_id: "other_service".to_owned(),
            required_scope: read_scope.clone(),
            operation: "fetch_snapshot".to_owned(),
            payload: json!({}),
            now_epoch_ms: T0_MS + 1_000,
        }),
        Err(WorkerAuthError::ServiceMismatch { .. })
    ));
    assert!(matches!(
        auth_broker.mediate_service_call(&AuthorizedServiceCall {
            handle: lease.handle.clone(),
            call_id: call_id.clone(),
            service_id: "local_portfolio".to_owned(),
            required_scope: write_scope,
            operation: "fetch_snapshot".to_owned(),
            payload: json!({}),
            now_epoch_ms: T0_MS + 1_000,
        }),
        Err(WorkerAuthError::ScopeDenied { .. })
    ));
    assert!(matches!(
        auth_broker.mediate_service_call(&AuthorizedServiceCall {
            handle: lease.handle.clone(),
            call_id: call_id.clone(),
            service_id: "local_portfolio".to_owned(),
            required_scope: read_scope.clone(),
            operation: "fetch_snapshot".to_owned(),
            payload: json!({}),
            now_epoch_ms: T0_MS + 10_000,
        }),
        Err(WorkerAuthError::HandleExpired { .. })
    ));

    // Valid mediated call succeeds on the host transport, consumes the single use, and redacts receipt.
    let response: MediatedServiceResponse = auth_broker
        .mediate_service_call(&AuthorizedServiceCall {
            handle: lease.handle.clone(),
            call_id: call_id.clone(),
            service_id: "local_portfolio".to_owned(),
            required_scope: read_scope.clone(),
            operation: "fetch_snapshot".to_owned(),
            payload: json!({ "account_scope": "primary" }),
            now_epoch_ms: T0_MS + 1_000,
        })
        .expect("mediated service call should succeed");
    assert_eq!(response.status_code, 200);
    assert!(response.receipt.is_sanitized());
    assert_eq!(
        transport.observed_secret.lock().unwrap().as_deref(),
        Some(raw_secret)
    );
    assert!(
        !serde_json::to_string(&response.body)
            .unwrap()
            .contains(raw_secret)
    );
    assert!(
        !serde_json::to_string(&response.receipt)
            .unwrap()
            .contains(raw_secret)
    );

    // Replay beyond max_uses=1 fails closed with HandleExhausted.
    let replay_err = auth_broker
        .mediate_service_call(&AuthorizedServiceCall {
            handle: lease.handle.clone(),
            call_id: call_id.clone(),
            service_id: "local_portfolio".to_owned(),
            required_scope: read_scope.clone(),
            operation: "fetch_snapshot".to_owned(),
            payload: json!({}),
            now_epoch_ms: T0_MS + 1_100,
        })
        .expect_err("single-use handle replay must fail closed");
    assert!(matches!(
        replay_err,
        WorkerAuthError::HandleExhausted { .. }
    ));

    // Upstream response echoing secret value is blocked fail-closed with SecretLeakPrevented.
    let leaky_transport = Arc::new(RecordingServiceTransport {
        observed_secret: Mutex::new(None),
        echo_secret_in_body: true,
    });
    let leaky_broker = Arc::new(CredentialBackedWorkerAuthBroker::new(
        Arc::clone(&cred_broker),
        leaky_transport,
    ));
    let (lease2, _) = leaky_broker
        .issue_scoped_handle(WorkerAuthLeaseRequest {
            call_id: ToolCallId::parse("tc_auth_02").unwrap(),
            run_id: run_id.clone(),
            tool_key: tool_key.clone(),
            service_id: "local_portfolio".to_owned(),
            owner_principal_id: owner.clone(),
            vault_ref: vault_ref.clone(),
            required_scopes: BTreeSet::from([read_scope.clone()]),
            granted_scopes: BTreeSet::from([read_scope.clone()]),
            issued_at_epoch_ms: T0_MS,
            ttl_ms: 10_000,
            max_uses: 2,
        })
        .unwrap();
    let leak_err = leaky_broker
        .mediate_service_call(&AuthorizedServiceCall {
            handle: lease2.handle.clone(),
            call_id: ToolCallId::parse("tc_auth_02").unwrap(),
            service_id: "local_portfolio".to_owned(),
            required_scope: read_scope.clone(),
            operation: "fetch_snapshot".to_owned(),
            payload: json!({}),
            now_epoch_ms: T0_MS + 500,
        })
        .expect_err("upstream secret echo must be blocked fail-closed");
    assert!(matches!(
        leak_err,
        WorkerAuthError::SecretLeakPrevented { .. }
    ));
    assert!(!format!("{leak_err} {leak_err:?}").contains(raw_secret));

    // RAII WorkerAuthHandleGuard revokes all call handles automatically on drop.
    {
        let _guard = WorkerAuthHandleGuard::new(
            Arc::clone(&leaky_broker) as Arc<dyn WorkerAuthBroker>,
            ToolCallId::parse("tc_auth_02").unwrap(),
        );
    }
    let after_guard_err = leaky_broker
        .mediate_service_call(&AuthorizedServiceCall {
            handle: lease2.handle,
            call_id: ToolCallId::parse("tc_auth_02").unwrap(),
            service_id: "local_portfolio".to_owned(),
            required_scope: read_scope,
            operation: "fetch_snapshot".to_owned(),
            payload: json!({}),
            now_epoch_ms: T0_MS + 600,
        })
        .expect_err("handle must be revoked after guard drop");
    assert!(matches!(
        after_guard_err,
        WorkerAuthError::HandleRevoked { .. }
    ));
}

// ===========================================================================
// 5. End-to-end ToolBroker + ContainerToolWorker + WorkerAuthBroker integration
// ===========================================================================

fn build_portfolio_broker_fixture(
    worker: Arc<dyn ToolWorkerDispatcher>,
) -> (
    ToolBroker,
    Arc<InMemoryApprovalVerifier>,
    AuthoritySnapshot,
    Principal,
    RoomId,
    BotRunId,
) {
    let operator = Principal::new(
        PrincipalId::parse("prn_operator").unwrap(),
        PrincipalKind::Human,
        "Workspace Operator",
    )
    .unwrap();
    let owner = Principal::new(
        PrincipalId::parse("prn_owner").unwrap(),
        PrincipalKind::Human,
        "Desk Owner",
    )
    .unwrap();
    let bot_p = Principal::new(
        PrincipalId::parse("prn_bot_wire").unwrap(),
        PrincipalKind::Bot,
        "Night Wire Specialist",
    )
    .unwrap();
    let bot_id = BotId::parse("bot_wire").unwrap();
    let room_id = RoomId::parse("rm_desk").unwrap();
    let turn_id = TurnId::parse("trn_10").unwrap();
    let run_id = BotRunId::parse("run_10").unwrap();
    let policy_rev = Revision::new(1).unwrap();

    let mut reg = ToolManifestRegistry::new();
    register_initial_readonly_manifests(&mut reg, &operator, T0_RFC3339).unwrap();
    let registry = Arc::new(RwLock::new(reg));
    let verifier = Arc::new(InMemoryApprovalVerifier::new());
    let broker = ToolBroker::new(
        registry,
        Arc::clone(&verifier) as Arc<dyn ApprovalVerifier>,
        worker,
    );

    let all_caps = BTreeSet::from([
        BotCapability::ReadRoomContext,
        BotCapability::ReadDocuments,
        BotCapability::InspectPortfolio,
        BotCapability::DeterministicCalculation,
        BotCapability::PublishContribution,
    ]);
    let all_tools = BTreeSet::from([
        ToolId::parse(TOOL_ID_DOCUMENT_RETRIEVE).unwrap(),
        ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).unwrap(),
        ToolId::parse(TOOL_ID_DETERMINISTIC_CALCULATE).unwrap(),
    ]);
    let portfolio_scopes = BTreeSet::from([ServiceScope::parse("portfolio.read").unwrap()]);
    let local_policy = ProcessingPolicy::local_default();

    let delegation = InitiatingDelegation::new(InitiatingDelegationSpec {
        acting_bot_principal: bot_p.clone(),
        acting_bot_id: bot_id.clone(),
        acting_bot_version: BotVersion::initial(),
        initiating_user: owner.clone(),
        initiating_session_id: "sess_owner_10".to_owned(),
        initiating_role: PrincipalRole::Owner,
        room_id: room_id.clone(),
        turn_id,
        run_id: run_id.clone(),
        execution_generation: ExecutionGeneration::initial(),
        delegated_capabilities: all_caps.clone(),
        delegated_tools: all_tools.clone(),
        delegated_scopes: portfolio_scopes.clone(),
        processing_policy: local_policy.clone(),
        allow_room_disclosure: false,
        active: true,
    })
    .unwrap();

    let service = ServiceAuthority::new().with_binding(ServiceBindingGrant {
        service_id: "local_portfolio".to_owned(),
        owner_principal_id: owner.id().clone(),
        granted_scopes: portfolio_scopes.clone(),
        revoked: false,
        allow_room_disclosure: false,
    });

    let room = Room::new(
        room_id.clone(),
        &owner,
        vec![owner.id().clone(), bot_p.id().clone()],
    )
    .unwrap();
    let room_auth = RoomAuthority {
        room,
        status: RoomStatus::Active,
        policy_revision: policy_rev,
        bot_member_active: true,
        allowed_capabilities: all_caps.clone(),
        allowed_tools: all_tools.clone(),
        allowed_scopes: portfolio_scopes.clone(),
        processing_policy: local_policy.clone(),
        allow_private_data_disclosure: false,
    };

    let bot_def = BotDefinition::new(
        bot_id,
        BotVersion::initial(),
        &operator,
        BotDefinitionSpec {
            role: "Desk specialist".to_owned(),
            instructions: "Use brokered read-only tools only.".to_owned(),
            harness: HarnessId::parse("synthetic").unwrap(),
            model_selection: ModelSelection::new("local_anvil", "synthetic-v1").unwrap(),
            declared_capabilities: all_caps.clone(),
            required_tools: all_tools.clone(),
            supported_output_types: BTreeSet::from([BotOutputType::Contribution]),
            processing_policy: local_policy.clone(),
        },
    )
    .unwrap();
    let room_grants = RoomBotGrants::new(
        room_id.clone(),
        policy_rev,
        all_caps,
        all_tools,
        BTreeSet::from([BotOutputType::Contribution]),
        local_policy,
    );
    let bot_auth = BotAuthority {
        definition: bot_def,
        enabled: true,
        room_grants,
        allowed_scopes: portfolio_scopes.clone(),
        allow_room_disclosure: false,
    };

    let v1 = BTreeSet::from([ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION).unwrap()]);
    let dests = BTreeSet::from(["local_anvil".to_owned(), "synthetic".to_owned()]);
    let tool_grants = ToolGrantSet::new().with_grant(ToolGrant {
        tool_id: ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).unwrap(),
        allowed_versions: v1,
        granted_scopes: portfolio_scopes,
        allowed_destinations: dests,
        allow_room_disclosure: false,
    });

    let snapshot = AuthoritySnapshot {
        delegation,
        service,
        room: room_auth,
        bot: bot_auth,
        tool_grants,
        active_run_generation: ExecutionGeneration::initial(),
    };

    (broker, verifier, snapshot, owner, room_id, run_id)
}

#[test]
fn container_tool_worker_integrates_with_tool_broker_and_revokes_auth_handles_after_dispatch() {
    let workdir_root = TempDirGuard(unique_test_dir("broker-integration"));
    let raw_secret = "sk-portfolio-secret-never-in-container-424242";
    let owner_id = PrincipalId::parse("prn_owner").unwrap();
    let vault_ref = VaultRef::parse("vlt_portfolio_desk").unwrap();

    let cred_broker = Arc::new(CredentialBroker::synthetic(SyntheticVault::new()));
    cred_broker
        .register_binding("bind_portfolio_desk", &owner_id, &vault_ref)
        .unwrap();
    cred_broker
        .store(
            &owner_id,
            &vault_ref,
            &SecretValue::new(raw_secret).unwrap(),
        )
        .unwrap();

    let auth_broker = Arc::new(CredentialBackedWorkerAuthBroker::with_deny_all_transport(
        Arc::clone(&cred_broker),
    ));

    let captured_handles = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured_handles_clone = Arc::clone(&captured_handles);

    let worker_payload = json!({
        "source_refs": [{
            "source_kind": "portfolio",
            "source_name": "Synthetic Portfolio Fixture",
            "locator": "synthetic://portfolio/pf_owner_primary",
            "evidence_id": null
        }],
        "observation_time": "2026-01-10T08:30:00Z",
        "cache_status": "cache_hit",
        "warnings": [],
        "visibility": "private_owner",
        "output": {
            "portfolio_id": "pf_owner_primary",
            "as_of": "2026-01-10T08:30:00Z",
            "currency": "USD",
            "total_value_cents": 25_000_000,
            "total_value_display": "$250,000.00",
            "weight_sum_tenths_pct": 1000,
            "filtered": false,
            "holding_count": 1,
            "holdings": [
                {
                    "symbol": "VTI",
                    "name": "Total Stock Market ETF",
                    "asset_class": "broad_market_etf",
                    "cap_eligible": false,
                    "market_value_cents": 25_000_000,
                    "market_value_display": "$250,000.00",
                    "weight_tenths_pct": 1000,
                    "weight_display": "100.0%",
                    "last_price_cents": 25_000,
                    "last_display": "$250.00",
                    "change_bps": 45,
                    "change_display": "+0.45%",
                    "flags": []
                }
            ]
        }
    });
    let worker_payload_bytes = serde_json::to_vec(&worker_payload).unwrap();

    let runner = Arc::new(MockContainerRunner::new(Box::new(move |spec, _cancel| {
        if spec.args.first().map(String::as_str) == Some("info") {
            return Ok(ok_outcome(b"27.3.1\n"));
        }
        if spec.args == ["run", "--help"] {
            return Ok(ok_outcome(FULL_HELP_OUTPUT.as_bytes()));
        }
        // Raw secret must NEVER appear in container argv, host env, or stdin!
        let joined_args = spec.args.join(" ");
        assert!(!joined_args.contains(raw_secret));
        if let Some(stdin) = &spec.stdin_payload {
            assert!(!String::from_utf8_lossy(stdin).contains(raw_secret));
        }
        for arg in &spec.args {
            if let Some(handles) = arg.strip_prefix(&format!("{WORKER_AUTH_HANDLES_ENV_VAR}=")) {
                captured_handles_clone
                    .lock()
                    .unwrap()
                    .push(handles.to_owned());
            }
        }
        Ok(ok_outcome(&worker_payload_bytes))
    })));

    let backend = Arc::new(ContainerWorkerBackend::new(
        ContainerWorkerBackendConfig::for_platform(HostPlatform::Linux)
            .with_workdir_root(&workdir_root.0),
        runner,
    ));
    let portfolio_key = sample_key(TOOL_ID_PORTFOLIO_INSPECT);
    let container_worker = Arc::new(
        ContainerToolWorker::new(Arc::clone(&backend))
            .with_tool_image(portfolio_key.clone(), TEST_IMAGE)
            .with_auth_broker(
                Arc::clone(&auth_broker) as Arc<dyn WorkerAuthBroker>,
                BTreeMap::from([("local_portfolio".to_owned(), vault_ref)]),
            ),
    );

    let (broker, verifier, snapshot, owner, _room_id, run_id) =
        build_portfolio_broker_fixture(container_worker);

    let raw_args = json!({
        "portfolio_id": "pf_owner_primary",
        "include_cash": true
    });
    let digest = compute_canonical_args_digest(&raw_args).unwrap();
    let target_resource = ResourceId::parse("res_pf_owner_primary").unwrap();
    let approval_id = ApprovalId::parse("apr_portfolio_01").unwrap();
    let policy_rev = Revision::new(1).unwrap();

    let binding = ApprovalBinding::new(ApprovalBindingSpec {
        tool_id: ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).unwrap(),
        tool_version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION).unwrap(),
        canonical_args_digest: digest,
        target: target_resource.clone(),
        acting_principal: owner.id().clone(),
        disclosure_audience: DisclosureAudience::PrivateOwner(owner.id().clone()),
        destination: ProcessingDestination::local_default(),
        expires_at_epoch_ms: EXPIRES_MS,
        policy_revision: policy_rev,
        max_uses: SINGLE_USE_MAX_USES,
    })
    .unwrap();
    let mut approval =
        ApprovalRequest::new(approval_id.clone(), run_id, binding, T0_MS - 1_000).unwrap();
    approval
        .apply_decision(
            &owner,
            ApprovalDecisionKind::Approve,
            T0_MS - 500,
            policy_rev,
        )
        .unwrap();
    verifier.insert(approval, None).unwrap();

    let proposal = ProposedToolInvocation {
        call_id: ToolCallId::parse("tc_broker_container_01").unwrap(),
        evidence_id: EvidenceId::parse("ev_broker_container_01").unwrap(),
        tool_id: ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).unwrap(),
        tool_version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION).unwrap(),
        target_resource_id: target_resource,
        raw_args,
        execution_mode: ExecutionMode::Synthetic,
        requested_destination: ProcessingDestination::local_default(),
        execution_disclosure_audience: DisclosureAudience::PrivateOwner(owner.id().clone()),
        execution_approval_id: Some(approval_id),
        require_approval: true,
        additional_required_capabilities: BTreeSet::new(),
        requested_at: T0_RFC3339.to_owned(),
        requested_at_epoch_ms: T0_MS,
    };

    let queued = match broker.queue_invocation(proposal, &snapshot) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("expected queued, got denied: {d}"),
    };

    let executed = match broker.dispatch_queued(queued, &snapshot, T1_RFC3339, T1_MS) {
        DispatchOutcome::Executed(exec) => *exec,
        other => panic!("expected Executed, got {other:?}"),
    };
    assert_eq!(executed.receipt().status, ToolCallStatus::Completed);
    assert!(executed.receipt().is_sanitized());

    // Verify opaque handle was injected into container env and automatically revoked after dispatch.
    let handles = captured_handles.lock().unwrap().clone();
    assert_eq!(handles.len(), 1);
    let parsed_handle = WorkerAuthHandle::parse(&handles[0]).expect("opaque whd_ handle");
    let lease = auth_broker
        .inspect_lease(&parsed_handle)
        .expect("lease tracked");
    assert!(
        lease.revoked,
        "WorkerAuthHandleGuard must revoke scoped handle automatically when dispatch returns"
    );

    // Container receipt recorded and sanitized.
    let container_receipt = backend
        .recorded_receipt(&ToolCallId::parse("tc_broker_container_01").unwrap())
        .expect("container execution receipt recorded");
    assert!(container_receipt.is_sanitized());
    assert_eq!(container_receipt.auth_handles_attached, vec![parsed_handle]);
}

#[tokio::test]
async fn regression_hardening_cancel_wakeup_orphaned_descendant_stderr_overflow_vault_status_and_entropy()
 {
    // 1. WorkerCancellationToken::cancelled() wakes reliably across concurrent cancel().
    for _ in 0..32 {
        let token = WorkerCancellationToken::new();
        let waiter_token = token.clone();
        let waiter = tokio::spawn(async move {
            waiter_token.cancelled().await;
        });
        tokio::task::yield_now().await;
        token.cancel();
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("cancelled() must never miss wakeup")
            .expect("waiter task completed");
    }

    // 2. Process-group kill terminates orphaned descendants holding stdout/stderr FDs and reclaims
    //    all stdio reader threads cleanly across repeated timeouts/cancellations.
    #[cfg(unix)]
    {
        let script_dir = TempDirGuard(unique_test_dir("orphan-fd-cli"));
        let workdir_root = TempDirGuard(unique_test_dir("orphan-fd-work"));
        let child_pid_file = script_dir.0.join("descendant.pid");
        let fake_cli = write_fake_cli_script(
            &script_dir.0,
            "fake-docker-orphan.sh",
            &format!(
                r#"#!/bin/sh
set -eu
case "${{1:-}}" in
  info) echo "27.4.0"; exit 0 ;;
  rm) exit 0 ;;
  run)
    if [ "${{2:-}}" = "--help" ]; then
      echo "--read-only --network --cpus --memory --pids-limit"
      exit 0
    fi
    # Spawn a long-lived background descendant inheriting stdout/stderr FDs and record its PID.
    sleep 30 &
    echo "$!" > "{pid_file}"
    exec sleep 30
    ;;
esac
exit 1
"#,
                pid_file = child_pid_file.display()
            ),
        );
        let backend = ContainerWorkerBackend::new(
            ContainerWorkerBackendConfig::for_platform(HostPlatform::current())
                .with_preferred_runtimes(vec![ContainerRuntimeKind::Docker])
                .with_binary_override(ContainerRuntimeKind::Docker, fake_cli.to_string_lossy())
                .with_workdir_root(&workdir_root.0),
            Arc::new(ProcessContainerCommandRunner),
        );
        for iter in 0..3 {
            let _ = std::fs::remove_file(&child_pid_file);
            let mut spec = sample_spec(
                TOOL_ID_DETERMINISTIC_CALCULATE,
                &format!("tc_orphan_timeout_{iter}"),
            );
            spec.resource_limits.timeout_ms = 120;
            let started = std::time::Instant::now();
            let err = backend
                .execute(spec, WorkerCancellationToken::new())
                .await
                .expect_err("must time out even if descendant inherits stdout FD");
            assert!(matches!(err, IsolationError::TimedOut { .. }));
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "timeout must return promptly after process-group kill and reader join"
            );
            if let Ok(pid_str) = std::fs::read_to_string(&child_pid_file) {
                let pid = pid_str.trim();
                if !pid.is_empty() {
                    let alive = std::process::Command::new("/bin/kill")
                        .args(["-0", pid])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    assert!(
                        !alive,
                        "descendant pid {pid} must be terminated by process-group kill so stdio threads exit"
                    );
                }
            }
        }
        assert_eq!(
            std::fs::read_dir(&workdir_root.0).unwrap().count(),
            0,
            "ephemeral workdir must be cleaned up promptly"
        );
    }

    // 3. revoke_handle preserves backing VaultStatus::Available and two fresh brokers mint distinct CSPRNG handles.
    let owner = PrincipalId::parse("prn_owner").unwrap();
    let vault_ref = VaultRef::parse("vlt_entropy_check").unwrap();
    let scope = ServiceScope::parse("portfolio.read").unwrap();
    let cred_broker = Arc::new(CredentialBroker::synthetic(SyntheticVault::new()));
    cred_broker
        .register_binding("bind_entropy_check", &owner, &vault_ref)
        .unwrap();
    cred_broker
        .store(
            &owner,
            &vault_ref,
            &SecretValue::new("sk-entropy-test-secret-0011223344").unwrap(),
        )
        .unwrap();

    let broker_a =
        CredentialBackedWorkerAuthBroker::with_deny_all_transport(Arc::clone(&cred_broker));
    let broker_b =
        CredentialBackedWorkerAuthBroker::with_deny_all_transport(Arc::clone(&cred_broker));
    let make_req = || WorkerAuthLeaseRequest {
        call_id: ToolCallId::parse("tc_same_meta").unwrap(),
        run_id: BotRunId::parse("run_same_meta").unwrap(),
        tool_key: sample_key(TOOL_ID_PORTFOLIO_INSPECT),
        service_id: "local_portfolio".to_owned(),
        owner_principal_id: owner.clone(),
        vault_ref: vault_ref.clone(),
        required_scopes: BTreeSet::from([scope.clone()]),
        granted_scopes: BTreeSet::from([scope.clone()]),
        issued_at_epoch_ms: T0_MS,
        ttl_ms: DEFAULT_WORKER_AUTH_TTL_MS,
        max_uses: 1,
    };
    let (lease_a, _) = broker_a.issue_scoped_handle(make_req()).unwrap();
    let (lease_b, _) = broker_b.issue_scoped_handle(make_req()).unwrap();
    assert_ne!(
        lease_a.handle, lease_b.handle,
        "identical request metadata on two fresh brokers must produce distinct CSPRNG handles"
    );
    let revoke_receipt = broker_a.revoke_handle(&lease_a.handle).unwrap();
    assert_eq!(
        revoke_receipt.vault_status,
        VaultStatus::Available,
        "revoking an ephemeral worker handle must not misreport backing vault as Revoked"
    );
    assert_eq!(
        cred_broker.binding_status("bind_entropy_check"),
        Some(VaultStatus::Available)
    );

    // 3b. If the backing CredentialBroker binding IS revoked between issuance and handle
    //     revocation, revoke_handle queries live status and accurately reports VaultStatus::Revoked.
    let vault_ref_revoked = VaultRef::parse("vlt_revoked_midflight").unwrap();
    cred_broker
        .register_binding("bind_revoked_midflight", &owner, &vault_ref_revoked)
        .unwrap();
    cred_broker
        .store(
            &owner,
            &vault_ref_revoked,
            &SecretValue::new("sk-midflight-revoke-secret-556677").unwrap(),
        )
        .unwrap();
    let (lease_mid, _) = broker_a
        .issue_scoped_handle(WorkerAuthLeaseRequest {
            call_id: ToolCallId::parse("tc_midflight_revoke").unwrap(),
            run_id: BotRunId::parse("run_midflight_revoke").unwrap(),
            tool_key: sample_key(TOOL_ID_PORTFOLIO_INSPECT),
            service_id: "local_portfolio".to_owned(),
            owner_principal_id: owner.clone(),
            vault_ref: vault_ref_revoked,
            required_scopes: BTreeSet::from([scope.clone()]),
            granted_scopes: BTreeSet::from([scope.clone()]),
            issued_at_epoch_ms: T0_MS,
            ttl_ms: DEFAULT_WORKER_AUTH_TTL_MS,
            max_uses: 1,
        })
        .unwrap();
    cred_broker
        .revoke_binding(&owner, "bind_revoked_midflight")
        .unwrap();
    let mid_revoke_receipt = broker_a.revoke_handle(&lease_mid.handle).unwrap();
    assert_eq!(
        mid_revoke_receipt.vault_status,
        VaultStatus::Revoked,
        "revoke_handle must reflect live backing vault revocation rather than stale issuance status"
    );

    // 4. Stderr-only output limit overflow through ContainerToolWorker reports actual_bytes > max_bytes.
    let workdir_stderr = TempDirGuard(unique_test_dir("stderr-overflow"));
    let stderr_runner = Arc::new(MockContainerRunner::new(Box::new(|spec, _cancel| {
        if spec.args.first().map(String::as_str) == Some("info") {
            return Ok(ok_outcome(b"27.3.1\n"));
        }
        if spec.args == ["run", "--help"] {
            return Ok(ok_outcome(FULL_HELP_OUTPUT.as_bytes()));
        }
        if spec.args.first().map(String::as_str) == Some("rm") {
            return Ok(ok_outcome(b""));
        }
        Ok(ContainerProcessOutcome {
            exit_code: None,
            stdout: Vec::new(),
            stdout_bytes_captured: 0,
            stderr_bytes_captured: spec.max_output_bytes,
            stderr_tail: b"stderr overflow".to_vec(),
            output_truncated: true,
            timed_out: false,
            cancelled: false,
            elapsed_ms: 9,
        })
    })));
    let stderr_backend = Arc::new(ContainerWorkerBackend::new(
        ContainerWorkerBackendConfig::for_platform(HostPlatform::Linux)
            .with_workdir_root(&workdir_stderr.0),
        stderr_runner,
    ));
    let portfolio_key = sample_key(TOOL_ID_PORTFOLIO_INSPECT);
    let auth_broker = Arc::new(CredentialBackedWorkerAuthBroker::with_deny_all_transport(
        Arc::clone(&cred_broker),
    ));
    let container_worker = Arc::new(
        ContainerToolWorker::new(Arc::clone(&stderr_backend))
            .with_tool_image(portfolio_key.clone(), TEST_IMAGE)
            .with_auth_lease_ttl_ms(120_000)
            .with_auth_broker(
                Arc::clone(&auth_broker) as Arc<dyn WorkerAuthBroker>,
                BTreeMap::from([("local_portfolio".to_owned(), vault_ref.clone())]),
            ),
    );
    let (broker, verifier, snapshot, owner_p, _room_id, run_id) =
        build_portfolio_broker_fixture(container_worker);
    let raw_args = json!({ "portfolio_id": "pf_owner_primary", "include_cash": true });
    let digest = compute_canonical_args_digest(&raw_args).unwrap();
    let target = ResourceId::parse("res_pf_stderr_01").unwrap();
    let approval_id = ApprovalId::parse("apr_stderr_01").unwrap();
    let policy_rev = Revision::new(1).unwrap();
    let binding = ApprovalBinding::new(ApprovalBindingSpec {
        tool_id: ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).unwrap(),
        tool_version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION).unwrap(),
        canonical_args_digest: digest,
        target: target.clone(),
        acting_principal: owner_p.id().clone(),
        disclosure_audience: DisclosureAudience::PrivateOwner(owner_p.id().clone()),
        destination: ProcessingDestination::local_default(),
        expires_at_epoch_ms: EXPIRES_MS,
        policy_revision: policy_rev,
        max_uses: SINGLE_USE_MAX_USES,
    })
    .unwrap();
    let mut approval =
        ApprovalRequest::new(approval_id.clone(), run_id, binding, T0_MS - 1_000).unwrap();
    approval
        .apply_decision(
            &owner_p,
            ApprovalDecisionKind::Approve,
            T0_MS - 500,
            policy_rev,
        )
        .unwrap();
    verifier.insert(approval, None).unwrap();
    let queued = match broker.queue_invocation(
        ProposedToolInvocation {
            call_id: ToolCallId::parse("tc_stderr_overflow").unwrap(),
            evidence_id: EvidenceId::parse("ev_stderr_overflow").unwrap(),
            tool_id: ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).unwrap(),
            tool_version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION).unwrap(),
            target_resource_id: target,
            raw_args,
            execution_mode: ExecutionMode::Synthetic,
            requested_destination: ProcessingDestination::local_default(),
            execution_disclosure_audience: DisclosureAudience::PrivateOwner(owner_p.id().clone()),
            execution_approval_id: Some(approval_id),
            require_approval: true,
            additional_required_capabilities: BTreeSet::new(),
            requested_at: T0_RFC3339.to_owned(),
            requested_at_epoch_ms: T0_MS,
        },
        &snapshot,
    ) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("expected queued, got denied: {d}"),
    };
    match broker.dispatch_queued(queued, &snapshot, T1_RFC3339, T1_MS) {
        DispatchOutcome::WorkerFailed { error, receipt } => {
            assert!(receipt.is_sanitized());
            match *error {
                terminalq_runtime::tools::ToolExecutionError::OutputLimitExceeded {
                    actual_bytes,
                    max_bytes,
                    ..
                } => {
                    assert!(
                        actual_bytes > max_bytes,
                        "stderr overflow must report actual_bytes ({actual_bytes}) > max_bytes ({max_bytes})"
                    );
                }
                other => panic!("expected OutputLimitExceeded, got {other:?}"),
            }
        }
        other => panic!("expected WorkerFailed, got {other:?}"),
    }

    // 5. Cold runtime verification completes before handle issuance and lease expiry covers full
    //    timeout + prep/launch margin so a near-deadline mediated call succeeds.
    let workdir_cold = TempDirGuard(unique_test_dir("cold-probe-ttl"));
    let observed_handle_during_run = Arc::new(Mutex::new(None::<WorkerAuthHandle>));
    let observed_handle_clone = Arc::clone(&observed_handle_during_run);
    let cold_transport = Arc::new(RecordingServiceTransport {
        observed_secret: Mutex::new(None),
        echo_secret_in_body: false,
    });
    let cold_auth_broker = Arc::new(CredentialBackedWorkerAuthBroker::new(
        Arc::clone(&cred_broker),
        Arc::clone(&cold_transport) as Arc<dyn AuthorizedServiceTransport>,
    ));
    let cold_auth_for_runner = Arc::clone(&cold_auth_broker);
    let cold_runner = Arc::new(MockContainerRunner::new(Box::new(move |spec, _cancel| {
        if spec.args.first().map(String::as_str) == Some("info") {
            // Simulate a 40ms cold runtime verification probe before handle issuance.
            std::thread::sleep(Duration::from_millis(40));
            return Ok(ok_outcome(b"27.3.1\n"));
        }
        if spec.args == ["run", "--help"] {
            return Ok(ok_outcome(FULL_HELP_OUTPUT.as_bytes()));
        }
        let handle_str = spec
            .args
            .iter()
            .find_map(|arg| arg.strip_prefix(&format!("{WORKER_AUTH_HANDLES_ENV_VAR}=")))
            .expect("auth handle passed to container");
        let handle = WorkerAuthHandle::parse(handle_str).unwrap();
        let lease = cold_auth_for_runner
            .inspect_lease(&handle)
            .expect("active lease present during container run");
        // Verify TTL covers full default timeout (15_000ms) + launch margin + cold probe time.
        let effective_ttl = lease.expires_at_epoch_ms - lease.issued_at_epoch_ms;
        assert!(
            effective_ttl >= 15_000 + 5_000 + 40,
            "lease TTL ({effective_ttl}ms) must cover timeout + launch margin + cold probe"
        );
        // Near-deadline mediated call (at timeout_ms + 30ms past T1_MS) must still succeed!
        let resp = cold_auth_for_runner
            .mediate_service_call(&AuthorizedServiceCall {
                handle: handle.clone(),
                call_id: ToolCallId::parse("tc_cold_probe_ttl").unwrap(),
                service_id: "local_portfolio".to_owned(),
                required_scope: ServiceScope::parse("portfolio.read").unwrap(),
                operation: "fetch_snapshot".to_owned(),
                payload: json!({}),
                now_epoch_ms: T1_MS + 15_030,
            })
            .expect("near-deadline mediated call after cold probe must succeed");
        assert_eq!(resp.status_code, 200);
        *observed_handle_clone.lock().unwrap() = Some(handle);
        Ok(ok_outcome(
            &serde_json::to_vec(&json!({
                "source_refs": [{
                    "source_kind": "portfolio",
                    "source_name": "Synthetic Portfolio Fixture",
                    "locator": "synthetic://portfolio/pf_owner_primary",
                    "evidence_id": null
                }],
                "observation_time": "2026-01-10T08:30:00Z",
                "cache_status": "cache_hit",
                "warnings": [],
                "visibility": "private_owner",
                "output": {
                    "portfolio_id": "pf_owner_primary",
                    "as_of": "2026-01-10T08:30:00Z",
                    "currency": "USD",
                    "total_value_cents": 25_000_000,
                    "total_value_display": "$250,000.00",
                    "weight_sum_tenths_pct": 1000,
                    "filtered": false,
                    "holding_count": 0,
                    "holdings": []
                }
            }))
            .unwrap(),
        ))
    })));
    let cold_backend = Arc::new(ContainerWorkerBackend::new(
        ContainerWorkerBackendConfig::for_platform(HostPlatform::Linux)
            .with_workdir_root(&workdir_cold.0),
        cold_runner,
    ));
    let cold_worker = Arc::new(
        ContainerToolWorker::new(Arc::clone(&cold_backend))
            .with_tool_image(portfolio_key, TEST_IMAGE)
            .with_auth_lease_ttl_ms(15_000)
            .with_auth_broker(
                Arc::clone(&cold_auth_broker) as Arc<dyn WorkerAuthBroker>,
                BTreeMap::from([("local_portfolio".to_owned(), vault_ref)]),
            ),
    );
    let (cold_broker, cold_verifier, cold_snapshot, cold_owner, _room, cold_run_id) =
        build_portfolio_broker_fixture(cold_worker);
    let raw_args = json!({ "portfolio_id": "pf_owner_primary", "include_cash": true });
    let digest = compute_canonical_args_digest(&raw_args).unwrap();
    let target = ResourceId::parse("res_pf_cold_01").unwrap();
    let approval_id = ApprovalId::parse("apr_cold_01").unwrap();
    let binding = ApprovalBinding::new(ApprovalBindingSpec {
        tool_id: ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).unwrap(),
        tool_version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION).unwrap(),
        canonical_args_digest: digest,
        target: target.clone(),
        acting_principal: cold_owner.id().clone(),
        disclosure_audience: DisclosureAudience::PrivateOwner(cold_owner.id().clone()),
        destination: ProcessingDestination::local_default(),
        expires_at_epoch_ms: EXPIRES_MS,
        policy_revision: policy_rev,
        max_uses: SINGLE_USE_MAX_USES,
    })
    .unwrap();
    let mut approval =
        ApprovalRequest::new(approval_id.clone(), cold_run_id, binding, T0_MS - 1_000).unwrap();
    approval
        .apply_decision(
            &cold_owner,
            ApprovalDecisionKind::Approve,
            T0_MS - 500,
            policy_rev,
        )
        .unwrap();
    cold_verifier.insert(approval, None).unwrap();
    let queued = match cold_broker.queue_invocation(
        ProposedToolInvocation {
            call_id: ToolCallId::parse("tc_cold_probe_ttl").unwrap(),
            evidence_id: EvidenceId::parse("ev_cold_probe_ttl").unwrap(),
            tool_id: ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).unwrap(),
            tool_version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION).unwrap(),
            target_resource_id: target,
            raw_args,
            execution_mode: ExecutionMode::Synthetic,
            requested_destination: ProcessingDestination::local_default(),
            execution_disclosure_audience: DisclosureAudience::PrivateOwner(
                cold_owner.id().clone(),
            ),
            execution_approval_id: Some(approval_id),
            require_approval: true,
            additional_required_capabilities: BTreeSet::new(),
            requested_at: T0_RFC3339.to_owned(),
            requested_at_epoch_ms: T0_MS,
        },
        &cold_snapshot,
    ) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("expected queued, got denied: {d}"),
    };
    match cold_broker.dispatch_queued(queued, &cold_snapshot, T1_RFC3339, T1_MS) {
        DispatchOutcome::Executed(exec) => {
            assert_eq!(exec.receipt().status, ToolCallStatus::Completed);
        }
        other => panic!("expected Executed after cold probe, got {other:?}"),
    }
    let handle = observed_handle_during_run
        .lock()
        .unwrap()
        .clone()
        .expect("handle captured");
    assert!(cold_auth_broker.inspect_lease(&handle).unwrap().revoked);
}

#[test]
fn container_tool_worker_fails_closed_through_tool_broker_when_isolation_unavailable() {
    let workdir_root = TempDirGuard(unique_test_dir("broker-iso-unavail"));
    let owner_id = PrincipalId::parse("prn_owner").unwrap();
    let vault_ref = VaultRef::parse("vlt_portfolio_desk").unwrap();

    let cred_broker = Arc::new(CredentialBroker::synthetic(SyntheticVault::new()));
    cred_broker
        .register_binding("bind_portfolio_desk", &owner_id, &vault_ref)
        .unwrap();
    cred_broker
        .store(
            &owner_id,
            &vault_ref,
            &SecretValue::new("sk-never-exposed-secret-777777").unwrap(),
        )
        .unwrap();
    let auth_broker = Arc::new(CredentialBackedWorkerAuthBroker::with_deny_all_transport(
        Arc::clone(&cred_broker),
    ));

    let missing_runner = Arc::new(MockContainerRunner::new(Box::new(|_spec, _cancel| {
        Err(ContainerSpawnError::NotFound)
    })));
    let backend = Arc::new(ContainerWorkerBackend::new(
        ContainerWorkerBackendConfig::for_platform(HostPlatform::Linux)
            .with_workdir_root(&workdir_root.0),
        missing_runner,
    ));
    let portfolio_key = sample_key(TOOL_ID_PORTFOLIO_INSPECT);
    let container_worker = Arc::new(
        ContainerToolWorker::new(Arc::clone(&backend))
            .with_tool_image(portfolio_key.clone(), TEST_IMAGE)
            .with_auth_broker(
                Arc::clone(&auth_broker) as Arc<dyn WorkerAuthBroker>,
                BTreeMap::from([("local_portfolio".to_owned(), vault_ref)]),
            ),
    );

    let (broker, verifier, snapshot, owner, _room_id, run_id) =
        build_portfolio_broker_fixture(container_worker);
    let raw_args = json!({
        "portfolio_id": "pf_owner_primary",
        "include_cash": true
    });
    let digest = compute_canonical_args_digest(&raw_args).unwrap();
    let target_resource = ResourceId::parse("res_pf_owner_primary").unwrap();
    let approval_id = ApprovalId::parse("apr_portfolio_unavail").unwrap();
    let policy_rev = Revision::new(1).unwrap();

    let binding = ApprovalBinding::new(ApprovalBindingSpec {
        tool_id: ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).unwrap(),
        tool_version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION).unwrap(),
        canonical_args_digest: digest,
        target: target_resource.clone(),
        acting_principal: owner.id().clone(),
        disclosure_audience: DisclosureAudience::PrivateOwner(owner.id().clone()),
        destination: ProcessingDestination::local_default(),
        expires_at_epoch_ms: EXPIRES_MS,
        policy_revision: policy_rev,
        max_uses: SINGLE_USE_MAX_USES,
    })
    .unwrap();
    let mut approval =
        ApprovalRequest::new(approval_id.clone(), run_id, binding, T0_MS - 1_000).unwrap();
    approval
        .apply_decision(
            &owner,
            ApprovalDecisionKind::Approve,
            T0_MS - 500,
            policy_rev,
        )
        .unwrap();
    verifier.insert(approval, None).unwrap();

    let proposal = ProposedToolInvocation {
        call_id: ToolCallId::parse("tc_broker_iso_unavail").unwrap(),
        evidence_id: EvidenceId::parse("ev_broker_iso_unavail").unwrap(),
        tool_id: ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).unwrap(),
        tool_version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION).unwrap(),
        target_resource_id: target_resource,
        raw_args,
        execution_mode: ExecutionMode::Synthetic,
        requested_destination: ProcessingDestination::local_default(),
        execution_disclosure_audience: DisclosureAudience::PrivateOwner(owner.id().clone()),
        execution_approval_id: Some(approval_id),
        require_approval: true,
        additional_required_capabilities: BTreeSet::new(),
        requested_at: T0_RFC3339.to_owned(),
        requested_at_epoch_ms: T0_MS,
    };

    let queued = match broker.queue_invocation(proposal, &snapshot) {
        QueueOutcome::Queued(q) => *q,
        QueueOutcome::Denied(d) => panic!("expected queued, got denied: {d}"),
    };

    match broker.dispatch_queued(queued, &snapshot, T1_RFC3339, T1_MS) {
        DispatchOutcome::WorkerFailed { receipt, error } => {
            assert_eq!(receipt.status, ToolCallStatus::Failed);
            assert!(receipt.is_sanitized());
            assert!(
                error.to_string().contains("isolation_unavailable"),
                "expected isolation_unavailable error, got: {error}"
            );
            assert!(!error.to_string().contains("sk-never-exposed-secret-777777"));
        }
        other => panic!("expected WorkerFailed, got {other:?}"),
    }

    assert_eq!(
        backend.tool_availability(&portfolio_key),
        ToolIsolationAvailability::Unavailable {
            reason: IsolationUnavailableReason::RuntimeBinaryMissing
        }
    );
}
