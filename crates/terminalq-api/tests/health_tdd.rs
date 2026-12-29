use terminalq_api::auth::AuthState;
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::{HealthReport, HealthStatus, LiveDependencies, diagnostic_lines};
use terminalq_api::server::{bind, router, router_with_auth};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn scratch_home(label: &str) -> std::path::PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("tq-api-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch home");
    path
}

fn seed_managed_layout(config: &AppConfig) {
    #[cfg(unix)]
    let private_dir = |path: &std::path::Path| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).expect("dir mode");
    };
    #[cfg(not(unix))]
    let private_dir = |_: &std::path::Path| {};
    #[cfg(unix)]
    let private_file = |path: &std::path::Path| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("file mode");
    };
    #[cfg(not(unix))]
    let private_file = |_: &std::path::Path| {};
    private_dir(&config.home);
    for root in [&config.synthetic_root, &config.live_root] {
        std::fs::create_dir_all(root).expect("mode root");
        private_dir(root);
        for leaf in ["data", "cache", "runtime"] {
            std::fs::create_dir_all(root.join(leaf)).expect("managed leaf");
            private_dir(&root.join(leaf));
        }
    }
    let synthetic_config = config.synthetic_root.join("config.toml");
    std::fs::write(&synthetic_config, "mode = \"synthetic\"\n").expect("synthetic config");
    private_file(&synthetic_config);
    let live_config = config.live_root.join("config.toml");
    std::fs::write(&live_config, "mode = \"live\"\n").expect("live config");
    private_file(&live_config);
    let marker = config.home.join("environment.json");
    std::fs::write(&marker, "{}\n").expect("environment marker");
    private_file(&marker);
}

#[test]
fn synthetic_is_default_and_modes_have_disjoint_configuration() {
    assert_eq!(Mode::parse("synthetic").unwrap(), Mode::Synthetic);
    assert_eq!(Mode::parse("live").unwrap(), Mode::Live);
    assert!(Mode::parse("unknown").is_err());
    let home = scratch_home("modes");
    let synthetic = AppConfig::new(&home, Mode::Synthetic);
    let live = AppConfig::new(&home, Mode::Live);
    assert_eq!(synthetic.mode, Mode::Synthetic);
    assert_eq!(live.mode, Mode::Live);
    assert_ne!(synthetic.synthetic_root, live.live_root);
    assert_ne!(synthetic.live_root, live.synthetic_root);
    assert_ne!(synthetic.active_root(), live.active_root());
    assert_ne!(synthetic.store_path(), live.store_path());
    assert_ne!(synthetic.cache_dir(), live.cache_dir());
    assert_ne!(synthetic.config_path, live.config_path);
    assert!(synthetic.modes_are_isolated());
    assert!(live.modes_are_isolated());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn health_diagnostics_and_chrome_agree_for_synthetic_and_unconfigured_live() {
    let home = scratch_home("health");
    let synthetic = AppConfig::new(&home, Mode::Synthetic);
    seed_managed_layout(&synthetic);
    std::fs::create_dir_all(&synthetic.synthetic_root).expect("synthetic root");
    std::fs::create_dir_all(&synthetic.live_root).expect("live root");
    std::fs::write(&synthetic.config_path, "mode = \"synthetic\"\n").expect("synthetic config");
    let synthetic_report = HealthReport::for_config(&synthetic, &LiveDependencies::default());
    assert_eq!(synthetic_report.status, HealthStatus::Ok);
    assert_eq!(synthetic_report.mode, Mode::Synthetic);
    assert_eq!(synthetic_report.chrome_mode_label(), "synthetic");
    assert_eq!(
        synthetic_report.schema_version,
        terminalq_store::STORE_SCHEMA_VERSION
    );
    assert!(synthetic_report.synthetic_isolated);
    assert!(synthetic_report.remediation.is_empty());

    let live = AppConfig::new(&home, Mode::Live);
    seed_managed_layout(&live);
    std::fs::create_dir_all(&live.live_root).expect("live root");
    std::fs::create_dir_all(&live.synthetic_root).expect("synthetic root");
    let live_report = HealthReport::for_config(&live, &LiveDependencies::default());
    assert_eq!(live_report.status, HealthStatus::Unconfigured);
    assert_eq!(live_report.mode, Mode::Live);
    assert_eq!(live_report.chrome_mode_label(), "live");
    assert_eq!(
        diagnostic_lines(&live, &LiveDependencies::default())
            .iter()
            .find(|line| line.starts_with("mode:"))
            .map(String::as_str),
        Some("mode: live")
    );
    let remediation = live_report.primary_remediation().expect("live remediation");
    assert!(remediation.contains("Live mode is unconfigured"));
    assert!(!remediation.contains("synthetic store"));
    std::fs::write(&live.config_path, "mode = \"live\"\n").expect("live config");

    let live_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("dummy live endpoint");
    let live_port = live_listener.local_addr().expect("dummy live addr").port();
    let ready_live = HealthReport::for_config(
        &live,
        &LiveDependencies {
            opt_in: true,
            endpoint: Some(format!("http://127.0.0.1:{live_port}/smoke")),
        },
    );
    assert_eq!(ready_live.status, HealthStatus::Ok);
    assert_eq!(ready_live.chrome_mode_label(), "live");
    let unavailable_live = HealthReport::for_config(
        &live,
        &LiveDependencies {
            opt_in: true,
            endpoint: Some("http://192.0.2.1:9/smoke".to_owned()),
        },
    );
    assert_eq!(unavailable_live.status, HealthStatus::Unconfigured);
    assert!(
        unavailable_live
            .primary_remediation()
            .expect("unavailable remediation")
            .contains("Live endpoint is unavailable")
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn local_server_serves_chrome_health_and_diagnostics_with_matching_mode() {
    let home = scratch_home("server");
    let config = AppConfig::new(&home, Mode::Synthetic);
    seed_managed_layout(&config);
    std::fs::create_dir_all(config.active_root()).expect("active root");
    std::fs::create_dir_all(&config.live_root).expect("live root");
    std::fs::write(&config.config_path, "mode = \"synthetic\"\n").expect("config");
    let (listener, addr) = bind(0).await.expect("bind ephemeral loopback port");
    let auth = AuthState::from_bootstrap_secret("health-tdd-bootstrap-secret", Mode::Synthetic);
    let app = router_with_auth(config, LiveDependencies::default(), auth);
    let server_task = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve router");
    });
    let session_cookie = bootstrap_cookie(addr, "health-tdd-bootstrap-secret").await;

    let mut stream = TcpStream::connect(addr).await.expect("connect server");
    let request = "GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read response");
    let text = String::from_utf8_lossy(&response);
    assert!(text.starts_with("HTTP/1.1 200"), "status line: {text}");
    assert!(text.contains("\"status\":\"ok\""));
    assert!(text.contains("\"startup_stage\":\"ready\""));
    assert!(text.contains("\"mode\":\"synthetic\""));
    assert!(text.contains(&format!(
        "\"schema_version\":{}",
        terminalq_store::STORE_SCHEMA_VERSION
    )));
    assert!(
        text.to_ascii_lowercase()
            .contains("cache-control: no-store")
    );
    assert!(
        text.to_ascii_lowercase()
            .contains("x-content-type-options: nosniff")
    );

    let mut stream = TcpStream::connect(addr).await.expect("connect server");
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .await
        .expect("write index request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read index response");
    let text = String::from_utf8_lossy(&response);
    assert!(text.starts_with("HTTP/1.1 200"));
    assert!(text.contains("src=\"/assets/app.js\""));
    assert!(text.contains("terminalq-bootstrap-ready"));
    assert!(text.contains("id=\"terminalq-runtime-status\""));
    assert!(text.contains("data-mode=\"synthetic\""));
    assert!(text.contains("data-status=\"ready\""));
    assert!(text.contains("Mode: synthetic"));
    assert!(text.contains("Status: ready"));
    assert!(!text.contains("Unconfigured:"));
    assert!(!text.contains("Local browser application scaffold."));
    assert!(
        text.to_ascii_lowercase()
            .contains("cache-control: no-store")
    );

    // Unauthenticated diagnostics returns 401; authenticated returns 200 matching health.
    let unauthed_diag = get(addr, "/api/v1/diagnostics").await;
    assert!(
        unauthed_diag.starts_with("HTTP/1.1 401"),
        "expected 401: {unauthed_diag}"
    );
    let text = get_with_cookie(addr, "/api/v1/diagnostics", &session_cookie).await;
    assert!(text.starts_with("HTTP/1.1 200"), "expected 200: {text}");
    assert!(text.contains("\"mode\":\"synthetic\""));
    assert!(text.contains("\"status\":\"ok\""));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = scratch_home("server-outside");
        let outside_config = outside.join("config.toml");
        std::fs::write(&outside_config, "mode = \"synthetic\"\n").expect("outside config");
        let active_config = home.join("synthetic").join("config.toml");
        std::fs::remove_file(&active_config).expect("remove active config");
        symlink(&outside_config, &active_config).expect("symlink active config");
        let mut stream = TcpStream::connect(addr).await.expect("connect server");
        stream
            .write_all(
                b"GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            )
            .await
            .expect("write dynamic health request");
        let mut response = Vec::new();
        stream
            .read_to_end(&mut response)
            .await
            .expect("read dynamic health response");
        let text = String::from_utf8_lossy(&response);
        assert!(text.contains("\"status\":\"unconfigured\""));
        assert!(text.contains("\"store_configured\":false"));
        assert!(text.contains("symlinked or unsafe state paths"));
        let _ = std::fs::remove_dir_all(&outside);
    }

    server_task.abort();
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn configured_live_server_reports_ready_health_matching_chrome() {
    let home = scratch_home("live-server");
    let config = AppConfig::new(&home, Mode::Live);
    seed_managed_layout(&config);
    std::fs::create_dir_all(config.active_root()).expect("live root");
    std::fs::create_dir_all(&config.synthetic_root).expect("synthetic root");
    std::fs::write(&config.config_path, "mode = \"live\"\n").expect("live config");
    let live_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("dummy live endpoint");
    let live_port = live_listener.local_addr().expect("dummy live addr").port();
    let live = LiveDependencies {
        opt_in: true,
        endpoint: Some(format!("http://127.0.0.1:{live_port}/smoke")),
    };
    let report = HealthReport::for_config(&config, &live);
    assert_eq!(report.status, HealthStatus::Ok);
    assert_eq!(report.chrome_mode_label(), "live");
    let (listener, addr) = bind(0).await.expect("bind ephemeral loopback port");
    let app = router(config, live);
    let server_task = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve router");
    });
    let mut stream = TcpStream::connect(addr).await.expect("connect server");
    stream
        .write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .await
        .expect("write request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read response");
    let text = String::from_utf8_lossy(&response);
    assert!(text.contains("\"status\":\"ok\""));
    assert!(text.contains("\"startup_stage\":\"ready\""));
    assert!(text.contains("\"mode\":\"live\""));
    assert!(text.contains("\"store_configured\":true"));
    assert!(
        text.to_ascii_lowercase()
            .contains("cache-control: no-store")
    );
    let chrome = get(addr, "/").await;
    assert!(chrome.contains("data-mode=\"live\""));
    assert!(chrome.contains("data-status=\"ready\""));
    assert!(chrome.contains("Mode: live"));
    assert!(chrome.contains("Status: ready"));
    assert!(!chrome.contains("Unconfigured:"));
    server_task.abort();
    let _ = std::fs::remove_dir_all(&home);
}

async fn get(addr: std::net::SocketAddr, path: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect server");
    let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read response");
    String::from_utf8(response).expect("UTF-8 response")
}

async fn get_with_cookie(addr: std::net::SocketAddr, path: &str, cookie: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect server");
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read response");
    String::from_utf8(response).expect("UTF-8 response")
}

async fn bootstrap_cookie(addr: std::net::SocketAddr, secret: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect server");
    let body = format!("{{\"secret\":\"{secret}\"}}");
    let request = format!(
        "POST /api/v1/session/bootstrap HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write bootstrap request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read bootstrap response");
    let text = String::from_utf8(response).expect("UTF-8 bootstrap response");
    assert!(text.starts_with("HTTP/1.1 200"), "bootstrap failed: {text}");
    text.lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("set-cookie") {
                value.trim().split(';').next().map(str::to_owned)
            } else {
                None
            }
        })
        .expect("Set-Cookie header in bootstrap response")
}

#[tokio::test]
async fn mode_config_drift_is_consistent_across_health_diagnostics_and_chrome() {
    let home = scratch_home("mode-drift");
    let config = AppConfig::new(&home, Mode::Synthetic);
    seed_managed_layout(&config);
    std::fs::write(&config.config_path, "mode = \"live\"\n").expect("drifted config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config.config_path, std::fs::Permissions::from_mode(0o600))
            .expect("private config mode");
    }

    let direct = HealthReport::for_config(&config, &LiveDependencies::default());
    assert_eq!(direct.status, HealthStatus::Unconfigured);
    assert_eq!(direct.mode, Mode::Synthetic);
    assert_eq!(direct.chrome_mode_label(), "synthetic");
    assert!(!direct.store_configured);
    assert!(
        direct
            .primary_remediation()
            .is_some_and(|text| text.contains("Configuration drift"))
    );
    let lines = diagnostic_lines(&config, &LiveDependencies::default());
    assert!(lines.iter().any(|line| line == "mode: synthetic"));
    assert!(lines.iter().any(|line| line == "status: unconfigured"));
    assert!(
        lines
            .iter()
            .any(|line| line.contains("Configuration drift"))
    );

    let (listener, addr) = bind(0).await.expect("bind ephemeral loopback port");
    let auth = AuthState::from_bootstrap_secret("health-drift-bootstrap-secret", Mode::Synthetic);
    let app = router_with_auth(config.clone(), LiveDependencies::default(), auth);
    let server_task = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve router");
    });
    let session_cookie = bootstrap_cookie(addr, "health-drift-bootstrap-secret").await;

    let health = get(addr, "/api/v1/health").await;
    assert!(health.contains("\"mode\":\"synthetic\""));
    assert!(health.contains("\"status\":\"unconfigured\""));
    assert!(health.contains("\"store_configured\":false"));
    assert!(health.contains("Configuration drift"));
    assert!(
        health
            .to_ascii_lowercase()
            .contains("cache-control: no-store")
    );

    let diagnostics = get_with_cookie(addr, "/api/v1/diagnostics", &session_cookie).await;
    assert!(diagnostics.starts_with("HTTP/1.1 200"));
    assert!(diagnostics.contains("\"mode\":\"synthetic\""));
    assert!(diagnostics.contains("\"status\":\"unconfigured\""));
    assert!(diagnostics.contains("Configuration drift"));

    let chrome = get(addr, "/").await;
    assert!(chrome.contains("src=\"/assets/app.js\""));
    assert!(chrome.contains("terminalq-bootstrap-ready"));
    assert!(chrome.contains("data-mode=\"synthetic\""));
    assert!(chrome.contains("data-status=\"unconfigured\""));
    assert!(chrome.contains("Mode: synthetic"));
    assert!(chrome.contains("Status: unconfigured"));
    assert!(chrome.contains("Unconfigured: Configuration drift"));
    assert!(!chrome.contains("Local browser application scaffold."));

    std::fs::write(&config.config_path, "mode = \"synthetic\"\n").expect("restore config");
    let restored = get(addr, "/api/v1/health").await;
    assert!(restored.contains("\"mode\":\"synthetic\""));
    assert!(restored.contains("\"status\":\"ok\""));
    assert!(restored.contains("\"startup_stage\":\"ready\""));
    assert!(restored.contains("\"store_configured\":true"));
    let restored_chrome = get(addr, "/").await;
    assert!(restored_chrome.contains("data-mode=\"synthetic\""));
    assert!(restored_chrome.contains("data-status=\"ready\""));
    assert!(restored_chrome.contains("Status: ready"));
    assert!(!restored_chrome.contains("Unconfigured:"));

    server_task.abort();
    let _ = std::fs::remove_dir_all(&home);
}

async fn get_raw(addr: std::net::SocketAddr, path: &str) -> Vec<u8> {
    let mut stream = TcpStream::connect(addr).await.expect("connect server");
    let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read response");
    response
}

#[tokio::test]
async fn local_server_serves_night_wire_css_and_allowlisted_fonts_only() {
    let home = scratch_home("web-assets");
    let config = AppConfig::new(&home, Mode::Synthetic);
    seed_managed_layout(&config);
    let (listener, addr) = bind(0).await.expect("bind ephemeral loopback port");
    let app = router(config, LiveDependencies::default());
    let server_task = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve router");
    });

    let index = get(addr, "/").await;
    assert!(index.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(index.contains("meta name=\"theme-color\" content=\"#FFFFFF\""));
    assert!(index.contains("href=\"/assets/index.css\""));
    assert!(index.contains("src=\"/assets/app.js\""));

    let javascript = get(addr, "/assets/app.js").await;
    let (_, body) = javascript.split_once("\r\n\r\n").expect("response body");
    let notices = body
        .strip_prefix(include_str!("../assets/web/assets/app.js"))
        .and_then(|text| text.strip_prefix("\n/*!\n"))
        .and_then(|text| text.strip_suffix("\n*/\n"))
        .expect("unchanged application followed by a license comment");
    assert!(
        !notices.contains("*/"),
        "notice must stay inside the comment"
    );
    assert!(notices.contains(include_str!("../../../LICENSE")));
    assert!(notices.contains(include_str!("../assets/web/THIRD_PARTY_NOTICES.txt")));
    assert!(notices.contains(include_str!("../assets/web/fonts/OFL.txt")));

    let css = get(addr, "/assets/index.css").await;
    assert!(css.starts_with("HTTP/1.1 200 OK\r\n"));
    let css_lower = css.to_ascii_lowercase();
    assert!(css_lower.contains("content-type: text/css; charset=utf-8"));
    assert!(css_lower.contains("x-content-type-options: nosniff"));
    assert!(css.contains("--nw-canvas"));
    assert!(css.contains("/fonts/lato-400-latin.woff2"));
    assert!(css.contains("/fonts/lato-700-latin.woff2"));
    assert!(css.contains("/fonts/spectral-400-latin.woff2"));

    for font_name in [
        "lato-400-latin.woff2",
        "lato-700-latin.woff2",
        "archivo-latin.woff2",
        "azeret-mono-latin.woff2",
        "spectral-400-latin.woff2",
        "spectral-500-latin.woff2",
        "spectral-600-latin.woff2",
        "spectral-400-italic-latin.woff2",
        "spectral-500-italic-latin.woff2",
        "spectral-600-italic-latin.woff2",
    ] {
        let raw = get_raw(addr, &format!("/fonts/{font_name}")).await;
        let split = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("HTTP header separator");
        let headers = std::str::from_utf8(&raw[..split]).expect("UTF-8 headers");
        let body = &raw[split + 4..];
        assert!(
            headers.starts_with("HTTP/1.1 200 OK\r\n"),
            "expected 200 for {font_name}, got: {headers}"
        );
        let headers_lower = headers.to_ascii_lowercase();
        assert!(headers_lower.contains("content-type: font/woff2"));
        assert!(headers_lower.contains("x-content-type-options: nosniff"));
        assert!(
            body.starts_with(b"wOF2"),
            "expected wOF2 body for {font_name}"
        );
    }

    for rejected_path in [
        "/fonts/nonexistent.woff2",
        "/fonts/LICENSES.md",
        "/fonts/..%2Findex.html",
    ] {
        let raw = get_raw(addr, rejected_path).await;
        let header_line = std::str::from_utf8(&raw[..raw.len().min(64)]).expect("UTF-8 status");
        assert!(
            header_line.starts_with("HTTP/1.1 404 Not Found\r\n"),
            "expected 404 for {rejected_path}, got: {header_line}"
        );
    }

    server_task.abort();
    let _ = std::fs::remove_dir_all(&home);
}
