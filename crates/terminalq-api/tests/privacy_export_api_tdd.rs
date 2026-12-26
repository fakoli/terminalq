//! Authenticated HTTP and OpenAPI schema validation TDD tests for memory
//! correction (`POST /api/v1/memories/{memory_id}/correct`), recall exclusion
//! (`PATCH /api/v1/memories/{memory_id}`) and canonical versioned JSON +
//! Markdown companion export (`POST /api/v1/me/exports`)
//! (`terminalq-04-memory-services:T409`).

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use terminalq_api::auth::{AuthState, SessionPrincipal};
use terminalq_api::config::Mode;
use terminalq_api::memory_routes::MemoryRoutesState;
use terminalq_api::privacy_lifecycle_routes::{
    PrivacyLifecycleRoutesState, compose_memory_lifecycle_router,
};
use terminalq_api::routes;
use terminalq_api::services_disclosure_routes::{
    PROBLEM_SAFE_DETAIL_PRIVACY_CONFLICT, PROBLEM_SAFE_TITLE_PRIVACY_CONFLICT,
    PROBLEM_SAFE_TYPE_PRIVACY_CONFLICT,
};
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::memory::MemoryScope;
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyMode,
    PolicyService, PrincipalRole, ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::memory_lifecycle::MemoryLifecycleStore;
use terminalq_store::memory_store::{MemoryRecallRequest, MemoryStore, ProposeSuggestionRequest};
use terminalq_store::startup;
use tower::ServiceExt;

const OPENAPI_YAML: &str = include_str!("../../../contracts/openapi.yaml");

const SECRET_OWNER: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const SECRET_MEMBER: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const SECRET_BOT: &str = "3333333333333333333333333333333333333333333333333333333333333333";
const LOOPBACK_HOST: &str = "127.0.0.1:7313";
const LOOPBACK_ORIGIN: &str = "http://127.0.0.1:7313";
const T0: &str = "2026-01-15T14:00:00Z";
const T0_MS: u64 = 1_768_485_600_000;
const T0_SECS: i64 = 1_768_485_600;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct LifecycleApiHarness {
    owner_app: Router,
    owner_lifecycle_state: PrivacyLifecycleRoutesState,
    member_app: Router,
    bot_app: Router,
    memory_store: MemoryStore,
    lifecycle_store: MemoryLifecycleStore,
    pool: sqlx::SqlitePool,
    clock_secs: Arc<AtomicI64>,
    owner_cookie: String,
    member_cookie: String,
    bot_cookie: String,
    root: PathBuf,
}

impl Drop for LifecycleApiHarness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn owner_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_owner_human",
        kind: "human",
        display_name: "Demo Owner",
        role: "owner",
        owner_principal_id: None,
    }
}

fn member_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_member_human",
        kind: "human",
        display_name: "Room Member",
        role: "member",
        owner_principal_id: None,
    }
}

fn bot_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "bot_desk_wire",
        kind: "bot",
        display_name: "Desk Wire",
        role: "member",
        owner_principal_id: Some("prn_owner_human"),
    }
}

async fn bootstrap_cookie(auth: &AuthState, secret: &str) -> String {
    let app = routes::router(auth.clone());
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/session/bootstrap")
        .header(HOST, LOOPBACK_HOST)
        .header(ORIGIN, LOOPBACK_ORIGIN)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "secret": secret }).to_string()))
        .expect("bootstrap request");
    let res = app.oneshot(req).await.expect("bootstrap response");
    assert_eq!(res.status(), StatusCode::OK);
    let set_cookie = res
        .headers()
        .get(SET_COOKIE)
        .expect("Set-Cookie header")
        .to_str()
        .expect("valid header");
    set_cookie.split(';').next().unwrap().to_owned()
}

async fn boot_harness(label: &str) -> LifecycleApiHarness {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-lifecycle-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create temp dir");
    let db_path = root.join("store.sqlite3");
    let pool = startup::open_local(&db_path, false)
        .await
        .expect("init store");

    for (id, kind, name) in [
        ("prn_owner_human", "human", "Demo Owner"),
        ("prn_member_human", "human", "Room Member"),
        ("bot_desk_wire", "bot", "Desk Wire"),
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
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_desk_shared', 'prn_owner_human', 'Shared Desk', ?)",
    )
    .bind(T0)
    .execute(&pool)
    .await
    .expect("seed room");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES ('room_desk_shared', 'prn_owner_human', 'owner'),
                ('room_desk_shared', 'prn_member_human', 'member'),
                ('room_desk_shared', 'bot_desk_wire', 'member')",
    )
    .execute(&pool)
    .await
    .expect("seed room members");
    sqlx::query(
        "UPDATE room_privacy_policies
         SET memory_capture_mode = 'suggest_only',
             memory_recall_enabled = 1
         WHERE room_id = 'room_desk_shared'",
    )
    .execute(&pool)
    .await
    .expect("configure room policy");

    let memory_store = MemoryStore::new(pool.clone(), PolicyMode::Synthetic);
    let lifecycle_store = MemoryLifecycleStore::new(memory_store.clone());

    let clock_secs = Arc::new(AtomicI64::new(T0_SECS));
    let make_clock = |clock: Arc<AtomicI64>| {
        move || {
            let secs = clock.load(Ordering::Relaxed);
            DateTime::<Utc>::from_timestamp(secs, 0).expect("valid ts")
        }
    };

    let owner_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_OWNER,
        Mode::Synthetic,
        owner_principal(),
    );
    let member_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_MEMBER,
        Mode::Synthetic,
        member_principal(),
    );
    let bot_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_BOT,
        Mode::Synthetic,
        bot_principal(),
    );

    let owner_cookie = bootstrap_cookie(&owner_auth, SECRET_OWNER).await;
    let member_cookie = bootstrap_cookie(&member_auth, SECRET_MEMBER).await;
    let bot_cookie = bootstrap_cookie(&bot_auth, SECRET_BOT).await;

    let build_app = |auth: AuthState| -> (Router, PrivacyLifecycleRoutesState) {
        let mem_state = MemoryRoutesState::new(auth.clone(), memory_store.clone())
            .with_clock(make_clock(Arc::clone(&clock_secs)));
        let life_state = PrivacyLifecycleRoutesState::new(auth, lifecycle_store.clone())
            .with_clock(make_clock(Arc::clone(&clock_secs)));
        let app = compose_memory_lifecycle_router(mem_state, life_state.clone());
        (app, life_state)
    };

    let (owner_app, owner_lifecycle_state) = build_app(owner_auth);
    let (member_app, _) = build_app(member_auth);
    let (bot_app, _) = build_app(bot_auth);

    LifecycleApiHarness {
        owner_app,
        owner_lifecycle_state,
        member_app,
        bot_app,
        memory_store,
        lifecycle_store,
        pool,
        clock_secs,
        owner_cookie,
        member_cookie,
        bot_cookie,
        root,
    }
}

fn resolved_human(id: &str, name: &str, role: PrincipalRole) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let principal =
        Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Human, name).unwrap();
    let identity =
        CallerIdentity::authenticated_human(principal, format!("sess_{id}"), role).unwrap();
    policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(identity),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Memory,
            operation: OperationKind::Read,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: T0_MS,
        })
        .unwrap()
        .0
}

fn resolved_bot(bot_id: &str, owner_id: &str, room_id: &str, run_id: &str) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let bot_principal = Principal::new(
        PrincipalId::parse(bot_id).unwrap(),
        PrincipalKind::Bot,
        "Desk Wire",
    )
    .unwrap();
    let owner_principal = Principal::new(
        PrincipalId::parse(owner_id).unwrap(),
        PrincipalKind::Human,
        "Demo Owner",
    )
    .unwrap();
    let attr = BotActionAttribution::new(
        bot_principal,
        BotId::parse(bot_id).unwrap(),
        owner_principal,
        format!("sess_{bot_id}"),
        PrincipalRole::Member,
        RoomId::parse(room_id).unwrap(),
        BotRunId::parse(run_id).unwrap(),
    )
    .unwrap();
    policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(CallerIdentity::Bot(attr)),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Memory,
            operation: OperationKind::Read,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: T0_MS,
        })
        .unwrap()
        .0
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
    for (name, val) in extra_headers {
        builder = builder.header(*name, *val);
    }
    let req = builder
        .body(Body::from(body.unwrap_or("").to_owned()))
        .expect("build request");
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .expect("read body");
    let json: Value = serde_json::from_slice(&bytes).expect("valid JSON response");
    (status, headers, json)
}

fn assert_no_store_headers(headers: &axum::http::HeaderMap) {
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

fn assert_privacy_conflict(
    status: StatusCode,
    headers: &axum::http::HeaderMap,
    body: &Value,
    expected_code: &str,
) {
    assert_eq!(status, StatusCode::CONFLICT);
    assert_no_store_headers(headers);
    assert_eq!(
        headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );
    assert_eq!(body["type"], PROBLEM_SAFE_TYPE_PRIVACY_CONFLICT);
    assert_eq!(body["title"], PROBLEM_SAFE_TITLE_PRIVACY_CONFLICT);
    assert_eq!(body["status"], 409);
    assert_eq!(body["detail"], PROBLEM_SAFE_DETAIL_PRIVACY_CONFLICT);
    assert_eq!(body["code"], expected_code);
    assert!(body.get("errors").is_none());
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

/// Validates `MemoryItem` strictly against `contracts/openapi.yaml#/components/schemas/MemoryItem`.
fn assert_openapi_memory_item(value: &Value) {
    assert!(
        OPENAPI_YAML.contains("    MemoryItem:\n"),
        "contracts/openapi.yaml missing MemoryItem schema"
    );
    let obj = value.as_object().expect("MemoryItem must be object");
    let required_keys: BTreeSet<&str> = [
        "memory_id",
        "owner_principal_id",
        "subject",
        "content",
        "scope",
        "visibility",
        "author_principal_id",
        "origin_evidence_ref",
        "capture_method",
        "confidence",
        "confirmation_status",
        "status",
        "excluded_from_recall",
        "version",
        "revision",
        "policy_version",
        "supersedes_memory_id",
        "superseded_by_memory_id",
        "room_id",
        "bot_id",
        "expires_at",
        "created_at",
        "updated_at",
    ]
    .into_iter()
    .collect();
    let mut allowed_keys = required_keys.clone();
    allowed_keys.insert("recall_count");

    let actual_keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    for req in &required_keys {
        assert!(actual_keys.contains(req), "MemoryItem missing `{req}`");
    }
    for key in &actual_keys {
        assert!(
            allowed_keys.contains(key),
            "MemoryItem has undeclared field `{key}` (additionalProperties: false)"
        );
    }

    assert!(is_contract_identifier(obj["memory_id"].as_str().unwrap()));
    assert!(is_contract_identifier(
        obj["owner_principal_id"].as_str().unwrap()
    ));
    assert!(is_contract_identifier(
        obj["author_principal_id"].as_str().unwrap()
    ));
    assert!((1..=200).contains(&obj["subject"].as_str().unwrap().chars().count()));
    assert!((1..=4000).contains(&obj["content"].as_str().unwrap().chars().count()));
    let scope = obj["scope"].as_str().unwrap();
    assert!(["user_private", "user_bot", "room_shared", "room_bot"].contains(&scope));
    match scope {
        "user_private" => {
            assert!(obj["room_id"].is_null());
            assert!(obj["bot_id"].is_null());
        }
        "user_bot" => {
            assert!(obj["room_id"].is_null());
            assert!(is_contract_identifier(obj["bot_id"].as_str().unwrap()));
        }
        "room_shared" => {
            assert!(is_contract_identifier(obj["room_id"].as_str().unwrap()));
            assert!(obj["bot_id"].is_null());
        }
        "room_bot" => {
            assert!(is_contract_identifier(obj["room_id"].as_str().unwrap()));
            assert!(is_contract_identifier(obj["bot_id"].as_str().unwrap()));
        }
        _ => unreachable!(),
    }
    let conf = obj["confidence"].as_f64().unwrap();
    assert!((0.0..=1.0).contains(&conf));
    assert!(obj["version"].as_u64().unwrap() >= 1);
    assert!(obj["revision"].as_u64().unwrap() >= 1);
    assert!(obj["policy_version"].as_u64().unwrap() >= 1);
    assert!(obj["excluded_from_recall"].is_boolean());
    assert!(is_contract_timestamp(obj["created_at"].as_str().unwrap()));
    assert!(is_contract_timestamp(obj["updated_at"].as_str().unwrap()));
    for nullable_id in [
        "origin_evidence_ref",
        "supersedes_memory_id",
        "superseded_by_memory_id",
    ] {
        assert!(
            obj[nullable_id].is_null()
                || obj[nullable_id]
                    .as_str()
                    .is_some_and(is_contract_identifier),
            "invalid nullable identifier {nullable_id}"
        );
    }
    assert!(
        obj["expires_at"].is_null()
            || obj["expires_at"]
                .as_str()
                .is_some_and(is_contract_timestamp)
    );
}

/// Validates `MemoryLineageEdge` strictly against `contracts/openapi.yaml#/components/schemas/MemoryLineageEdge`.
fn assert_openapi_lineage_edge(value: &Value) {
    assert!(
        OPENAPI_YAML.contains("    MemoryLineageEdge:\n"),
        "contracts/openapi.yaml missing MemoryLineageEdge schema"
    );
    let obj = value.as_object().expect("MemoryLineageEdge must be object");
    let expected_keys: BTreeSet<&str> = [
        "memory_id",
        "version",
        "supersedes_memory_id",
        "origin_evidence_ref",
        "recorded_at",
    ]
    .into_iter()
    .collect();
    let actual_keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(
        actual_keys, expected_keys,
        "MemoryLineageEdge keys must exactly match contracts/openapi.yaml"
    );
    assert!(is_contract_identifier(obj["memory_id"].as_str().unwrap()));
    assert!(obj["version"].as_u64().unwrap() >= 1);
    assert!(
        obj["supersedes_memory_id"].is_null()
            || obj["supersedes_memory_id"]
                .as_str()
                .is_some_and(is_contract_identifier)
    );
    assert!(
        obj["origin_evidence_ref"].is_null()
            || obj["origin_evidence_ref"]
                .as_str()
                .is_some_and(is_contract_identifier)
    );
    assert!(is_contract_timestamp(obj["recorded_at"].as_str().unwrap()));
}

/// Validates `MemoryCorrectionResult` strictly against `contracts/openapi.yaml#/components/schemas/MemoryCorrectionResult`.
fn assert_openapi_correction_result(value: &Value) {
    assert!(
        OPENAPI_YAML.contains("    MemoryCorrectionResult:\n"),
        "contracts/openapi.yaml missing MemoryCorrectionResult schema"
    );
    let obj = value
        .as_object()
        .expect("MemoryCorrectionResult must be object");
    let expected_keys: BTreeSet<&str> = ["superseded_memory", "current_memory", "corrected_at"]
        .into_iter()
        .collect();
    let actual_keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(actual_keys, expected_keys);
    assert_openapi_memory_item(&obj["superseded_memory"]);
    assert_openapi_memory_item(&obj["current_memory"]);
    assert!(is_contract_timestamp(obj["corrected_at"].as_str().unwrap()));
}

/// Validates `PrivacyExport` strictly against `contracts/openapi.yaml#/components/schemas/PrivacyExport`.
fn assert_openapi_privacy_export(value: &Value, expected_format: &str) {
    assert!(
        OPENAPI_YAML.contains("    PrivacyExport:\n"),
        "contracts/openapi.yaml missing PrivacyExport schema"
    );
    assert!(
        OPENAPI_YAML.contains("    PrivacyExportFormat:\n"),
        "contracts/openapi.yaml missing PrivacyExportFormat schema"
    );
    assert_no_credential_shaped_keys(value);

    let obj = value.as_object().expect("PrivacyExport must be object");
    let expected_keys: BTreeSet<&str> = [
        "export_id",
        "schema_version",
        "owner_principal_id",
        "format",
        "exported_at",
        "memory_count",
        "items",
        "lineage",
        "markdown_companion",
        "excluded_forgotten_count",
        "vault_values_excluded",
    ]
    .into_iter()
    .collect();
    let actual_keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(
        actual_keys, expected_keys,
        "PrivacyExport keys must exactly match contracts/openapi.yaml"
    );

    assert!(is_contract_identifier(obj["export_id"].as_str().unwrap()));
    assert_eq!(obj["schema_version"], json!("1.0"));
    assert!(is_contract_identifier(
        obj["owner_principal_id"].as_str().unwrap()
    ));
    assert_eq!(obj["format"], json!(expected_format));
    assert!(is_contract_timestamp(obj["exported_at"].as_str().unwrap()));
    assert_eq!(obj["vault_values_excluded"], json!(true));
    assert!(obj["excluded_forgotten_count"].as_u64().is_some());

    let items = obj["items"].as_array().expect("items array");
    assert_eq!(obj["memory_count"].as_u64().unwrap(), items.len() as u64);
    for item in items {
        assert_openapi_memory_item(item);
        assert_ne!(item["status"], json!("forgotten"));
        assert_ne!(item["status"], json!("forgetting"));
        assert_ne!(item["visibility"], json!("deleted"));
    }

    let lineage = obj["lineage"].as_array().expect("lineage array");
    for edge in lineage {
        assert_openapi_lineage_edge(edge);
    }

    match expected_format {
        "json" => assert!(
            obj["markdown_companion"].is_null(),
            "format=json requires markdown_companion: null"
        ),
        "json_with_markdown" => {
            let md = obj["markdown_companion"]
                .as_str()
                .expect("format=json_with_markdown requires string markdown_companion");
            assert!(
                !md.is_empty(),
                "markdown_companion must satisfy minLength: 1"
            );
        }
        other => panic!("unexpected format {other}"),
    }
}

#[tokio::test]
async fn enforces_cookie_auth_loopback_host_origin_no_store_bot_403_and_duplicate_json_key_400() {
    let h = boot_harness("guards").await;
    let valid_body = r#"{"format":"json"}"#;

    // 1. Missing session cookie -> 401.
    let (st, hdr, body) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        None,
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(valid_body),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_no_store_headers(&hdr);
    assert_eq!(body["status"], 401);

    // 2. Non-loopback Host -> 403.
    let (st, hdr, _) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        Some(&h.owner_cookie),
        Some("evil.example.test:7313"),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(valid_body),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_no_store_headers(&hdr);

    // 3. Missing Origin on POST -> 403.
    let (st, hdr, _) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        Some("application/json"),
        &[],
        Some(valid_body),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_no_store_headers(&hdr);

    // 4. Cross-origin Origin -> 403.
    let (st, hdr, _) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some("http://127.0.0.1:9999"),
        Some("application/json"),
        &[],
        Some(valid_body),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_no_store_headers(&hdr);

    // 5. Client-supplied spoofing header -> 403.
    let (st, hdr, _) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[("x-user-id", "prn_member_human")],
        Some(valid_body),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_no_store_headers(&hdr);

    // 6. Bot caller -> 403 even on malformed JSON, wrong Content-Type or extra query params.
    for (uri, ct, payload) in [
        ("/api/v1/me/exports", Some("application/json"), valid_body),
        (
            "/api/v1/me/exports",
            Some("application/json"),
            r#"{"format":"json","format":"xml"}"#,
        ),
        ("/api/v1/me/exports?extra=1", Some("text/plain"), "not-json"),
    ] {
        let (st, hdr, _) = send_raw(
            &h.bot_app,
            Method::POST,
            uri,
            Some(&h.bot_cookie),
            Some(LOOPBACK_HOST),
            Some(LOOPBACK_ORIGIN),
            ct,
            &[],
            Some(payload),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "bot request to {uri} must fail closed with 403 before payload validation"
        );
        assert_no_store_headers(&hdr);
    }

    // 7. Duplicate JSON keys -> 400 ValidationProblem (never 422).
    let (st, hdr, body) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(r#"{"format":"json","format":"json_with_markdown"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_no_store_headers(&hdr);
    assert_eq!(body["errors"][0]["code"], "duplicate_key");

    // 8. Query params, unknown fields, invalid format, empty/duplicate/null scopes -> 400.
    for (uri, payload) in [
        ("/api/v1/me/exports?extra=1", r#"{"format":"json"}"#),
        ("/api/v1/me/exports", r#"{"format":"json","unknown":1}"#),
        ("/api/v1/me/exports", r#"{"format":"xml"}"#),
        ("/api/v1/me/exports", r#"{"format":"json","scopes":[]}"#),
        ("/api/v1/me/exports", r#"{"format":"json","scopes":null}"#),
        (
            "/api/v1/me/exports",
            r#"{"format":"json","scopes":["user_private","user_private"]}"#,
        ),
        (
            "/api/v1/me/exports",
            r#"{"format":"json","include_superseded":null}"#,
        ),
        (
            "/api/v1/me/exports",
            r#"{"format":"json","idempotency_key":"short"}"#,
        ),
    ] {
        let (st, hdr, body) = send_raw(
            &h.owner_app,
            Method::POST,
            uri,
            Some(&h.owner_cookie),
            Some(LOOPBACK_HOST),
            Some(LOOPBACK_ORIGIN),
            Some("application/json"),
            &[],
            Some(payload),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "invalid payload {payload} at {uri} must return 400 (got {st}, body={body})"
        );
        assert_no_store_headers(&hdr);
    }
}

#[tokio::test]
async fn http_correction_supersession_lineage_concurrent_409_and_fts5_citations() {
    let h = boot_harness("correct-http").await;
    let bot = resolved_bot(
        "bot_desk_wire",
        "prn_owner_human",
        "room_desk_shared",
        "run_http_sug_01",
    );

    // 1. Propose and accept a bot suggestion via HTTP -> v1 memory.
    let suggestion = h
        .memory_store
        .propose_suggestion(
            &bot,
            ProposeSuggestionRequest {
                suggestion_id: Some("sug_http_01".to_owned()),
                owner_principal_id: PrincipalId::parse("prn_owner_human").unwrap(),
                proposing_bot_display_name: "Desk Wire".to_owned(),
                origin_evidence_ref: ResourceId::parse("ev_http_origin_01").unwrap(),
                proposed_subject: "Dividend focus".to_owned(),
                proposed_content: "Prefer dividend growers with 5-year payout stability."
                    .to_owned(),
                proposed_scope: MemoryScope::RoomShared,
                proposed_room_id: Some(RoomId::parse("room_desk_shared").unwrap()),
                proposed_bot_id: None,
                confidence: 0.88,
                expires_at: None,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("propose suggestion");

    let (st, hdr, decided) = send_raw(
        &h.owner_app,
        Method::POST,
        &format!(
            "/api/v1/memories/suggestions/{}/decide",
            suggestion.suggestion_id
        ),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(r#"{"decision":"accept","expected_revision":1}"#),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_no_store_headers(&hdr);
    let v1_id = decided["created_memory"]["memory_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. Correct accepted memory via POST /api/v1/memories/{id}/correct -> v2.
    h.clock_secs.store(T0_SECS + 60, Ordering::Relaxed);
    let (st, hdr, corrected) = send_raw(
        &h.owner_app,
        Method::POST,
        &format!("/api/v1/memories/{v1_id}/correct"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(
            r#"{"expected_revision":1,"corrected_content":"Prefer dividend growers with 10-year payout stability."}"#,
        ),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_no_store_headers(&hdr);
    assert_openapi_correction_result(&corrected);
    assert_eq!(corrected["superseded_memory"]["memory_id"], json!(v1_id));
    assert_eq!(
        corrected["superseded_memory"]["status"],
        json!("superseded")
    );
    assert_eq!(corrected["current_memory"]["version"], json!(2));
    assert_eq!(
        corrected["current_memory"]["supersedes_memory_id"],
        json!(v1_id)
    );
    assert_eq!(
        corrected["current_memory"]["origin_evidence_ref"],
        json!("ev_http_origin_01")
    );
    let v2_id = corrected["current_memory"]["memory_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 3. FTS5 search and recall surface ONLY v2 (never v1) and cite v2.
    let (st, _, search) = send_raw(
        &h.owner_app,
        Method::GET,
        "/api/v1/memories?q=dividend+payout+stability",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let items = search["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["memory_id"], json!(v2_id));
    assert_eq!(items[0]["version"], json!(2));

    let recall = h
        .memory_store
        .recall_memories(
            &bot,
            MemoryRecallRequest {
                query: "dividend payout stability".to_owned(),
                room_id: Some(RoomId::parse("room_desk_shared").unwrap()),
                scope: None,
                limit: Some(10),
                execution_id: Some(BotRunId::parse("run_http_recall_v2").unwrap()),
                now: "2026-01-15T14:01:00Z".to_owned(),
                timestamp_epoch_ms: (T0_SECS as u64 + 60) * 1000,
            },
        )
        .await
        .expect("recall v2");
    assert_eq!(recall.items.len(), 1);
    assert_eq!(recall.items[0].citation.memory_id, v2_id);
    assert_eq!(recall.items[0].citation.version, 2);

    // 4. Historical conclusion on v1 remains preserved and inspectable.
    let (st, _, hist) = send_raw(
        &h.owner_app,
        Method::GET,
        &format!("/api/v1/memories/{v1_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        hist["content"],
        json!("Prefer dividend growers with 5-year payout stability.")
    );
    assert_eq!(hist["superseded_by_memory_id"], json!(v2_id));

    // 5. Concurrent conflicting corrections on v2 -> one 201 (v3) and one 409 PrivacyConflictProblem.
    h.clock_secs.store(T0_SECS + 120, Ordering::Relaxed);
    let uri = format!("/api/v1/memories/{v2_id}/correct");
    let body_a = r#"{"expected_revision":1,"corrected_content":"Prefer dividend growers with 15-year payout stability."}"#;
    let body_b = r#"{"expected_revision":1,"corrected_content":"Prefer dividend growers with 20-year payout stability."}"#;
    let (res_a, res_b) = tokio::join!(
        send_raw(
            &h.owner_app,
            Method::POST,
            &uri,
            Some(&h.owner_cookie),
            Some(LOOPBACK_HOST),
            Some(LOOPBACK_ORIGIN),
            Some("application/json"),
            &[],
            Some(body_a),
        ),
        send_raw(
            &h.owner_app,
            Method::POST,
            &uri,
            Some(&h.owner_cookie),
            Some(LOOPBACK_HOST),
            Some(LOOPBACK_ORIGIN),
            Some("application/json"),
            &[],
            Some(body_b),
        ),
    );

    let (win, lose) = if res_a.0 == StatusCode::CREATED {
        (res_a, res_b)
    } else {
        (res_b, res_a)
    };
    assert_eq!(win.0, StatusCode::CREATED);
    assert_openapi_correction_result(&win.2);
    assert_eq!(win.2["current_memory"]["version"], json!(3));
    assert_privacy_conflict(lose.0, &lose.1, &lose.2, "stale_revision");
}

#[tokio::test]
async fn http_patch_exclusion_omits_from_recall_immediately_and_preserves_audit_until_forgotten() {
    let h = boot_harness("exclude-http").await;
    let owner = resolved_human("prn_owner_human", "Demo Owner", PrincipalRole::Owner);

    // 1. Save a private memory via HTTP POST /api/v1/memories.
    let (st, _, created) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(
            r#"{"subject":"Macro hedge note","content":"Review treasury inflation hedge quarterly.","scope":"user_private"}"#,
        ),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let mem_id = created["memory_id"].as_str().unwrap().to_owned();

    // 2. Recall while active so recall audit history exists.
    let recalled = h
        .memory_store
        .recall_memories(
            &owner,
            MemoryRecallRequest {
                query: "treasury inflation hedge".to_owned(),
                room_id: None,
                scope: None,
                limit: Some(10),
                execution_id: None,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("recall before exclusion");
    assert_eq!(recalled.items.len(), 1);

    // 3. Exclude via HTTP PATCH /api/v1/memories/{memory_id}.
    h.clock_secs.store(T0_SECS + 60, Ordering::Relaxed);
    let (st, hdr, patched) = send_raw(
        &h.owner_app,
        Method::PATCH,
        &format!("/api/v1/memories/{mem_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(r#"{"expected_revision":1,"excluded_from_recall":true}"#),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_no_store_headers(&hdr);
    assert_openapi_memory_item(&patched);
    assert_eq!(patched["status"], json!("excluded"));
    assert_eq!(patched["excluded_from_recall"], json!(true));

    // 4. Retrieval immediately omits it.
    let (st, _, list_default) = send_raw(
        &h.owner_app,
        Method::GET,
        "/api/v1/memories?q=treasury+inflation+hedge",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list_default["items"].as_array().unwrap().len(), 0);

    let recall_after = h
        .memory_store
        .recall_memories(
            &owner,
            MemoryRecallRequest {
                query: "treasury inflation hedge".to_owned(),
                room_id: None,
                scope: None,
                limit: Some(10),
                execution_id: None,
                now: "2026-01-15T14:01:00Z".to_owned(),
                timestamp_epoch_ms: (T0_SECS as u64 + 60) * 1000,
            },
        )
        .await
        .expect("recall after exclusion");
    assert!(recall_after.items.is_empty());

    // 5. Inspection and audit history remain preserved until forgotten.
    let (st, _, detail) = send_raw(
        &h.owner_app,
        Method::GET,
        &format!("/api/v1/memories/{mem_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["status"], json!("excluded"));
    assert_eq!(detail["recall_count"], json!(1));

    let inspected = h
        .lifecycle_store
        .inspect_memory(
            &owner,
            &mem_id,
            "2026-01-15T14:01:00Z",
            (T0_SECS as u64 + 60) * 1000,
        )
        .await
        .expect("inspect excluded memory audit");
    assert!(
        inspected
            .recall_audit
            .iter()
            .any(|a| a.authorization_outcome == "allowed")
    );

    // 6. Forgetting removes inspectability (404).
    let (st, _, _) = send_raw(
        &h.owner_app,
        Method::DELETE,
        &format!("/api/v1/memories/{mem_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, _) = send_raw(
        &h.owner_app,
        Method::GET,
        &format!("/api/v1/memories/{mem_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn http_post_me_exports_validates_openapi_json_markdown_isolation_and_idempotency_revocation()
{
    let h = boot_harness("exports-http").await;

    // Seed owner's service binding canary (`vault_ref` must never appear in export).
    sqlx::query(
        "INSERT INTO service_bindings (
             binding_id, owner_principal_id, provider, account_ref, account_label,
             granted_scopes_json, read_only, status, vault_ref, vault_status,
             processing_policy_json, created_at, updated_at
         ) VALUES (
             'bnd_export_canary', 'prn_owner_human', 'portfolio', 'acct_broker_canary_01',
             'Personal Broker', '[\"portfolio:read\"]', 1, 'connected',
             'vlt_export_canary_99', 'available',
             '{\"local_only\":true}', ?, ?
         )",
    )
    .bind(T0)
    .bind(T0)
    .execute(&h.pool)
    .await
    .expect("seed service binding canary");

    // 1. Owner creates a memory and corrects it (v1 -> v2).
    let (st, _, m1) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(
            r#"{"subject":"Risk tolerance","content":"Limit single equity exposure to 10 percent.","scope":"user_private","origin_evidence_ref":"ev_risk_01"}"#,
        ),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let m1_id = m1["memory_id"].as_str().unwrap().to_owned();

    h.clock_secs.store(T0_SECS + 30, Ordering::Relaxed);
    let (st, _, c1) = send_raw(
        &h.owner_app,
        Method::POST,
        &format!("/api/v1/memories/{m1_id}/correct"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(
            r#"{"expected_revision":1,"corrected_content":"Limit single equity exposure to 8 percent."}"#,
        ),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let m1_v2_id = c1["current_memory"]["memory_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. Owner creates a second memory and excludes it.
    let (st, _, m2) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(
            r#"{"subject":"Excluded note","content":"Temporarily excluded research preference.","scope":"user_private"}"#,
        ),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let m2_id = m2["memory_id"].as_str().unwrap().to_owned();
    let (st, _, _) = send_raw(
        &h.owner_app,
        Method::PATCH,
        &format!("/api/v1/memories/{m2_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(r#"{"expected_revision":1,"excluded_from_recall":true}"#),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 3. Owner creates a third memory and forgets it immediately.
    let (st, _, m3) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(
            r#"{"subject":"CANARY_HTTP_FORGOTTEN_111","content":"CANARY_HTTP_FORGOTTEN_BODY_111","scope":"user_private"}"#,
        ),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let m3_id = m3["memory_id"].as_str().unwrap().to_owned();
    let (st, _, _) = send_raw(
        &h.owner_app,
        Method::DELETE,
        &format!("/api/v1/memories/{m3_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 4. Member creates private + shared-room memories (must NEVER leak into Owner's export).
    let (st, _, _) = send_raw(
        &h.member_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.member_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(
            r#"{"subject":"CANARY_MEMBER_PRIVATE_222","content":"Member private memory","scope":"user_private"}"#,
        ),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _, _) = send_raw(
        &h.member_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.member_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(
            r#"{"subject":"CANARY_MEMBER_SHARED_333","content":"Member shared room memory","scope":"room_shared","room_id":"room_desk_shared"}"#,
        ),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 5. POST /api/v1/me/exports (`format: "json"`, with idempotency_key) -> OpenAPI valid.
    h.clock_secs.store(T0_SECS + 90, Ordering::Relaxed);
    let (st, hdr, export_json) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(r#"{"format":"json","idempotency_key":"idem_export_001"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_no_store_headers(&hdr);
    assert_openapi_privacy_export(&export_json, "json");
    assert_eq!(export_json["owner_principal_id"], json!("prn_owner_human"));
    assert_eq!(export_json["memory_count"], json!(1));
    assert_eq!(export_json["excluded_forgotten_count"], json!(1));
    assert_eq!(export_json["items"][0]["memory_id"], json!(m1_v2_id));
    assert_eq!(export_json["lineage"].as_array().unwrap().len(), 2);

    let serialized_json = serde_json::to_string(&export_json).unwrap();
    for forbidden in [
        "CANARY_HTTP_FORGOTTEN_111",
        "CANARY_HTTP_FORGOTTEN_BODY_111",
        m3_id.as_str(),
        "CANARY_MEMBER_PRIVATE_222",
        "CANARY_MEMBER_SHARED_333",
        "vlt_export_canary_99",
        "acct_broker_canary_01",
    ] {
        assert!(
            !serialized_json.contains(forbidden),
            "JSON export leaked forbidden string: {forbidden}"
        );
    }

    // 6. Idempotent replay returns exact same export_id; conflicting payload returns 409.
    let (st, _, replay) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(r#"{"format":"json","idempotency_key":"idem_export_001"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(replay["export_id"], export_json["export_id"]);

    let (st, hdr, conflict) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(r#"{"format":"json_with_markdown","idempotency_key":"idem_export_001"}"#),
    )
    .await;
    assert_privacy_conflict(st, &hdr, &conflict, "conflicting_idempotency_key");

    // 7. POST /api/v1/me/exports (`format: "json_with_markdown"`, include_superseded + include_excluded).
    let (st, hdr, export_md) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(
            r#"{"format":"json_with_markdown","include_superseded":true,"include_excluded":true}"#,
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_no_store_headers(&hdr);
    assert_openapi_privacy_export(&export_md, "json_with_markdown");
    assert_eq!(export_md["memory_count"], json!(3));
    let md = export_md["markdown_companion"].as_str().unwrap();
    assert!(md.contains("Limit single equity exposure to 10 percent."));
    assert!(md.contains("Limit single equity exposure to 8 percent."));
    assert!(md.contains("Excluded note"));
    for forbidden in [
        "CANARY_HTTP_FORGOTTEN_111",
        "CANARY_MEMBER_PRIVATE_222",
        "CANARY_MEMBER_SHARED_333",
        "vlt_export_canary_99",
    ] {
        assert!(!md.contains(forbidden));
    }

    // 8. Forgetting `m1_v2_id` immediately scrubs cached export payloads from RAM
    // (before any replay occurs), invalidates cached idempotency replay (409 policy_changed)
    // and fresh export excludes it cleanly.
    assert!(
        h.owner_lifecycle_state
            .has_cached_exports_for_owner("prn_owner_human"),
        "idempotent export should be cached prior to forget"
    );
    let (st, _, _) = send_raw(
        &h.owner_app,
        Method::DELETE,
        &format!("/api/v1/memories/{m1_v2_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        !h.owner_lifecycle_state
            .has_cached_exports_for_owner("prn_owner_human"),
        "DELETE /api/v1/memories/{{id}} must immediately scrub cached owner export payloads from RAM"
    );

    let (st, hdr, stale_replay) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(r#"{"format":"json","idempotency_key":"idem_export_001"}"#),
    )
    .await;
    assert_privacy_conflict(st, &hdr, &stale_replay, "policy_changed");

    let (st, hdr, fresh_export) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/me/exports",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(r#"{"format":"json"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_no_store_headers(&hdr);
    assert_openapi_privacy_export(&fresh_export, "json");
    assert_eq!(fresh_export["memory_count"], json!(0));
    assert_eq!(fresh_export["excluded_forgotten_count"], json!(2));
    assert!(
        !serde_json::to_string(&fresh_export)
            .unwrap()
            .contains(&m1_v2_id)
    );

    // 9. Member's export contains ONLY Member's own memories (zero of Owner's memories).
    let (st, hdr, member_export) = send_raw(
        &h.member_app,
        Method::POST,
        "/api/v1/me/exports",
        Some(&h.member_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        &[],
        Some(r#"{"format":"json_with_markdown"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_no_store_headers(&hdr);
    assert_openapi_privacy_export(&member_export, "json_with_markdown");
    assert_eq!(
        member_export["owner_principal_id"],
        json!("prn_member_human")
    );
    assert_eq!(member_export["memory_count"], json!(2));
    let member_str = serde_json::to_string(&member_export).unwrap();
    assert!(!member_str.contains("Risk tolerance"));
    assert!(!member_str.contains("Excluded note"));
    assert!(!member_str.contains("vlt_export_canary_99"));
}
