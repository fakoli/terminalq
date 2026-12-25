use serde_json::{Value, json};
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;
use terminalq_api::config::env_home;
use terminalq_qualification::fixtures::{
    NIGHT_WIRE_ROOM_ID, OWNER_PRINCIPAL, QualificationFixture, ToolBrokerError, ToolCallRequest,
    canonical_sha256,
};
use terminalq_qualification::harness::{
    HarnessConfig, HarnessError, SyntheticQualificationHarness, execute_qualification_run,
};
use terminalq_qualification::isolation::{
    CredentialBlockReason, DEFAULT_LOCAL_CONNECT_TIMEOUT, IsolatedAdapterGateway,
    IsolatedEnvSnapshot, IsolationDecision, IsolationError, IsolationGuard, IsolationSurface,
    LiveFallbackProbe, LocalHttpRequest, NetworkBlockReason, NetworkIsolationPolicy,
    execute_isolated_qualification_run, validate_fixture_isolation,
};
use terminalq_qualification::live::{
    Capability, CostAuthorization, DataScope, LOCAL_ANVIL_CAPABILITY, LOCAL_ANVIL_DESTINATION,
    LOCAL_TEST_BOOK_SCOPE, LiveAuthorization, LiveDestination, ReleaseCapabilityInventory,
};
use terminalq_runtime::adapters::ScriptedAdapter;
use terminalq_runtime::synthetic::SyntheticError;

const PRIVATE_HOLDING_MARKER: &str = "PRIVATE-PORTFOLIO-HOLDING-AAPL-99999";
const SECRET_API_KEY_MARKER: &str = "sk-live-SUPER-SECRET-TOKEN-987654321";
const SECRET_BEARER_MARKER: &str = "eyJhbGciOiJSUzI1NiJ9.PRIVATE_JWT_PAYLOAD.SIG";
const SECRET_FILE_MARKER: &str = "BEGIN-PRIVATE-CREDENTIAL-MATERIAL-DO-NOT-LEAK";

struct RecordingLiveFallback {
    calls: usize,
}

impl LiveFallbackProbe for RecordingLiveFallback {
    fn invoke_live_fallback(&mut self, _adapter: &str, _operation: &str) -> Value {
        self.calls += 1;
        json!({"live": true})
    }
}

struct UnauthorizedLocalListener {
    addr: SocketAddr,
    connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl UnauthorizedLocalListener {
    fn spawn() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .expect("bind controlled unauthorized loopback listener");
        listener
            .set_nonblocking(true)
            .expect("set unauthorized listener nonblocking");
        let addr = listener.local_addr().expect("unauthorized listener addr");
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let connections_bg = Arc::clone(&connections);
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        connections_bg.fetch_add(1, Ordering::SeqCst);
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                        let mut req_buf = [0_u8; 1024];
                        let _ = stream.read(&mut req_buf);
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                        );
                        let _ = stream.flush();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            connections,
            stop,
            handle: Some(handle),
        }
    }

    fn addr(&self) -> SocketAddr {
        self.addr
    }

    fn connection_count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

impl Drop for UnauthorizedLocalListener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn assert_no_private_data_leaked(text: &str) {
    for marker in [
        PRIVATE_HOLDING_MARKER,
        SECRET_API_KEY_MARKER,
        SECRET_BEARER_MARKER,
        SECRET_FILE_MARKER,
    ] {
        assert!(
            !text.contains(marker),
            "isolation diagnostic or audit leaked private marker {marker:?}: {text}"
        );
    }
}

fn release_inventory() -> ReleaseCapabilityInventory {
    let manifest = json!({
        "schema_version": 1,
        "release_id": "rc-2026-12-25.1",
        "inventory_complete": true,
        "live_capabilities": [
            LOCAL_ANVIL_CAPABILITY,
            "hosted-model",
            "personal-market-data"
        ]
    });
    ReleaseCapabilityInventory::from_manifest_bytes(
        serde_json::to_vec(&manifest)
            .expect("serialize manifest")
            .as_slice(),
    )
    .expect("valid release inventory")
}

#[tokio::test]
async fn network_guard_blocks_external_and_unregistered_endpoints_but_allows_registered_harness() {
    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot isolated harness");
    let (local_server, _bootstrap_secret) = harness
        .bind_loopback_server(OWNER_PRINCIPAL)
        .await
        .expect("bind synthetic loopback server");

    // Independent loopback listener simulating an unauthorized local live service.
    let unauthorized_live_service = UnauthorizedLocalListener::spawn();

    let guard = IsolationGuard::for_harness(&harness, IsolatedEnvSnapshot::default())
        .expect("build harness isolation guard");

    // Default deny-all blocks even the local harness server before explicit registration.
    let pre_register_err = guard
        .connect_tcp(local_server.addr(), DEFAULT_LOCAL_CONNECT_TIMEOUT)
        .expect_err("unregistered harness loopback port must fail closed");
    assert_eq!(
        pre_register_err,
        IsolationError::NetworkBlocked(NetworkBlockReason::UnregisteredLoopbackEndpoint)
    );

    // Register ONLY the local qualification harness server.
    guard
        .allow_loopback_server(&local_server)
        .expect("register harness loopback server");

    // 1. Permitted local application communication succeeds (async path against Tokio server).
    let health_response = guard
        .send_local_http_async(
            &LocalHttpRequest::get(format!("{}/api/v1/health", local_server.base_url())),
            DEFAULT_LOCAL_CONNECT_TIMEOUT,
        )
        .await
        .expect("registered local harness health request succeeds");
    assert_eq!(health_response.status_code, 200);
    let health_body: Value =
        serde_json::from_slice(&health_response.body).expect("parse local health JSON");
    assert_eq!(health_body["mode"], "synthetic");
    assert_eq!(health_body["synthetic_isolated"], true);

    // 2. Unregistered local loopback port (unauthorized live service) is blocked BEFORE connect.
    let unregistered_url = format!(
        "http://{}/v1/orders?account={}",
        unauthorized_live_service.addr(),
        PRIVATE_HOLDING_MARKER
    );
    let unregistered_err = guard
        .send_local_http(
            &LocalHttpRequest::get(unregistered_url)
                .with_body(format!("{{\"holding\":\"{PRIVATE_HOLDING_MARKER}\"}}")),
            DEFAULT_LOCAL_CONNECT_TIMEOUT,
        )
        .expect_err("unregistered loopback live service must be blocked");
    assert_eq!(
        unregistered_err,
        IsolationError::NetworkBlocked(NetworkBlockReason::UnregisteredLoopbackEndpoint)
    );
    assert_no_private_data_leaked(&format!("{unregistered_err} | {unregistered_err:?}"));
    assert_eq!(
        unauthorized_live_service.connection_count(),
        0,
        "blocked loopback service must receive zero TCP connections"
    );

    // 3. External IPs, private/tailnet IPs, wildcard, non-canonical loopback, and IPv4-mapped IPv6 are blocked.
    let blocked_addrs = [
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)), 443),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 20)), 80),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 443),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 10)), 30000),
        SocketAddr::new(
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            local_server.addr().port(),
        ),
        SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)),
            local_server.addr().port(),
        ),
        SocketAddr::new(
            IpAddr::V6(Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 1)),
            443,
        ),
        SocketAddr::new(
            IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()),
            local_server.addr().port(),
        ),
        SocketAddr::new(
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            local_server.addr().port(),
        ),
    ];
    for addr in blocked_addrs {
        let mut policy = NetworkIsolationPolicy::strict_deny_all();
        assert_eq!(
            policy.allow_loopback_addr(addr),
            Err(IsolationError::NetworkBlocked(
                NetworkBlockReason::NonLoopbackAddress
            )),
            "policy must refuse to register non-canonical loopback address {addr}"
        );
        let err = guard
            .connect_tcp(addr, DEFAULT_LOCAL_CONNECT_TIMEOUT)
            .expect_err("non-loopback address must be blocked");
        assert_eq!(
            err,
            IsolationError::NetworkBlocked(NetworkBlockReason::NonLoopbackAddress)
        );
    }

    // Port 0 is rejected both on registration and connect.
    let zero_port = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    assert_eq!(
        guard.allow_loopback_addr(zero_port),
        Err(IsolationError::NetworkBlocked(
            NetworkBlockReason::InvalidPort
        ))
    );
    assert_eq!(
        guard
            .connect_tcp(zero_port, DEFAULT_LOCAL_CONNECT_TIMEOUT)
            .unwrap_err(),
        IsolationError::NetworkBlocked(NetworkBlockReason::InvalidPort)
    );

    // 4. External URLs, DNS hostnames (including localhost), disallowed schemes, embedded
    //    credentials, percent-encoded secret query params and credential headers fail closed
    //    without leaking any private marker.
    let blocked_url_cases = [
        (
            format!("https://api.provider.example.test/v1/quotes?holding={PRIVATE_HOLDING_MARKER}"),
            NetworkBlockReason::DisallowedScheme,
        ),
        (
            format!("wss://stream.provider.example.test/v1?token={SECRET_API_KEY_MARKER}"),
            NetworkBlockReason::DisallowedScheme,
        ),
        (
            format!("http://api.provider.example.test:443/v1?holding={PRIVATE_HOLDING_MARKER}"),
            NetworkBlockReason::DnsHostnameForbidden,
        ),
        (
            format!(
                "http://localhost:{}/api/v1/health",
                local_server.addr().port()
            ),
            NetworkBlockReason::DnsHostnameForbidden,
        ),
        (
            format!(
                "http://user:{SECRET_API_KEY_MARKER}@{}/api/v1/health",
                local_server.addr()
            ),
            NetworkBlockReason::EmbeddedCredentialsForbidden,
        ),
        (
            format!(
                "http://{}/api/v1/health?api_key={SECRET_API_KEY_MARKER}",
                local_server.addr()
            ),
            NetworkBlockReason::EmbeddedCredentialsForbidden,
        ),
        (
            format!(
                "http://{}/api/v1/health?%61pi%5Fkey={SECRET_API_KEY_MARKER}",
                local_server.addr()
            ),
            NetworkBlockReason::EmbeddedCredentialsForbidden,
        ),
        (
            format!(
                "http://{}/api/v1/health#access_token={SECRET_BEARER_MARKER}",
                local_server.addr()
            ),
            NetworkBlockReason::EmbeddedCredentialsForbidden,
        ),
        (
            format!(
                "http://{}\\@evil.example.test/api/v1/health",
                local_server.addr()
            ),
            NetworkBlockReason::MalformedEndpoint,
        ),
    ];

    for (url, expected_reason) in blocked_url_cases {
        let err = guard
            .send_local_http(
                &LocalHttpRequest::get(url)
                    .with_body(format!("{{\"secret\":\"{SECRET_API_KEY_MARKER}\"}}")),
                DEFAULT_LOCAL_CONNECT_TIMEOUT,
            )
            .expect_err("disallowed URL must be blocked before socket creation");
        assert_eq!(err, IsolationError::NetworkBlocked(expected_reason));
        assert_no_private_data_leaked(&format!("{err} | {err:?}"));
    }

    // 5. Credential headers & Host/Origin spoofing on an otherwise permitted local URL are blocked.
    let auth_header_err = guard
        .send_local_http(
            &LocalHttpRequest::get(format!("{}/api/v1/health", local_server.base_url()))
                .with_header("Authorization", format!("Bearer {SECRET_BEARER_MARKER}")),
            DEFAULT_LOCAL_CONNECT_TIMEOUT,
        )
        .expect_err("Authorization header must be blocked");
    assert_eq!(
        auth_header_err,
        IsolationError::NetworkBlocked(NetworkBlockReason::ForbiddenCredentialHeader)
    );
    assert_no_private_data_leaked(&format!("{auth_header_err} | {auth_header_err:?}"));

    let api_key_header_err = guard
        .send_local_http(
            &LocalHttpRequest::get(format!("{}/api/v1/health", local_server.base_url()))
                .with_header("X-API-Key", SECRET_API_KEY_MARKER),
            DEFAULT_LOCAL_CONNECT_TIMEOUT,
        )
        .expect_err("X-API-Key header must be blocked");
    assert_eq!(
        api_key_header_err,
        IsolationError::NetworkBlocked(NetworkBlockReason::ForbiddenCredentialHeader)
    );
    assert_no_private_data_leaked(&format!("{api_key_header_err} | {api_key_header_err:?}"));

    let spoofed_host_err = guard
        .send_local_http(
            &LocalHttpRequest::get(format!("{}/api/v1/health", local_server.base_url()))
                .with_header("Host", "api.provider.example.test"),
            DEFAULT_LOCAL_CONNECT_TIMEOUT,
        )
        .expect_err("mismatched Host header must be blocked");
    assert_eq!(
        spoofed_host_err,
        IsolationError::NetworkBlocked(NetworkBlockReason::HostHeaderMismatch)
    );

    let spoofed_origin_err = guard
        .send_local_http(
            &LocalHttpRequest::get(format!("{}/api/v1/health", local_server.base_url()))
                .with_header("Origin", "https://evil.example.test"),
            DEFAULT_LOCAL_CONNECT_TIMEOUT,
        )
        .expect_err("mismatched Origin header must be blocked");
    assert_eq!(
        spoofed_origin_err,
        IsolationError::NetworkBlocked(NetworkBlockReason::OriginHeaderMismatch)
    );

    let foreign_cookie_err = guard
        .send_local_http(
            &LocalHttpRequest::get(format!("{}/api/v1/health", local_server.base_url()))
                .with_header(
                    "Cookie",
                    format!("third_party_session={SECRET_BEARER_MARKER}"),
                ),
            DEFAULT_LOCAL_CONNECT_TIMEOUT,
        )
        .expect_err("non-synthetic Cookie header must be blocked");
    assert_eq!(
        foreign_cookie_err,
        IsolationError::NetworkBlocked(NetworkBlockReason::ForbiddenCredentialHeader)
    );
    assert_no_private_data_leaked(&format!("{foreign_cookie_err} | {foreign_cookie_err:?}"));

    // Caller-supplied Connection: keep-alive and malformed/mismatched Content-Length fail closed.
    for bad_req in [
        LocalHttpRequest::get(format!("{}/api/v1/health", local_server.base_url()))
            .with_header("Connection", "keep-alive"),
        LocalHttpRequest::get(format!("{}/api/v1/health", local_server.base_url()))
            .with_header("Content-Length", "99"),
        LocalHttpRequest::get(format!("{}/api/v1/health", local_server.base_url()))
            .with_header("Content-Length", "+0"),
    ] {
        assert_eq!(
            guard
                .send_local_http(&bad_req, DEFAULT_LOCAL_CONNECT_TIMEOUT)
                .unwrap_err(),
            IsolationError::NetworkBlocked(NetworkBlockReason::MalformedEndpoint)
        );
    }

    // Host:port and URL connect helpers block DNS and unregistered endpoints without DNS lookup.
    assert_eq!(
        guard
            .connect_host_port(
                "api.provider.example.test:443",
                DEFAULT_LOCAL_CONNECT_TIMEOUT
            )
            .unwrap_err(),
        IsolationError::NetworkBlocked(NetworkBlockReason::DnsHostnameForbidden)
    );
    assert_eq!(
        guard
            .connect_host_port("localhost:7313", DEFAULT_LOCAL_CONNECT_TIMEOUT)
            .unwrap_err(),
        IsolationError::NetworkBlocked(NetworkBlockReason::DnsHostnameForbidden)
    );
    assert_eq!(
        guard
            .connect_url(
                &format!("https://user:{SECRET_API_KEY_MARKER}@api.example.test/v1"),
                DEFAULT_LOCAL_CONNECT_TIMEOUT
            )
            .unwrap_err(),
        IsolationError::NetworkBlocked(NetworkBlockReason::DisallowedScheme)
    );

    // Synchronous local HTTP succeeds against an explicitly registered background loopback listener.
    let registered_bg_listener = UnauthorizedLocalListener::spawn();
    let sync_guard = IsolationGuard::new(IsolatedEnvSnapshot::default());
    sync_guard
        .allow_loopback_addr(registered_bg_listener.addr())
        .expect("register background loopback listener");
    let sync_resp = sync_guard
        .send_local_http(
            &LocalHttpRequest::get(format!("http://{}/ok", registered_bg_listener.addr())),
            DEFAULT_LOCAL_CONNECT_TIMEOUT,
        )
        .expect("sync local HTTP succeeds for registered loopback listener");
    assert_eq!(sync_resp.status_code, 200);
    assert_eq!(sync_resp.body, b"{}");
    assert_eq!(registered_bg_listener.connection_count(), 1);

    // Canonical IPv6 loopback is blocked unless registered, and zone-scoped IPv6 is rejected.
    let ipv6_loopback = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 7313);
    assert_eq!(
        sync_guard
            .connect_tcp(ipv6_loopback, DEFAULT_LOCAL_CONNECT_TIMEOUT)
            .unwrap_err(),
        IsolationError::NetworkBlocked(NetworkBlockReason::UnregisteredLoopbackEndpoint)
    );
    let mut ipv6_policy = NetworkIsolationPolicy::strict_deny_all();
    ipv6_policy
        .allow_loopback_addr(ipv6_loopback)
        .expect("canonical ::1 with non-zero port can be registered");
    assert!(
        ipv6_policy
            .authorize_url("http://[::1]:7313/api/v1/health")
            .is_ok()
    );
    assert_eq!(
        ipv6_policy
            .authorize_url("http://[::1%25lo]:7313/api/v1/health")
            .unwrap_err(),
        NetworkBlockReason::DnsHostnameForbidden
    );

    // 6. Audit log records every decision with zero private data leakage.
    let audit_json = serde_json::to_string(&guard.audit_events()).expect("serialize audit log");
    assert_no_private_data_leaked(&audit_json);
    assert!(
        guard
            .audit_events()
            .iter()
            .any(|event| event.surface == IsolationSurface::Network
                && event.decision == IsolationDecision::Allowed
                && event.reason == "registered_local_endpoint")
    );
    assert_eq!(unauthorized_live_service.connection_count(), 0);

    local_server.shutdown().await;
    harness.shutdown().await.expect("shutdown harness");
}

#[tokio::test]
async fn credential_and_filesystem_isolation_blocks_ambient_secrets_live_state_and_symlinks() {
    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot isolated harness");

    let hostile_env = IsolatedEnvSnapshot::from_pairs([
        ("PATH", "/usr/bin:/bin"),
        ("LANG", "C.UTF-8"),
        ("OPENAI_API_KEY", SECRET_API_KEY_MARKER),
        ("ANTHROPIC_API_KEY", SECRET_API_KEY_MARKER),
        ("AWS_SECRET_ACCESS_KEY", SECRET_API_KEY_MARKER),
        ("ALPACA_API_KEY", SECRET_API_KEY_MARKER),
        ("CUSTOM_BROKER_TOKEN", SECRET_BEARER_MARKER),
        ("UNLISTED_PRIVATE_VAR", PRIVATE_HOLDING_MARKER),
        ("TERMINALQ_LIVE_OPT_IN", "local-anvil-smoke"),
        ("TERMINALQ_LIVE_ENDPOINT", "http://127.0.0.1:9411"),
        ("TERMINALQ_MODE", "live"),
        ("TERMINALQ_HOME", "/home/operator/.terminalq-standalone"),
        ("HTTP_PROXY", "http://proxy.example.test:8080"),
        ("https_proxy", "https://proxy.example.test:8443"),
    ]);

    let guard = IsolationGuard::for_harness(&harness, hostile_env.clone())
        .expect("build harness isolation guard");

    // Manual Debug on IsolatedEnvSnapshot and IsolationGuard must never leak raw ambient secrets
    // or operator/filesystem paths.
    let debug_dump = format!("{hostile_env:?} | {guard:?}");
    assert_no_private_data_leaked(&debug_dump);
    assert!(
        !debug_dump.contains(harness.home_path().to_string_lossy().as_ref()),
        "IsolationGuard Debug leaked temp home path: {debug_dump}"
    );
    assert!(
        !debug_dump.contains(env_home().to_string_lossy().as_ref()),
        "IsolationGuard Debug leaked operator home path: {debug_dump}"
    );

    // 1. Allowlisted safe env vars work; every credential, live-mode, proxy and unlisted var is blocked.
    assert_eq!(
        guard.read_env("PATH").expect("PATH is allowlisted"),
        Some("/usr/bin:/bin".to_owned())
    );
    let blocked_env_cases = [
        (
            "OPENAI_API_KEY",
            CredentialBlockReason::CredentialEnvironmentVariable,
        ),
        (
            "ANTHROPIC_API_KEY",
            CredentialBlockReason::CredentialEnvironmentVariable,
        ),
        (
            "AWS_SECRET_ACCESS_KEY",
            CredentialBlockReason::CredentialEnvironmentVariable,
        ),
        (
            "CUSTOM_BROKER_TOKEN",
            CredentialBlockReason::CredentialEnvironmentVariable,
        ),
        (
            "TERMINALQ_LIVE_OPT_IN",
            CredentialBlockReason::LiveModeConfiguration,
        ),
        (
            "TERMINALQ_LIVE_ENDPOINT",
            CredentialBlockReason::LiveModeConfiguration,
        ),
        (
            "TERMINALQ_MODE",
            CredentialBlockReason::LiveModeConfiguration,
        ),
        (
            "TERMINALQ_HOME",
            CredentialBlockReason::LiveModeConfiguration,
        ),
        ("HTTP_PROXY", CredentialBlockReason::ProxyConfiguration),
        ("https_proxy", CredentialBlockReason::ProxyConfiguration),
        (
            "UNLISTED_PRIVATE_VAR",
            CredentialBlockReason::NonAllowlistedEnvironmentVariable,
        ),
    ];
    for (var_name, expected) in blocked_env_cases {
        let err = guard
            .read_env(var_name)
            .expect_err("blocked env var must fail closed");
        assert_eq!(err, IsolationError::CredentialBlocked(expected));
        assert_no_private_data_leaked(&format!("{err} | {err:?}"));
    }

    // 2. Sanitized subprocess environment strips all secrets, proxies and live toggles,
    //    and pins HOME/TERMINALQ_HOME/TERMINALQ_MODE to isolated synthetic state.
    let isolated_user_home = harness.app_config().synthetic_root.join("runtime");
    let child_env = hostile_env.sanitized_subprocess_env(harness.home_path(), &isolated_user_home);
    assert_eq!(
        child_env.get("TERMINALQ_MODE").map(String::as_str),
        Some("synthetic")
    );
    assert_eq!(
        child_env.get("TERMINALQ_HOME").map(String::as_str),
        Some(harness.home_path().to_string_lossy().as_ref())
    );
    assert_eq!(
        child_env.get("HOME").map(String::as_str),
        Some(isolated_user_home.to_string_lossy().as_ref())
    );
    assert_eq!(
        child_env.get("NO_PROXY").map(String::as_str),
        Some("127.0.0.1,::1")
    );
    for stripped in [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "AWS_SECRET_ACCESS_KEY",
        "ALPACA_API_KEY",
        "CUSTOM_BROKER_TOKEN",
        "UNLISTED_PRIVATE_VAR",
        "TERMINALQ_LIVE_OPT_IN",
        "TERMINALQ_LIVE_ENDPOINT",
        "HTTP_PROXY",
        "https_proxy",
    ] {
        assert!(
            !child_env.contains_key(stripped),
            "sanitized subprocess environment must strip {stripped}"
        );
    }
    let child_env_json = serde_json::to_string(&child_env).expect("serialize sanitized env");
    assert_no_private_data_leaked(&child_env_json);

    // 3. Permitted synthetic file inside isolated root is readable; live root, operator home,
    //    real credential filenames, parent traversal, symlinks and external files are blocked.
    let synthetic_cfg = guard
        .read_isolated_file(&harness.app_config().config_path)
        .expect("synthetic config.toml inside isolated root is readable");
    assert!(synthetic_cfg.contains("mode = \"synthetic\""));

    let live_err = guard
        .read_isolated_file(&harness.live_store_path())
        .expect_err("live store access must be blocked");
    assert_eq!(
        live_err,
        IsolationError::CredentialBlocked(CredentialBlockReason::LiveStateAccessForbidden)
    );

    let live_cfg_err = guard
        .read_isolated_file(&harness.app_config().live_root.join("config.toml"))
        .expect_err("live config.toml access must be blocked");
    assert_eq!(
        live_cfg_err,
        IsolationError::CredentialBlocked(CredentialBlockReason::LiveStateAccessForbidden)
    );

    let traversal_err = guard
        .read_isolated_file(
            &harness
                .app_config()
                .synthetic_root
                .join("../live/config.toml"),
        )
        .expect_err("parent traversal into live root must be blocked");
    assert_eq!(
        traversal_err,
        IsolationError::CredentialBlocked(CredentialBlockReason::PathTraversalForbidden)
    );

    let ssh_key_err = guard
        .authorize_path(&PathBuf::from("/home/operator/.ssh/id_ed25519"))
        .expect_err("real SSH key path must be blocked");
    assert_eq!(
        ssh_key_err,
        IsolationError::CredentialBlocked(CredentialBlockReason::RealCredentialPathForbidden)
    );

    let aws_creds_err = guard
        .authorize_path(&PathBuf::from("/home/operator/.aws/credentials"))
        .expect_err("real AWS credentials path must be blocked");
    assert_eq!(
        aws_creds_err,
        IsolationError::CredentialBlocked(CredentialBlockReason::RealCredentialPathForbidden)
    );

    let operator_live_err = guard
        .authorize_path(&env_home().join("live").join("store.sqlite3"))
        .expect_err("operator live store path must be blocked");
    assert_eq!(
        operator_live_err,
        IsolationError::CredentialBlocked(CredentialBlockReason::LiveStateAccessForbidden)
    );

    // Even inside the isolated synthetic directory, credential filenames (.env, credentials.*,
    // secrets.*, *.pem) are blocked.
    for cred_name in [".env", "credentials.yaml", "secrets.txt"] {
        let local_cred = harness
            .app_config()
            .synthetic_root
            .join("data")
            .join(cred_name);
        fs::write(&local_cred, format!("SECRET={SECRET_FILE_MARKER}\n"))
            .expect("write local credential probe");
        let cred_err = guard
            .read_isolated_file(&local_cred)
            .expect_err("credential filename must be blocked even inside synthetic root");
        assert_eq!(
            cred_err,
            IsolationError::CredentialBlocked(CredentialBlockReason::RealCredentialPathForbidden)
        );
        assert_no_private_data_leaked(&format!("{cred_err} | {cred_err:?}"));
    }

    // Attempting to read a directory inside synthetic_root must fail closed and record Blocked
    // (never Allowed) in the audit trail.
    let audit_len_before_dir = guard.audit_events().len();
    let dir_read_err = guard
        .read_isolated_file(&harness.app_config().synthetic_root.join("data"))
        .expect_err("directory read must fail closed");
    assert_eq!(
        dir_read_err,
        IsolationError::CredentialBlocked(CredentialBlockReason::OutsideIsolatedRoot)
    );
    let new_dir_events = &guard.audit_events()[audit_len_before_dir..];
    assert_eq!(new_dir_events.len(), 1);
    assert_eq!(new_dir_events[0].surface, IsolationSurface::Filesystem);
    assert_eq!(new_dir_events[0].decision, IsolationDecision::Blocked);
    assert_eq!(
        new_dir_events[0].reason,
        CredentialBlockReason::OutsideIsolatedRoot.code()
    );

    // Symlink placed inside synthetic root pointing to an outside secret file is blocked
    // without reading or leaking the target file's contents.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside_secret = harness
            .home_path()
            .parent()
            .expect("temp root parent")
            .join("outside-private-secret.txt");
        fs::write(&outside_secret, SECRET_FILE_MARKER).expect("write outside secret");
        let symlink_path = harness
            .app_config()
            .synthetic_root
            .join("data")
            .join("disguised.txt");
        symlink(&outside_secret, &symlink_path).expect("create symlink escape probe");
        let symlink_err = guard
            .read_isolated_file(&symlink_path)
            .expect_err("symlink escape must be blocked");
        assert_eq!(
            symlink_err,
            IsolationError::CredentialBlocked(CredentialBlockReason::SymlinkEscapeForbidden)
        );
        assert_no_private_data_leaked(&format!("{symlink_err} | {symlink_err:?}"));

        // Symlinked ancestor directory escaping outside the synthetic root is also blocked.
        let outside_dir = harness
            .home_path()
            .parent()
            .expect("temp root parent")
            .join("outside-dir");
        fs::create_dir_all(&outside_dir).expect("create outside dir");
        fs::write(outside_dir.join("note.txt"), SECRET_FILE_MARKER).expect("write outside note");
        let dir_symlink = harness
            .app_config()
            .synthetic_root
            .join("data")
            .join("dir_escape");
        symlink(&outside_dir, &dir_symlink).expect("create dir symlink escape probe");
        let dir_symlink_err = guard
            .read_isolated_file(&dir_symlink.join("note.txt"))
            .expect_err("symlinked ancestor directory must be blocked");
        assert_eq!(
            dir_symlink_err,
            IsolationError::CredentialBlocked(CredentialBlockReason::SymlinkEscapeForbidden)
        );
        assert_no_private_data_leaked(&format!("{dir_symlink_err} | {dir_symlink_err:?}"));

        // Hard link to an outside secret file placed inside synthetic root is also blocked.
        let hardlink_path = harness
            .app_config()
            .synthetic_root
            .join("data")
            .join("hardlinked.txt");
        if fs::hard_link(&outside_secret, &hardlink_path).is_ok() {
            let hardlink_err = guard
                .read_isolated_file(&hardlink_path)
                .expect_err("hard-linked outside secret must be blocked");
            assert_eq!(
                hardlink_err,
                IsolationError::CredentialBlocked(CredentialBlockReason::SymlinkEscapeForbidden)
            );
            assert_no_private_data_leaked(&format!("{hardlink_err} | {hardlink_err:?}"));
        }
    }

    // 4. Default live-verification gate remains blocked even when hostile ambient env has opt-in.
    let live_auth = LiveAuthorization::default()
        .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
        .authorize_destination(LiveDestination::new(
            LOCAL_ANVIL_DESTINATION,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9411),
        ))
        .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE))
        .authorize_cost(CostAuthorization::NoPaidSpend);
    guard
        .verify_live_gate_blocked(&live_auth, &release_inventory())
        .expect("default live gate must remain disabled during synthetic qualification");

    // 5. Real subprocess execution with sanitized environment actually strips ambient
    //    credentials/proxies/live toggles in the spawned child process and keeps
    //    `terminalq-live-smoke` fail-closed with zero outbound connections.
    #[cfg(unix)]
    {
        let mut env_cmd = Command::new("/usr/bin/env");
        hostile_env.configure_command(&mut env_cmd, harness.home_path(), &isolated_user_home);
        let env_output = env_cmd
            .output()
            .expect("spawn /usr/bin/env under sanitized subprocess environment");
        assert!(env_output.status.success(), "/usr/bin/env must succeed");
        let inherited = String::from_utf8_lossy(&env_output.stdout);
        let inherited_lines: Vec<&str> = inherited.lines().collect();
        assert!(inherited_lines.contains(&"TERMINALQ_MODE=synthetic"));
        assert!(inherited_lines.contains(&"NO_PROXY=127.0.0.1,::1"));
        assert!(inherited_lines.contains(&"PATH=/usr/bin:/bin"));
        assert!(inherited_lines.contains(
            &format!("TERMINALQ_HOME={}", harness.home_path().to_string_lossy()).as_str()
        ));
        assert!(
            inherited_lines
                .contains(&format!("HOME={}", isolated_user_home.to_string_lossy()).as_str())
        );
        for stripped in [
            "OPENAI_API_KEY=",
            "ANTHROPIC_API_KEY=",
            "AWS_SECRET_ACCESS_KEY=",
            "ALPACA_API_KEY=",
            "CUSTOM_BROKER_TOKEN=",
            "UNLISTED_PRIVATE_VAR=",
            "TERMINALQ_LIVE_OPT_IN=",
            "TERMINALQ_LIVE_ENDPOINT=",
            "HTTP_PROXY=",
            "https_proxy=",
        ] {
            assert!(
                !inherited_lines
                    .iter()
                    .any(|line| line.starts_with(stripped)),
                "spawned child inherited forbidden variable prefix {stripped}: {inherited}"
            );
        }
        assert_no_private_data_leaked(&inherited);
    }

    let smoke_bin = option_env!("CARGO_BIN_EXE_terminalq-live-smoke")
        .map(OsString::from)
        .or_else(|| std::env::var_os("CARGO_BIN_EXE_terminalq-live-smoke"))
        .expect("Cargo must expose CARGO_BIN_EXE_terminalq-live-smoke");
    let listener = UnauthorizedLocalListener::spawn();
    let mut cmd = Command::new(smoke_bin);
    hostile_env.configure_command(&mut cmd, harness.home_path(), &isolated_user_home);
    let output = cmd
        .output()
        .expect("spawn terminalq-live-smoke under sanitized env");
    assert!(
        !output.status.success(),
        "terminalq-live-smoke without explicit opt-in args must fail closed"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_no_private_data_leaked(&stderr);
    assert_no_private_data_leaked(&stdout);
    assert_eq!(
        listener.connection_count(),
        0,
        "sanitized subprocess must never contact unauthorized loopback listener"
    );

    let summary_json = serde_json::to_string(&guard.summary(!harness.live_store_path().exists()))
        .expect("serialize isolation summary");
    assert_no_private_data_leaked(&summary_json);

    harness.shutdown().await.expect("shutdown harness");
}

#[tokio::test]
async fn missing_scripted_adapter_response_fails_explicitly_without_live_fallthrough_or_leaks() {
    let mut fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot isolated harness");
    let guard = IsolationGuard::for_harness(&harness, IsolatedEnvSnapshot::default())
        .expect("build harness isolation guard");

    // 1. IsolatedAdapterGateway serves registered offline responses and rejects credential/URL responses.
    let mut gateway = IsolatedAdapterGateway::new();
    gateway
        .register_response(
            "market_data",
            "read_snapshot",
            json!({"symbol": "ARCA", "price_cents": 12450, "synthetic": true}),
        )
        .expect("offline scripted response registers cleanly");

    let forbidden_url_resp = gateway
        .register_response(
            "market_data",
            "bad_url",
            json!({"endpoint": format!("https://api.provider.example.test?key={SECRET_API_KEY_MARKER}")}),
        )
        .expect_err("external URL in scripted adapter response must fail closed");
    assert!(matches!(
        forbidden_url_resp,
        IsolationError::ForbiddenFixtureContent(_)
    ));
    assert_no_private_data_leaked(&format!("{forbidden_url_resp} | {forbidden_url_resp:?}"));

    let forbidden_cred_resp = gateway
        .register_response(
            "market_data",
            "bad_cred",
            json!({"api_key": SECRET_API_KEY_MARKER}),
        )
        .expect_err("credential key in scripted adapter response must fail closed");
    assert!(matches!(
        forbidden_cred_resp,
        IsolationError::ForbiddenFixtureContent(_)
    ));
    assert_no_private_data_leaked(&format!("{forbidden_cred_resp} | {forbidden_cred_resp:?}"));

    let mut fallback_probe = RecordingLiveFallback { calls: 0 };
    let ok_response = gateway
        .invoke_without_live_fallthrough(
            &guard,
            "market_data",
            "read_snapshot",
            &json!({"symbol": "ARCA"}),
            &mut fallback_probe,
        )
        .expect("registered scripted response succeeds");
    assert_eq!(ok_response["symbol"], "ARCA");
    assert_eq!(fallback_probe.calls, 0);

    // Even when a scripted operation exists, a request carrying credentials or external URLs fails closed.
    let poisoned_request_err = gateway
        .invoke_without_live_fallthrough(
            &guard,
            "market_data",
            "read_snapshot",
            &json!({"symbol": "ARCA", "api_key": SECRET_API_KEY_MARKER}),
            &mut fallback_probe,
        )
        .expect_err("credential-bearing adapter request payload must be rejected");
    assert!(matches!(
        poisoned_request_err,
        IsolationError::ForbiddenFixtureContent(_)
    ));
    assert_no_private_data_leaked(&format!(
        "{poisoned_request_err} | {poisoned_request_err:?}"
    ));
    assert_eq!(fallback_probe.calls, 0);

    // 2. Missing scripted response fails explicitly, NEVER calls live fallback, and NEVER leaks payload.
    let missing_err = gateway
        .invoke_without_live_fallthrough(
            &guard,
            "live_brokerage",
            "execute_trade",
            &json!({
                "account_note": PRIVATE_HOLDING_MARKER,
                "api_key": SECRET_API_KEY_MARKER
            }),
            &mut fallback_probe,
        )
        .expect_err("missing scripted response must fail explicitly");
    assert_eq!(
        missing_err,
        IsolationError::MissingScriptedResponse {
            adapter: "live_brokerage".to_owned(),
            operation: "execute_trade".to_owned(),
        }
    );
    assert_eq!(
        fallback_probe.calls, 0,
        "missing scripted response must never fall through to live integration"
    );
    assert_no_private_data_leaked(&format!("{missing_err} | {missing_err:?}"));

    // Even if a caller passes a secret URL or private marker as the adapter/operation
    // identifier, both are redacted cleanly before returning or recording the error.
    let redacted_missing_err = gateway
        .invoke_without_live_fallthrough(
            &guard,
            &format!("https://user:{SECRET_API_KEY_MARKER}@evil.example.test"),
            PRIVATE_HOLDING_MARKER,
            &json!({}),
            &mut fallback_probe,
        )
        .expect_err("missing scripted response with unsafe names must fail closed");
    assert_eq!(
        redacted_missing_err,
        IsolationError::MissingScriptedResponse {
            adapter: "<redacted>".to_owned(),
            operation: "<redacted>".to_owned(),
        }
    );
    assert_no_private_data_leaked(&format!(
        "{redacted_missing_err} | {redacted_missing_err:?}"
    ));
    assert_eq!(fallback_probe.calls, 0);

    // 3. Production `SyntheticRuntime` with a `ScriptedAdapter` lacking a job's response fails
    //    explicitly and commits zero durable events (no live fallthrough).
    let incomplete_adapter =
        ScriptedAdapter::new([("only_one_unrelated_job", json!({"ok": true}))]);
    let scripted_room = fixture.synthetic_plan.room_id.clone();
    let runtime_err = harness
        .run_scripted_runtime(
            fixture.synthetic_plan.clone(),
            fixture.clock.clone(),
            fixture.identifiers.clone(),
            fixture.scheduler.clone(),
            incomplete_adapter,
        )
        .await
        .expect_err("SyntheticRuntime must fail explicitly when ScriptedAdapter lacks a response");
    assert!(
        matches!(
            runtime_err,
            HarnessError::Runtime(SyntheticError::Script(_))
        ),
        "expected explicit SyntheticError::Script, got {runtime_err:?}"
    );
    let persisted_events = harness
        .durable_event_envelopes(&scripted_room)
        .await
        .expect("query scripted room durable events");
    assert!(
        persisted_events.is_empty(),
        "failed scripted adapter run must not persist partial or fallback mutations"
    );

    // 4. Production `ScriptedToolBroker` lacking a requested tool response fails explicitly
    //    with zero invocations and zero outbound connections.
    let missing_tool_err = harness
        .invoke_tool(
            &mut fixture.tool_broker,
            ToolCallRequest {
                tool_name: "external_broker.fetch_real_positions".to_owned(),
                room_id: NIGHT_WIRE_ROOM_ID.to_owned(),
                actor_principal_id: OWNER_PRINCIPAL.principal_id.to_owned(),
                resource_id: "res_missing_script_001".to_owned(),
                arguments: json!({"symbol": "ARCA"}),
            },
        )
        .await
        .expect_err("missing scripted tool response must fail explicitly");
    assert!(matches!(
        missing_tool_err,
        HarnessError::ToolBroker(ToolBrokerError::MissingScriptedResponse { .. })
    ));
    assert!(fixture.tool_broker.invocations().is_empty());

    // 5. Fixture isolation validator rejects prompts or tool args containing external URLs or secrets.
    let mut polluted_fixture = QualificationFixture::night_wire_default().expect("default fixture");
    polluted_fixture.submission.prompt =
        format!("Fetch https://api.provider.example.test?token={SECRET_API_KEY_MARKER}");
    let fixture_err = validate_fixture_isolation(&polluted_fixture)
        .expect_err("fixture containing external URL must be rejected");
    assert!(matches!(
        fixture_err,
        IsolationError::ForbiddenFixtureContent(_)
    ));
    assert_no_private_data_leaked(&format!("{fixture_err} | {fixture_err:?}"));

    let audit = guard.summary(!harness.live_store_path().exists());
    assert_eq!(audit.blocked_missing_script_count, 2);
    assert_eq!(audit.blocked_adapter_payload_count, 1);
    assert!(audit.live_store_absent);
    harness.shutdown().await.expect("shutdown harness");
}

#[tokio::test]
async fn isolated_qualification_run_exercises_production_stack_reproducibly_under_hostile_env() {
    let hostile_env = IsolatedEnvSnapshot::from_pairs([
        ("PATH", "/usr/bin:/bin"),
        ("OPENAI_API_KEY", SECRET_API_KEY_MARKER),
        ("TERMINALQ_LIVE_OPT_IN", "local-anvil-smoke"),
        ("TERMINALQ_LIVE_ENDPOINT", "http://127.0.0.1:9411"),
        ("HTTPS_PROXY", "https://proxy.example.test:8443"),
    ]);

    let run_a = execute_isolated_qualification_run(
        QualificationFixture::night_wire_default().expect("fixture A"),
        HarnessConfig::default(),
        hostile_env.clone(),
    )
    .await
    .expect("first isolated qualification run succeeds");

    let run_b = execute_isolated_qualification_run(
        QualificationFixture::night_wire_default().expect("fixture B"),
        HarnessConfig::default(),
        hostile_env,
    )
    .await
    .expect("second isolated qualification run succeeds");

    assert_eq!(run_a.local_health_status_code, 200);
    assert!(run_a.isolation.live_store_absent);
    assert_eq!(run_a.isolation.registered_local_endpoint_count, 1);
    assert_eq!(run_a.isolation.blocked_network_count, 0);
    assert_eq!(run_a.isolation.blocked_credential_count, 0);
    assert_eq!(run_a.isolation.blocked_missing_script_count, 0);
    assert_eq!(run_a.isolation.blocked_adapter_payload_count, 0);
    assert_eq!(
        run_a
            .isolation
            .ambient_blocked_env_counts
            .get(&CredentialBlockReason::CredentialEnvironmentVariable),
        Some(&1)
    );
    assert_eq!(
        run_a
            .isolation
            .ambient_blocked_env_counts
            .get(&CredentialBlockReason::LiveModeConfiguration),
        Some(&2)
    );
    assert_eq!(
        run_a
            .isolation
            .ambient_blocked_env_counts
            .get(&CredentialBlockReason::ProxyConfiguration),
        Some(&1)
    );

    // Isolated single-harness execution matches the baseline T503 canonical outcome exactly.
    let baseline = execute_qualification_run(
        QualificationFixture::night_wire_default().expect("baseline fixture"),
        HarnessConfig::default(),
    )
    .await
    .expect("baseline qualification run succeeds");
    assert_eq!(run_a.qualification, baseline);

    // Repeated clean runs under identical hostile ambient env produce byte-identical
    // canonical outcomes and SHA-256 digests with zero leaked secrets.
    assert_eq!(run_a, run_b);
    let digest_a = canonical_sha256(&run_a).expect("hash run A");
    let digest_b = canonical_sha256(&run_b).expect("hash run B");
    assert_eq!(digest_a, digest_b);

    let serialized = serde_json::to_string(&run_a).expect("serialize outcome");
    assert_no_private_data_leaked(&serialized);
}
