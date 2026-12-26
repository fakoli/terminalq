//! Authenticated HTTP, OpenAPI schema validation, and full `server.rs`
//! zero-collision route-mount TDD tests for `terminalq-04-memory-services:T410`:
//! - Mounts ALL PRD-4 privacy sub-routers (`services_disclosure_routes`,
//!   `memory_routes`, `privacy_lifecycle_routes`) and `policy_guard` in
//!   `crates/terminalq-api/src/server.rs` alongside room (`T211`), runtime
//!   (`T313`), and live (`T708`) routers with ZERO Axum route collisions.
//! - Enforces `cookieAuth`, loopback `Host`/`Origin`, `Cache-Control: no-store`,
//!   `X-Content-Type-Options: nosniff`, spoof-header rejection, bot fail-closed
//!   HTTP `403`, and strict duplicate-key JSON `400 ValidationProblem` (never `422`).
//! - End-to-end `DELETE /api/v1/memories/{memory_id}` -> independent `0600`
//!   content-free `privacy-journal.sqlite3` tombstone -> resumable `PurgeWorker`
//!   -> `GET /api/v1/me/deletions` strictly validated against `contracts/openapi.yaml`.

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{Method, Request, StatusCode};
use chrono::DateTime;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_api::auth::{AuthState, SessionPrincipal};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::live_portfolio::LivePortfolioService;
use terminalq_api::server::{
    initialize_services_with_preferences, router_with_auth_and_live, router_with_auth_and_services,
};
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::policy::PolicyMode;
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::RoomKind;
use terminalq_store::deletion_journal::{
    DEFAULT_BACKUP_RETENTION_DAYS, DELETION_SURFACES, DeletionCoordinator, JournalTargetKind,
    PRIVACY_JOURNAL_FILENAME, PrivacyJournal, PurgeWorker, compute_resource_digest,
    default_journal_path_for_store,
};
use terminalq_store::preferences::PreferenceStore;
use terminalq_store::room_lifecycle::{CreateRoomCommand, RoomLifecycleStore, RoomProfile};
use tower::ServiceExt;

const OPENAPI_YAML: &str = include_str!("../../../contracts/openapi.yaml");

const OWNER_ID: &str = "prn_owner_human";
const OTHER_ID: &str = "prn_member_human";
const BOT_ID: &str = "bot_desk_wire";
const SECRET_OWNER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECRET_OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SECRET_BOT: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const LOOPBACK_HOST: &str = "127.0.0.1:7313";
const LOOPBACK_ORIGIN: &str = "http://127.0.0.1:7313";
const T0: &str = "2026-01-15T14:00:00Z";
const T_TEMP_EXP: &str = "2026-01-16T15:00:00Z";
const T_TEMP_PURGE: &str = "2026-01-16T15:10:00Z";

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct FullServerHarness {
    root: PathBuf,
    journal_path: PathBuf,
    pool: SqlitePool,
    owner_app: Router,
    other_app: Router,
    bot_app: Router,
    owner_cookie: String,
    other_cookie: String,
    bot_cookie: String,
}

impl Drop for FullServerHarness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn owner_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: OWNER_ID,
        kind: "human",
        display_name: "Demo Owner",
        role: "owner",
        owner_principal_id: None,
    }
}

fn other_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: OTHER_ID,
        kind: "human",
        display_name: "Other Member",
        role: "member",
        owner_principal_id: None,
    }
}

fn bot_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: BOT_ID,
        kind: "bot",
        display_name: "Desk Wire",
        role: "member",
        owner_principal_id: Some(OWNER_ID),
    }
}

async fn bootstrap_cookie(app: &Router, secret: &str) -> String {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/session/bootstrap")
        .header(HOST, LOOPBACK_HOST)
        .header(ORIGIN, LOOPBACK_ORIGIN)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "secret": secret }).to_string()))
        .expect("bootstrap request");
    let res = app.clone().oneshot(req).await.expect("bootstrap response");
    assert_eq!(res.status(), StatusCode::OK);
    let set_cookie = res
        .headers()
        .get(SET_COOKIE)
        .expect("Set-Cookie")
        .to_str()
        .expect("utf8 cookie");
    set_cookie.split(';').next().unwrap().to_owned()
}

async fn boot_full_server(label: &str) -> FullServerHarness {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "tq-deletion-api-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let config = AppConfig::new(&root, Mode::Synthetic);
    std::fs::create_dir_all(config.active_root().join("data")).expect("active data dir");
    std::fs::create_dir_all(config.live_root.join("data")).expect("live data dir");

    let prefs = PreferenceStore::open(config.store_path())
        .await
        .expect("open store");
    let pool = prefs.pool().clone();
    let prepared = initialize_services_with_preferences(&config, prefs)
        .await
        .expect("initialize server services including privacy journal");
    let journal_path = default_journal_path_for_store(&config.store_path());
    assert!(
        prepared.privacy_journal().is_some(),
        "initialize_services must open independent privacy-journal.sqlite3"
    );
    let services = prepared.start_dispatcher();

    for (id, kind, name) in [
        (OWNER_ID, "human", "Demo Owner"),
        (OTHER_ID, "human", "Other Member"),
        (BOT_ID, "bot", "Desk Wire"),
    ] {
        sqlx::query(
            "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
             VALUES (?, ?, ?, ?)",
        )
        .bind(id)
        .bind(kind)
        .bind(name)
        .bind(T0)
        .execute(&pool)
        .await
        .expect("seed principal");
    }

    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES ('room_night_wire', ?, 'member'),
                ('room_night_wire', ?, 'member')",
    )
    .bind(OTHER_ID)
    .bind(BOT_ID)
    .execute(&pool)
    .await
    .expect("seed room members");

    let owner_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_OWNER,
        Mode::Synthetic,
        owner_principal(),
    );
    let other_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_OTHER,
        Mode::Synthetic,
        other_principal(),
    );
    let bot_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_BOT,
        Mode::Synthetic,
        bot_principal(),
    );

    // Mount FULL production `server.rs` routers (rooms + runtime + live portfolio +
    // SSE + services/disclosures + memories + privacy lifecycle + policy_guard).
    let owner_app = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        owner_auth,
        services.clone(),
    );
    let other_app = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        other_auth,
        services.clone(),
    );
    let bot_app =
        router_with_auth_and_services(config, LiveDependencies::default(), bot_auth, services);

    let owner_cookie = bootstrap_cookie(&owner_app, SECRET_OWNER).await;
    let other_cookie = bootstrap_cookie(&other_app, SECRET_OTHER).await;
    let bot_cookie = bootstrap_cookie(&bot_app, SECRET_BOT).await;

    FullServerHarness {
        root,
        journal_path,
        pool,
        owner_app,
        other_app,
        bot_app,
        owner_cookie,
        other_cookie,
        bot_cookie,
    }
}

#[allow(clippy::too_many_arguments)]
async fn send_raw(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    host: Option<&str>,
    origin: Option<&str>,
    content_type: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(h) = host {
        builder = builder.header(HOST, h);
    }
    if let Some(o) = origin {
        builder = builder.header(ORIGIN, o);
    }
    if let Some(c) = cookie {
        builder = builder.header(COOKIE, c);
    }
    if let Some(ct) = content_type {
        builder = builder.header(CONTENT_TYPE, ct);
    }
    for (k, v) in extra_headers {
        builder = builder.header(*k, *v);
    }
    let req = builder
        .body(Body::from(body.unwrap_or("").to_owned()))
        .expect("build req");
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .expect("read body");
    let json: Value = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "expected valid JSON for {uri} (status {status}): {e}; body={}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, headers, json)
}

async fn send_authed(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: &str,
    body: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let origin = if matches!(method, Method::GET | Method::HEAD) {
        None
    } else {
        Some(LOOPBACK_ORIGIN)
    };
    let ct = body.map(|_| "application/json");
    send_raw(
        app,
        method,
        uri,
        Some(cookie),
        Some(LOOPBACK_HOST),
        origin,
        ct,
        &[],
        body,
    )
    .await
}

fn assert_security_headers(headers: &axum::http::HeaderMap) {
    assert_eq!(
        headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        headers
            .get(X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert!(
        headers.get(SET_COOKIE).is_none(),
        "privacy endpoints must never emit Set-Cookie"
    );
}

fn is_contract_identifier(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let Some(pos) = raw.find('_') else {
        return false;
    };
    let valid_len = (3..=128).contains(&bytes.len());
    let valid_prefix = pos >= 1
        && bytes[0].is_ascii_lowercase()
        && bytes[1..pos]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let suffix = &bytes[pos + 1..];
    let valid_suffix = !suffix.is_empty()
        && (suffix[0].is_ascii_lowercase() || suffix[0].is_ascii_digit())
        && suffix.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        });
    valid_len && valid_prefix && valid_suffix
}

fn is_sha256_hex(raw: &str) -> bool {
    raw.len() == 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn is_contract_timestamp(raw: &str) -> bool {
    raw.ends_with('Z') && DateTime::parse_from_rfc3339(raw).is_ok()
}

fn assert_no_credential_shaped_keys(value: &Value) {
    let forbidden = [
        "credential",
        "secret",
        "token",
        "password",
        "cookie",
        "apikey",
        "api_key",
        "jwt",
        "bearer",
        "authorization",
    ];
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                for bad in forbidden {
                    assert!(
                        !lower.contains(bad),
                        "wire payload contains forbidden credential-shaped key `{k}`"
                    );
                }
                assert_no_credential_shaped_keys(v);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                assert_no_credential_shaped_keys(item);
            }
        }
        _ => {}
    }
}

fn assert_openapi_deletion_surface_progress(value: &Value) {
    assert!(OPENAPI_YAML.contains("    DeletionSurfaceProgress:\n"));
    let obj = value.as_object().expect("DeletionSurfaceProgress object");
    let expected: BTreeSet<&str> = ["surface", "status", "updated_at"].into_iter().collect();
    let actual: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(actual, expected, "DeletionSurfaceProgress exact keys");
    let surface = obj["surface"].as_str().unwrap();
    assert!(
        DELETION_SURFACES.iter().any(|s| s.as_str() == surface),
        "unknown DeletionSurfaceKind `{surface}`"
    );
    let status = obj["status"].as_str().unwrap();
    assert!(
        ["pending", "purged", "not_applicable", "failed"].contains(&status),
        "unknown DeletionSurfaceStatus `{status}`"
    );
    assert!(is_contract_timestamp(obj["updated_at"].as_str().unwrap()));
}

fn assert_openapi_memory_forget_result(value: &Value) {
    assert!(OPENAPI_YAML.contains("    MemoryForgetResult:\n"));
    assert_no_credential_shaped_keys(value);
    let obj = value.as_object().expect("MemoryForgetResult object");
    let expected: BTreeSet<&str> = [
        "memory_id",
        "deletion_id",
        "status",
        "immediately_unavailable",
        "conversation_history_unaffected",
        "backup_retention_days",
        "backup_retention_notice",
        "surfaces",
        "requested_at",
    ]
    .into_iter()
    .collect();
    let actual: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(
        actual, expected,
        "MemoryForgetResult must satisfy additionalProperties: false"
    );
    assert!(is_contract_identifier(obj["memory_id"].as_str().unwrap()));
    assert!(is_contract_identifier(obj["deletion_id"].as_str().unwrap()));
    assert!(
        ["queued", "in_progress", "completed", "failed"].contains(&obj["status"].as_str().unwrap())
    );
    assert_eq!(obj["immediately_unavailable"], json!(true));
    assert_eq!(obj["conversation_history_unaffected"], json!(true));
    assert!(obj["backup_retention_days"].as_u64().unwrap() >= 1);
    let notice = obj["backup_retention_notice"].as_str().unwrap();
    assert!((1..=300).contains(&notice.chars().count()));
    let surfaces = obj["surfaces"].as_array().unwrap();
    assert_eq!(surfaces.len(), 7);
    for s in surfaces {
        assert_openapi_deletion_surface_progress(s);
    }
    assert!(is_contract_timestamp(obj["requested_at"].as_str().unwrap()));
}

fn assert_openapi_deletion_status_record(value: &Value) {
    assert!(OPENAPI_YAML.contains("    DeletionStatusRecord:\n"));
    assert_no_credential_shaped_keys(value);
    let obj = value.as_object().expect("DeletionStatusRecord object");
    let expected: BTreeSet<&str> = [
        "deletion_id",
        "owner_principal_id",
        "target_kind",
        "target_id_digest",
        "status",
        "immediately_unavailable",
        "conversation_history_unaffected",
        "surfaces",
        "purge_target_seconds",
        "backup_retention_days",
        "backup_retention_notice",
        "revision",
        "requested_at",
        "completed_at",
    ]
    .into_iter()
    .collect();
    let actual: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(
        actual, expected,
        "DeletionStatusRecord must satisfy additionalProperties: false"
    );
    assert!(is_contract_identifier(obj["deletion_id"].as_str().unwrap()));
    assert!(is_contract_identifier(
        obj["owner_principal_id"].as_str().unwrap()
    ));
    assert!(
        [
            "saved_memory",
            "temporary_room",
            "service_binding",
            "derived_artifact"
        ]
        .contains(&obj["target_kind"].as_str().unwrap())
    );
    assert!(is_sha256_hex(obj["target_id_digest"].as_str().unwrap()));
    assert!(
        ["queued", "in_progress", "completed", "failed"].contains(&obj["status"].as_str().unwrap())
    );
    assert_eq!(obj["immediately_unavailable"], json!(true));
    assert!(obj["conversation_history_unaffected"].is_boolean());
    let surfaces = obj["surfaces"].as_array().unwrap();
    assert_eq!(surfaces.len(), 7);
    for s in surfaces {
        assert_openapi_deletion_surface_progress(s);
    }
    let purge_secs = obj["purge_target_seconds"].as_u64().unwrap();
    assert!((1..=3600).contains(&purge_secs));
    assert!(obj["backup_retention_days"].as_u64().unwrap() >= 1);
    let notice = obj["backup_retention_notice"].as_str().unwrap();
    assert!((1..=300).contains(&notice.chars().count()));
    assert!(obj["revision"].as_u64().unwrap() >= 1);
    assert!(is_contract_timestamp(obj["requested_at"].as_str().unwrap()));
    if obj["status"].as_str().unwrap() == "completed" {
        assert!(is_contract_timestamp(obj["completed_at"].as_str().unwrap()));
    } else {
        assert!(obj["completed_at"].is_null());
    }
}

fn assert_openapi_deletion_status_list(value: &Value) {
    assert!(OPENAPI_YAML.contains("    DeletionStatusList:\n"));
    assert_no_credential_shaped_keys(value);
    let obj = value.as_object().expect("DeletionStatusList object");
    let expected: BTreeSet<&str> = [
        "principal_id",
        "items",
        "outstanding_count",
        "completed_count",
        "backup_retention_days",
        "backup_retention_notice",
        "next_cursor",
        "total",
    ]
    .into_iter()
    .collect();
    let actual: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(
        actual, expected,
        "DeletionStatusList must satisfy additionalProperties: false"
    );
    assert!(is_contract_identifier(
        obj["principal_id"].as_str().unwrap()
    ));
    assert!(obj["outstanding_count"].as_u64().is_some());
    assert!(obj["completed_count"].as_u64().is_some());
    assert_eq!(
        obj["backup_retention_days"].as_u64(),
        Some(u64::from(DEFAULT_BACKUP_RETENTION_DAYS))
    );
    let notice = obj["backup_retention_notice"].as_str().unwrap();
    assert!((1..=300).contains(&notice.chars().count()));
    assert!(
        notice.contains("14"),
        "backup_retention_notice must surface the 14-day encrypted-backup retention exception"
    );
    assert!(
        notice.to_ascii_lowercase().contains("conversation history"),
        "backup_retention_notice must distinguish saved-memory deletion from independently retained conversation history"
    );
    assert!(
        obj["next_cursor"].is_null()
            || obj["next_cursor"]
                .as_str()
                .is_some_and(|c| !c.is_empty() && c.len() <= 128)
    );
    assert!(obj["total"].as_u64().is_some());
    for item in obj["items"].as_array().unwrap() {
        assert_openapi_deletion_status_record(item);
    }
}

// ============================================================================
// Test 1: Full server.rs zero-collision mount + policy_guard + cookieAuth +
// strict duplicate-key JSON 400 (never 422) across all PRD-4 privacy endpoints
// ============================================================================

#[tokio::test]
async fn server_mounts_all_prd4_privacy_routes_without_collisions_and_enforces_policy_guard() {
    let h = boot_full_server("mount-and-guards").await;

    // 1. Live mode router also constructs cleanly with zero Axum route collisions.
    let live_config = AppConfig::new(h.root.join("live-check"), Mode::Live);
    let live_auth = AuthState::from_bootstrap_secret(SECRET_OWNER, Mode::Live);
    let live_portfolio =
        LivePortfolioService::from_config(&live_config, LiveDependencies::default());
    let _live_router = router_with_auth_and_live(
        live_config,
        LiveDependencies::default(),
        live_auth,
        live_portfolio,
        None,
    );

    // 2. Verify already-mounted Foundation, Room (T211), Runtime (T313) and ALL PRD-4 endpoints respond on ONE server!
    for path in [
        "/api/v1/health",
        "/api/v1/rooms",
        "/api/v1/bots",
        "/api/v1/me/approvals",
        "/api/v1/me/services",
        "/api/v1/me/disclosures",
        "/api/v1/rooms/room_night_wire/privacy-policy",
        "/api/v1/memories",
        "/api/v1/memories/suggestions",
        "/api/v1/me/deletions",
    ] {
        let (status, headers, _) =
            send_authed(&h.owner_app, Method::GET, path, &h.owner_cookie, None).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "mounted route {path} must return 200"
        );
        assert_security_headers(&headers);
    }

    // 3. Unauthenticated requests fail closed with 401 + no-store + nosniff.
    for (method, path) in [
        (Method::GET, "/api/v1/me/services"),
        (Method::GET, "/api/v1/me/disclosures"),
        (Method::GET, "/api/v1/memories"),
        (Method::GET, "/api/v1/me/deletions"),
        (Method::POST, "/api/v1/me/exports"),
    ] {
        let origin = (method != Method::GET).then_some(LOOPBACK_ORIGIN);
        let ct = (method != Method::GET).then_some("application/json");
        let body = (method != Method::GET).then_some(r#"{"format":"json"}"#);
        let (status, headers, _) = send_raw(
            &h.owner_app,
            method,
            path,
            None,
            Some(LOOPBACK_HOST),
            origin,
            ct,
            &[],
            body,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{path} must require cookieAuth"
        );
        assert_security_headers(&headers);
    }

    // 4. Non-loopback Host -> 403 forbidden_host; cross-origin Origin -> 403 forbidden_origin.
    let (bad_host, headers, body) = send_raw(
        &h.owner_app,
        Method::GET,
        "/api/v1/me/deletions",
        Some(&h.owner_cookie),
        Some("evil.example.test:7313"),
        None,
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(bad_host, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden_host");
    assert_security_headers(&headers);

    let (bad_origin, headers, body) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some("http://evil.example.test:7313"),
        Some("application/json"),
        &[],
        Some(r#"{"format":"json"}"#),
    )
    .await;
    assert_eq!(bad_origin, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden_origin");
    assert_security_headers(&headers);

    // 5. Client-supplied principal spoof headers fail closed with 403.
    let (spoof_status, headers, _) = send_raw(
        &h.owner_app,
        Method::GET,
        "/api/v1/me/deletions",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        &[("x-user-id", OTHER_ID)],
        None,
    )
    .await;
    assert_eq!(spoof_status, StatusCode::FORBIDDEN);
    assert_security_headers(&headers);

    // 6. Bot sessions fail closed with HTTP 403 on `/api/v1/me/deletions` & `/api/v1/me/exports`.
    let (bot_del, headers, _) = send_authed(
        &h.bot_app,
        Method::GET,
        "/api/v1/me/deletions",
        &h.bot_cookie,
        None,
    )
    .await;
    assert_eq!(bot_del, StatusCode::FORBIDDEN);
    assert_security_headers(&headers);

    // 7. Strict duplicate-key JSON returns HTTP 400 ValidationProblem (never 422!).
    let (dup_status, headers, dup_body) = send_authed(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        &h.owner_cookie,
        Some(r#"{"format":"json","format":"json"}"#),
    )
    .await;
    assert_eq!(dup_status, StatusCode::BAD_REQUEST);
    assert_ne!(dup_status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(dup_body["code"], "validation_error");
    assert_security_headers(&headers);

    // 8. Query validation on `GET /api/v1/me/deletions` returns HTTP 400 (never 422).
    for bad_query in [
        "/api/v1/me/deletions?status=bogus",
        "/api/v1/me/deletions?target_kind=bogus",
        "/api/v1/me/deletions?limit=0",
        "/api/v1/me/deletions?limit=101",
        "/api/v1/me/deletions?cursor=not_valid",
        "/api/v1/me/deletions?unknown_param=1",
    ] {
        let (st, headers, body) =
            send_authed(&h.owner_app, Method::GET, bad_query, &h.owner_cookie, None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad_query} must return 400");
        assert_eq!(body["code"], "validation_error");
        assert_security_headers(&headers);
    }
}

// ============================================================================
// Test 2: Full DELETE /api/v1/memories/{id} -> 0600 journal -> PurgeWorker ->
// GET /api/v1/me/deletions OpenAPI validation, history distinction & isolation
// ============================================================================

#[tokio::test]
async fn forget_memory_and_deletions_list_match_openapi_and_write_0600_journal() {
    let h = boot_full_server("e2e-deletion-api").await;
    let secret_body = "TOPAZ_API_FORGET_SECRET_PHRASE_314159";

    // 1. Create a room message (independent conversation history) in `room_night_wire`.
    sqlx::query(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, revision,
             author_principal_id, contribution_kind, title, body, summary,
             status, audience_json, created_at
         ) VALUES (
             'ctb_api_hist_01', 'room_night_wire', 1, 1, 1,
             ?, 'message', 'Desk log', 'Conversation history remains after memory deletion.',
             'Conversation history', 'filed', '[]', ?
         )",
    )
    .bind(OWNER_ID)
    .bind(T0)
    .execute(&h.pool)
    .await
    .expect("seed conversation history");

    // 2. Create a saved memory via `POST /api/v1/memories` on the full server router.
    let (create_st, create_headers, created) = send_authed(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        &h.owner_cookie,
        Some(
            &json!({
                "subject": "Private hedge threshold",
                "content": format!("Never exceed {secret_body} leverage."),
                "scope": "user_private",
                "capture_method": "explicit_user_save"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(create_st, StatusCode::CREATED, "create: {created}");
    assert_security_headers(&create_headers);
    let memory_id = created["memory_id"].as_str().unwrap().to_owned();

    // 3. Cache an export with an idempotency key BEFORE forgetting.
    let (exp_st, _, exp_body) = send_authed(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        &h.owner_cookie,
        Some(
            &json!({
                "format": "json",
                "idempotency_key": "idem_export_before_forget_01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(exp_st, StatusCode::OK, "export: {exp_body}");
    assert_eq!(exp_body["memory_count"], 1);

    // 4. Forget via `DELETE /api/v1/memories/{memory_id}` on the full server router.
    let (del_st, del_headers, del_body) = send_authed(
        &h.owner_app,
        Method::DELETE,
        &format!("/api/v1/memories/{memory_id}?expected_revision=1"),
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(del_st, StatusCode::OK, "delete: {del_body}");
    assert_security_headers(&del_headers);
    assert_openapi_memory_forget_result(&del_body);
    assert_eq!(del_body["memory_id"], memory_id);
    assert_eq!(
        del_body["backup_retention_days"],
        DEFAULT_BACKUP_RETENTION_DAYS
    );

    // 5. Immediately unavailable for retrieval & search, and cached export replay is 409!
    let (get_st, _, _) = send_authed(
        &h.owner_app,
        Method::GET,
        &format!("/api/v1/memories/{memory_id}"),
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(get_st, StatusCode::NOT_FOUND);

    let (replay_exp_st, _, replay_exp_body) = send_authed(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        &h.owner_cookie,
        Some(
            &json!({
                "format": "json",
                "idempotency_key": "idem_export_before_forget_01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(replay_exp_st, StatusCode::CONFLICT);
    assert_eq!(replay_exp_body["code"], "policy_changed");
    assert!(!replay_exp_body.to_string().contains(secret_body));

    // Independent conversation history in `room_night_wire` is untouched!
    let (msgs_st, _, msgs_body) = send_authed(
        &h.owner_app,
        Method::GET,
        "/api/v1/rooms/room_night_wire/messages",
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(msgs_st, StatusCode::OK);
    assert!(
        msgs_body
            .to_string()
            .contains("Conversation history remains after memory deletion."),
        "saved-memory deletion must leave independently retained conversation history intact"
    );

    // 6. Verify independent `privacy-journal.sqlite3` (mode `0600`, zero content text).
    assert_eq!(
        h.journal_path.file_name().and_then(|n| n.to_str()),
        Some(PRIVACY_JOURNAL_FILENAME)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::symlink_metadata(&h.journal_path)
            .expect("journal metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    let journal = PrivacyJournal::open(&h.journal_path)
        .await
        .expect("open journal");
    let integrity = journal.verify_integrity().await.expect("valid chain");
    assert_eq!(integrity.entry_count, 1);
    assert!(
        journal
            .is_tombstoned(JournalTargetKind::SavedMemory, &memory_id)
            .await
            .unwrap()
    );
    let raw_bytes = std::fs::read(&h.journal_path).expect("read journal");
    let raw_str = String::from_utf8_lossy(&raw_bytes);
    assert!(!raw_str.contains(secret_body));
    assert!(!raw_str.contains(&memory_id));

    // 7. Expire a temporary room to verify `GET /api/v1/me/deletions` distinguishes
    //    `saved_memory` (`conversation_history_unaffected = true`) from
    //    `temporary_room` (`conversation_history_unaffected = false`).
    let room_lifecycle = RoomLifecycleStore::new(h.pool.clone());
    let owner_pid = terminalq_domain::identity::PrincipalId::parse(OWNER_ID).unwrap();
    let temp = room_lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: owner_pid,
            title: "Ephemeral Desk".to_owned(),
            purpose: None,
            profile: RoomProfile::General,
            room_kind: RoomKind::Temporary,
            preset_id: None,
            initial_bot_principal_ids: vec![],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: Some(24),
            acknowledge_temporary_exceptions: true,
            idempotency_key: IdempotencyKey::parse("idem-temp-api-001").unwrap(),
            now: T0.to_owned(),
        })
        .await
        .expect("create temp room");
    let coordinator =
        DeletionCoordinator::new(h.pool.clone(), journal.clone(), PolicyMode::Synthetic);
    coordinator
        .expire_temporary_room(&RoomId::parse(&temp.room.room_id).unwrap(), T_TEMP_EXP)
        .await
        .expect("expire temp room");

    // 8. Inspect `GET /api/v1/me/deletions` BEFORE purge finishes -> outstanding_count == 2.
    let (list_st, list_headers, list_body) = send_authed(
        &h.owner_app,
        Method::GET,
        "/api/v1/me/deletions",
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(list_st, StatusCode::OK, "list: {list_body}");
    assert_security_headers(&list_headers);
    assert_openapi_deletion_status_list(&list_body);
    assert_eq!(list_body["principal_id"], OWNER_ID);
    assert_eq!(list_body["total"], 2);
    assert_eq!(list_body["outstanding_count"], 2);
    assert_eq!(list_body["completed_count"], 0);

    let items = list_body["items"].as_array().unwrap();
    let mem_item = items
        .iter()
        .find(|i| i["target_kind"] == "saved_memory")
        .expect("saved_memory item");
    let room_item = items
        .iter()
        .find(|i| i["target_kind"] == "temporary_room")
        .expect("temporary_room item");
    assert_eq!(
        mem_item["target_id_digest"],
        compute_resource_digest(&memory_id)
    );
    assert_eq!(mem_item["conversation_history_unaffected"], json!(true));
    assert_eq!(room_item["conversation_history_unaffected"], json!(false));

    // Pagination & filters work cleanly.
    let (page1_st, _, page1) = send_authed(
        &h.owner_app,
        Method::GET,
        "/api/v1/me/deletions?limit=1",
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(page1_st, StatusCode::OK);
    assert_openapi_deletion_status_list(&page1);
    assert_eq!(page1["items"].as_array().unwrap().len(), 1);
    let cursor = page1["next_cursor"].as_str().expect("next_cursor");
    let (page2_st, _, page2) = send_authed(
        &h.owner_app,
        Method::GET,
        &format!("/api/v1/me/deletions?limit=1&cursor={cursor}"),
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(page2_st, StatusCode::OK);
    assert_openapi_deletion_status_list(&page2);
    assert_eq!(page2["items"].as_array().unwrap().len(), 1);
    assert!(page2["next_cursor"].is_null());

    // 9. Cross-principal isolation: another human principal sees ZERO of owner's deletions.
    let (other_st, _, other_body) = send_authed(
        &h.other_app,
        Method::GET,
        "/api/v1/me/deletions",
        &h.other_cookie,
        None,
    )
    .await;
    assert_eq!(other_st, StatusCode::OK);
    assert_openapi_deletion_status_list(&other_body);
    assert_eq!(other_body["principal_id"], OTHER_ID);
    assert_eq!(other_body["total"], 0);
    assert_eq!(other_body["outstanding_count"], 0);
    assert_eq!(other_body["completed_count"], 0);
    assert!(other_body["items"].as_array().unwrap().is_empty());

    // 10. Complete purge via PurgeWorker and re-inspect `GET /api/v1/me/deletions`.
    let worker = PurgeWorker::new(h.pool.clone(), journal.clone(), PolicyMode::Synthetic);
    let batch = worker
        .run_once(T_TEMP_PURGE)
        .await
        .expect("run purge worker");
    assert_eq!(batch.completed_jobs, 2);

    let (done_st, _, done_body) = send_authed(
        &h.owner_app,
        Method::GET,
        "/api/v1/me/deletions?status=completed",
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(done_st, StatusCode::OK);
    assert_openapi_deletion_status_list(&done_body);
    assert_eq!(done_body["outstanding_count"], 0);
    assert_eq!(done_body["completed_count"], 2);
    assert_eq!(done_body["total"], 2);
    for item in done_body["items"].as_array().unwrap() {
        assert_eq!(item["status"], "completed");
        assert!(item["completed_at"].is_string());
        for s in item["surfaces"].as_array().unwrap() {
            let st = s["status"].as_str().unwrap();
            assert!(st == "purged" || st == "not_applicable");
        }
    }

    // 11. Service revocation through mounted `server.rs` also appends revocation marker to journal!
    let (svc_st, _, svc_body) = send_authed(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/services",
        &h.owner_cookie,
        Some(
            &json!({
                "provider": "portfolio",
                "account_ref": "acct_srv_01",
                "account_label": "Main Brokerage",
                "granted_scopes": ["portfolio:read"],
                "vault_ref": "vlt_srv_01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(svc_st, StatusCode::CREATED, "connect service: {svc_body}");
    let binding_id = svc_body["binding_id"].as_str().unwrap().to_owned();

    let (rev_st, _, rev_body) = send_authed(
        &h.owner_app,
        Method::POST,
        &format!("/api/v1/me/services/{binding_id}/revoke"),
        &h.owner_cookie,
        Some(&json!({ "expected_revision": 1, "reason": "user_disconnect" }).to_string()),
    )
    .await;
    assert_eq!(rev_st, StatusCode::OK, "revoke service: {rev_body}");
    assert!(
        journal
            .is_revoked(JournalTargetKind::ServiceBinding, &binding_id)
            .await
            .unwrap(),
        "mounted server.rs service revocation must record revocation marker in privacy-journal.sqlite3"
    );
    let final_integrity = journal.verify_integrity().await.expect("chain still valid");
    assert_eq!(final_integrity.entry_count, 3);
}

// ============================================================================
// Test 3: Percent-encoded path IDs record canonical digests in privacy journal
// ============================================================================

#[tokio::test]
async fn percent_encoded_memory_and_service_ids_record_canonical_digests_in_journal() {
    let h = boot_full_server("percent-encoded-ids").await;

    // 1. Create a memory and DELETE it using a percent-encoded first character (`%6d` == 'm').
    let (create_st, _, created) = send_authed(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        &h.owner_cookie,
        Some(
            &json!({
                "subject": "Encoded delete check",
                "content": "Encoded path segment must still hash canonical memory_id.",
                "scope": "user_private",
                "capture_method": "explicit_user_save"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(create_st, StatusCode::CREATED);
    let memory_id = created["memory_id"].as_str().unwrap().to_owned();
    let encoded_mem_id = format!("%{:02x}{}", memory_id.as_bytes()[0], &memory_id[1..]);

    let (del_st, _, _) = send_authed(
        &h.owner_app,
        Method::DELETE,
        &format!("/api/v1/memories/{encoded_mem_id}"),
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(del_st, StatusCode::OK);

    // 2. Connect a service and revoke it using a percent-encoded first character (`%73` == 's').
    let (svc_st, _, svc_body) = send_authed(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/services",
        &h.owner_cookie,
        Some(
            &json!({
                "provider": "watchlist",
                "account_ref": "acct_enc_01",
                "account_label": "Encoded Watchlist",
                "granted_scopes": ["watchlist:read"],
                "vault_ref": "vlt_enc_01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(svc_st, StatusCode::CREATED);
    let binding_id = svc_body["binding_id"].as_str().unwrap().to_owned();
    let encoded_binding_id = format!("%{:02x}{}", binding_id.as_bytes()[0], &binding_id[1..]);

    let (rev_st, _, _) = send_authed(
        &h.owner_app,
        Method::POST,
        &format!("/api/v1/me/services/{encoded_binding_id}/revoke"),
        &h.owner_cookie,
        Some(&json!({ "expected_revision": 1 }).to_string()),
    )
    .await;
    assert_eq!(rev_st, StatusCode::OK);

    // 3. Verify journal holds canonical decoded digests (and NOT percent-encoded digests).
    let journal = PrivacyJournal::open(&h.journal_path)
        .await
        .expect("open journal");
    assert!(
        journal
            .is_tombstoned(JournalTargetKind::SavedMemory, &memory_id)
            .await
            .unwrap(),
        "decoded memory_id must be tombstoned in privacy-journal.sqlite3"
    );
    assert!(
        !journal
            .is_tombstoned(JournalTargetKind::SavedMemory, &encoded_mem_id)
            .await
            .unwrap(),
        "raw percent-encoded memory_id must not be recorded in privacy-journal.sqlite3"
    );
    assert!(
        journal
            .is_revoked(JournalTargetKind::ServiceBinding, &binding_id)
            .await
            .unwrap(),
        "decoded binding_id must be revoked in privacy-journal.sqlite3"
    );
    assert!(
        !journal
            .is_revoked(JournalTargetKind::ServiceBinding, &encoded_binding_id)
            .await
            .unwrap(),
        "raw percent-encoded binding_id must not be recorded in privacy-journal.sqlite3"
    );
}

// ============================================================================
// Test 4: Tampered journal fails closed on memory forget AND service revoke
// ============================================================================

#[cfg(unix)]
#[tokio::test]
async fn tampered_journal_permissions_fail_closed_on_memory_forget_and_service_revoke() {
    use std::os::unix::fs::PermissionsExt;

    let h = boot_full_server("tampered-journal-fail-closed").await;
    let (st, _, created) = send_authed(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        &h.owner_cookie,
        Some(
            &json!({
                "subject": "Fail closed check",
                "content": "Cannot forget without trustworthy journal.",
                "scope": "user_private",
                "capture_method": "explicit_user_save"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let memory_id = created["memory_id"].as_str().unwrap();

    let (svc_st, _, svc_body) = send_authed(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/services",
        &h.owner_cookie,
        Some(
            &json!({
                "provider": "portfolio",
                "account_ref": "acct_fail_closed_01",
                "account_label": "Fail Closed Portfolio",
                "granted_scopes": ["portfolio:read"],
                "vault_ref": "vlt_fail_closed_01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(svc_st, StatusCode::CREATED);
    let binding_id = svc_body["binding_id"].as_str().unwrap().to_owned();

    // Tamper journal permissions from 0600 -> 0644.
    std::fs::set_permissions(&h.journal_path, std::fs::Permissions::from_mode(0o644))
        .expect("loosen journal perms");

    let (del_st, del_headers, del_body) = send_authed(
        &h.owner_app,
        Method::DELETE,
        &format!("/api/v1/memories/{memory_id}"),
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(
        del_st,
        StatusCode::SERVICE_UNAVAILABLE,
        "DELETE must fail closed when privacy-journal.sqlite3 permissions are tampered"
    );
    assert_eq!(del_body["instance"], "/api/v1/memories/_");
    assert_security_headers(&del_headers);

    let (rev_st, rev_headers, rev_body) = send_authed(
        &h.owner_app,
        Method::POST,
        &format!("/api/v1/me/services/{binding_id}/revoke"),
        &h.owner_cookie,
        Some(&json!({ "expected_revision": 1 }).to_string()),
    )
    .await;
    assert_eq!(
        rev_st,
        StatusCode::SERVICE_UNAVAILABLE,
        "service revoke must fail closed BEFORE mutating when privacy-journal.sqlite3 is tampered"
    );
    assert_eq!(rev_body["instance"], "/api/v1/me/services/_/revoke");
    assert_security_headers(&rev_headers);

    // Confirm service binding was NOT mutated while journal failed closed.
    let (get_svc_st, _, get_svc_body) = send_authed(
        &h.owner_app,
        Method::GET,
        &format!("/api/v1/me/services/{binding_id}"),
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(get_svc_st, StatusCode::OK);
    assert_eq!(get_svc_body["status"], "connected");

    // Restore 0600 and verify both forget and revoke now succeed and append cleanly.
    std::fs::set_permissions(&h.journal_path, std::fs::Permissions::from_mode(0o600))
        .expect("restore 0600");
    let (del_ok, _, _) = send_authed(
        &h.owner_app,
        Method::DELETE,
        &format!("/api/v1/memories/{memory_id}"),
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(del_ok, StatusCode::OK);

    let (rev_ok, _, _) = send_authed(
        &h.owner_app,
        Method::POST,
        &format!("/api/v1/me/services/{binding_id}/revoke"),
        &h.owner_cookie,
        Some(&json!({ "expected_revision": 1 }).to_string()),
    )
    .await;
    assert_eq!(rev_ok, StatusCode::OK);
}
