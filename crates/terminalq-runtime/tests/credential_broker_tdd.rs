//! TDD verification for `terminalq-04-memory-services:T403`
//! (OS credential-store broker and isolated synthetic credential vault).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use terminalq_domain::identity::PrincipalId;
use terminalq_runtime::credential_broker::{
    BrokerError, BrokerMode, BrokerOperation, BrokerOutcome, CredentialBroker, SecretValue,
    VaultRef, VaultStatus,
};
use terminalq_runtime::os_keyring::{
    ALLOWED_KEYCHAIN_ENV_VARS, CommandSpawnError, KEYCHAIN_SERVICE_NAME, KeychainBackendKind,
    KeychainCommandOutput, KeychainCommandRunner, KeychainCommandSpec, LINUX_SECRET_TOOL_CLI,
    MACOS_SECURITY_CLI_PATH, OsKeyringClient, StoreUnavailableReason, sanitized_keychain_env,
};
use terminalq_runtime::synthetic_vault::{DEFAULT_SYNTHETIC_OWNER_PRINCIPAL, SyntheticVault};

const CANARY_SECRET: &str = "TQ_CANARY_9f3a8c7b_NEVER_LEAK_42";

fn principal(raw: &str) -> PrincipalId {
    PrincipalId::parse(raw).expect("valid test principal id")
}

fn vault_ref(raw: &str) -> VaultRef {
    VaultRef::parse(raw).expect("valid test vault_ref")
}

/// Captured sanitized view of a command invocation (including raw stdin bytes
/// solely for test assertions).
#[derive(Debug, Clone)]
struct RecordedCall {
    program: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    stdin_payload: Option<Vec<u8>>,
    spec_debug: String,
}

enum FakeResponse {
    Output {
        exit_code: Option<i32>,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    SpawnError(CommandSpawnError),
}

struct RecordingKeychainRunner {
    calls: Mutex<Vec<RecordedCall>>,
    responses: Mutex<Vec<FakeResponse>>,
}

impl RecordingKeychainRunner {
    fn new(responses: Vec<FakeResponse>) -> Arc<Self> {
        let mut reversed = responses;
        reversed.reverse();
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            responses: Mutex::new(reversed),
        })
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().expect("calls mutex").clone()
    }
}

impl KeychainCommandRunner for RecordingKeychainRunner {
    fn run(&self, spec: &KeychainCommandSpec) -> Result<KeychainCommandOutput, CommandSpawnError> {
        self.calls.lock().expect("calls mutex").push(RecordedCall {
            program: spec.program.clone(),
            args: spec.args.clone(),
            env: spec.env.clone(),
            stdin_payload: spec.stdin_payload.clone(),
            spec_debug: format!("{spec:?}"),
        });
        let response = self
            .responses
            .lock()
            .expect("responses mutex")
            .pop()
            .unwrap_or(FakeResponse::Output {
                exit_code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            });
        match response {
            FakeResponse::Output {
                exit_code,
                stdout,
                stderr,
            } => Ok(KeychainCommandOutput {
                exit_code,
                stdout,
                stderr,
            }),
            FakeResponse::SpawnError(err) => Err(err),
        }
    }
}

fn assert_no_canary_in_call_surface(call: &RecordedCall, canary: &str) {
    assert!(
        !call.program.contains(canary),
        "canary leaked into program path"
    );
    for arg in &call.args {
        assert!(!arg.contains(canary), "canary leaked into argv: {arg}");
    }
    for (k, v) in &call.env {
        assert!(!k.contains(canary), "canary leaked into env key");
        assert!(!v.contains(canary), "canary leaked into env value");
    }
    assert!(
        !call.spec_debug.contains(canary),
        "canary leaked into KeychainCommandSpec Debug output"
    );
}

#[test]
fn vault_ref_validation_enforces_opaque_contract_and_rejects_unsafe_inputs() {
    for valid in [
        "vlt_synth_portfolio_001",
        "vlt_demo_portfolio_001",
        "vlt_live-acct.01",
        "vlt_0",
    ] {
        let parsed = VaultRef::parse(valid).expect("valid opaque vault_ref must parse");
        assert_eq!(parsed.as_str(), valid);
    }

    for invalid in [
        "",
        "vlt_",
        "vault://owner/book",
        "VLT_upper_001",
        "vlt_Upper_001",
        "vlt_-badstart",
        "vlt_.badstart",
        "vlt_bad..traversal",
        "vlt_has space",
        "vlt_has/slash",
        "vlt_has;semi",
        "vlt_has\nnewline",
        "vlt_secret_001",
        "vlt_token_001",
        "vlt_password_001",
        "vlt_apikey_001",
    ] {
        assert!(
            matches!(
                VaultRef::parse(invalid),
                Err(BrokerError::InvalidVaultRef { .. })
            ),
            "expected InvalidVaultRef for {invalid:?}"
        );
    }

    let too_long = format!("vlt_{}", "a".repeat(125));
    assert!(matches!(
        VaultRef::parse(&too_long),
        Err(BrokerError::InvalidVaultRef { .. })
    ));

    let bad_json = serde_json::from_str::<VaultRef>("\"not_a_vault_ref\"");
    assert!(
        bad_json.is_err(),
        "serde must fail closed on invalid vault_ref"
    );
}

#[test]
fn secret_value_rejects_empty_and_control_chars_and_redacts_debug_display() {
    assert_eq!(SecretValue::new(""), Err(BrokerError::EmptySecret));
    assert_eq!(SecretValue::new("   \t  "), Err(BrokerError::EmptySecret));
    assert_eq!(
        SecretValue::new("line1\nline2"),
        Err(BrokerError::SecretContainsInvalidControlChars)
    );
    assert_eq!(
        SecretValue::new("has\0nul"),
        Err(BrokerError::SecretContainsInvalidControlChars)
    );

    let secret = SecretValue::new(CANARY_SECRET).expect("valid canary secret");
    assert_eq!(secret.expose_secret(), CANARY_SECRET);
    assert_eq!(format!("{secret:?}"), "[REDACTED]");
    assert_eq!(format!("{secret}"), "[REDACTED]");
    assert!(!format!("{secret:?}").contains(CANARY_SECRET));
    assert!(!format!("{secret}").contains(CANARY_SECRET));
}

#[test]
fn live_macos_keychain_passes_secrets_exclusively_over_stdin_in_batch_mode() {
    let runner = RecordingKeychainRunner::new(vec![
        // store
        FakeResponse::Output {
            exit_code: Some(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        },
        // resolve (raw UTF-8 output)
        FakeResponse::Output {
            exit_code: Some(0),
            stdout: format!("{CANARY_SECRET}\n").into_bytes(),
            stderr: Vec::new(),
        },
        // resolve (0x-prefixed hex output from macOS security -w)
        FakeResponse::Output {
            exit_code: Some(0),
            stdout: b"0x54515f43414e415259\n".to_vec(),
            stderr: Vec::new(),
        },
        // delete
        FakeResponse::Output {
            exit_code: Some(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        },
    ]);

    let client = OsKeyringClient::with_runner(KeychainBackendKind::MacOsKeychain, runner.clone());
    let broker = CredentialBroker::live_with_client(client);
    assert_eq!(broker.mode(), BrokerMode::Live);
    assert_eq!(broker.backend_kind(), KeychainBackendKind::MacOsKeychain);

    let owner = principal("prn_owner_human");
    let vref = vault_ref("vlt_live_portfolio_001");
    let secret = SecretValue::new(CANARY_SECRET).expect("canary secret");

    broker
        .register_binding("bnd_portfolio_001", &owner, &vref)
        .expect("register binding");

    let store_receipt = broker
        .store(&owner, &vref, &secret)
        .expect("macos store succeeds");
    assert_eq!(store_receipt.operation, BrokerOperation::Store);
    assert_eq!(store_receipt.mode, BrokerMode::Live);
    assert_eq!(store_receipt.backend, KeychainBackendKind::MacOsKeychain);
    assert_eq!(store_receipt.vault_status, VaultStatus::Available);
    assert_eq!(store_receipt.outcome, BrokerOutcome::Succeeded);

    let (resolved, resolve_receipt) = broker
        .resolve(&owner, &vref)
        .expect("macos resolve succeeds");
    assert_eq!(resolved.expose_secret(), CANARY_SECRET);
    assert_eq!(resolve_receipt.operation, BrokerOperation::Resolve);

    let (resolved_hex, _) = broker
        .resolve(&owner, &vref)
        .expect("macos hex resolve succeeds");
    assert_eq!(resolved_hex.expose_secret(), "TQ_CANARY");

    let delete_receipt = broker.delete(&owner, &vref).expect("macos delete succeeds");
    assert_eq!(delete_receipt.operation, BrokerOperation::Delete);
    assert_eq!(delete_receipt.vault_status, VaultStatus::Revoked);
    assert_eq!(
        delete_receipt.affected_binding_ids,
        vec!["bnd_portfolio_001".to_string()]
    );
    assert_eq!(
        broker.binding_status("bnd_portfolio_001"),
        Some(VaultStatus::Revoked)
    );

    let calls = runner.calls();
    assert_eq!(calls.len(), 4);
    for call in &calls {
        assert_eq!(call.program, MACOS_SECURITY_CLI_PATH);
        assert_eq!(call.args, vec!["-i".to_string()]);
        assert_no_canary_in_call_surface(call, CANARY_SECRET);
    }

    let store_stdin = String::from_utf8(
        calls[0]
            .stdin_payload
            .clone()
            .expect("macos store must use stdin"),
    )
    .expect("utf8 stdin");
    assert!(store_stdin.starts_with(&format!(
        "add-generic-password -U -s {KEYCHAIN_SERVICE_NAME} -a prn_owner_human:vlt_live_portfolio_001 -X "
    )));
    // Secret is hex-encoded on stdin so raw quotes/spaces cannot inject commands.
    assert!(
        !store_stdin.contains(CANARY_SECRET),
        "macos stdin uses hex encoding to prevent command injection"
    );
    assert!(store_stdin.ends_with('\n'));

    let lookup_stdin = String::from_utf8(
        calls[1]
            .stdin_payload
            .clone()
            .expect("macos lookup must use stdin"),
    )
    .expect("utf8 stdin");
    assert_eq!(
        lookup_stdin,
        format!(
            "find-generic-password -w -s {KEYCHAIN_SERVICE_NAME} -a prn_owner_human:vlt_live_portfolio_001\n"
        )
    );

    let delete_stdin = String::from_utf8(
        calls[3]
            .stdin_payload
            .clone()
            .expect("macos delete must use stdin"),
    )
    .expect("utf8 stdin");
    assert_eq!(
        delete_stdin,
        format!(
            "delete-generic-password -s {KEYCHAIN_SERVICE_NAME} -a prn_owner_human:vlt_live_portfolio_001\n"
        )
    );

    // Ensure zero canary leakage in serialized receipts and broker Debug output.
    for receipt in [&store_receipt, &resolve_receipt, &delete_receipt] {
        let json = serde_json::to_string(receipt).expect("serialize receipt");
        assert!(!json.contains(CANARY_SECRET));
        assert!(!format!("{receipt:?}").contains(CANARY_SECRET));
    }
    assert!(!format!("{broker:?}").contains(CANARY_SECRET));
}

#[test]
fn live_linux_secret_tool_passes_secrets_exclusively_over_stdin() {
    let runner = RecordingKeychainRunner::new(vec![
        // store
        FakeResponse::Output {
            exit_code: Some(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        },
        // resolve
        FakeResponse::Output {
            exit_code: Some(0),
            stdout: format!("{CANARY_SECRET}\n").into_bytes(),
            stderr: Vec::new(),
        },
        // delete (clear)
        FakeResponse::Output {
            exit_code: Some(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        },
        // health_check (exit 1 + empty stderr => unlocked daemon, sentinel absent)
        FakeResponse::Output {
            exit_code: Some(1),
            stdout: Vec::new(),
            stderr: Vec::new(),
        },
    ]);

    let client = OsKeyringClient::with_runner(KeychainBackendKind::LinuxSecretTool, runner.clone());
    let broker = CredentialBroker::live_with_client(client);
    let owner = principal("prn_owner_human");
    let vref = vault_ref("vlt_live_watch_001");
    let secret = SecretValue::new(CANARY_SECRET).expect("canary secret");

    let store_receipt = broker
        .store(&owner, &vref, &secret)
        .expect("linux store succeeds");
    let (resolved, resolve_receipt) = broker
        .resolve(&owner, &vref)
        .expect("linux resolve succeeds");
    assert_eq!(resolved.expose_secret(), CANARY_SECRET);
    let delete_receipt = broker.delete(&owner, &vref).expect("linux clear succeeds");
    assert_eq!(broker.health_check(), Ok(VaultStatus::Available));

    let calls = runner.calls();
    assert_eq!(calls.len(), 4);
    for call in &calls {
        assert_eq!(call.program, LINUX_SECRET_TOOL_CLI);
        assert_no_canary_in_call_surface(call, CANARY_SECRET);
    }

    assert_eq!(calls[0].args[0], "store");
    assert!(calls[0].args.contains(&"prn_owner_human".to_string()));
    assert!(calls[0].args.contains(&"vlt_live_watch_001".to_string()));
    assert_eq!(
        calls[0].stdin_payload.as_deref(),
        Some(CANARY_SECRET.as_bytes())
    );

    assert_eq!(calls[1].args[0], "lookup");
    assert!(calls[1].stdin_payload.is_none());

    assert_eq!(calls[2].args[0], "clear");
    assert!(calls[2].stdin_payload.is_none());

    for receipt in [&store_receipt, &resolve_receipt, &delete_receipt] {
        let json = serde_json::to_string(receipt).expect("serialize receipt");
        assert!(!json.contains(CANARY_SECRET));
    }
}

#[test]
fn missing_locked_or_failing_os_store_fails_closed_and_marks_dependent_bindings_unavailable() {
    let scenarios = [
        (
            KeychainBackendKind::LinuxSecretTool,
            FakeResponse::SpawnError(CommandSpawnError::NotFound),
            StoreUnavailableReason::CliMissing,
        ),
        (
            KeychainBackendKind::MacOsKeychain,
            FakeResponse::Output {
                exit_code: Some(36),
                stdout: Vec::new(),
                stderr: format!("security: User interaction is not allowed ({CANARY_SECRET})")
                    .into_bytes(),
            },
            StoreUnavailableReason::KeychainLocked,
        ),
        (
            KeychainBackendKind::LinuxSecretTool,
            FakeResponse::Output {
                exit_code: Some(1),
                stdout: Vec::new(),
                stderr: format!("Cannot autolaunch D-Bus without X11 ({CANARY_SECRET})")
                    .into_bytes(),
            },
            StoreUnavailableReason::SessionBusUnavailable,
        ),
        (
            KeychainBackendKind::LinuxSecretTool,
            FakeResponse::Output {
                exit_code: Some(2),
                stdout: Vec::new(),
                stderr: format!("unexpected failure echoing {CANARY_SECRET}").into_bytes(),
            },
            StoreUnavailableReason::CommandFailed { exit_code: Some(2) },
        ),
    ];

    for (backend, response, expected_reason) in scenarios {
        let runner = RecordingKeychainRunner::new(vec![response]);
        let client = OsKeyringClient::with_runner(backend, runner);
        let broker = CredentialBroker::live_with_client(client);

        let owner = principal("prn_owner_human");
        let vref_a = vault_ref("vlt_live_a");
        let vref_b = vault_ref("vlt_live_b");
        let vref_revoked = vault_ref("vlt_live_revoked");

        broker
            .register_binding("bnd_a", &owner, &vref_a)
            .expect("register bnd_a");
        broker
            .register_binding("bnd_b", &owner, &vref_b)
            .expect("register bnd_b");
        broker
            .register_binding("bnd_revoked", &owner, &vref_revoked)
            .expect("register bnd_revoked");

        // Trigger failure on resolve; no plaintext or ~/.env fallback is permitted.
        let err = broker
            .resolve(&owner, &vref_a)
            .expect_err("unavailable OS store must fail closed");

        assert!(err.is_store_unavailable());
        assert_eq!(
            err,
            BrokerError::StoreUnavailable {
                backend,
                reason: expected_reason.clone(),
                affected_bindings: vec![
                    "bnd_a".to_string(),
                    "bnd_b".to_string(),
                    "bnd_revoked".to_string(),
                ],
            }
        );

        // Dependent bindings are marked unavailable.
        assert_eq!(
            broker.binding_status("bnd_a"),
            Some(VaultStatus::Unavailable)
        );
        assert_eq!(
            broker.binding_status("bnd_b"),
            Some(VaultStatus::Unavailable)
        );

        // Even when the OS CLI echoes a canary on stderr, Display/Debug never leak it.
        assert!(!format!("{err}").contains(CANARY_SECRET));
        assert!(!format!("{err:?}").contains(CANARY_SECRET));
    }
}

#[test]
fn unsupported_platform_fails_closed_without_plaintext_fallback() {
    let runner = RecordingKeychainRunner::new(Vec::new());
    let client = OsKeyringClient::with_runner(KeychainBackendKind::Unsupported, runner.clone());
    let broker = CredentialBroker::live_with_client(client);

    let owner = principal("prn_owner_human");
    let vref = vault_ref("vlt_live_unsupported");
    broker
        .register_binding("bnd_unsupported", &owner, &vref)
        .expect("register binding");

    let err = broker
        .resolve(&owner, &vref)
        .expect_err("unsupported platform must fail closed");
    assert_eq!(
        err,
        BrokerError::StoreUnavailable {
            backend: KeychainBackendKind::Unsupported,
            reason: StoreUnavailableReason::UnsupportedPlatform,
            affected_bindings: vec!["bnd_unsupported".to_string()],
        }
    );
    assert!(
        runner.calls().is_empty(),
        "unsupported backend must not spawn any process"
    );
    assert_eq!(
        broker.binding_status("bnd_unsupported"),
        Some(VaultStatus::Unavailable)
    );
}

#[test]
fn synthetic_vault_is_isolated_deterministic_and_zero_os_or_network() {
    let vault = SyntheticVault::with_fictional_defaults();
    let owner = principal(DEFAULT_SYNTHETIC_OWNER_PRINCIPAL);
    let accounts = vault.list_accounts(&owner);
    assert_eq!(accounts.len(), 3);
    assert!(
        accounts
            .iter()
            .any(|a| a.vault_ref.as_str() == "vlt_synth_portfolio_001")
    );

    let broker = CredentialBroker::synthetic(vault);
    assert_eq!(broker.mode(), BrokerMode::Synthetic);
    assert_eq!(broker.backend_kind(), KeychainBackendKind::SyntheticVault);

    let vref = vault_ref("vlt_synth_portfolio_001");
    let (default_secret, receipt) = broker
        .resolve(&owner, &vref)
        .expect("resolve seeded fictional account");
    assert_eq!(
        default_secret.expose_secret(),
        "synth_fictional_portfolio_001"
    );
    assert_eq!(receipt.backend, KeychainBackendKind::SyntheticVault);
    assert_eq!(receipt.vault_status, VaultStatus::Available);

    // Store and resolve a custom synthetic canary without touching OS keychain.
    let custom_ref = vault_ref("vlt_synth_custom_01");
    let canary = SecretValue::new(CANARY_SECRET).expect("canary secret");
    broker
        .register_binding("bnd_custom_01", &owner, &custom_ref)
        .expect("register synthetic binding");

    let store_receipt = broker
        .store(&owner, &custom_ref, &canary)
        .expect("synthetic store succeeds");
    let (resolved, resolve_receipt) = broker
        .resolve(&owner, &custom_ref)
        .expect("synthetic resolve succeeds");
    assert_eq!(resolved.expose_secret(), CANARY_SECRET);

    // Revoke binding permanently removes secret and blocks future resolves.
    let revoke_receipt = broker
        .revoke_binding(&owner, "bnd_custom_01")
        .expect("revoke binding succeeds");
    assert_eq!(revoke_receipt.vault_status, VaultStatus::Revoked);
    assert_eq!(
        broker.binding_status("bnd_custom_01"),
        Some(VaultStatus::Revoked)
    );
    assert_eq!(
        broker.resolve(&owner, &custom_ref),
        Err(BrokerError::BindingRevoked {
            vault_ref: custom_ref.clone()
        })
    );

    // Canary never appears in broker debug or serialized receipts.
    assert!(!format!("{broker:?}").contains(CANARY_SECRET));
    for r in [&store_receipt, &resolve_receipt, &revoke_receipt] {
        let json = serde_json::to_string(r).expect("receipt json");
        assert!(!json.contains(CANARY_SECRET));
    }
}

#[test]
fn cross_principal_access_is_denied_in_both_synthetic_and_live_modes() {
    let owner_a = principal("prn_owner_a");
    let owner_b = principal("prn_owner_b");
    let vref = vault_ref("vlt_shared_attempt_001");
    let secret = SecretValue::new(CANARY_SECRET).expect("canary secret");

    // Synthetic mode isolation
    let synth_broker = CredentialBroker::synthetic(SyntheticVault::new());
    synth_broker
        .store(&owner_a, &vref, &secret)
        .expect("owner A stores");
    assert_eq!(
        synth_broker.resolve(&owner_b, &vref),
        Err(BrokerError::CrossPrincipalAccessDenied {
            vault_ref: vref.clone()
        })
    );
    assert_eq!(
        synth_broker.delete(&owner_b, &vref),
        Err(BrokerError::CrossPrincipalAccessDenied {
            vault_ref: vref.clone()
        })
    );
    assert_eq!(
        synth_broker.store(&owner_b, &vref, &secret),
        Err(BrokerError::CrossPrincipalAccessDenied {
            vault_ref: vref.clone()
        })
    );

    // Live mode isolation: cross-principal attempt fails closed before touching OS CLI.
    let runner = RecordingKeychainRunner::new(vec![FakeResponse::Output {
        exit_code: Some(0),
        stdout: Vec::new(),
        stderr: Vec::new(),
    }]);
    let client = OsKeyringClient::with_runner(KeychainBackendKind::LinuxSecretTool, runner.clone());
    let live_broker = CredentialBroker::live_with_client(client);
    live_broker
        .store(&owner_a, &vref, &secret)
        .expect("owner A live store");
    assert_eq!(runner.calls().len(), 1);

    assert_eq!(
        live_broker.resolve(&owner_b, &vref),
        Err(BrokerError::CrossPrincipalAccessDenied {
            vault_ref: vref.clone()
        })
    );
    assert_eq!(
        runner.calls().len(),
        1,
        "cross-principal live resolve must fail closed before spawning OS CLI"
    );
}

#[test]
fn locked_synthetic_vault_fails_closed_and_preserves_revoked_status() {
    let vault = SyntheticVault::new();
    let owner = principal("prn_owner_human");
    let vref_active = vault_ref("vlt_synth_active");
    let vref_revoked = vault_ref("vlt_synth_revoked");
    let secret = SecretValue::new(CANARY_SECRET).expect("canary");

    vault.store(&owner, &vref_active, &secret).expect("store");
    vault.store(&owner, &vref_revoked, &secret).expect("store");
    vault.set_locked(false);

    // Keep handle to lock after wiring into broker via separate test using health_check:
    let broker = CredentialBroker::synthetic(SyntheticVault::new());
    broker
        .register_binding("bnd_active", &owner, &vref_active)
        .expect("register active");
    broker
        .register_binding("bnd_revoked", &owner, &vref_revoked)
        .expect("register revoked");
    broker
        .store(&owner, &vref_revoked, &secret)
        .expect("store revoked");
    broker
        .revoke_binding(&owner, "bnd_revoked")
        .expect("revoke");

    // Simulate a locked vault directly.
    let locked_vault = SyntheticVault::new();
    locked_vault.set_locked(true);
    let locked_broker = CredentialBroker::synthetic(locked_vault);
    locked_broker
        .register_binding("bnd_locked", &owner, &vref_active)
        .expect("register locked");
    let err = locked_broker
        .health_check()
        .expect_err("locked synthetic vault must fail closed");
    assert_eq!(
        err,
        BrokerError::StoreUnavailable {
            backend: KeychainBackendKind::SyntheticVault,
            reason: StoreUnavailableReason::SyntheticStoreLocked,
            affected_bindings: vec!["bnd_locked".to_string()],
        }
    );
    assert_eq!(
        locked_broker.binding_status("bnd_locked"),
        Some(VaultStatus::Unavailable)
    );
    assert_eq!(
        broker.binding_status("bnd_revoked"),
        Some(VaultStatus::Revoked)
    );
}

#[test]
fn sanitized_keychain_env_only_forwards_allowlisted_variables() {
    let env = sanitized_keychain_env();
    for key in env.keys() {
        assert!(
            ALLOWED_KEYCHAIN_ENV_VARS.contains(&key.as_str()),
            "unexpected env var forwarded to keychain CLI: {key}"
        );
    }
}
