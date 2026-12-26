#![forbid(unsafe_code)]

use axum::Router;
use axum::body::Body;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use terminalq_api::auth::AuthState;
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::errors::{
    PROBLEM_MEDIA_TYPE, PROBLEM_SAFE_TYPE_UNAUTHORIZED, PROBLEM_SAFE_TYPE_VALIDATION,
};
use terminalq_api::health::{APPLICATION_VERSION, LiveDependencies, instance_identity};
use terminalq_api::live_portfolio::{MAX_PORTFOLIO_IMPORT_BODY_BYTES, PORTFOLIO_IMPORTS_PATH};
use terminalq_api::server::{
    initialize_services_with_preferences, router_with_auth, router_with_auth_and_services,
};
use terminalq_domain::DOMAIN_MODEL_VERSION;
use terminalq_runtime::submission::ProgressSchedule;
use terminalq_store::STORE_SCHEMA_VERSION;
use terminalq_store::preferences::PreferenceStore;
use tower::ServiceExt;

const LOOPBACK_HOST: &str = "127.0.0.1:7313";
const LOOPBACK_ORIGIN: &str = "http://127.0.0.1:7313";
const HEALTH_EXAMPLE_JSON: &str = include_str!("../../../contracts/examples/health.json");
const MODE_STATUS_EXAMPLE_JSON: &str = include_str!("../../../contracts/examples/mode-status.json");

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct ScratchHome {
    root: PathBuf,
}

impl ScratchHome {
    fn new(label: &str) -> Self {
        let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tq-health-contract-{label}-{}-{n}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("create scratch root");
        Self { root }
    }

    fn seeded_config(&self, mode: Mode) -> AppConfig {
        let config = AppConfig::new(&self.root, mode);
        #[cfg(unix)]
        let set_dir_mode = |path: &std::path::Path| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                .expect("dir 0700");
        };
        #[cfg(not(unix))]
        let set_dir_mode = |_: &std::path::Path| {};
        #[cfg(unix)]
        let set_file_mode = |path: &std::path::Path| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .expect("file 0600");
        };
        #[cfg(not(unix))]
        let set_file_mode = |_: &std::path::Path| {};

        set_dir_mode(&config.home);
        for root in [&config.synthetic_root, &config.live_root] {
            std::fs::create_dir_all(root).expect("mode root");
            set_dir_mode(root);
            for leaf in ["data", "cache", "runtime"] {
                let leaf_path = root.join(leaf);
                std::fs::create_dir_all(&leaf_path).expect("managed leaf");
                set_dir_mode(&leaf_path);
            }
        }
        let synthetic_cfg = config.synthetic_root.join("config.toml");
        std::fs::write(&synthetic_cfg, "mode = \"synthetic\"\n").expect("synthetic config");
        set_file_mode(&synthetic_cfg);
        let live_cfg = config.live_root.join("config.toml");
        std::fs::write(&live_cfg, "mode = \"live\"\n").expect("live config");
        set_file_mode(&live_cfg);
        let env_marker = config.home.join("environment.json");
        std::fs::write(&env_marker, "{}\n").expect("environment marker");
        set_file_mode(&env_marker);
        config
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn assert_security_headers(headers: &HeaderMap, context: &str) {
    assert_eq!(
        headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "{context}: expected Cache-Control: no-store"
    );
    assert_eq!(
        headers
            .get(X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff"),
        "{context}: expected X-Content-Type-Options: nosniff"
    );
}

fn is_canonical_utc_timestamp(value: &str) -> bool {
    value.ends_with('Z') && chrono::DateTime::parse_from_rfc3339(value).is_ok()
}

fn assert_strict_openapi_health(body: &Value, context: &str) {
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("{context}: Health must be a JSON object"));
    let required: BTreeSet<&str> = [
        "status",
        "mode",
        "app_version",
        "schema_version",
        "startup_stage",
        "synthetic",
        "live_configured",
        "remediation",
        "generated_at",
    ]
    .into_iter()
    .collect();
    let optional: BTreeSet<&str> = [
        "live_providers",
        "instance_id",
        "domain_model_version",
        "store_configured",
        "synthetic_isolated",
    ]
    .into_iter()
    .collect();
    let allowed: BTreeSet<&str> = required.union(&optional).copied().collect();
    let actual: BTreeSet<&str> = object.keys().map(String::as_str).collect();
    let missing: Vec<&str> = required.difference(&actual).copied().collect();
    let extras: Vec<&str> = actual.difference(&allowed).copied().collect();
    assert!(
        missing.is_empty() && extras.is_empty(),
        "{context}: Health keys violated additionalProperties:false (missing={missing:?}, extras={extras:?})"
    );

    let status = body["status"]
        .as_str()
        .unwrap_or_else(|| panic!("{context}: status must be string"));
    assert!(
        matches!(status, "ok" | "degraded" | "unconfigured"),
        "{context}: status must be ok|degraded|unconfigured, got {status:?}"
    );
    let mode = body["mode"]
        .as_str()
        .unwrap_or_else(|| panic!("{context}: mode must be string"));
    assert!(
        matches!(mode, "synthetic" | "live"),
        "{context}: invalid mode {mode:?}"
    );
    assert!(
        body["app_version"].as_str().is_some_and(|v| !v.is_empty()),
        "{context}: app_version must be non-empty string"
    );
    assert!(
        body["schema_version"].as_u64().is_some(),
        "{context}: schema_version must be integer >= 0"
    );
    let stage = body["startup_stage"]
        .as_str()
        .unwrap_or_else(|| panic!("{context}: startup_stage must be string"));
    assert!(
        matches!(
            stage,
            "initializing" | "migrating" | "ready" | "degraded" | "failed"
        ),
        "{context}: invalid startup_stage {stage:?}"
    );
    assert!(
        body["synthetic"].is_boolean(),
        "{context}: synthetic must be boolean"
    );
    assert!(
        body["live_configured"].is_boolean(),
        "{context}: live_configured must be boolean"
    );
    let remediation = body["remediation"]
        .as_array()
        .unwrap_or_else(|| panic!("{context}: remediation must be array of strings"));
    assert!(
        remediation.iter().all(Value::is_string),
        "{context}: remediation items must be strings"
    );
    let generated_at = body["generated_at"]
        .as_str()
        .unwrap_or_else(|| panic!("{context}: generated_at must be string"));
    assert!(
        is_canonical_utc_timestamp(generated_at),
        "{context}: generated_at must be canonical RFC 3339 UTC timestamp, got {generated_at:?}"
    );
    if let Some(instance_id) = object.get("instance_id") {
        let text = instance_id
            .as_str()
            .unwrap_or_else(|| panic!("{context}: instance_id must be string"));
        assert!(!text.is_empty() && text.len() <= 120);
    }
    if let Some(domain_ver) = object.get("domain_model_version") {
        let text = domain_ver
            .as_str()
            .unwrap_or_else(|| panic!("{context}: domain_model_version must be string"));
        assert!(!text.is_empty() && text.len() <= 32);
    }
    if let Some(store_configured) = object.get("store_configured") {
        assert!(store_configured.is_boolean());
    }
    if let Some(synthetic_isolated) = object.get("synthetic_isolated") {
        assert!(synthetic_isolated.is_boolean());
    }
    if let Some(live_providers) = object.get("live_providers") {
        assert!(live_providers.is_array());
    }
}

fn assert_strict_openapi_mode_status(body: &Value, expected_mode: &str, expected_synthetic: bool) {
    let object = body.as_object().expect("ModeStatus must be object");
    let actual: BTreeSet<&str> = object.keys().map(String::as_str).collect();
    let expected: BTreeSet<&str> = ["mode", "synthetic"].into_iter().collect();
    assert_eq!(
        actual, expected,
        "ModeStatus violated additionalProperties:false"
    );
    assert_eq!(body["mode"].as_str(), Some(expected_mode));
    assert_eq!(body["synthetic"].as_bool(), Some(expected_synthetic));
}

async fn send(
    router: &Router,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    body: Option<String>,
    extra_headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(path)
        .header(HOST, LOOPBACK_HOST);
    if !matches!(method, Method::GET | Method::HEAD) {
        builder = builder.header(ORIGIN, LOOPBACK_ORIGIN);
    }
    if let Some(cookie) = cookie {
        builder = builder.header(COOKIE, cookie);
    }
    if body.is_some() {
        builder = builder.header(CONTENT_TYPE, "application/json");
    }
    for (name, value) in extra_headers {
        builder = builder.header(*name, *value);
    }
    let req = builder
        .body(match body {
            Some(text) => Body::from(text),
            None => Body::empty(),
        })
        .expect("build request");
    let resp = router.clone().oneshot(req).await.expect("dispatch request");
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect response body")
        .to_bytes()
        .to_vec();
    (status, headers, bytes)
}

async fn bootstrap_cookie(router: &Router, secret: &str) -> String {
    let (status, headers, bytes) = send(
        router,
        Method::POST,
        "/api/v1/session/bootstrap",
        None,
        Some(json!({ "secret": secret }).to_string()),
        &[],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bootstrap failed: {}",
        String::from_utf8_lossy(&bytes)
    );
    assert_security_headers(&headers, "POST /api/v1/session/bootstrap");
    headers
        .get(SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.split(';').next())
        .expect("tq_session cookie")
        .to_owned()
}

#[test]
fn golden_health_and_mode_status_examples_satisfy_strict_validators() {
    let health_example: Value =
        serde_json::from_str(HEALTH_EXAMPLE_JSON).expect("parse health.json");
    assert_strict_openapi_health(&health_example, "contracts/examples/health.json");
    assert_eq!(
        health_example["schema_version"].as_u64(),
        Some(u64::from(STORE_SCHEMA_VERSION))
    );

    let mode_example: Value =
        serde_json::from_str(MODE_STATUS_EXAMPLE_JSON).expect("parse mode-status.json");
    assert_strict_openapi_mode_status(&mode_example, "synthetic", true);
}

#[tokio::test]
async fn live_health_diagnostics_and_mode_conform_strictly_to_openapi_in_synthetic_and_live_modes()
{
    // 1. Synthetic mode: unauthenticated /health + authenticated /diagnostics & /mode.
    let home = ScratchHome::new("synthetic-conformance");
    let config = home.seeded_config(Mode::Synthetic);
    let expected_instance_id = instance_identity(&config);
    let pool = terminalq_store::startup::open_local(&config.store_path(), true)
        .await
        .expect("open synthetic store");
    let preferences = PreferenceStore::new(pool);
    let prepared = initialize_services_with_preferences(&config, preferences)
        .await
        .expect("init services");
    let services = prepared
        .start_dispatcher()
        .with_progress_schedule(ProgressSchedule::ObservationWindow(Duration::ZERO));
    let secret = "t806-synthetic-bootstrap-secret-0123456789";
    let auth = AuthState::from_bootstrap_secret(secret, Mode::Synthetic);
    let router = router_with_auth_and_services(config, LiveDependencies::default(), auth, services);

    // Unauthenticated GET /api/v1/health succeeds and strictly satisfies OpenAPI Health.
    let (status, headers, bytes) =
        send(&router, Method::GET, "/api/v1/health", None, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_security_headers(&headers, "GET /api/v1/health (synthetic)");
    assert_eq!(
        headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    let health: Value = serde_json::from_slice(&bytes).expect("health JSON");
    assert_strict_openapi_health(&health, "GET /api/v1/health (synthetic)");
    assert_eq!(health["status"], "ok");
    assert_eq!(health["mode"], "synthetic");
    assert_eq!(health["app_version"], APPLICATION_VERSION);
    assert_eq!(health["schema_version"], STORE_SCHEMA_VERSION);
    assert_eq!(health["startup_stage"], "ready");
    assert_eq!(health["synthetic"], true);
    assert_eq!(health["live_configured"], false);
    assert_eq!(health["remediation"], json!([]));
    assert_eq!(health["instance_id"], expected_instance_id);
    assert_eq!(
        health["domain_model_version"],
        format!("{DOMAIN_MODEL_VERSION}.0.0")
    );
    assert_eq!(health["store_configured"], true);
    assert_eq!(health["synthetic_isolated"], true);
    assert!(health.get("live_providers").is_none());

    // HTML shell keeps startup_stage == "ready" for status injection (D002).
    let (html_status, html_headers, html_bytes) =
        send(&router, Method::GET, "/", None, None, &[]).await;
    assert_eq!(html_status, StatusCode::OK);
    assert_security_headers(&html_headers, "GET /");
    let html = String::from_utf8(html_bytes).expect("HTML UTF-8");
    assert!(html.contains("data-mode=\"synthetic\""));
    assert!(html.contains("data-status=\"ready\""));

    // Authenticated GET /api/v1/diagnostics and GET /api/v1/mode conform strictly.
    let cookie = bootstrap_cookie(&router, secret).await;
    let (diag_status, diag_headers, diag_bytes) = send(
        &router,
        Method::GET,
        "/api/v1/diagnostics",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(diag_status, StatusCode::OK);
    assert_security_headers(&diag_headers, "GET /api/v1/diagnostics (synthetic)");
    let diag: Value = serde_json::from_slice(&diag_bytes).expect("diagnostics JSON");
    assert_strict_openapi_health(&diag, "GET /api/v1/diagnostics (synthetic)");
    assert_eq!(diag["status"], "ok");
    assert_eq!(diag["mode"], "synthetic");
    assert_eq!(diag["instance_id"], expected_instance_id);

    let (mode_status, mode_headers, mode_bytes) = send(
        &router,
        Method::GET,
        "/api/v1/mode",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(mode_status, StatusCode::OK);
    assert_security_headers(&mode_headers, "GET /api/v1/mode (synthetic)");
    let mode_json: Value = serde_json::from_slice(&mode_bytes).expect("mode JSON");
    assert_strict_openapi_mode_status(&mode_json, "synthetic", true);

    // 2. Live mode unconfigured vs configured.
    let live_home = ScratchHome::new("live-conformance");
    let live_config = live_home.seeded_config(Mode::Live);
    let live_unconf_secret = "t806-live-unconf-secret-0123456789";
    let live_unconf_router = router_with_auth(
        live_config.clone(),
        LiveDependencies::default(),
        AuthState::from_bootstrap_secret(live_unconf_secret, Mode::Live),
    );
    let (status, headers, bytes) = send(
        &live_unconf_router,
        Method::GET,
        "/api/v1/health",
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_security_headers(&headers, "GET /api/v1/health (live unconfigured)");
    let live_unconf_health: Value = serde_json::from_slice(&bytes).expect("live unconf health");
    assert_strict_openapi_health(
        &live_unconf_health,
        "GET /api/v1/health (live unconfigured)",
    );
    assert_eq!(live_unconf_health["status"], "unconfigured");
    assert_eq!(live_unconf_health["mode"], "live");
    assert_eq!(live_unconf_health["synthetic"], false);
    assert_eq!(live_unconf_health["live_configured"], false);
    assert_eq!(live_unconf_health["startup_stage"], "degraded");
    assert!(
        !live_unconf_health["remediation"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(live_unconf_health["live_providers"].is_array());

    let dummy_live = std::net::TcpListener::bind("127.0.0.1:0").expect("dummy live listener");
    let dummy_port = dummy_live.local_addr().expect("dummy addr").port();
    let live_ok_secret = "t806-live-ok-secret-0123456789";
    let live_ok_router = router_with_auth(
        live_config,
        LiveDependencies {
            opt_in: true,
            endpoint: Some(format!("http://127.0.0.1:{dummy_port}/smoke")),
        },
        AuthState::from_bootstrap_secret(live_ok_secret, Mode::Live),
    );
    let (status, headers, bytes) = send(
        &live_ok_router,
        Method::GET,
        "/api/v1/health",
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_security_headers(&headers, "GET /api/v1/health (live configured)");
    let live_ok_health: Value = serde_json::from_slice(&bytes).expect("live ok health");
    assert_strict_openapi_health(&live_ok_health, "GET /api/v1/health (live configured)");
    assert_eq!(live_ok_health["status"], "ok");
    assert_eq!(live_ok_health["mode"], "live");
    assert_eq!(live_ok_health["startup_stage"], "ready");
    assert_eq!(live_ok_health["synthetic"], false);
    assert_eq!(live_ok_health["live_configured"], true);
    assert_eq!(live_ok_health["remediation"], json!([]));
    assert!(live_ok_health["live_providers"].is_array());

    let live_cookie = bootstrap_cookie(&live_ok_router, live_ok_secret).await;
    let (mode_status, mode_headers, mode_bytes) = send(
        &live_ok_router,
        Method::GET,
        "/api/v1/mode",
        Some(&live_cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(mode_status, StatusCode::OK);
    assert_security_headers(&mode_headers, "GET /api/v1/mode (live)");
    let live_mode: Value = serde_json::from_slice(&mode_bytes).expect("live mode JSON");
    assert_strict_openapi_mode_status(&live_mode, "live", false);
}

#[tokio::test]
async fn unauthenticated_diagnostics_and_mode_return_401_unauthorized_problem_and_reject_spoof_headers()
 {
    let home = ScratchHome::new("auth-guards");
    let config = home.seeded_config(Mode::Synthetic);
    let secret = "t806-auth-guards-bootstrap-secret-0123456";
    let auth = AuthState::from_bootstrap_secret(secret, Mode::Synthetic);
    let router = router_with_auth(config, LiveDependencies::default(), auth);

    for path in ["/api/v1/diagnostics", "/api/v1/mode"] {
        let (status, headers, bytes) = send(&router, Method::GET, path, None, None, &[]).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "unauthenticated GET {path} must return 401"
        );
        assert_security_headers(&headers, path);
        assert_eq!(
            headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
            Some(PROBLEM_MEDIA_TYPE)
        );
        let problem: Value = serde_json::from_slice(&bytes).expect("401 ProblemDetails JSON");
        assert_eq!(problem["type"], PROBLEM_SAFE_TYPE_UNAUTHORIZED);
        assert_eq!(problem["status"], 401);
        assert_eq!(problem["code"], "unauthorized");
        assert_eq!(problem["instance"], path);
        assert!(problem.get("errors").is_none());
    }

    // Even with a valid session cookie, client-supplied identity spoofing headers fail closed (403).
    let cookie = bootstrap_cookie(&router, secret).await;
    for path in ["/api/v1/diagnostics", "/api/v1/mode"] {
        let (status, headers, _) = send(
            &router,
            Method::GET,
            path,
            Some(&cookie),
            None,
            &[("x-user-id", "prn_spoofed_attacker")],
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "spoofed identity header on {path} must fail closed with 403"
        );
        assert_security_headers(&headers, path);
    }
}

#[tokio::test]
async fn default_body_limit_and_strict_json_reject_oversized_and_duplicate_key_bodies() {
    let home = ScratchHome::new("body-limits");
    let config = home.seeded_config(Mode::Synthetic);
    let pool = terminalq_store::startup::open_local(&config.store_path(), true)
        .await
        .expect("open synthetic store");
    let preferences = PreferenceStore::new(pool);
    let prepared = initialize_services_with_preferences(&config, preferences)
        .await
        .expect("init services");
    let services = prepared
        .start_dispatcher()
        .with_progress_schedule(ProgressSchedule::ObservationWindow(Duration::ZERO));
    let secret = "t806-body-limits-bootstrap-secret-0123456";
    let auth = AuthState::from_bootstrap_secret(secret, Mode::Synthetic);
    let router = router_with_auth_and_services(config, LiveDependencies::default(), auth, services);

    // 1. Duplicate JSON keys on POST /api/v1/session/bootstrap -> HTTP 400 duplicate_key (never 422).
    let (status, headers, bytes) = send(
        &router,
        Method::POST,
        "/api/v1/session/bootstrap",
        None,
        Some(r#"{"secret":"first","secret":"second"}"#.to_owned()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_security_headers(&headers, "bootstrap duplicate key");
    let problem: Value = serde_json::from_slice(&bytes).expect("problem JSON");
    assert_eq!(problem["type"], PROBLEM_SAFE_TYPE_VALIDATION);
    assert_eq!(problem["errors"][0]["code"], "duplicate_key");

    // 2. Oversized 1 MiB body on POST /api/v1/session/bootstrap -> rejected cleanly (400 payload_too_large).
    let one_mib_body = format!(r#"{{"secret":"{}"}}"#, "a".repeat(1024 * 1024));
    let (status, headers, bytes) = send(
        &router,
        Method::POST,
        "/api/v1/session/bootstrap",
        None,
        Some(one_mib_body),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_security_headers(&headers, "bootstrap 1 MiB body");
    let problem: Value = serde_json::from_slice(&bytes).expect("problem JSON");
    assert_eq!(problem["type"], PROBLEM_SAFE_TYPE_VALIDATION);
    assert_eq!(problem["errors"][0]["code"], "payload_too_large");

    // Bootstrap valid session for authenticated route checks.
    let cookie = bootstrap_cookie(&router, secret).await;

    // 3. Duplicate key and oversized body on PUT /api/v1/preferences, submissions, and mandate.
    for (method, path, dup_body) in [
        (
            Method::PUT,
            "/api/v1/preferences",
            r#"{"last_selected_room_id":null,"last_selected_room_id":"room_night_wire"}"#,
        ),
        (
            Method::POST,
            "/api/v1/rooms/room_night_wire/submissions",
            r#"{"prompt":"a","prompt":"b","idempotency_key":"dup-key:0001"}"#,
        ),
        (
            Method::PATCH,
            "/api/v1/rooms/room_night_wire/mandate",
            r#"{"risk_band":"balanced","risk_band":"growth","idempotency_key":"dup-mandate:0001"}"#,
        ),
    ] {
        let (status, headers, bytes) = send(
            &router,
            method.clone(),
            path,
            Some(&cookie),
            Some(dup_body.to_owned()),
            &[],
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{path} duplicate key must return 400"
        );
        assert_security_headers(&headers, path);
        let problem: Value = serde_json::from_slice(&bytes).expect("problem JSON");
        assert_eq!(
            problem["errors"][0]["code"], "duplicate_key",
            "{path} expected duplicate_key: {problem}"
        );

        let big_body = format!(r#"{{"padding":"{}"}}"#, "x".repeat(70 * 1024));
        let (status, headers, bytes) =
            send(&router, method, path, Some(&cookie), Some(big_body), &[]).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{path} >64 KiB body must return 400"
        );
        assert_security_headers(&headers, path);
        let problem: Value = serde_json::from_slice(&bytes).expect("problem JSON");
        assert_eq!(
            problem["errors"][0]["code"], "payload_too_large",
            "{path} expected payload_too_large: {problem}"
        );
    }

    // 4. Portfolio import route-scoped 512 KiB override accepts >64 KiB (128 KiB) payloads
    //    past DefaultBodyLimit while still rejecting >512 KiB payloads fail-closed.
    let medium_csv = "symbol,quantity,avg_cost\n".to_owned() + &"AAPL,10,150.00\n".repeat(8000);
    assert!(medium_csv.len() > 64 * 1024 && medium_csv.len() < 256 * 1024);
    let medium_import_body = json!({
        "source_format": "csv",
        "account_label": "Taxable Brokerage",
        "as_of": "2026-01-15T14:30:00Z",
        "currency": "USD",
        "holdings_csv": medium_csv,
        "idempotency_key": "t806-csv-override:0001"
    })
    .to_string();
    assert!(
        medium_import_body.len() > 64 * 1024
            && medium_import_body.len() < MAX_PORTFOLIO_IMPORT_BODY_BYTES
    );
    let (status, headers, bytes) = send(
        &router,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(medium_import_body),
        &[],
    )
    .await;
    // In synthetic mode, reaching the handler yields 409 mode_conflict (proving it passed the 512 KiB body limit).
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "128 KiB portfolio import must pass 512 KiB route-scoped limit: {}",
        String::from_utf8_lossy(&bytes)
    );
    assert_security_headers(&headers, "POST /api/v1/portfolio/imports (128 KiB)");

    let oversized_import = format!(
        r#"{{"source_format":"csv","holdings_csv":"{}"}}"#,
        "A".repeat(MAX_PORTFOLIO_IMPORT_BODY_BYTES + 16 * 1024)
    );
    let (status, headers, bytes) = send(
        &router,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(oversized_import),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_security_headers(&headers, "POST /api/v1/portfolio/imports (>512 KiB)");
    let problem: Value = serde_json::from_slice(&bytes).expect("problem JSON");
    assert_eq!(problem["errors"][0]["code"], "payload_too_large");
}
