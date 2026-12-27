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
    MACOS_SECURITY_CLI_PATH, OsKeyringClient, ProcessKeychainRunner, StoreUnavailableReason,
    filter_keychain_env, sanitized_keychain_env,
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
        "vlt_credential_001",
        "vlt_authorization_001",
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
        // resolve (versioned tqv1: hex envelope round-trip for "0x41424344")
        FakeResponse::Output {
            exit_code: Some(0),
            stdout: b"tqv1:30783431343234333434\n".to_vec(),
            stderr: Vec::new(),
        },
        // resolve (literal 0x-prefixed ASCII secret without envelope must NOT be corrupted)
        FakeResponse::Output {
            exit_code: Some(0),
            stdout: b"0x41424344\n".to_vec(),
            stderr: Vec::new(),
        },
        // resolve (raw UTF-8 output)
        FakeResponse::Output {
            exit_code: Some(0),
            stdout: format!("{CANARY_SECRET}\n").into_bytes(),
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

    let (resolved_envelope, _) = broker
        .resolve(&owner, &vref)
        .expect("macos tqv1 envelope resolve succeeds");
    assert_eq!(resolved_envelope.expose_secret(), "0x41424344");

    let (resolved_literal_0x, _) = broker
        .resolve(&owner, &vref)
        .expect("macos literal 0x resolve succeeds without corruption");
    assert_eq!(resolved_literal_0x.expose_secret(), "0x41424344");

    let (resolved, resolve_receipt) = broker
        .resolve(&owner, &vref)
        .expect("macos raw UTF-8 resolve succeeds");
    assert_eq!(resolved.expose_secret(), CANARY_SECRET);
    assert_eq!(resolve_receipt.operation, BrokerOperation::Resolve);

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
    assert_eq!(calls.len(), 5);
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
    let expected_hex: String = CANARY_SECRET
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        store_stdin,
        format!(
            "add-generic-password -U -s {KEYCHAIN_SERVICE_NAME} -a prn_owner_human:vlt_live_portfolio_001 -w tqv1:{expected_hex}\n"
        )
    );
    assert!(
        !store_stdin.contains(CANARY_SECRET),
        "macos stdin uses hex envelope encoding to prevent command injection"
    );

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
        calls[4]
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

    for receipt in [&store_receipt, &resolve_receipt, &delete_receipt] {
        let json = serde_json::to_string(receipt).expect("serialize receipt");
        assert!(!json.contains(CANARY_SECRET));
        assert!(!format!("{receipt:?}").contains(CANARY_SECRET));
        assert!(json.contains("\"backend\":\"macos_keychain\""));
        let round_trip: terminalq_runtime::credential_broker::BrokerReceipt =
            serde_json::from_str(&json).expect("deserialize macos BrokerReceipt");
        assert_eq!(round_trip.backend, KeychainBackendKind::MacOsKeychain);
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

    assert_eq!(
        calls[3].args,
        vec![
            "lookup".to_string(),
            "application".to_string(),
            "terminalq".to_string(),
            "service".to_string(),
            KEYCHAIN_SERVICE_NAME.to_string(),
            "principal".to_string(),
            "__health_probe__".to_string(),
            "vault_ref".to_string(),
            "__health_probe__".to_string(),
        ]
    );
    assert!(calls[3].stdin_payload.is_none());

    for receipt in [&store_receipt, &resolve_receipt, &delete_receipt] {
        let json = serde_json::to_string(receipt).expect("serialize receipt");
        assert!(!json.contains(CANARY_SECRET));
    }
}

#[test]
fn missing_locked_or_failing_os_store_fails_closed_and_preserves_revoked_bindings() {
    let scenarios = [
        (
            KeychainBackendKind::LinuxSecretTool,
            FakeResponse::SpawnError(CommandSpawnError::NotFound),
            StoreUnavailableReason::CliMissing,
            true,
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
            true,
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
            true,
        ),
        (
            KeychainBackendKind::LinuxSecretTool,
            FakeResponse::Output {
                exit_code: Some(36),
                stdout: Vec::new(),
                stderr: format!("unexpected failure echoing {CANARY_SECRET}").into_bytes(),
            },
            // Exit code 36 is macOS-specific; on Linux it stays entry-scoped CommandFailed(36).
            StoreUnavailableReason::CommandFailed {
                exit_code: Some(36),
            },
            false,
        ),
    ];

    for (backend, failing_response, expected_reason, expect_store_wide) in scenarios {
        // First response succeeds for revoking `bnd_revoked`, second triggers store unavailability.
        let runner = RecordingKeychainRunner::new(vec![
            FakeResponse::Output {
                exit_code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
            failing_response,
        ]);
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
        broker
            .revoke_binding(&owner, "bnd_revoked")
            .expect("revoke bnd_revoked before store outage");
        assert_eq!(
            broker.binding_status("bnd_revoked"),
            Some(VaultStatus::Revoked)
        );

        let err = broker
            .resolve(&owner, &vref_a)
            .expect_err("unavailable OS store must fail closed");

        assert!(err.is_store_unavailable());
        let expected_affected = if expect_store_wide {
            vec!["bnd_a".to_string(), "bnd_b".to_string()]
        } else {
            vec!["bnd_a".to_string()]
        };
        assert_eq!(
            err,
            BrokerError::StoreUnavailable {
                backend,
                reason: expected_reason.clone(),
                affected_bindings: expected_affected,
            }
        );

        assert_eq!(
            broker.binding_status("bnd_a"),
            Some(VaultStatus::Unavailable)
        );
        assert_eq!(
            broker.binding_status("bnd_b"),
            Some(if expect_store_wide {
                VaultStatus::Unavailable
            } else {
                VaultStatus::Available
            })
        );
        assert_eq!(
            broker.binding_status("bnd_revoked"),
            Some(VaultStatus::Revoked),
            "revoked bindings must stay Revoked across StoreUnavailable"
        );

        // Even when the OS CLI echoes a canary on stderr, Display/Debug never leak it.
        assert!(!format!("{err}").contains(CANARY_SECRET));
        assert!(!format!("{err:?}").contains(CANARY_SECRET));
    }
}

#[test]
fn single_entry_invalid_output_only_marks_target_binding_unavailable_and_survives_health_check() {
    let runner = RecordingKeychainRunner::new(vec![
        // invalid UTF-8 for single entry
        FakeResponse::Output {
            exit_code: Some(0),
            stdout: vec![0xff, 0xfe],
            stderr: Vec::new(),
        },
        // whitespace-only secret also maps to StoreUnavailable(InvalidOutput)
        FakeResponse::Output {
            exit_code: Some(0),
            stdout: b"   \n".to_vec(),
            stderr: Vec::new(),
        },
        // store-wide health_check succeeds, but must NOT unmask corrupted entry bnd_a
        FakeResponse::Output {
            exit_code: Some(1),
            stdout: Vec::new(),
            stderr: Vec::new(),
        },
    ]);
    let client = OsKeyringClient::with_runner(KeychainBackendKind::LinuxSecretTool, runner);
    let broker = CredentialBroker::live_with_client(client);

    let owner_a = principal("prn_owner_a");
    let owner_b = principal("prn_owner_b");
    let vref_a = vault_ref("vlt_live_a");
    let vref_b = vault_ref("vlt_live_b");

    broker
        .register_binding("bnd_a", &owner_a, &vref_a)
        .expect("register bnd_a");
    broker
        .register_binding("bnd_b", &owner_b, &vref_b)
        .expect("register bnd_b");

    let err = broker
        .resolve(&owner_a, &vref_a)
        .expect_err("corrupt entry must fail closed");
    assert_eq!(
        err,
        BrokerError::StoreUnavailable {
            backend: KeychainBackendKind::LinuxSecretTool,
            reason: StoreUnavailableReason::InvalidOutput,
            affected_bindings: vec!["bnd_a".to_string()],
        }
    );
    assert_eq!(
        broker.binding_status("bnd_a"),
        Some(VaultStatus::Unavailable)
    );
    assert_eq!(
        broker.binding_status("bnd_b"),
        Some(VaultStatus::Available),
        "unrelated principal binding must remain Available on single-entry InvalidOutput"
    );

    // Whitespace-only entry also maps to StoreUnavailable(InvalidOutput).
    let err2 = broker
        .resolve(&owner_a, &vref_a)
        .expect_err("whitespace-only entry must map to InvalidOutput");
    assert_eq!(
        err2,
        BrokerError::StoreUnavailable {
            backend: KeychainBackendKind::LinuxSecretTool,
            reason: StoreUnavailableReason::InvalidOutput,
            affected_bindings: vec!["bnd_a".to_string()],
        }
    );

    // Store-wide health_check Ok must NOT silently clear per-entry corruption.
    assert_eq!(broker.health_check(), Ok(VaultStatus::Available));
    assert_eq!(
        broker.binding_status("bnd_a"),
        Some(VaultStatus::Unavailable)
    );
    assert_eq!(broker.binding_status("bnd_b"), Some(VaultStatus::Available));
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
fn synthetic_vault_is_isolated_deterministic_and_protects_seeded_owners() {
    let vault = SyntheticVault::with_fictional_defaults();
    let owner = principal(DEFAULT_SYNTHETIC_OWNER_PRINCIPAL);
    let intruder = principal("prn_other_user");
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

    let seeded_ref = vault_ref("vlt_synth_portfolio_001");
    // Another principal cannot hijack pre-seeded ownership via register_binding.
    assert_eq!(
        broker.register_binding("bnd_hijack", &intruder, &seeded_ref),
        Err(BrokerError::CrossPrincipalAccessDenied {
            vault_ref: seeded_ref.clone()
        })
    );

    let (default_secret, receipt) = broker
        .resolve(&owner, &seeded_ref)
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

    // Distinguish malformed vs unknown binding_id on revoke_binding.
    assert_eq!(
        broker.revoke_binding(&owner, "BAD..ID"),
        Err(BrokerError::InvalidBindingId)
    );
    assert_eq!(
        broker.revoke_binding(&owner, "bnd_missing_001"),
        Err(BrokerError::BindingNotFound {
            binding_id: "bnd_missing_001".to_string()
        })
    );

    assert!(!format!("{broker:?}").contains(CANARY_SECRET));
    for r in [&store_receipt, &resolve_receipt, &revoke_receipt] {
        let json = serde_json::to_string(r).expect("receipt json");
        assert!(!json.contains(CANARY_SECRET));
    }
}

#[test]
fn register_binding_prevents_cross_principal_overwrite_and_vault_remapping() {
    let owner_a = principal("prn_owner_a");
    let owner_b = principal("prn_owner_b");
    let vref_1 = vault_ref("vlt_bind_001");
    let vref_2 = vault_ref("vlt_bind_002");

    let broker = CredentialBroker::synthetic(SyntheticVault::new());
    let first = broker
        .register_binding("bnd_001", &owner_a, &vref_1)
        .expect("initial registration succeeds");
    // Idempotent re-registration succeeds.
    assert_eq!(
        broker
            .register_binding("bnd_001", &owner_a, &vref_1)
            .expect("idempotent re-registration succeeds"),
        first
    );
    // Cross-principal overwrite or revoke probe of existing binding_id fails closed
    // without disclosing the owner's vault_ref.
    let cross_reg_err = broker
        .register_binding("bnd_001", &owner_b, &vref_2)
        .expect_err("cross-principal register_binding must fail");
    assert_eq!(
        cross_reg_err,
        BrokerError::CrossPrincipalBindingAccessDenied {
            binding_id: "bnd_001".to_string()
        }
    );
    assert!(!format!("{cross_reg_err}").contains(vref_1.as_str()));

    let cross_rev_err = broker
        .revoke_binding(&owner_b, "bnd_001")
        .expect_err("cross-principal revoke_binding must fail");
    assert_eq!(
        cross_rev_err,
        BrokerError::CrossPrincipalBindingAccessDenied {
            binding_id: "bnd_001".to_string()
        }
    );
    assert!(!format!("{cross_rev_err}").contains(vref_1.as_str()));
    // Same-principal remapping of existing binding_id to a new vault_ref fails closed.
    assert_eq!(
        broker.register_binding("bnd_001", &owner_a, &vref_2),
        Err(BrokerError::BindingConflict {
            binding_id: "bnd_001".to_string()
        })
    );
    // Unsafe binding_id values fail closed.
    assert_eq!(
        broker.register_binding("bnd_secret_001", &owner_a, &vref_2),
        Err(BrokerError::InvalidBindingId)
    );
    assert_eq!(
        broker.register_binding("bnd_a..b", &owner_a, &vref_2),
        Err(BrokerError::InvalidBindingId)
    );
    assert_eq!(
        broker.register_binding("bnd_credential_001", &owner_a, &vref_2),
        Err(BrokerError::InvalidBindingId)
    );
    assert_eq!(
        broker.register_binding("bnd_authorization_001", &owner_a, &vref_2),
        Err(BrokerError::InvalidBindingId)
    );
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
fn locked_synthetic_vault_fails_closed_preserves_revoked_and_recovers_on_health_check() {
    let vault = SyntheticVault::new();
    let broker = CredentialBroker::synthetic(vault.clone());
    let owner = principal("prn_owner_human");
    let vref_active = vault_ref("vlt_synth_active");
    let vref_revoked = vault_ref("vlt_synth_revoked");
    let vref_late = vault_ref("vlt_synth_late");
    let secret = SecretValue::new(CANARY_SECRET).expect("canary");

    broker
        .register_binding("bnd_active", &owner, &vref_active)
        .expect("register active");
    broker
        .register_binding("bnd_revoked", &owner, &vref_revoked)
        .expect("register revoked");
    broker
        .store(&owner, &vref_active, &secret)
        .expect("store active");
    broker
        .store(&owner, &vref_revoked, &secret)
        .expect("store revoked");
    broker
        .revoke_binding(&owner, "bnd_revoked")
        .expect("revoke bnd_revoked");

    // Lock the SAME vault backing `broker`.
    vault.set_locked(true);
    let err = broker
        .health_check()
        .expect_err("locked synthetic vault must fail closed");
    assert_eq!(
        err,
        BrokerError::StoreUnavailable {
            backend: KeychainBackendKind::SyntheticVault,
            reason: StoreUnavailableReason::SyntheticStoreLocked,
            affected_bindings: vec!["bnd_active".to_string()],
        }
    );
    assert_eq!(
        broker.binding_status("bnd_active"),
        Some(VaultStatus::Unavailable)
    );
    assert_eq!(
        broker.binding_status("bnd_revoked"),
        Some(VaultStatus::Revoked)
    );

    // Newly registered bindings while store is unavailable initialize Unavailable.
    let late = broker
        .register_binding("bnd_late", &owner, &vref_late)
        .expect("register late binding while store unavailable");
    assert_eq!(late.vault_status, VaultStatus::Unavailable);

    // Unlocking and passing health_check restores Unavailable bindings, never Revoked.
    vault.set_locked(false);
    assert_eq!(broker.health_check(), Ok(VaultStatus::Available));
    assert_eq!(
        broker.binding_status("bnd_active"),
        Some(VaultStatus::Available)
    );
    assert_eq!(
        broker.binding_status("bnd_late"),
        Some(VaultStatus::Available)
    );
    assert_eq!(
        broker.binding_status("bnd_revoked"),
        Some(VaultStatus::Revoked)
    );
}

#[test]
fn sanitized_keychain_env_forwards_only_allowlisted_vars_and_strips_secrets() {
    let filtered = filter_keychain_env([
        ("PATH", "/usr/bin"),
        ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
        ("HOME", ""),
        ("OPENAI_API_KEY", CANARY_SECRET),
        ("ANTHROPIC_API_KEY", "sk-ant-should-be-stripped"),
        ("AWS_SECRET_ACCESS_KEY", "aws-secret-should-be-stripped"),
    ]);
    assert_eq!(filtered.get("PATH").map(String::as_str), Some("/usr/bin"));
    assert_eq!(
        filtered.get("DBUS_SESSION_BUS_ADDRESS").map(String::as_str),
        Some("unix:path=/run/user/1000/bus")
    );
    assert!(!filtered.contains_key("HOME"), "empty values are excluded");
    assert!(!filtered.contains_key("OPENAI_API_KEY"));
    assert!(!filtered.contains_key("ANTHROPIC_API_KEY"));
    assert!(!filtered.contains_key("AWS_SECRET_ACCESS_KEY"));

    let env = sanitized_keychain_env();
    for key in env.keys() {
        assert!(
            ALLOWED_KEYCHAIN_ENV_VARS.contains(&key.as_str()),
            "unexpected env var forwarded to keychain CLI: {key}"
        );
    }
}

#[cfg(unix)]
#[test]
fn process_keychain_runner_handles_stdin_null_broken_pipe_missing_binary_and_env_clear() {
    let runner = ProcessKeychainRunner;

    // 1. Stdin piping works without leaking payload on argv.
    let echo_spec = KeychainCommandSpec {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), "cat".to_string()],
        env: BTreeMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())]),
        stdin_payload: Some(CANARY_SECRET.as_bytes().to_vec()),
    };
    let echo_out = runner.run(&echo_spec).expect("stdin pipe succeeds");
    assert_eq!(echo_out.exit_code, Some(0));
    assert_eq!(echo_out.stdout, CANARY_SECRET.as_bytes());

    // 2. stdin_payload: None uses Stdio::null() and succeeds without spawning writer thread.
    let null_stdin_spec = KeychainCommandSpec {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), "printf ok".to_string()],
        env: BTreeMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())]),
        stdin_payload: None,
    };
    let null_out = runner.run(&null_stdin_spec).expect("null stdin succeeds");
    assert_eq!(null_out.exit_code, Some(0));
    assert_eq!(null_out.stdout, b"ok");

    // 3. Early-exiting child causing BrokenPipe is reaped and exit_code + stderr are preserved.
    let broken_pipe_spec = KeychainCommandSpec {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), "echo locked >&2; exit 36".to_string()],
        env: BTreeMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())]),
        stdin_payload: Some(vec![b'x'; 256 * 1024]),
    };
    let bp_out = runner
        .run(&broken_pipe_spec)
        .expect("broken pipe must preserve child exit code and stderr");
    assert_eq!(bp_out.exit_code, Some(36));
    assert!(String::from_utf8_lossy(&bp_out.stderr).contains("locked"));

    // 4. Missing executable maps cleanly to CommandSpawnError::NotFound.
    let missing_spec = KeychainCommandSpec {
        program: "/nonexistent/terminalq-keychain-cli-does-not-exist".to_string(),
        args: Vec::new(),
        env: BTreeMap::new(),
        stdin_payload: None,
    };
    assert_eq!(runner.run(&missing_spec), Err(CommandSpawnError::NotFound));

    // 5. env_clear() strips ambient host environment variables.
    let env_spec = KeychainCommandSpec {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), "env".to_string()],
        env: BTreeMap::from([("TQ_TEST_ONLY".to_string(), "isolated".to_string())]),
        stdin_payload: None,
    };
    let env_out = runner.run(&env_spec).expect("env isolation check succeeds");
    assert_eq!(env_out.exit_code, Some(0));
    let env_text = String::from_utf8_lossy(&env_out.stdout);
    assert!(env_text.contains("TQ_TEST_ONLY=isolated"));
    assert!(
        !env_text.contains("CARGO_TARGET_DIR="),
        "ambient parent env vars must be cleared"
    );
}

#[cfg(unix)]
#[test]
fn hung_os_keyring_command_times_out_promptly_and_unblocks_concurrent_revoke_binding() {
    use std::time::{Duration, Instant};

    // 1. Direct bounded runner times out promptly on a hung process (plus child
    //    holding stdout open) and returns CommandSpawnError::TimedOut.
    let bounded_runner = ProcessKeychainRunner::with_timeout(Duration::from_millis(120));
    let hung_spec = KeychainCommandSpec {
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            "printf partial-secret; sleep 30".to_string(),
        ],
        env: BTreeMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())]),
        stdin_payload: Some(CANARY_SECRET.as_bytes().to_vec()),
    };
    let start = Instant::now();
    let res = bounded_runner.run(&hung_spec);
    let elapsed = start.elapsed();
    assert_eq!(res, Err(CommandSpawnError::TimedOut));
    assert!(
        elapsed < Duration::from_secs(2),
        "hung keychain command must time out promptly, elapsed={elapsed:?}"
    );

    // 2. Through CredentialBroker: a hung lookup fails closed with
    //    StoreUnavailableReason::CommandTimedOut, releases op_gate, and unblocks
    //    a concurrent revoke_binding call without deadlocking.
    struct HangingLookupRunner {
        inner: terminalq_runtime::os_keyring::BoundedProcessKeychainRunner,
        lookup_started: Arc<std::sync::Barrier>,
    }

    impl KeychainCommandRunner for HangingLookupRunner {
        fn run(
            &self,
            spec: &KeychainCommandSpec,
        ) -> Result<KeychainCommandOutput, CommandSpawnError> {
            if spec.args.first().map(String::as_str) == Some("lookup") {
                self.lookup_started.wait();
                let hung_spec = KeychainCommandSpec {
                    program: "/bin/sh".to_string(),
                    args: vec!["-c".to_string(), "sleep 30".to_string()],
                    env: BTreeMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())]),
                    stdin_payload: None,
                };
                return self.inner.run(&hung_spec);
            }
            Ok(KeychainCommandOutput {
                exit_code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
        }
    }

    let barrier = Arc::new(std::sync::Barrier::new(2));
    let runner = Arc::new(HangingLookupRunner {
        inner: ProcessKeychainRunner::with_timeout(Duration::from_millis(120)),
        lookup_started: Arc::clone(&barrier),
    });
    let client = OsKeyringClient::with_runner(KeychainBackendKind::LinuxSecretTool, runner);
    let broker = Arc::new(CredentialBroker::live_with_client(client));

    let owner = principal("prn_alice");
    let vref = vault_ref("vlt_hung_test_01");
    broker
        .register_binding("sb_hung_01", &owner, &vref)
        .expect("register binding");
    broker
        .store(&owner, &vref, &SecretValue::new(CANARY_SECRET).unwrap())
        .expect("store binding secret");

    let broker_for_lookup = Arc::clone(&broker);
    let owner_for_lookup = owner.clone();
    let vref_for_lookup = vref.clone();
    let lookup_thread =
        std::thread::spawn(move || broker_for_lookup.resolve(&owner_for_lookup, &vref_for_lookup));

    // Wait until resolve is holding op_gate inside the hung subprocess.
    barrier.wait();
    let revoke_start = Instant::now();
    let revoke_receipt = broker
        .revoke_binding(&owner, "sb_hung_01")
        .expect("revoke_binding must unblock once hung lookup times out");
    let revoke_elapsed = revoke_start.elapsed();
    assert_eq!(revoke_receipt.operation, BrokerOperation::Revoke);
    assert_eq!(revoke_receipt.outcome, BrokerOutcome::Succeeded);
    assert!(
        revoke_elapsed < Duration::from_secs(2),
        "revoke_binding must not deadlock behind hung keychain lookup, elapsed={revoke_elapsed:?}"
    );

    let lookup_err = lookup_thread
        .join()
        .expect("lookup thread joined")
        .expect_err("hung lookup must fail closed");
    assert!(
        matches!(
            lookup_err,
            BrokerError::StoreUnavailable {
                backend: KeychainBackendKind::LinuxSecretTool,
                reason: StoreUnavailableReason::CommandTimedOut,
                ..
            }
        ),
        "expected StoreUnavailable(CommandTimedOut), got {lookup_err:?}"
    );
    assert!(
        !lookup_err.to_string().contains(CANARY_SECRET),
        "timeout error must never leak secret material"
    );
}

#[cfg(unix)]
#[test]
fn orphaned_descendant_holding_pipe_and_oversized_stdout_fail_closed() {
    use std::time::{Duration, Instant};
    use terminalq_runtime::os_keyring::MAX_KEYCHAIN_OUTPUT_BYTES;

    // 1. F6: Child exits (or times out) while a detached background descendant
    //    outside its process group holds stdout open past the grace window ->
    //    runner returns CommandSpawnError::TimedOut promptly instead of hanging
    //    forever in `.join()`.
    let bounded_runner = ProcessKeychainRunner::with_timeout(Duration::from_millis(120));
    let detached_pipe_spec = KeychainCommandSpec {
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            // Prefer `setsid` when available so the sleeper lives in its own
            // session/process group, falling back to a background subshell.
            "(command -v setsid >/dev/null 2>&1 && setsid /bin/sh -c 'sleep 2' &) || (sleep 2 &); exit 0"
                .to_string(),
        ],
        env: BTreeMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())]),
        stdin_payload: None,
    };
    let start = Instant::now();
    let detached_res = bounded_runner.run(&detached_pipe_spec);
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(1),
        "runner must not block waiting on orphaned descendant holding pipe open, elapsed={elapsed:?}"
    );
    // When setsid detached the sleeper outside the process group, pipe drain
    // times out fail-closed; when setsid is unavailable, kill_process_group
    // reaps it promptly. Either way it never hangs!
    if let Err(err) = detached_res {
        assert_eq!(err, CommandSpawnError::TimedOut);
    }

    // 2. F10: Oversized keychain stdout (> MAX_KEYCHAIN_OUTPUT_BYTES) must fail
    //    closed with OutputTruncated -> StoreUnavailableReason::InvalidOutput
    //    instead of returning a silently truncated secret value!
    let oversized_runner = ProcessKeychainRunner::with_timeout(Duration::from_secs(5));
    let oversized_bytes = MAX_KEYCHAIN_OUTPUT_BYTES + 8_192;
    let oversized_spec = KeychainCommandSpec {
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            format!("head -c {oversized_bytes} /dev/zero | tr '\\0' 'A'"),
        ],
        env: BTreeMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())]),
        stdin_payload: None,
    };
    let trunc_err = oversized_runner
        .run(&oversized_spec)
        .expect_err("oversized keychain stdout must fail closed");
    assert_eq!(trunc_err, CommandSpawnError::OutputTruncated);

    // Verify OsKeyringClient maps OutputTruncated -> StoreUnavailableReason::InvalidOutput.
    struct TruncatingRunner;
    impl KeychainCommandRunner for TruncatingRunner {
        fn run(
            &self,
            _spec: &KeychainCommandSpec,
        ) -> Result<KeychainCommandOutput, CommandSpawnError> {
            Err(CommandSpawnError::OutputTruncated)
        }
    }
    let client = OsKeyringClient::with_runner(
        KeychainBackendKind::LinuxSecretTool,
        Arc::new(TruncatingRunner),
    );
    let resolve_err = client
        .resolve(&principal("prn_alice"), &vault_ref("vlt_oversized_01"))
        .expect_err("truncated lookup must fail closed");
    assert!(matches!(
        resolve_err,
        BrokerError::StoreUnavailable {
            backend: KeychainBackendKind::LinuxSecretTool,
            reason: StoreUnavailableReason::InvalidOutput,
            ..
        }
    ));
}
