#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::{
    APPLICATION_VERSION, HealthReport, HealthStartupStage, HealthStatus, LiveDependencies,
    current_utc_timestamp, domain_model_version_label,
};
use terminalq_api::server::{bind, render_runtime_status_banner, router};
use terminalq_store::STORE_SCHEMA_VERSION;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct ScratchHome {
    root: PathBuf,
}

impl ScratchHome {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tq-shell-banner-{label}-{}-{nonce}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create scratch home");
        Self { root }
    }

    fn seeded_config(&self, mode: Mode) -> AppConfig {
        let config = AppConfig::new(&self.root, mode);
        seed_managed_layout(&config);
        config
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn seed_managed_layout(config: &AppConfig) {
    #[cfg(unix)]
    let private_dir = |path: &Path| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).expect("dir mode");
    };
    #[cfg(not(unix))]
    let private_dir = |_: &Path| {};
    #[cfg(unix)]
    let private_file = |path: &Path| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("file mode");
    };
    #[cfg(not(unix))]
    let private_file = |_: &Path| {};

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

async fn http_get(addr: SocketAddr, path: &str) -> String {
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
    String::from_utf8(response).expect("UTF-8 HTTP response")
}

fn response_body(response: &str) -> &str {
    response.split_once("\r\n\r\n").map_or("", |(_, body)| body)
}

fn extract_runtime_status_element(html: &str) -> (&str, &str) {
    let start = html
        .find("id=\"terminalq-runtime-status\"")
        .expect("HTML shell must include #terminalq-runtime-status");
    let open_start = html[..start]
        .rfind('<')
        .expect("opening tag before #terminalq-runtime-status");
    let open_end = html[open_start..]
        .find('>')
        .map(|offset| open_start + offset)
        .expect("closing bracket for #terminalq-runtime-status opening tag");
    let open_tag = &html[open_start..=open_end];
    let tag_name = open_tag
        .trim_start_matches('<')
        .split_whitespace()
        .next()
        .expect("tag name");
    let close_marker = format!("</{tag_name}>");
    let close_end = html[open_end..]
        .find(&close_marker)
        .map(|offset| open_end + offset + close_marker.len())
        .expect("closing tag for #terminalq-runtime-status");
    (open_tag, &html[open_start..close_end])
}

fn has_boolean_hidden_attr(open_tag: &str) -> bool {
    let inner = open_tag
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim_end_matches('/');
    inner
        .split_whitespace()
        .skip(1)
        .any(|token| token == "hidden" || token.starts_with("hidden="))
}

#[tokio::test]
async fn ready_synthetic_shell_hides_runtime_status_banner_and_preserves_metadata() {
    let home = ScratchHome::new("ready-synthetic");
    let config = home.seeded_config(Mode::Synthetic);
    let (listener, addr) = bind(0).await.expect("bind loopback port");
    let app = router(config, LiveDependencies::default());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve router");
    });

    let health = http_get(addr, "/api/v1/health").await;
    assert!(health.starts_with("HTTP/1.1 200"));
    assert!(health.contains("\"status\":\"ok\""));
    assert!(health.contains("\"startup_stage\":\"ready\""));

    let index = http_get(addr, "/").await;
    assert!(index.starts_with("HTTP/1.1 200"));
    let body = response_body(&index);
    let (open_tag, element) = extract_runtime_status_element(body);

    assert!(
        has_boolean_hidden_attr(open_tag),
        "ready synthetic shell must emit hidden attribute on #terminalq-runtime-status: {open_tag}"
    );
    assert!(
        open_tag.contains("style=\"display:none\""),
        "ready synthetic shell must guarantee zero visual layout height against author CSS: {open_tag}"
    );
    assert!(open_tag.contains("id=\"terminalq-runtime-status\""));
    assert!(open_tag.contains("data-mode=\"synthetic\""));
    assert!(open_tag.contains("data-status=\"ready\""));
    assert!(element.contains("Mode: synthetic"));
    assert!(element.contains("Status: ready"));
    assert!(!element.contains("Unconfigured:"));

    server.abort();
}

#[tokio::test]
async fn ready_configured_live_shell_hides_runtime_status_banner_and_preserves_metadata() {
    let home = ScratchHome::new("ready-live");
    let config = home.seeded_config(Mode::Live);
    let dummy_live = std::net::TcpListener::bind("127.0.0.1:0").expect("dummy live listener");
    let live_port = dummy_live.local_addr().expect("dummy live addr").port();
    let live = LiveDependencies {
        opt_in: true,
        endpoint: Some(format!("http://127.0.0.1:{live_port}/smoke")),
    };
    let (listener, addr) = bind(0).await.expect("bind loopback port");
    let app = router(config, live);
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve router");
    });

    let health = http_get(addr, "/api/v1/health").await;
    assert!(health.starts_with("HTTP/1.1 200"));
    assert!(health.contains("\"mode\":\"live\""));
    assert!(health.contains("\"status\":\"ok\""));
    assert!(health.contains("\"startup_stage\":\"ready\""));

    let index = http_get(addr, "/").await;
    assert!(index.starts_with("HTTP/1.1 200"));
    let body = response_body(&index);
    let (open_tag, element) = extract_runtime_status_element(body);

    assert!(
        has_boolean_hidden_attr(open_tag),
        "ready configured live shell must emit hidden attribute: {open_tag}"
    );
    assert!(
        open_tag.contains("style=\"display:none\""),
        "ready configured live shell must guarantee zero layout height: {open_tag}"
    );
    assert!(open_tag.contains("id=\"terminalq-runtime-status\""));
    assert!(open_tag.contains("data-mode=\"live\""));
    assert!(open_tag.contains("data-status=\"ready\""));
    assert!(element.contains("Mode: live"));
    assert!(element.contains("Status: ready"));
    assert!(!element.contains("Unconfigured:"));

    server.abort();
}

#[tokio::test]
async fn unconfigured_live_shell_keeps_runtime_status_banner_visible_and_accessible() {
    let home = ScratchHome::new("unconfigured-live");
    let config = home.seeded_config(Mode::Live);
    let (listener, addr) = bind(0).await.expect("bind loopback port");
    let app = router(config, LiveDependencies::default());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve router");
    });

    let health = http_get(addr, "/api/v1/health").await;
    assert!(health.starts_with("HTTP/1.1 200"));
    assert!(health.contains("\"mode\":\"live\""));
    assert!(health.contains("\"status\":\"unconfigured\""));
    assert!(health.contains("\"startup_stage\":\"degraded\""));

    let index = http_get(addr, "/").await;
    assert!(index.starts_with("HTTP/1.1 200"));
    let body = response_body(&index);
    let (open_tag, element) = extract_runtime_status_element(body);

    assert!(
        !has_boolean_hidden_attr(open_tag),
        "unconfigured live shell must keep #terminalq-runtime-status visible: {open_tag}"
    );
    assert!(
        !open_tag.contains("display:none"),
        "unconfigured live shell must not hide banner with inline style: {open_tag}"
    );
    assert!(open_tag.contains("id=\"terminalq-runtime-status\""));
    assert!(open_tag.contains("data-mode=\"live\""));
    assert!(open_tag.contains("data-status=\"unconfigured\""));
    assert!(open_tag.contains("role=\"status\""));
    assert!(open_tag.contains("aria-live=\"polite\""));
    assert!(element.contains("Mode: live"));
    assert!(element.contains("Status: unconfigured"));
    assert!(element.contains("Unconfigured: Live mode is unconfigured"));

    server.abort();
}

#[tokio::test]
async fn degraded_synthetic_config_drift_shows_banner_and_hides_again_once_ready() {
    let home = ScratchHome::new("degraded-synthetic-recovery");
    let config = home.seeded_config(Mode::Synthetic);
    std::fs::write(&config.config_path, "mode = \"live\"\n").expect("write drifted config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config.config_path, std::fs::Permissions::from_mode(0o600))
            .expect("private config mode");
    }

    let (listener, addr) = bind(0).await.expect("bind loopback port");
    let app = router(config.clone(), LiveDependencies::default());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve router");
    });

    let degraded_index = http_get(addr, "/").await;
    let (degraded_tag, degraded_el) =
        extract_runtime_status_element(response_body(&degraded_index));
    assert!(
        !has_boolean_hidden_attr(degraded_tag),
        "degraded synthetic shell must keep banner visible: {degraded_tag}"
    );
    assert!(!degraded_tag.contains("display:none"));
    assert!(degraded_tag.contains("data-mode=\"synthetic\""));
    assert!(degraded_tag.contains("data-status=\"unconfigured\""));
    assert!(degraded_tag.contains("role=\"status\""));
    assert!(degraded_tag.contains("aria-live=\"polite\""));
    assert!(degraded_el.contains("Configuration drift"));

    std::fs::write(&config.config_path, "mode = \"synthetic\"\n").expect("restore config");
    let recovered_index = http_get(addr, "/").await;
    let (recovered_tag, recovered_el) =
        extract_runtime_status_element(response_body(&recovered_index));
    assert!(
        has_boolean_hidden_attr(recovered_tag),
        "recovered ready shell must hide banner again: {recovered_tag}"
    );
    assert!(recovered_tag.contains("style=\"display:none\""));
    assert!(recovered_tag.contains("data-mode=\"synthetic\""));
    assert!(recovered_tag.contains("data-status=\"ready\""));
    assert!(!recovered_el.contains("Configuration drift"));

    server.abort();
}

#[test]
fn non_ready_and_degraded_startup_stages_remain_visible_with_escaped_remediation() {
    let make_report =
        |status: HealthStatus, startup_stage: HealthStartupStage, remediation: Vec<String>| {
            HealthReport {
                status,
                mode: Mode::Live,
                app_version: APPLICATION_VERSION,
                schema_version: STORE_SCHEMA_VERSION,
                startup_stage,
                synthetic: false,
                live_configured: matches!(status, HealthStatus::Ok),
                remediation,
                generated_at: current_utc_timestamp(),
                instance_id: "0123456789abcdef".to_owned(),
                domain_model_version: domain_model_version_label(),
                store_configured: matches!(status, HealthStatus::Ok),
                synthetic_isolated: true,
            }
        };

    let visible_cases = [
        (
            HealthStatus::Ok,
            HealthStartupStage::Initializing,
            "initializing",
        ),
        (HealthStatus::Ok, HealthStartupStage::Migrating, "migrating"),
        (
            HealthStatus::Degraded,
            HealthStartupStage::Degraded,
            "degraded",
        ),
        (
            HealthStatus::Degraded,
            HealthStartupStage::Failed,
            "degraded",
        ),
        (
            HealthStatus::Degraded,
            HealthStartupStage::Ready,
            "degraded",
        ),
        (
            HealthStatus::Unconfigured,
            HealthStartupStage::Degraded,
            "unconfigured",
        ),
    ];

    for (status, stage, expected_status_attr) in visible_cases {
        let html = render_runtime_status_banner(&make_report(
            status,
            stage,
            vec!["Check <endpoint> & \"credentials\"".to_owned()],
        ));
        let (open_tag, element) = extract_runtime_status_element(&html);
        assert!(
            !has_boolean_hidden_attr(open_tag),
            "status={status:?} stage={stage:?} must stay visible: {open_tag}"
        );
        assert!(!open_tag.contains("display:none"));
        assert!(open_tag.contains("role=\"status\""));
        assert!(open_tag.contains("aria-live=\"polite\""));
        assert!(open_tag.contains(&format!("data-status=\"{expected_status_attr}\"")));
        assert!(element.contains("Check &lt;endpoint&gt; &amp; &quot;credentials&quot;"));
        assert!(!element.contains("<endpoint>"));
    }

    let ready_html = render_runtime_status_banner(&make_report(
        HealthStatus::Ok,
        HealthStartupStage::Ready,
        Vec::new(),
    ));
    let (ready_tag, _) = extract_runtime_status_element(&ready_html);
    assert!(has_boolean_hidden_attr(ready_tag));
    assert!(ready_tag.contains("style=\"display:none\""));
    assert!(ready_tag.contains("data-status=\"ready\""));
}
