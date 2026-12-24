use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use terminalq_qualification::live::{
    AdapterErrorCategory, AuthorizationField, Capability, CapabilityInventoryError,
    CostAuthorization, DataScope, LOCAL_ANVIL_CAPABILITY, LOCAL_ANVIL_DESTINATION,
    LOCAL_ANVIL_SMOKE_PATH, LOCAL_SMOKE_OPT_IN, LOCAL_TEST_BOOK_SCOPE, LiveAuthorization,
    LiveDestination, LiveGateError, LiveVerificationGate, LocalAnvilSmokeAdapter,
    LocalAnvilSmokeRequest, REQUIRED_RELEASE_LIVE_CAPABILITIES, ReleaseCapabilityInventory,
    ReleaseSmokeRunner, SmokeObservation,
};

#[derive(Default)]
struct RecordingAdapter {
    calls: usize,
    request: Option<(Capability, LiveDestination, DataScope, CostAuthorization)>,
    observed_paid_spend_microunits: u64,
    error: Option<&'static str>,
}

impl LocalAnvilSmokeAdapter for RecordingAdapter {
    type Error = &'static str;

    fn error_category(_error: &Self::Error) -> AdapterErrorCategory {
        AdapterErrorCategory::Execution
    }

    fn verify_local_test_book(
        &mut self,
        request: &LocalAnvilSmokeRequest<'_>,
    ) -> Result<SmokeObservation, Self::Error> {
        self.calls += 1;
        self.request = Some((
            request.capability.clone(),
            request.destination.clone(),
            request.data_scope.clone(),
            request.cost,
        ));
        if let Some(error) = self.error {
            return Err(error);
        }
        Ok(SmokeObservation::new(self.observed_paid_spend_microunits))
    }
}

fn loopback_destination() -> LiveDestination {
    LiveDestination::new(
        LOCAL_ANVIL_DESTINATION,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9411),
    )
}

fn complete_authorization() -> LiveAuthorization {
    LiveAuthorization::default()
        .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
        .authorize_destination(loopback_destination())
        .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE))
        .authorize_cost(CostAuthorization::NoPaidSpend)
}

fn release_manifest_bytes(release_id: &str) -> Vec<u8> {
    let manifest = serde_json::json!({
        "schema_version": 1,
        "release_id": release_id,
        "inventory_complete": true,
        "live_capabilities": REQUIRED_RELEASE_LIVE_CAPABILITIES,
    });
    serde_json::to_vec(&manifest).expect("serialize test release manifest")
}

fn bound_inventory() -> ReleaseCapabilityInventory {
    ReleaseCapabilityInventory::from_manifest_bytes(&release_manifest_bytes("rc-test"))
        .expect("valid bound release inventory")
}

fn live_smoke_binary() -> OsString {
    // Cargo 1.85 exports this only while compiling integration tests; newer
    // Cargo versions may expose it only to the test process. Prefer the
    // compile-time value so the MSRV path never depends on a runtime lookup.
    if let Some(path) = option_env!("CARGO_BIN_EXE_terminalq-live-smoke") {
        return OsString::from(path);
    }
    std::env::var_os("CARGO_BIN_EXE_terminalq-live-smoke")
        .expect("Cargo did not expose the terminalq-live-smoke test binary")
}

#[test]
fn capability_inventory_must_be_complete_bound_and_include_local_anvil() {
    let incomplete = br#"{
        "schema_version":1,
        "release_id":"rc-test",
        "inventory_complete":false,
        "live_capabilities":["local-anvil-adapter","hosted-model"]
    }"#;
    assert_eq!(
        ReleaseCapabilityInventory::from_manifest_bytes(incomplete).expect_err("incomplete scope"),
        CapabilityInventoryError::Incomplete
    );

    let unbound = br#"{
        "schema_version":1,
        "release_id":"rc-test",
        "live_capabilities":["local-anvil-adapter"]
    }"#;
    assert_eq!(
        ReleaseCapabilityInventory::from_manifest_bytes(unbound).expect_err("unbound scope"),
        CapabilityInventoryError::InvalidManifest
    );

    let omitted_local = br#"{
        "schema_version":1,
        "release_id":"rc-test",
        "inventory_complete":true,
        "live_capabilities":["hosted-model","personal-market-data"]
    }"#;
    assert_eq!(
        ReleaseCapabilityInventory::from_manifest_bytes(omitted_local)
            .expect_err("authorized capability omitted from inventory"),
        CapabilityInventoryError::MissingLocalAnvil
    );

    let omitted_configured = br#"{
        "schema_version":1,
        "release_id":"rc-test",
        "inventory_complete":true,
        "live_capabilities":["local-anvil-adapter","personal-market-data"]
    }"#;
    assert_eq!(
        ReleaseCapabilityInventory::from_manifest_bytes(omitted_configured)
            .expect_err("source-controlled capability omitted from inventory"),
        CapabilityInventoryError::MissingConfiguredCapability
    );
}

#[test]
fn release_identifiers_accept_safe_semver_and_calver_forms_only() {
    for release_id in ["v1.2.3", "1.2.3-rc.1", "2026.12.24", "rc-2026-12-24.1"] {
        let inventory =
            ReleaseCapabilityInventory::from_manifest_bytes(&release_manifest_bytes(release_id))
                .expect("safe dotted release identifier");
        assert_eq!(inventory.release_id(), release_id);
    }

    for release_id in [
        ".rc-1", "rc-1.", "rc..1", "../rc-1", "rc/1.2.3", "rc 1.2.3", "RC-1.2.3",
    ] {
        assert_eq!(
            ReleaseCapabilityInventory::from_manifest_bytes(&release_manifest_bytes(release_id))
                .expect_err("unsafe release identifier"),
            CapabilityInventoryError::InvalidReleaseId,
            "unexpected result for {release_id}"
        );
    }
}

#[test]
fn default_and_invalid_opt_in_never_invoke_a_live_adapter() {
    let authorization = complete_authorization();
    let inventory = bound_inventory();

    for gate in [
        LiveVerificationGate::default(),
        LiveVerificationGate::from_opt_in_value(None),
        LiveVerificationGate::from_opt_in_value(Some("true")),
        LiveVerificationGate::from_opt_in_value(Some("local-anvil")),
    ] {
        let mut adapter = RecordingAdapter::default();
        let error = gate
            .run_local_anvil_smoke(&authorization, &inventory, &mut adapter)
            .expect_err("live verification must be opt-in");
        assert_eq!(error, LiveGateError::NotOptedIn);
        assert_eq!(
            adapter.calls, 0,
            "refusal must happen before adapter access"
        );
    }
}

#[test]
fn default_production_runner_refuses_before_opening_a_loopback_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind connection witness");
    listener
        .set_nonblocking(true)
        .expect("make connection witness nonblocking");
    let address = listener.local_addr().expect("connection witness address");
    let authorization = LiveAuthorization::default()
        .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
        .authorize_destination(LiveDestination::new(LOCAL_ANVIL_DESTINATION, address))
        .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE))
        .authorize_cost(CostAuthorization::NoPaidSpend);
    let inventory = bound_inventory();
    let mut runner = ReleaseSmokeRunner::default();

    let error = runner
        .run(&authorization, &inventory)
        .expect_err("default production runner must be disabled");

    assert_eq!(error, LiveGateError::NotOptedIn);
    let accept_error = listener
        .accept()
        .expect_err("disabled runner must not connect")
        .kind();
    assert_eq!(accept_error, std::io::ErrorKind::WouldBlock);
}

#[test]
fn runnable_smoke_refuses_unbound_inventory_without_connecting_or_hanging() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind inventory witness");
    listener
        .set_nonblocking(true)
        .expect("make inventory witness nonblocking");
    let address = listener.local_addr().expect("inventory witness address");
    let stop_server = Arc::new(AtomicBool::new(false));
    let server_stop = Arc::clone(&stop_server);
    let server = thread::spawn(move || accept_with_stop(&listener, &server_stop).is_some());

    let output = Command::new(live_smoke_binary())
        .args([
            "--opt-in",
            LOCAL_SMOKE_OPT_IN,
            "--capability",
            LOCAL_ANVIL_CAPABILITY,
            "--destination",
            &address.to_string(),
            "--data-scope",
            LOCAL_TEST_BOOK_SCOPE,
            "--cost",
            "no-paid-spend",
        ])
        .output()
        .expect("run release smoke without manifest");

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing --release-manifest"));
    let cleanup_started = Instant::now();
    stop_server.store(true, Ordering::Release);
    assert!(
        !server.join().expect("cancel inventory witness server"),
        "unbound inventory must not connect"
    );
    assert!(
        cleanup_started.elapsed() < Duration::from_secs(1),
        "pre-connect failure cleanup must not wait for the server deadline"
    );
}

#[test]
fn every_authorization_dimension_is_explicit_and_checked_before_adapter_access() {
    let gate = LiveVerificationGate::from_opt_in_value(Some(LOCAL_SMOKE_OPT_IN));
    let inventory = bound_inventory();
    let cases = [
        (
            LiveAuthorization::default()
                .authorize_destination(loopback_destination())
                .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE))
                .authorize_cost(CostAuthorization::NoPaidSpend),
            AuthorizationField::Capability,
        ),
        (
            LiveAuthorization::default()
                .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
                .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE))
                .authorize_cost(CostAuthorization::NoPaidSpend),
            AuthorizationField::Destination,
        ),
        (
            LiveAuthorization::default()
                .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
                .authorize_destination(loopback_destination())
                .authorize_cost(CostAuthorization::NoPaidSpend),
            AuthorizationField::DataScope,
        ),
        (
            LiveAuthorization::default()
                .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
                .authorize_destination(loopback_destination())
                .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE)),
            AuthorizationField::Cost,
        ),
    ];

    for (authorization, missing) in cases {
        let mut adapter = RecordingAdapter::default();
        let error = gate
            .run_local_anvil_smoke(&authorization, &inventory, &mut adapter)
            .expect_err("incomplete authorization must be refused");
        assert_eq!(error, LiveGateError::MissingAuthorization(missing));
        assert_eq!(
            adapter.calls, 0,
            "refusal must happen before adapter access"
        );
    }
}

#[test]
fn local_smoke_rejects_wrong_capability_destination_scope_and_paid_cost() {
    let gate = LiveVerificationGate::from_opt_in_value(Some(LOCAL_SMOKE_OPT_IN));
    let inventory = bound_inventory();
    let non_loopback = LiveDestination::new(
        LOCAL_ANVIL_DESTINATION,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)), 9411),
    );
    let cases = [
        complete_authorization().authorize_capability(Capability::new("hosted-provider")),
        complete_authorization().authorize_destination(non_loopback),
        complete_authorization().authorize_data_scope(DataScope::new("real-portfolio")),
        complete_authorization().authorize_cost(CostAuthorization::PaidSpend {
            maximum_microunits: 1,
        }),
    ];

    for authorization in cases {
        let mut adapter = RecordingAdapter::default();
        let error = gate
            .run_local_anvil_smoke(&authorization, &inventory, &mut adapter)
            .expect_err("the local no-spend policy must fail closed");
        assert!(matches!(error, LiveGateError::PolicyViolation(_)));
        assert_eq!(
            adapter.calls, 0,
            "refusal must happen before adapter access"
        );
    }
}

#[test]
fn authorized_local_anvil_smoke_records_only_exercised_capability_as_verified() {
    let gate = LiveVerificationGate::from_opt_in_value(Some(LOCAL_SMOKE_OPT_IN));
    let authorization = complete_authorization();
    let local = Capability::new(LOCAL_ANVIL_CAPABILITY);
    let inventory = bound_inventory();
    let mut adapter = RecordingAdapter::default();

    let evidence = gate
        .run_local_anvil_smoke(&authorization, &inventory, &mut adapter)
        .expect("authorized local smoke");

    assert_eq!(adapter.calls, 1);
    assert_eq!(
        adapter.request,
        Some((
            local.clone(),
            loopback_destination(),
            DataScope::new(LOCAL_TEST_BOOK_SCOPE),
            CostAuthorization::NoPaidSpend,
        ))
    );
    assert_eq!(evidence.release_id, "rc-test");
    assert_eq!(evidence.capability_manifest_sha256.len(), 64);
    assert_eq!(evidence.verified_capabilities, vec![local]);
    assert_eq!(
        evidence.unverified_capabilities,
        vec![
            Capability::new("hosted-model"),
            Capability::new("personal-market-data"),
        ]
    );
    assert_eq!(evidence.paid_spend_microunits, 0);
}

#[test]
fn smoke_fails_if_adapter_reports_any_paid_spend() {
    let gate = LiveVerificationGate::from_opt_in_value(Some(LOCAL_SMOKE_OPT_IN));
    let authorization = complete_authorization();
    let inventory = bound_inventory();
    let mut adapter = RecordingAdapter {
        observed_paid_spend_microunits: 1,
        ..RecordingAdapter::default()
    };

    let error = gate
        .run_local_anvil_smoke(&authorization, &inventory, &mut adapter)
        .expect_err("paid spend invalidates local smoke evidence");

    assert_eq!(error, LiveGateError::PaidSpendObserved { microunits: 1 });
    assert_eq!(adapter.calls, 1);
}

#[test]
fn adapter_error_details_are_replaced_with_a_credential_free_category() {
    let marker = "Bearer release-owner-secret-marker";
    let gate = LiveVerificationGate::from_opt_in_value(Some(LOCAL_SMOKE_OPT_IN));
    let authorization = complete_authorization();
    let inventory = bound_inventory();
    let mut adapter = RecordingAdapter {
        error: Some(marker),
        ..RecordingAdapter::default()
    };

    let error = gate
        .run_local_anvil_smoke(&authorization, &inventory, &mut adapter)
        .expect_err("adapter failure must be redacted");

    assert_eq!(
        error,
        LiveGateError::Adapter(AdapterErrorCategory::Execution)
    );
    assert!(!error.to_string().contains(marker));
    assert!(!format!("{error:?}").contains(marker));
}

fn read_controlled_request(stream: &mut TcpStream) -> String {
    const EXPECTED_BODY: &str = r#"{"capability":"local-anvil-adapter","data_scope":"local-test-book","cost":"no-paid-spend"}"#;
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set request timeout");
    let mut request = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        let read = stream.read(&mut chunk).expect("read smoke request");
        assert!(read > 0, "client closed before sending smoke request");
        request.extend_from_slice(&chunk[..read]);
        if request
            .windows(EXPECTED_BODY.len())
            .any(|window| window == EXPECTED_BODY.as_bytes())
        {
            break;
        }
        assert!(request.len() <= 8 * 1024, "smoke request exceeded bound");
    }
    String::from_utf8(request).expect("smoke request is UTF-8")
}

fn accept_with_stop(listener: &TcpListener, stop: &AtomicBool) -> Option<(TcpStream, SocketAddr)> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        match listener.accept() {
            Ok(connection) => return Some(connection),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for smoke request"
                );
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("accept release smoke: {error}"),
        }
    }
}

fn run_production_adapter_with_response(response: Vec<u8>) -> LiveGateError {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind controlled response server");
    listener
        .set_nonblocking(true)
        .expect("make controlled response server nonblocking");
    let address = listener.local_addr().expect("controlled response address");
    let stop_server = Arc::new(AtomicBool::new(false));
    let server_stop = Arc::clone(&stop_server);
    let server = thread::spawn(move || {
        let Some((mut stream, _)) = accept_with_stop(&listener, &server_stop) else {
            return false;
        };
        read_controlled_request(&mut stream);
        stream
            .write_all(&response)
            .expect("write controlled malformed response");
        true
    });

    let authorization = LiveAuthorization::default()
        .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
        .authorize_destination(LiveDestination::new(LOCAL_ANVIL_DESTINATION, address))
        .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE))
        .authorize_cost(CostAuthorization::NoPaidSpend);
    let mut runner = ReleaseSmokeRunner::from_opt_in_value(Some(LOCAL_SMOKE_OPT_IN));
    let error = runner
        .run(&authorization, &bound_inventory())
        .expect_err("malformed response must fail closed");

    stop_server.store(true, Ordering::Release);
    assert!(server.join().expect("controlled response server"));
    error
}

#[test]
fn production_adapter_rejects_duplicate_framing_and_content_type_headers() {
    let body = br#"{"capability":"local-anvil-adapter","data_scope":"local-test-book","paid_spend_microunits":0}"#;
    let duplicate_content_type = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    let duplicate_content_length = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len(),
        body.len()
    )
    .into_bytes();

    for mut response in [duplicate_content_type, duplicate_content_length] {
        response.extend_from_slice(body);
        assert_eq!(
            run_production_adapter_with_response(response),
            LiveGateError::Adapter(AdapterErrorCategory::Protocol)
        );
    }
}

#[test]
fn production_adapter_enforces_one_end_to_end_response_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind drip response server");
    listener
        .set_nonblocking(true)
        .expect("make drip response server nonblocking");
    let address = listener.local_addr().expect("drip response address");
    let stop_server = Arc::new(AtomicBool::new(false));
    let server_stop = Arc::clone(&stop_server);
    let server = thread::spawn(move || {
        let Some((mut stream, _)) = accept_with_stop(&listener, &server_stop) else {
            return;
        };
        read_controlled_request(&mut stream);
        for _ in 0..12 {
            if server_stop.load(Ordering::Acquire) || stream.write_all(b"H").is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(300));
        }
    });

    let authorization = LiveAuthorization::default()
        .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
        .authorize_destination(LiveDestination::new(LOCAL_ANVIL_DESTINATION, address))
        .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE))
        .authorize_cost(CostAuthorization::NoPaidSpend);
    let mut runner = ReleaseSmokeRunner::from_opt_in_value(Some(LOCAL_SMOKE_OPT_IN));
    let started = Instant::now();
    let error = runner
        .run(&authorization, &bound_inventory())
        .expect_err("drip response must exceed total deadline");
    let elapsed = started.elapsed();

    stop_server.store(true, Ordering::Release);
    server.join().expect("drip response server");
    assert_eq!(
        error,
        LiveGateError::Adapter(AdapterErrorCategory::Transport)
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "response deadline reset after each byte: {elapsed:?}"
    );
}

#[test]
fn production_release_runner_exercises_controlled_local_anvil_test_book() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind controlled local Anvil");
    listener
        .set_nonblocking(true)
        .expect("make controlled listener nonblocking");
    let address = listener.local_addr().expect("controlled local address");
    let stop_server = Arc::new(AtomicBool::new(false));
    let server_stop = Arc::clone(&stop_server);
    let server = thread::spawn(move || {
        let Some((mut stream, peer)) = accept_with_stop(&listener, &server_stop) else {
            return false;
        };
        assert!(peer.ip().is_loopback());
        let request = read_controlled_request(&mut stream);
        assert!(request.starts_with(&format!("POST {LOCAL_ANVIL_SMOKE_PATH} HTTP/1.1\r\n")));
        assert!(request.contains(&format!("Host: {address}\r\n")));
        assert!(request.contains("Content-Type: application/json\r\n"));
        let lower = request.to_ascii_lowercase();
        assert!(!lower.contains("authorization:"));
        assert!(!lower.contains("cookie:"));
        assert!(!lower.contains("token"));

        let body = r#"{"capability":"local-anvil-adapter","data_scope":"local-test-book","paid_spend_microunits":0}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .expect("write controlled smoke response");
        true
    });

    let manifest_path = std::env::temp_dir().join(format!(
        "terminalq-live-capabilities-{}-{}.json",
        std::process::id(),
        address.port()
    ));
    std::fs::write(
        &manifest_path,
        br#"{
            "schema_version":1,
            "release_id":"rc-integration",
            "inventory_complete":true,
            "live_capabilities":["local-anvil-adapter","hosted-model","personal-market-data"]
        }"#,
    )
    .expect("write authoritative release manifest");
    let manifest_arg = manifest_path.to_string_lossy().to_string();
    let output = Command::new(live_smoke_binary())
        .args([
            "--opt-in",
            LOCAL_SMOKE_OPT_IN,
            "--capability",
            LOCAL_ANVIL_CAPABILITY,
            "--destination",
            &address.to_string(),
            "--data-scope",
            LOCAL_TEST_BOOK_SCOPE,
            "--cost",
            "no-paid-spend",
            "--release-manifest",
            &manifest_arg,
        ])
        .output()
        .expect("run production release smoke binary");
    if !output.status.success() {
        stop_server.store(true, Ordering::Release);
        let _ = server.join();
        let _ = std::fs::remove_file(&manifest_path);
        panic!(
            "release smoke failed before server completion: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    stop_server.store(true, Ordering::Release);
    let handled_request = server.join().expect("controlled local Anvil server");
    std::fs::remove_file(&manifest_path).expect("remove release manifest fixture");
    assert!(handled_request, "successful child must exercise the server");

    let stdout = String::from_utf8(output.stdout).expect("runner output is UTF-8");
    assert!(stdout.contains("status=verified"));
    assert!(stdout.contains("release_id=rc-integration"));
    assert!(stdout.contains("capability_manifest_sha256="));
    assert!(stdout.contains("capability=local-anvil-adapter"));
    assert!(stdout.contains("data_scope=local-test-book"));
    assert!(stdout.contains("paid_spend_microunits=0"));
    assert!(stdout.contains("unverified=hosted-model,personal-market-data"));
}
