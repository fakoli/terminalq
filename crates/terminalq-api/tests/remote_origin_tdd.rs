use axum::body::Body;
use axum::http::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use terminalq_api::auth::{AuthState, REMOTE_BOOTSTRAP_LIFETIME};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::errors::ForbiddenCode;
use terminalq_api::health::LiveDependencies;
use terminalq_api::policy_guard::{
    AllowedOrigin, validate_request_host_and_origin, verify_asset_free_of_auth_tokens,
};
use terminalq_api::server::{initialize_services_with_preferences, router_with_auth_and_services};
use terminalq_store::preferences::PreferenceStore;
use tower::ServiceExt;

const REMOTE_ORIGIN: &str = "https://desk.example.test:7313";
const REMOTE_HOST: &str = "desk.example.test:7313";
const LOOPBACK_HOST: &str = "127.0.0.1:7313";
const EVIL_ORIGIN: &str = "https://evil.example.test";

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn scratch_dir(label: &str) -> PathBuf {
    let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "tq-remote-origin-{label}-{}-{n}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn synthetic_config(root: &std::path::Path) -> AppConfig {
    let config = AppConfig::new(root, Mode::Synthetic);
    std::fs::create_dir_all(config.active_root().join("data")).expect("active data dir");
    std::fs::create_dir_all(config.live_root.join("data")).expect("live data dir");
    config
}

fn headers_with(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        let name =
            axum::http::header::HeaderName::from_bytes(name.as_bytes()).expect("header name");
        let value = HeaderValue::from_str(value).expect("header value");
        map.append(name, value);
    }
    map
}

#[test]
fn allowed_origin_parse_canonicalizes_valid_and_rejects_unsafe_inputs() {
    let with_port = AllowedOrigin::parse("https://Desk.Example.Test:7313").expect("valid origin");
    assert_eq!(with_port.origin(), REMOTE_ORIGIN);
    assert_eq!(with_port.authority(), REMOTE_HOST);

    let default_port =
        AllowedOrigin::parse("https://DESK.EXAMPLE.TEST:443").expect("canonical :443");
    assert_eq!(default_port.origin(), "https://desk.example.test");
    assert_eq!(default_port.authority(), "desk.example.test");

    let bare = AllowedOrigin::parse("https://desk.example.test").expect("valid bare origin");
    assert_eq!(bare, default_port);

    for rejected in [
        "",
        "http://desk.example.test:7313",
        "ws://desk.example.test:7313",
        "file:///tmp/handoff.html",
        "desk.example.test:7313",
        "https://desk.example.test:7313/",
        "https://desk.example.test:7313/path",
        "https://desk.example.test:7313?a=1",
        "https://desk.example.test:7313#frag",
        "https://user:pass@desk.example.test:7313",
        "https://*.example.test:7313",
        "https://desk.example.test:7313\\evil",
        "https://[::1]:7313",
        "https://127.0.0.1:7313",
        "https://100.64.0.10:7313",
        "https://localhost:7313",
        "https://foo.localhost:7313",
        "https://singlelabel:7313",
        "https://desk.example.test.:7313",
        "https://-bad.example.test:7313",
        "https://bad-.example.test:7313",
        "https://desk.example.test:0",
        "https://desk.example.test:07313",
        "https://desk.example.test:65536",
        "https://desk.example.test:abc",
        "https://desk.example.test:7313 ",
        " https://desk.example.test:7313",
        "https://desk.example.test:7313\r\n",
    ] {
        assert!(
            AllowedOrigin::parse(rejected).is_err(),
            "expected rejection for {rejected:?}"
        );
    }
}

#[test]
fn host_and_origin_validation_enforces_opt_in_allowed_origin() {
    let allowed = AllowedOrigin::parse(REMOTE_ORIGIN).expect("valid allowed origin");

    // Disabled (None) rejects remote Host and remote Origin.
    assert_eq!(
        validate_request_host_and_origin(
            &headers_with(&[("host", REMOTE_HOST)]),
            &Method::GET,
            None,
        ),
        Err(ForbiddenCode::ForbiddenHost)
    );
    assert_eq!(
        validate_request_host_and_origin(
            &headers_with(&[("host", LOOPBACK_HOST), ("origin", REMOTE_ORIGIN)]),
            &Method::POST,
            None,
        ),
        Err(ForbiddenCode::ForbiddenOrigin)
    );

    // Proxy-rewritten loopback Host + matching HTTPS Origin succeeds.
    assert!(
        validate_request_host_and_origin(
            &headers_with(&[("host", LOOPBACK_HOST), ("origin", REMOTE_ORIGIN)]),
            &Method::POST,
            Some(&allowed),
        )
        .is_ok()
    );

    // Proxy-preserved remote Host + matching HTTPS Origin succeeds.
    assert!(
        validate_request_host_and_origin(
            &headers_with(&[("host", REMOTE_HOST), ("origin", REMOTE_ORIGIN)]),
            &Method::POST,
            Some(&allowed),
        )
        .is_ok()
    );

    // Loopback Host + matching loopback Origin still succeeds.
    assert!(
        validate_request_host_and_origin(
            &headers_with(&[("host", LOOPBACK_HOST), ("origin", "http://127.0.0.1:7313")]),
            &Method::POST,
            Some(&allowed),
        )
        .is_ok()
    );

    // GET without Origin succeeds for both loopback and allowed remote Host.
    assert!(
        validate_request_host_and_origin(
            &headers_with(&[("host", REMOTE_HOST)]),
            &Method::GET,
            Some(&allowed),
        )
        .is_ok()
    );

    // POST without Origin fails closed.
    assert_eq!(
        validate_request_host_and_origin(
            &headers_with(&[("host", REMOTE_HOST)]),
            &Method::POST,
            Some(&allowed),
        ),
        Err(ForbiddenCode::ForbiddenOrigin)
    );

    // Cross-origin HTTPS fails closed.
    assert_eq!(
        validate_request_host_and_origin(
            &headers_with(&[("host", LOOPBACK_HOST), ("origin", EVIL_ORIGIN)]),
            &Method::POST,
            Some(&allowed),
        ),
        Err(ForbiddenCode::ForbiddenOrigin)
    );

    // HTTP downgrade of the allowed remote origin fails closed.
    assert_eq!(
        validate_request_host_and_origin(
            &headers_with(&[
                ("host", LOOPBACK_HOST),
                ("origin", "http://desk.example.test:7313"),
            ]),
            &Method::POST,
            Some(&allowed),
        ),
        Err(ForbiddenCode::ForbiddenOrigin)
    );

    // DNS-rebinding Host fails closed.
    assert_eq!(
        validate_request_host_and_origin(
            &headers_with(&[("host", "evil.example.test:7313"), ("origin", EVIL_ORIGIN)]),
            &Method::POST,
            Some(&allowed),
        ),
        Err(ForbiddenCode::ForbiddenHost)
    );

    // Remote Host + loopback Origin fails closed.
    assert_eq!(
        validate_request_host_and_origin(
            &headers_with(&[("host", REMOTE_HOST), ("origin", "http://127.0.0.1:7313")]),
            &Method::POST,
            Some(&allowed),
        ),
        Err(ForbiddenCode::ForbiddenOrigin)
    );
}

#[tokio::test]
async fn remote_origin_full_router_enforces_secure_cookie_and_origin_guards() {
    assert_eq!(
        REMOTE_BOOTSTRAP_LIFETIME,
        std::time::Duration::from_secs(600)
    );
    let root = scratch_dir("full-router");
    let config = synthetic_config(&root);
    let prefs = PreferenceStore::open(config.store_path())
        .await
        .expect("open store");
    let prepared = initialize_services_with_preferences(&config, prefs)
        .await
        .expect("init services");
    let services = prepared.start_dispatcher();

    let allowed = AllowedOrigin::parse(REMOTE_ORIGIN).expect("valid allowed origin");
    let (auth, secret) =
        AuthState::generate_for_remote_origin(Mode::Synthetic, allowed).expect("remote auth");
    let secret_str = secret.expose_for_launcher().to_owned();
    let app = router_with_auth_and_services(config, LiveDependencies::default(), auth, services);

    // Index includes remote bootstrap helper without leaking tokens or tq_bootstrap.
    let index_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/")
                .header(HOST, LOOPBACK_HOST)
                .body(Body::empty())
                .expect("index req"),
        )
        .await
        .expect("index res");
    assert_eq!(index_res.status(), StatusCode::OK);
    let index_bytes = index_res
        .into_body()
        .collect()
        .await
        .expect("index body")
        .to_bytes();
    let index_html = String::from_utf8(index_bytes.to_vec()).expect("utf8 html");
    assert!(index_html.contains("terminalq-remote-bootstrap"));
    assert!(!index_html.contains("#terminalq-bootstrap="));
    assert!(!index_html.contains("tq_bootstrap"));
    assert!(!index_html.contains(&secret_str));
    verify_asset_free_of_auth_tokens(&index_html).expect("index must not embed auth tokens");

    // Bootstrap succeeds with proxy-rewritten Host + allowed HTTPS Origin and sets Secure cookie.
    let boot_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, LOOPBACK_HOST)
                .header(ORIGIN, REMOTE_ORIGIN)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "secret": secret_str }).to_string()))
                .expect("bootstrap req"),
        )
        .await
        .expect("bootstrap res");
    assert_eq!(boot_res.status(), StatusCode::OK);
    let set_cookie = boot_res
        .headers()
        .get(SET_COOKIE)
        .expect("Set-Cookie header")
        .to_str()
        .expect("utf8 cookie");
    let cookie_attrs = set_cookie.split_once(';').map_or("", |(_, attrs)| attrs);
    assert!(
        set_cookie.ends_with("; HttpOnly; Secure; SameSite=Strict; Path=/api/v1"),
        "expected Secure cookie suffix, got attributes: ;{cookie_attrs}"
    );
    let cookie_pair = set_cookie
        .split(';')
        .next()
        .expect("tq_session=... pair")
        .to_owned();

    // Replay of bootstrap secret fails closed with 401.
    let replay_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, LOOPBACK_HOST)
                .header(ORIGIN, REMOTE_ORIGIN)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "secret": secret_str }).to_string()))
                .expect("replay req"),
        )
        .await
        .expect("replay res");
    assert_eq!(replay_res.status(), StatusCode::UNAUTHORIZED);
    let replay_body = replay_res
        .into_body()
        .collect()
        .await
        .expect("replay body")
        .to_bytes();
    assert!(
        String::from_utf8_lossy(&replay_body).contains("\"code\":\"invalid_bootstrap_secret\"")
    );

    // Authenticated GET routes succeed across core and privacy/room sub-routers.
    for path in [
        "/api/v1/session",
        "/api/v1/rooms",
        "/api/v1/memories",
        "/api/v1/me/services",
        "/api/v1/preferences",
    ] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(path)
                    .header(HOST, LOOPBACK_HOST)
                    .header(ORIGIN, REMOTE_ORIGIN)
                    .header(COOKIE, &cookie_pair)
                    .body(Body::empty())
                    .expect("authed get req"),
            )
            .await
            .expect("authed get res");
        assert_eq!(
            res.status(),
            StatusCode::OK,
            "expected 200 OK for GET {path}"
        );
    }

    // Authenticated POST /api/v1/rooms with allowed HTTPS Origin passes origin guard.
    let create_room_payload = json!({
        "title": "Tailnet Verification Room",
        "profile": "general",
        "room_kind": "persistent",
        "idempotency_key": "idem_remote_origin_create_1"
    });
    let ok_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/rooms")
                .header(HOST, LOOPBACK_HOST)
                .header(ORIGIN, REMOTE_ORIGIN)
                .header(COOKIE, &cookie_pair)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(create_room_payload.to_string()))
                .expect("ok post req"),
        )
        .await
        .expect("ok post res");
    assert_eq!(ok_post.status(), StatusCode::CREATED);

    // Authenticated POST /api/v1/rooms with evil Origin fails closed with 403 forbidden_origin.
    let evil_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/rooms")
                .header(HOST, LOOPBACK_HOST)
                .header(ORIGIN, EVIL_ORIGIN)
                .header(COOKIE, &cookie_pair)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(create_room_payload.to_string()))
                .expect("evil post req"),
        )
        .await
        .expect("evil post res");
    assert_eq!(evil_post.status(), StatusCode::FORBIDDEN);
    let evil_body = evil_post
        .into_body()
        .collect()
        .await
        .expect("evil body")
        .to_bytes();
    assert!(String::from_utf8_lossy(&evil_body).contains("\"code\":\"forbidden_origin\""));

    let _ = std::fs::remove_dir_all(&root);
}
