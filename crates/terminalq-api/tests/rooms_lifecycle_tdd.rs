//! Authenticated HTTP contract TDD tests for `/api/v1/rooms` lifecycle routes
//! (`terminalq-02-rooms:T204`).

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use terminalq_api::auth::{AuthState, SessionPrincipal};
use terminalq_api::config::Mode;
use terminalq_api::rooms_lifecycle::{
    PROBLEM_SAFE_DETAIL_ROOM_CONFLICT, PROBLEM_SAFE_TITLE_ROOM_CONFLICT,
    PROBLEM_SAFE_TYPE_ROOM_CONFLICT, RoomsLifecycleState, router_with_state,
    temporary_room_retention_preview,
};
use terminalq_api::routes;
use terminalq_store::room_lifecycle::{DEFAULT_EXPIRY_POLICY_REASON, RoomLifecycleStore};
use terminalq_store::startup;
use tower::ServiceExt;

const SECRET: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LOOPBACK_HOST: &str = "127.0.0.1:7313";
const LOOPBACK_ORIGIN: &str = "http://127.0.0.1:7313";
static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct LifecycleTestHarness {
    app: Router,
    store: RoomLifecycleStore,
    cookie: String,
    clock_epoch: Arc<AtomicI64>,
    root: PathBuf,
}

impl Drop for LifecycleTestHarness {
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

fn outsider_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_outsider_human",
        kind: "human",
        display_name: "Outsider",
        role: "member",
        owner_principal_id: None,
    }
}

async fn boot_harness(
    label: &str,
    principal: SessionPrincipal,
    initial_iso: &str,
) -> LifecycleTestHarness {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-rooms-lifecycle-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create test root");
    let db_path = root.join("store.sqlite3");
    let pool = startup::open_local(&db_path, false)
        .await
        .expect("open v5 sqlite store");
    sqlx::raw_sql(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner_human', 'human', 'Demo Owner', '2026-01-10T09:00:00Z'),
             ('prn_outsider_human', 'human', 'Outsider', '2026-01-10T09:00:00Z'),
             ('prn_quill_bot', 'bot', 'QUILL', '2026-01-10T09:00:00Z'),
             ('prn_vigil_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z');",
    )
    .execute(&pool)
    .await
    .expect("seed principals");

    let initial_ts = DateTime::parse_from_rfc3339(initial_iso)
        .expect("valid iso")
        .timestamp();
    let clock_epoch = Arc::new(AtomicI64::new(initial_ts));
    let clock_clone = Arc::clone(&clock_epoch);

    let auth = AuthState::from_bootstrap_secret_for_principal(SECRET, Mode::Synthetic, principal);
    let store = RoomLifecycleStore::new(pool);
    let state = RoomsLifecycleState::new(auth.clone(), store.clone()).with_clock(move || {
        DateTime::<Utc>::from_timestamp(clock_clone.load(Ordering::SeqCst), 0)
            .expect("valid clock timestamp")
    });
    let app = routes::router(auth).merge(router_with_state(state));
    let cookie = bootstrap_cookie(&app).await;

    LifecycleTestHarness {
        app,
        store,
        cookie,
        clock_epoch,
        root,
    }
}

async fn bootstrap_cookie(app: &Router) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, LOOPBACK_HOST)
                .header(ORIGIN, LOOPBACK_ORIGIN)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"secret":"{SECRET}"}}"#)))
                .unwrap(),
        )
        .await
        .expect("bootstrap response");
    assert_eq!(response.status(), StatusCode::OK);
    response
        .headers()
        .get(SET_COOKIE)
        .expect("session cookie")
        .to_str()
        .expect("cookie str")
        .split(';')
        .next()
        .expect("cookie pair")
        .to_string()
}

struct RawRequest<'a> {
    method: Method,
    uri: &'a str,
    host: &'a str,
    origin: Option<&'a str>,
    cookie: Option<&'a str>,
    content_type: Option<&'a str>,
    extra_header: Option<(&'a str, &'a str)>,
    body: Body,
}

async fn send_raw(app: &Router, req: RawRequest<'_>) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(req.method)
        .uri(req.uri)
        .header(HOST, req.host);
    if let Some(origin) = req.origin {
        builder = builder.header(ORIGIN, origin);
    }
    if let Some(cookie) = req.cookie {
        builder = builder.header(COOKIE, cookie);
    }
    if let Some(ct) = req.content_type {
        builder = builder.header(CONTENT_TYPE, ct);
    }
    if let Some((k, v)) = req.extra_header {
        builder = builder.header(k, v);
    }
    let response = app
        .clone()
        .oneshot(builder.body(req.body).unwrap())
        .await
        .expect("http response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 256 * 1024)
        .await
        .expect("response body bytes");
    let json: Value = serde_json::from_slice(&bytes).expect("valid JSON response body");
    (status, headers, json)
}

async fn api_json(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: &str,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let is_mutation = !matches!(method, Method::GET | Method::HEAD);
    let (ct, payload) = match body {
        Some(value) => (Some("application/json"), Body::from(value.to_string())),
        None => (None, Body::empty()),
    };
    send_raw(
        app,
        RawRequest {
            method,
            uri,
            host: LOOPBACK_HOST,
            origin: if is_mutation {
                Some(LOOPBACK_ORIGIN)
            } else {
                None
            },
            cookie: Some(cookie),
            content_type: ct,
            extra_header: None,
            body: payload,
        },
    )
    .await
}

fn assert_no_store_headers(headers: &HeaderMap) {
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
    assert!(headers.get(SET_COOKIE).is_none());
}

fn assert_room_conflict_problem(
    status: StatusCode,
    headers: &HeaderMap,
    body: &Value,
    expected_code: &str,
) {
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );
    assert_no_store_headers(headers);
    assert_eq!(body["type"], PROBLEM_SAFE_TYPE_ROOM_CONFLICT);
    assert_eq!(body["title"], PROBLEM_SAFE_TITLE_ROOM_CONFLICT);
    assert_eq!(body["status"], 409);
    assert_eq!(body["detail"], PROBLEM_SAFE_DETAIL_ROOM_CONFLICT);
    assert_eq!(body["code"], expected_code);
    assert!(body.get("errors").is_none());
}

#[tokio::test]
async fn auth_loopback_origin_host_spoofing_and_validation_fail_closed() {
    let harness = boot_harness("security", owner_principal(), "2026-01-10T09:00:00Z").await;

    // 1. Unauthenticated requests return 401 with no-store.
    let (status, headers, body) = send_raw(
        &harness.app,
        RawRequest {
            method: Method::GET,
            uri: "/api/v1/rooms",
            host: LOOPBACK_HOST,
            origin: None,
            cookie: None,
            content_type: None,
            extra_header: None,
            body: Body::empty(),
        },
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "unauthorized");

    // 2. Non-loopback Host is rejected with 403 forbidden_host.
    let (status, headers, body) = send_raw(
        &harness.app,
        RawRequest {
            method: Method::GET,
            uri: "/api/v1/rooms",
            host: "evil.example.test:7313",
            origin: None,
            cookie: Some(&harness.cookie),
            content_type: None,
            extra_header: None,
            body: Body::empty(),
        },
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "forbidden_host");

    // 3. Cross-origin or missing Origin on POST is rejected with 403 forbidden_origin.
    for bad_origin in [None, Some("http://evil.example.test:7313")] {
        let (status, headers, body) = send_raw(
            &harness.app,
            RawRequest {
                method: Method::POST,
                uri: "/api/v1/rooms",
                host: LOOPBACK_HOST,
                origin: bad_origin,
                cookie: Some(&harness.cookie),
                content_type: Some("application/json"),
                extra_header: None,
                body: Body::from(r#"{"title":"Test","profile":"general","room_kind":"persistent","idempotency_key":"sec-test-0001"}"#),
            },
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_no_store_headers(&headers);
        assert_eq!(body["code"], "forbidden_origin");
    }

    // 4. Client-supplied principal spoofing header is rejected with 403 forbidden.
    for uri in ["/api/v1/rooms", "/api/v1/room-list/events"] {
        let (status, headers, body) = send_raw(
            &harness.app,
            RawRequest {
                method: Method::GET,
                uri,
                host: LOOPBACK_HOST,
                origin: None,
                cookie: Some(&harness.cookie),
                content_type: None,
                extra_header: Some(("x-principal-id", "prn_outsider_human")),
                body: Body::empty(),
            },
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_no_store_headers(&headers);
        assert_eq!(body["code"], "forbidden");
    }

    // 5. Validation errors return HTTP 400 (never 422), closed schema, non-echoing.
    let (status, headers, body) = api_json(
        &harness.app,
        Method::POST,
        "/api/v1/rooms",
        &harness.cookie,
        Some(json!({
            "title": "Bad Room",
            "profile": "secret_token_profile",
            "room_kind": "persistent",
            "idempotency_key": "short",
            "extra_undeclared": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "validation_error");
    assert!(!body.to_string().contains("secret_token_profile"));

    // Query parameters are rejected with 400.
    let (status, headers, body) = api_json(
        &harness.app,
        Method::GET,
        "/api/v1/rooms?debug=1",
        &harness.cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "validation_error");

    // Malformed room_id path fails with 400 and never echoes untrusted path in instance.
    let (status, headers, body) = api_json(
        &harness.app,
        Method::GET,
        "/api/v1/rooms/INVALID_UPPER_ROOM",
        &harness.cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_no_store_headers(&headers);
    assert_eq!(body["instance"], "/api/v1/rooms/_");

    // Duplicate JSON object keys fail closed with 400 ValidationProblem (F014).
    let (status, headers, body) = send_raw(
        &harness.app,
        RawRequest {
            method: Method::POST,
            uri: "/api/v1/rooms",
            host: LOOPBACK_HOST,
            origin: Some(LOOPBACK_ORIGIN),
            cookie: Some(&harness.cookie),
            content_type: Some("application/json"),
            extra_header: None,
            body: Body::from(
                r#"{"title":"First","title":"Second","profile":"general","room_kind":"persistent","idempotency_key":"dup-key-test-01"}"#,
            ),
        },
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "validation_error");
    assert_eq!(body["errors"][0]["code"], "duplicate_key");

    // Overlong >128-byte preset_id fails closed with 400 ValidationProblem (F007).
    let overlong_preset = format!("preset_{}", "a".repeat(125));
    let (status, headers, body) = api_json(
        &harness.app,
        Method::POST,
        "/api/v1/rooms",
        &harness.cookie,
        Some(json!({
            "title": "Overlong Preset",
            "profile": "general",
            "room_kind": "persistent",
            "preset_id": overlong_preset,
            "idempotency_key": "overlong-preset-1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_no_store_headers(&headers);
    assert_eq!(body["errors"][0]["field"], "preset_id");
}

#[tokio::test]
async fn persistent_room_crud_idempotency_optimistic_concurrency_and_isolation_over_http() {
    let harness = boot_harness("persistent-http", owner_principal(), "2026-01-10T09:00:00Z").await;

    let create_payload = json!({
        "title": "Research Panel",
        "purpose": "Structured specialist panel.",
        "profile": "general",
        "room_kind": "persistent",
        "preset_id": "preset_panel",
        "initial_bot_principal_ids": ["prn_quill_bot", "prn_vigil_bot"],
        "reply_policy": {
            "mode": "explicit_only",
            "coordinator_principal_id": null,
            "allow_broadcast": true,
            "allow_handoffs": true
        },
        "execution_limits": {
            "max_active_turns_per_bot": 1,
            "max_bot_replies_per_message": 3,
            "max_handoff_hops": 2,
            "max_runs_per_turn": 8,
            "max_tool_calls_per_turn": 24,
            "token_budget": 64000,
            "run_timeout_seconds": 60
        },
        "idempotency_key": "http-create-0001"
    });

    // 1. POST /api/v1/rooms -> 201 Created.
    let (status, headers, created) = api_json(
        &harness.app,
        Method::POST,
        "/api/v1/rooms",
        &harness.cookie,
        Some(create_payload.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_no_store_headers(&headers);
    let room_id = created["room"]["room_id"]
        .as_str()
        .expect("room_id")
        .to_owned();
    assert_eq!(created["room"]["revision"], 1);
    assert_eq!(created["policy"]["room_kind"], "persistent");
    assert!(created["policy"].get("temporary_retention").is_none());

    // 2. Exact idempotent retry returns identical room.
    let (status, _, replayed) = api_json(
        &harness.app,
        Method::POST,
        "/api/v1/rooms",
        &harness.cookie,
        Some(create_payload),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(replayed["room"]["room_id"], room_id);

    // 3. Conflicting idempotency key returns 409 RoomConflictProblem.
    let (status, headers, conflict) = api_json(
        &harness.app,
        Method::POST,
        "/api/v1/rooms",
        &harness.cookie,
        Some(json!({
            "title": "Different Title",
            "profile": "general",
            "room_kind": "persistent",
            "idempotency_key": "http-create-0001"
        })),
    )
    .await;
    assert_room_conflict_problem(status, &headers, &conflict, "conflicting_idempotency_key");

    // 4. GET /api/v1/rooms and GET /api/v1/rooms/{room_id}.
    let (status, headers, list) = api_json(
        &harness.app,
        Method::GET,
        "/api/v1/rooms",
        &harness.cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(list["rooms"].as_array().expect("rooms array").len(), 1);
    assert_eq!(list["rooms"][0]["room_id"], room_id);

    let (status, headers, detail) = api_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}"),
        &harness.cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(detail["room"]["title"], "Research Panel");

    // 5. Stale expected_revision on PATCH returns 409 stale_revision without mutating state.
    let (status, headers, stale) = api_json(
        &harness.app,
        Method::PATCH,
        &format!("/api/v1/rooms/{room_id}"),
        &harness.cookie,
        Some(json!({
            "title": "Stale Attempt",
            "expected_revision": 0
        })),
    )
    .await;
    assert_room_conflict_problem(status, &headers, &stale, "stale_revision");
    assert_eq!(stale["instance"], format!("/api/v1/rooms/{room_id}"));

    // Verify state was NOT mutated by stale write.
    let (_, _, unchanged) = api_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}"),
        &harness.cookie,
        None,
    )
    .await;
    assert_eq!(unchanged["room"]["title"], "Research Panel");
    assert_eq!(unchanged["room"]["revision"], 1);

    // 6. Valid PATCH updates title, clears purpose and lowers limits.
    let (status, headers, updated) = api_json(
        &harness.app,
        Method::PATCH,
        &format!("/api/v1/rooms/{room_id}"),
        &harness.cookie,
        Some(json!({
            "title": "Research Panel Updated",
            "purpose": null,
            "execution_limits": {
                "max_active_turns_per_bot": 1,
                "max_bot_replies_per_message": 2,
                "max_handoff_hops": 1,
                "max_runs_per_turn": 4,
                "max_tool_calls_per_turn": 12,
                "token_budget": 16000,
                "run_timeout_seconds": 30
            },
            "expected_revision": 1,
            "expected_policy_revision": 0,
            "idempotency_key": "http-patch-0001"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(updated["room"]["title"], "Research Panel Updated");
    assert!(updated["room"]["purpose"].is_null());
    assert_eq!(updated["room"]["revision"], 2);
    assert_eq!(updated["policy"]["policy_revision"], 1);
    assert_eq!(
        updated["policy"]["execution_limits"]["run_timeout_seconds"],
        30
    );

    // 7. Outsider human receives 403 Forbidden on GET and PATCH.
    let outsider_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET,
        Mode::Synthetic,
        outsider_principal(),
    );
    let outsider_state = RoomsLifecycleState::new(outsider_auth.clone(), harness.store.clone());
    let outsider_app = routes::router(outsider_auth).merge(router_with_state(outsider_state));
    let outsider_cookie = bootstrap_cookie(&outsider_app).await;

    let (status, headers, body) = api_json(
        &outsider_app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}"),
        &outsider_cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "forbidden");
}

#[tokio::test]
async fn temporary_room_lifecycle_renew_promote_archive_and_expiry_tombstone_over_http() {
    let harness = boot_harness("temp-http", owner_principal(), "2026-01-10T09:00:00Z").await;

    // 1. Pre-creation retention exceptions preview matches D006 defaults.
    let preview = temporary_room_retention_preview(None).expect("preview");
    assert_eq!(preview.ttl_hours, 24);
    assert_eq!(preview.purge_within_minutes, 60);
    assert!(!preview.durable_memory_enabled);
    assert!(preview.backup_excluded);
    assert!(preview.tombstone_retained);

    // 2. Temporary room creation without acknowledgement returns 400.
    let (status, headers, err) = api_json(
        &harness.app,
        Method::POST,
        "/api/v1/rooms",
        &harness.cookie,
        Some(json!({
            "title": "Unacked Temp Room",
            "profile": "general",
            "room_kind": "temporary",
            "idempotency_key": "http-temp-unacked-1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_no_store_headers(&headers);
    assert_eq!(
        err["errors"][0]["field"],
        "acknowledge_temporary_exceptions"
    );

    // 3. Create temporary room A -> renew -> confirm promote -> archive.
    let (status, headers, temp_a) = api_json(
        &harness.app,
        Method::POST,
        "/api/v1/rooms",
        &harness.cookie,
        Some(json!({
            "title": "Temp Promote Candidate",
            "purpose": "Compare answers before deciding to keep.",
            "profile": "general",
            "room_kind": "temporary",
            "initial_bot_principal_ids": ["prn_quill_bot"],
            "acknowledge_temporary_exceptions": true,
            "idempotency_key": "http-temp-a-0001"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_no_store_headers(&headers);
    let room_a = temp_a["room"]["room_id"].as_str().unwrap().to_owned();
    assert_eq!(temp_a["policy"]["room_kind"], "temporary");
    assert_eq!(temp_a["policy"]["expires_at"], "2026-01-11T09:00:00Z");
    assert_eq!(temp_a["policy"]["durable_memory_enabled"], false);
    assert_eq!(temp_a["policy"]["backup_excluded"], true);
    assert_eq!(temp_a["policy"]["temporary_retention"]["ttl_hours"], 24);
    assert_eq!(
        temp_a["policy"]["temporary_retention"]["purge_within_minutes"],
        60
    );

    // Renew before expiry (+12h).
    let (status, headers, renewed) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_a}/renew"),
        &harness.cookie,
        Some(json!({
            "extend_hours": 12,
            "expected_revision": 1,
            "idempotency_key": "http-renew-a-0001"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(renewed["room"]["revision"], 2);
    assert_eq!(renewed["policy"]["expires_at"], "2026-01-11T21:00:00Z");

    // Promote without confirmation fails closed with 400.
    let (status, _, unconfirmed) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_a}/promote"),
        &harness.cookie,
        Some(json!({
            "confirm_promotion": false,
            "expected_revision": 2
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(unconfirmed["errors"][0]["field"], "confirm_promotion");

    // Confirmed promotion transitions to persistent.
    let (status, headers, promoted) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_a}/promote"),
        &harness.cookie,
        Some(json!({
            "confirm_promotion": true,
            "enable_durable_memory": true,
            "expected_revision": 2,
            "idempotency_key": "http-promote-a-0001"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(promoted["room"]["revision"], 3);
    assert_eq!(promoted["policy"]["room_kind"], "persistent");
    assert!(promoted["policy"]["expires_at"].is_null());
    assert!(promoted["policy"].get("temporary_retention").is_none());
    assert_eq!(promoted["policy"]["backup_excluded"], false);
    assert_eq!(promoted["policy"]["durable_memory_enabled"], true);

    // Tombstone on an active non-expired room returns 404.
    let (status, headers, _) = api_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_a}/tombstone"),
        &harness.cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_no_store_headers(&headers);

    // Renewing an already-promoted persistent room returns 409 room_read_only.
    let (status, headers, persist_renew) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_a}/renew"),
        &harness.cookie,
        Some(json!({
            "extend_hours": 12,
            "expected_revision": 3
        })),
    )
    .await;
    assert_room_conflict_problem(status, &headers, &persist_renew, "room_read_only");

    // Stale expected_revision on archive returns 409 stale_revision.
    let (status, headers, stale_archive) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_a}/archive"),
        &harness.cookie,
        Some(json!({
            "reason": "Stale archive",
            "expected_revision": 1
        })),
    )
    .await;
    assert_room_conflict_problem(status, &headers, &stale_archive, "stale_revision");

    // Archive promoted room -> 200 RoomLifecycleResult; subsequent PATCH -> 409 room_read_only; GET -> 200.
    let (status, headers, archived) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_a}/archive"),
        &harness.cookie,
        Some(json!({
            "reason": "Work finished",
            "expected_revision": 3,
            "idempotency_key": "http-archive-a-0001"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(archived["room"]["revision"], 4);
    assert_eq!(archived["policy"]["room_status"], "archived");
    assert!(archived["policy"]["archived_at"].is_string());

    let (status, headers, ro_conflict) = api_json(
        &harness.app,
        Method::PATCH,
        &format!("/api/v1/rooms/{room_a}"),
        &harness.cookie,
        Some(json!({
            "title": "Blocked Edit",
            "expected_revision": 4
        })),
    )
    .await;
    assert_room_conflict_problem(status, &headers, &ro_conflict, "room_read_only");

    let (status, _, archived_read) = api_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_a}"),
        &harness.cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(archived_read["policy"]["room_status"], "archived");

    // 4. Create temporary room B, let it expire past 24h, verify immediate read/write
    // denial, run expiry sweep, and verify minimal non-content tombstone endpoint.
    let (status, _, temp_b) = api_json(
        &harness.app,
        Method::POST,
        "/api/v1/rooms",
        &harness.cookie,
        Some(json!({
            "title": "Ephemeral Secret Room",
            "purpose": "Private scratch text that must be purged",
            "profile": "general",
            "room_kind": "temporary",
            "ttl_hours": 24,
            "acknowledge_temporary_exceptions": true,
            "idempotency_key": "http-temp-b-0001"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let room_b = temp_b["room"]["room_id"].as_str().unwrap().to_owned();

    // Advance deterministic clock to 24h + 10m past creation.
    let past_expiry = DateTime::parse_from_rfc3339("2026-01-11T09:10:00Z")
        .unwrap()
        .timestamp();
    harness.clock_epoch.store(past_expiry, Ordering::SeqCst);

    // Reads immediately deny without disclosing content.
    let (status, headers, denied_read) = api_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_b}"),
        &harness.cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_no_store_headers(&headers);
    assert!(!denied_read.to_string().contains("Ephemeral Secret Room"));
    assert!(!denied_read.to_string().contains("Private scratch text"));

    // Writes immediately deny with 409 room_expired.
    let (status, headers, expired_write) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_b}/renew"),
        &harness.cookie,
        Some(json!({
            "extend_hours": 6,
            "expected_revision": 1
        })),
    )
    .await;
    assert_room_conflict_problem(status, &headers, &expired_write, "room_expired");

    // Sweep purges room B and writes tombstone.
    let reports = harness
        .store
        .sweep_expired_temporary_rooms("2026-01-11T09:10:00Z")
        .await
        .expect("sweep expired rooms");
    assert_eq!(reports.len(), 1);

    // GET /api/v1/rooms/{room_b}/tombstone returns ONLY the 4 non-content fields.
    let (status, headers, tombstone) = api_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_b}/tombstone"),
        &harness.cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    let obj = tombstone.as_object().expect("tombstone object");
    let keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        BTreeSet::from(["room_id", "expired_at", "purged_at", "policy_reason"])
    );
    assert_eq!(tombstone["room_id"], room_b);
    assert_eq!(tombstone["expired_at"], "2026-01-11T09:00:00Z");
    assert_eq!(tombstone["purged_at"], "2026-01-11T09:10:00Z");
    assert_eq!(tombstone["policy_reason"], DEFAULT_EXPIRY_POLICY_REASON);

    // Outsider human is forbidden from reading the owner's tombstone.
    let outsider_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET,
        Mode::Synthetic,
        outsider_principal(),
    );
    let outsider_state = RoomsLifecycleState::new(outsider_auth.clone(), harness.store.clone());
    let outsider_app = routes::router(outsider_auth).merge(router_with_state(outsider_state));
    let outsider_cookie = bootstrap_cookie(&outsider_app).await;

    let (status, headers, body) = api_json(
        &outsider_app,
        Method::GET,
        &format!("/api/v1/rooms/{room_b}/tombstone"),
        &outsider_cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "forbidden");
}
