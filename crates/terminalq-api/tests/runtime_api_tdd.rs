//! Comprehensive integration tests for authenticated `/api/v1` runtime,
//! approval, redacted audit REST endpoints and the reusable runtime
//! cancellation hook (`terminalq-03-runtime:T313`).

#![forbid(unsafe_code)]

use axum::Extension;
use axum::Router;
use axum::body::Body;
use axum::extract::Path;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use chrono::{TimeZone, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_api::auth::{
    AuthState, LOCAL_OWNER_DISPLAY_NAME, LOCAL_OWNER_PRINCIPAL_ID, SessionPrincipal,
};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::errors::{PROBLEM_MEDIA_TYPE, ProblemDetails};
use terminalq_api::health::LiveDependencies;
use terminalq_api::runtime_approval_routes::{
    RuntimeApprovalRoutesState, router as runtime_approval_router,
};
use terminalq_api::runtime_routes::{
    ActiveHarnessEntry, ActiveWorkerEntry, PROBLEM_SAFE_DETAIL_RUNTIME_CONFLICT,
    PROBLEM_SAFE_TITLE_RUNTIME_CONFLICT, PROBLEM_SAFE_TYPE_RUNTIME_CONFLICT,
    RuntimeCancellationHook, RuntimeCancellationRegistry, RuntimeRoutesState,
    router as runtime_router,
};
use terminalq_api::server::{
    initialize_services, router_with_auth, router_with_auth_and_runtime,
    router_with_auth_and_services,
};
use terminalq_api::startup_identity;
use terminalq_domain::approval::{
    ApprovalId, ApprovalInvocation, CanonicalArgsDigest, DisclosureAudience,
};
use terminalq_domain::bot::{
    BotCapability, BotId, BotVersion, HarnessId, ProcessingDestination, ToolId, ToolVersion,
};
use terminalq_domain::bot_run::{
    BotRunId, BotRunState, BudgetUsage, ExecutionGeneration, TurnBudget, TurnId,
};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::Revision;
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_runtime::harness::cancel_pair;
use terminalq_runtime::tools::WorkerCancellationToken;
use terminalq_store::STORE_SCHEMA_VERSION;
use terminalq_store::approvals::{ApprovalStore, ConsumeApprovalCommand, RequestApprovalCommand};
use terminalq_store::bot_runs::{
    BotRunStore, CreateRootRunCommand, EventCauseKind, ExecutionMode, SpawnHandoffRunCommand,
    TransitionBotRunCommand,
};
use terminalq_store::preferences::PreferenceStore;
use terminalq_store::runtime_audit::{
    RecordRuntimeAuditCommand, RuntimeAuditActionKind, RuntimeAuditStore, RuntimePolicyDecision,
    WITHHELD_AFTER_REVOCATION_SUMMARY,
};
use terminalq_store::runtime_bots::{
    ProcessingDestinationRecord, ProcessingPolicyRecord, RuntimeBotStore, UpsertBotRoomGrantCommand,
};
use terminalq_store::startup::open_local;
use terminalq_store::tool_calls::{
    CalculationLineageRecord, CreateToolCallCommand, MarkToolCallRedactedCommand,
    REDACTED_INPUT_SUMMARY, ToolCallCostSummaryRecord, ToolCallStatus, ToolCallStore,
    TransitionToolCallCommand, WorkerIsolationBackend, WorkerIsolationReceiptRecord,
    WorkerNetworkEgress,
};
use tower::ServiceExt;

const TEST_HOST: &str = "127.0.0.1:7313";
const TEST_ORIGIN: &str = "http://127.0.0.1:7313";
const TEST_OWNER_SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const TEST_BOT_SECRET: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
const TEST_OTHER_SECRET: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
const DIGEST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIGEST_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const DIGEST_C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const FIXED_NOW: &str = "2026-06-01T12:00:00Z";
const FIXED_EXPIRES: &str = "2026-06-01T13:00:00Z";

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn unique_temp_dir(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut path = std::env::temp_dir();
    path.push(format!("tq-runtime-api-{label}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("temp dir");
    path
}

async fn setup_store(label: &str) -> (PathBuf, AppConfig, SqlitePool) {
    let home = unique_temp_dir(label);
    let config = AppConfig::new(&home, Mode::Synthetic);
    std::fs::create_dir_all(config.active_root().join("data")).expect("data dir");
    std::fs::create_dir_all(config.live_root.join("data")).expect("live dir");
    let pool = open_local(&config.store_path(), true)
        .await
        .expect("open_local synthetic store");

    let prefs = PreferenceStore::new(pool.clone());
    prefs.initialize().await.expect("preferences init");
    let owner = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).expect("owner id");
    prefs
        .provision_owner_principal(&owner, LOCAL_OWNER_DISPLAY_NAME, "2026-06-01T10:00:00Z")
        .await
        .expect("provision owner");

    // Seed an additional non-owner human principal for isolation & permission tests.
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
         VALUES ('prn_other_human', 'human', 'Other Reviewer', '2026-06-01T10:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed other human");

    // Seed an authorized room where owner is an active member.
    sqlx::query(
        "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_desk_01', 'prn_owner_human', 'Runtime Desk', '2026-06-01T10:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed room");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES ('room_desk_01', 'prn_owner_human', 'owner')",
    )
    .execute(&pool)
    .await
    .expect("seed room member");

    // Seed a room owned by prn_other_human where prn_owner_human is NOT a member.
    sqlx::query(
        "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_private_other', 'prn_other_human', 'Private Other Room', '2026-06-01T10:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed other room");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES ('room_private_other', 'prn_other_human', 'owner')",
    )
    .execute(&pool)
    .await
    .expect("seed other room member");

    (home, config, pool)
}

async fn bootstrap_cookie(app: &Router, secret: &str) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, TEST_HOST)
                .header(ORIGIN, TEST_ORIGIN)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "secret": secret }).to_string()))
                .expect("bootstrap request"),
        )
        .await
        .expect("bootstrap response");
    assert_eq!(response.status(), StatusCode::OK, "bootstrap must succeed");
    let cookie_header = response
        .headers()
        .get(SET_COOKIE)
        .expect("Set-Cookie header")
        .to_str()
        .expect("utf8 cookie");
    cookie_header
        .split(';')
        .next()
        .expect("cookie kv")
        .to_owned()
}

async fn send_req(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    body: Option<String>,
    extra_headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(HOST, TEST_HOST);
    if method != Method::GET && method != Method::HEAD {
        builder = builder.header(ORIGIN, TEST_ORIGIN);
    }
    if let Some(cookie) = cookie {
        builder = builder.header(COOKIE, cookie);
    }
    if body.is_some() {
        builder = builder.header(CONTENT_TYPE, "application/json");
    }
    for (k, v) in extra_headers {
        builder = builder.header(*k, *v);
    }
    let req_body = body.map(Body::from).unwrap_or_else(Body::empty);
    let response = app
        .clone()
        .oneshot(builder.body(req_body).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body bytes")
        .to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            panic!(
                "response body is not JSON ({err}): {}",
                String::from_utf8_lossy(&bytes)
            )
        })
    };
    (status, headers, json)
}

fn assert_no_store_headers(headers: &HeaderMap) {
    assert_eq!(
        headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "Cache-Control: no-store must be set"
    );
    assert!(
        headers.get(SET_COOKIE).is_none(),
        "protected runtime endpoints must never emit Set-Cookie"
    );
}

fn assert_standard_problem(
    status: StatusCode,
    headers: &HeaderMap,
    body: &Value,
    expected_status: StatusCode,
    expected_code: &str,
) {
    assert_eq!(status, expected_status, "unexpected status; body={body}");
    assert_no_store_headers(headers);
    assert_eq!(
        headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some(PROBLEM_MEDIA_TYPE)
    );
    let parsed = ProblemDetails::parse_wire_value(body, expected_status)
        .unwrap_or_else(|err| panic!("invalid RFC 9457 problem ({err}): {body}"));
    assert_eq!(parsed.code(), expected_code);
}

fn assert_runtime_conflict(
    status: StatusCode,
    headers: &HeaderMap,
    body: &Value,
    expected_code: &str,
) {
    assert_eq!(status, StatusCode::CONFLICT, "expected 409; body={body}");
    assert_no_store_headers(headers);
    assert_eq!(
        headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some(PROBLEM_MEDIA_TYPE)
    );
    assert_eq!(body["type"], PROBLEM_SAFE_TYPE_RUNTIME_CONFLICT);
    assert_eq!(body["title"], PROBLEM_SAFE_TITLE_RUNTIME_CONFLICT);
    assert_eq!(body["status"], 409);
    assert_eq!(body["detail"], PROBLEM_SAFE_DETAIL_RUNTIME_CONFLICT);
    assert_eq!(body["code"], expected_code);
    assert!(body.get("errors").is_none(), "409 must not include errors");
    assert!(
        body["instance"]
            .as_str()
            .is_some_and(|s| s.starts_with('/')),
        "instance must be a safe path"
    );
}

fn valid_bot_create_payload(bot_id: Option<&str>, idempotency_key: &str) -> Value {
    let mut obj = json!({
        "display_name": "Desk Analyst",
        "role": "Macro and filing synthesis specialist",
        "instructions": "PRIVATE PROMPT: never leak this raw instruction string to receipts.",
        "instructions_summary": "Synthesizes filings and verified local tool evidence.",
        "harness_id": "synthetic",
        "model_selection": {
            "provider_alias": "local_synthetic",
            "model_id": "synthetic-desk-v1"
        },
        "declared_capabilities": ["read_room_context", "read_documents", "deterministic_calculation", "publish_contribution"],
        "required_tools": ["document_retrieve", "deterministic_calculate"],
        "supported_output_types": ["contribution", "evidence_summary"],
        "processing_policy": {
            "default_destination": {
                "kind": "local",
                "endpoint_id": "local_anvil",
                "destination_id": null,
                "provider_id": null
            },
            "allowed_local_endpoints": ["local_anvil"],
            "selected_external_destinations": [],
            "paid_api_opt_in": false,
            "paid_api_disabled_in_v1": true
        },
        "idempotency_key": idempotency_key
    });
    if let Some(id) = bot_id {
        obj["bot_id"] = json!(id);
    }
    obj
}

fn valid_tool_create_payload(tool_id: &str, version: &str, idempotency_key: &str) -> Value {
    json!({
        "tool_id": tool_id,
        "version": version,
        "display_name": "Document Retrieve",
        "description": "Read-only document retrieval returning EvidenceEnvelopes.",
        "effect_class": "read_only",
        "required_scopes": ["documents:read"],
        "service_dependencies": [],
        "allowed_destinations": ["local_anvil"],
        "approval_required": false,
        "input_schema_digest": DIGEST_A,
        "output_schema_digest": DIGEST_B,
        "input_schema_summary": "Accepts query string and max_results integer.",
        "output_schema_summary": "Returns bounded document EvidenceEnvelopes.",
        "resource_limits": {
            "max_cpu_millis": 1000,
            "max_memory_mib": 256,
            "max_pids": 16,
            "timeout_ms": 15000,
            "max_output_bytes": 65536,
            "network_egress": "none",
            "read_only_root_fs": true
        },
        "idempotency_key": idempotency_key
    })
}

fn fixed_clock() -> impl Fn() -> chrono::DateTime<Utc> + Send + Sync + 'static {
    || Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap()
}

// ============================================================================
// 1. StartupIdentity, Server Mounting, 503 Unavailable & Non-Duplicated /cancel
// ============================================================================

#[tokio::test]
async fn startup_identity_and_mounted_server_routes_conform_and_avoid_cancel_duplication() {
    let identity = startup_identity();
    assert_eq!(identity.store_schema_version, STORE_SCHEMA_VERSION);
    assert_eq!(identity.store_schema_version, 6);
    assert_eq!(identity.domain_model_version, 1);

    // 1. Server router without a store must enforce auth and return 503 UnavailableProblem.
    let home_no_store = unique_temp_dir("no-store");
    let cfg_no_store = AppConfig::new(&home_no_store, Mode::Synthetic);
    let auth_no_store = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let app_no_store = router_with_auth(cfg_no_store, LiveDependencies::default(), auth_no_store);
    let cookie = bootstrap_cookie(&app_no_store, TEST_OWNER_SECRET).await;

    for path in [
        "/api/v1/bots",
        "/api/v1/tools",
        "/api/v1/me/approvals",
        "/api/v1/audit/events",
    ] {
        let (status, headers, body) =
            send_req(&app_no_store, Method::GET, path, Some(&cookie), None, &[]).await;
        assert_standard_problem(
            status,
            &headers,
            &body,
            StatusCode::SERVICE_UNAVAILABLE,
            "store_unavailable",
        );
    }

    // 2. Production `initialize_services` + `router_with_auth_and_services` mounts all 10 routes
    //    and leaves `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel` unclaimed so
    //    `terminalq-02-rooms` can mount it without route collision.
    let home_srv = unique_temp_dir("full-services");
    let cfg_srv = AppConfig::new(&home_srv, Mode::Synthetic);
    std::fs::create_dir_all(cfg_srv.active_root().join("data")).expect("active data");
    std::fs::create_dir_all(cfg_srv.live_root.join("data")).expect("live data");
    let prepared = initialize_services(&cfg_srv)
        .await
        .expect("initialize_services");
    let services = prepared.start_dispatcher();
    let auth_srv = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let base_app =
        router_with_auth_and_services(cfg_srv, LiveDependencies::default(), auth_srv, services);

    // Merging a companion cancel route must NOT panic with overlapping routes!
    let companion_cancel = Router::new().route(
        "/api/v1/rooms/{room_id}/runs/{run_id}/cancel",
        post(
            |Path((_room_id, _run_id)): Path<(String, String)>,
             Extension(_hook): Extension<RuntimeCancellationHook>| async {
                (StatusCode::OK, "cancel_hook_reachable")
            },
        ),
    );
    let merged = base_app.merge(companion_cancel);
    let srv_cookie = bootstrap_cookie(&merged, TEST_OWNER_SECRET).await;

    let (status, headers, body) = send_req(
        &merged,
        Method::GET,
        "/api/v1/bots",
        Some(&srv_cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_no_store_headers(&headers);
    assert_eq!(body["total"], 0);

    let (status, headers, body) = send_req(
        &merged,
        Method::GET,
        "/api/v1/tools",
        Some(&srv_cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_no_store_headers(&headers);
    assert_eq!(body["total"], 0);

    let (status, headers, body) = send_req(
        &merged,
        Method::GET,
        "/api/v1/me/approvals",
        Some(&srv_cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_no_store_headers(&headers);
    assert_eq!(body["total"], 0);

    let (status, headers, body) = send_req(
        &merged,
        Method::GET,
        "/api/v1/audit/events",
        Some(&srv_cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_no_store_headers(&headers);
    assert_eq!(body["total"], 0);

    let _ = std::fs::remove_dir_all(&home_no_store);
    let _ = std::fs::remove_dir_all(&home_srv);
}

// ============================================================================
// 2. Auth, Host/Origin, Spoof-Header & Strict Duplicate-Key JSON Guards
// ============================================================================

#[tokio::test]
async fn guards_enforce_auth_host_origin_spoof_rejection_and_duplicate_json_keys() {
    let (home, config, pool) = setup_store("guards").await;
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let app = router_with_auth_and_runtime(
        config,
        LiveDependencies::default(),
        auth,
        PreferenceStore::new(pool),
        RuntimeCancellationRegistry::new(),
    );
    let cookie = bootstrap_cookie(&app, TEST_OWNER_SECRET).await;

    // 1. Unauthenticated requests -> 401 UnauthorizedProblem on all protected endpoints.
    for (method, path) in [
        (Method::GET, "/api/v1/bots"),
        (Method::POST, "/api/v1/bots"),
        (Method::GET, "/api/v1/bots/bot_alpha"),
        (Method::PATCH, "/api/v1/bots/bot_alpha"),
        (Method::GET, "/api/v1/rooms/room_desk_01/runs"),
        (Method::GET, "/api/v1/rooms/room_desk_01/runs/run_001"),
        (Method::GET, "/api/v1/tools"),
        (Method::POST, "/api/v1/tools"),
        (Method::GET, "/api/v1/tools/doc_tool/versions/1.0.0"),
        (Method::PATCH, "/api/v1/tools/doc_tool/versions/1.0.0"),
        (Method::GET, "/api/v1/rooms/room_desk_01/tool-calls/tc_001"),
        (Method::GET, "/api/v1/me/approvals"),
        (Method::POST, "/api/v1/me/approvals/apr_001/decision"),
        (Method::GET, "/api/v1/audit/events"),
    ] {
        let body = if method == Method::GET {
            None
        } else {
            Some("{}".to_owned())
        };
        let (status, headers, json_body) = send_req(&app, method, path, None, body, &[]).await;
        assert_standard_problem(
            status,
            &headers,
            &json_body,
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        );
    }

    // 2. Non-loopback Host -> 403 forbidden_host.
    let bad_host_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/bots")
                .header(HOST, "evil.example.test:7313")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = bad_host_resp.status();
    let headers = bad_host_resp.headers().clone();
    let body: Value = serde_json::from_slice(
        &bad_host_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_standard_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "forbidden_host",
    );

    // 3. Cross-origin or missing Origin on mutation -> 403 forbidden_origin.
    for bad_origin in [Some("http://evil.example.test"), None] {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/bots")
            .header(HOST, TEST_HOST)
            .header(COOKIE, &cookie)
            .header(CONTENT_TYPE, "application/json");
        if let Some(origin) = bad_origin {
            builder = builder.header(ORIGIN, origin);
        }
        let resp = app
            .clone()
            .oneshot(builder.body(Body::from("{}")).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let body: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_standard_problem(
            status,
            &headers,
            &body,
            StatusCode::FORBIDDEN,
            "forbidden_origin",
        );
    }

    // 4. Spoofed identity headers -> 403 forbidden.
    for spoof_header in [
        "x-user-id",
        "x-principal-id",
        "x-forwarded-user",
        "x-remote-user",
        "x-authenticated-user",
        "x-acting-as",
    ] {
        for path in [
            "/api/v1/bots",
            "/api/v1/me/approvals",
            "/api/v1/audit/events",
        ] {
            let (status, headers, body) = send_req(
                &app,
                Method::GET,
                path,
                Some(&cookie),
                None,
                &[(spoof_header, "prn_other_human")],
            )
            .await;
            assert_standard_problem(status, &headers, &body, StatusCode::FORBIDDEN, "forbidden");
        }
    }

    // 5. Duplicate JSON keys (top-level and nested) -> 400 ValidationProblem (never 422).
    let dup_bot_body = r#"{"display_name":"A","display_name":"B","role":"R","instructions":"I","instructions_summary":"S","harness_id":"synthetic","model_selection":{"provider_alias":"p","model_id":"m"},"declared_capabilities":[],"required_tools":[],"supported_output_types":["contribution"],"processing_policy":{"default_destination":{"kind":"local","endpoint_id":"local_anvil","destination_id":null,"provider_id":null},"allowed_local_endpoints":["local_anvil"],"selected_external_destinations":[],"paid_api_opt_in":false,"paid_api_disabled_in_v1":true},"idempotency_key":"idem_dup_bot_001"}"#;
    let (status, headers, body) = send_req(
        &app,
        Method::POST,
        "/api/v1/bots",
        Some(&cookie),
        Some(dup_bot_body.to_owned()),
        &[],
    )
    .await;
    assert_standard_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        "validation_error",
    );
    assert_eq!(body["errors"][0]["code"], "duplicate_key");

    let dup_nested_tool_body = format!(
        r#"{{"tool_id":"doc_dup","version":"1.0.0","display_name":"D","description":"Desc","effect_class":"read_only","required_scopes":[],"service_dependencies":[],"allowed_destinations":["local_anvil"],"approval_required":false,"input_schema_digest":"{DIGEST_A}","output_schema_digest":"{DIGEST_B}","input_schema_summary":"in","output_schema_summary":"out","resource_limits":{{"max_cpu_millis":500,"max_cpu_millis":600,"max_memory_mib":128,"max_pids":8,"timeout_ms":5000,"max_output_bytes":1024,"network_egress":"none","read_only_root_fs":true}},"idempotency_key":"idem_dup_tool_01"}}"#
    );
    let (status, headers, body) = send_req(
        &app,
        Method::POST,
        "/api/v1/tools",
        Some(&cookie),
        Some(dup_nested_tool_body),
        &[],
    )
    .await;
    assert_standard_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        "validation_error",
    );
    assert_eq!(body["errors"][0]["code"], "duplicate_key");

    let dup_approval_body = format!(
        r#"{{"decision":"approve","decision":"deny","expected_policy_revision":1,"expected_canonical_args_digest":"{DIGEST_A}","idempotency_key":"idem_dup_apr_001"}}"#
    );
    let (status, headers, body) = send_req(
        &app,
        Method::POST,
        "/api/v1/me/approvals/apr_001/decision",
        Some(&cookie),
        Some(dup_approval_body),
        &[],
    )
    .await;
    assert_standard_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        "validation_error",
    );
    assert_eq!(body["errors"][0]["code"], "duplicate_key");

    // 6. Unknown JSON field & unknown query param -> 400 (never 422).
    let (status, headers, body) = send_req(
        &app,
        Method::POST,
        "/api/v1/bots",
        Some(&cookie),
        Some(r#"{"unknown_field":true}"#.to_owned()),
        &[],
    )
    .await;
    assert_standard_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        "validation_error",
    );

    let (status, headers, body) = send_req(
        &app,
        Method::GET,
        "/api/v1/bots?bogus=1",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_standard_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        "validation_error",
    );

    let _ = std::fs::remove_dir_all(&home);
}

// ============================================================================
// 3. Bots CRUD, Versioning, Room-Narrowed Permissions & 409 Conflicts
// ============================================================================

#[tokio::test]
async fn bots_endpoints_enforce_versioning_permissions_and_conflicts() {
    let (home, config, pool) = setup_store("bots").await;
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let app = router_with_auth_and_runtime(
        config,
        LiveDependencies::default(),
        auth,
        PreferenceStore::new(pool.clone()),
        RuntimeCancellationRegistry::new(),
    );
    let cookie = bootstrap_cookie(&app, TEST_OWNER_SECRET).await;

    // 1. Register bot v1 -> 201 Created, never leaks full prompt instructions.
    let create_payload = valid_bot_create_payload(Some("bot_desk_alpha"), "idem_create_bot_001");
    let (status, headers, created) = send_req(
        &app,
        Method::POST,
        "/api/v1/bots",
        Some(&cookie),
        Some(create_payload.to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body={created}");
    assert_no_store_headers(&headers);
    assert_eq!(created["bot"]["bot_id"], "bot_desk_alpha");
    assert_eq!(created["bot"]["current_version"], 1);
    assert_eq!(created["bot"]["revision"], 1);
    assert_eq!(created["bot"]["status"], "active");
    assert_eq!(created["versions"].as_array().unwrap().len(), 1);
    assert!(
        !created.to_string().contains("PRIVATE PROMPT"),
        "full hidden instructions must never be serialized in BotDetail"
    );

    // 2. Identical idempotency replay -> 201 Created; conflicting replay -> 409 RuntimeConflictProblem.
    let (status, _, replayed) = send_req(
        &app,
        Method::POST,
        "/api/v1/bots",
        Some(&cookie),
        Some(create_payload.to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(replayed, created);

    let mut conflict_payload = create_payload.clone();
    conflict_payload["display_name"] = json!("Different Display Name");
    let (status, headers, body) = send_req(
        &app,
        Method::POST,
        "/api/v1/bots",
        Some(&cookie),
        Some(conflict_payload.to_string()),
        &[],
    )
    .await;
    assert_runtime_conflict(status, &headers, &body, "conflicting_idempotency_key");

    // 3. Duplicate explicit bot_id with new key -> 409 version_already_exists.
    let dup_id_payload = valid_bot_create_payload(Some("bot_desk_alpha"), "idem_create_bot_002");
    let (status, headers, body) = send_req(
        &app,
        Method::POST,
        "/api/v1/bots",
        Some(&cookie),
        Some(dup_id_payload.to_string()),
        &[],
    )
    .await;
    assert_runtime_conflict(status, &headers, &body, "version_already_exists");

    // 4. Upsert room-narrowed grant and verify declared vs effective permissions on GET /bots & GET /bots/{id}.
    let bot_store = RuntimeBotStore::new(pool.clone());
    bot_store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: RoomId::parse("room_desk_01").unwrap(),
            bot_id: BotId::parse("bot_desk_alpha").unwrap(),
            granted_by_principal_id: PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).unwrap(),
            policy_revision: Revision::new(3).unwrap(),
            expected_policy_revision: None,
            allowed_capabilities: BTreeSet::from([
                BotCapability::ReadRoomContext,
                BotCapability::ReadDocuments,
            ]),
            allowed_tool_ids: BTreeSet::from([ToolId::parse("document_retrieve").unwrap()]),
            room_processing_policy: ProcessingPolicyRecord::local_default(),
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("upsert room grant");

    let (status, headers, list_body) = send_req(
        &app,
        Method::GET,
        "/api/v1/bots?room_id=room_desk_01&status=active&limit=10",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={list_body}");
    assert_no_store_headers(&headers);
    assert_eq!(list_body["total"], 1);
    assert_eq!(list_body["room_id"], "room_desk_01");
    let effective = &list_body["items"][0]["effective_permissions"];
    assert_eq!(effective["room_id"], "room_desk_01");
    assert_eq!(effective["policy_revision"], 3);
    assert_eq!(effective["allowed_tool_ids"], json!(["document_retrieve"]));
    assert!(
        effective["denied_capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "deterministic_calculation")
    );

    // Unauthorized room_id -> 403; nonexistent room_id -> 404 room_not_found.
    let (status, headers, body) = send_req(
        &app,
        Method::GET,
        "/api/v1/bots?room_id=room_private_other",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_standard_problem(status, &headers, &body, StatusCode::FORBIDDEN, "forbidden");

    let (status, headers, body) = send_req(
        &app,
        Method::GET,
        "/api/v1/bots?room_id=room_missing_999",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_standard_problem(
        status,
        &headers,
        &body,
        StatusCode::NOT_FOUND,
        "room_not_found",
    );

    // 5. PATCH /api/v1/bots/{bot_id}: publish v2 monotonically, reject stale revision, disable & keep inspectable.
    let patch_v2 = json!({
        "expected_version": 1,
        "expected_revision": 1,
        "display_name": "Desk Analyst v2",
        "instructions_summary": "Updated summary for v2.",
        "idempotency_key": "idem_patch_bot_v2"
    });
    let (status, headers, v2_body) = send_req(
        &app,
        Method::PATCH,
        "/api/v1/bots/bot_desk_alpha",
        Some(&cookie),
        Some(patch_v2.to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={v2_body}");
    assert_no_store_headers(&headers);
    assert_eq!(v2_body["bot"]["current_version"], 2);
    assert_eq!(v2_body["bot"]["revision"], 2);
    assert_eq!(v2_body["versions"].as_array().unwrap().len(), 2);
    assert_eq!(v2_body["versions"][0]["display_name"], "Desk Analyst");
    assert_eq!(v2_body["versions"][1]["display_name"], "Desk Analyst v2");

    // Stale expected_revision -> 409 stale_revision.
    let stale_patch = json!({
        "expected_version": 2,
        "expected_revision": 1,
        "status": "disabled",
        "idempotency_key": "idem_patch_bot_stale"
    });
    let (status, headers, body) = send_req(
        &app,
        Method::PATCH,
        "/api/v1/bots/bot_desk_alpha",
        Some(&cookie),
        Some(stale_patch.to_string()),
        &[],
    )
    .await;
    assert_runtime_conflict(status, &headers, &body, "stale_revision");

    // Disable bot -> remains inspectable via GET /api/v1/bots/{bot_id}.
    let disable_patch = json!({
        "expected_version": 2,
        "expected_revision": 2,
        "status": "disabled",
        "idempotency_key": "idem_patch_bot_disable"
    });
    let (status, _, disabled_body) = send_req(
        &app,
        Method::PATCH,
        "/api/v1/bots/bot_desk_alpha",
        Some(&cookie),
        Some(disable_patch.to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(disabled_body["bot"]["status"], "disabled");

    let (status, _, fetched_disabled) = send_req(
        &app,
        Method::GET,
        "/api/v1/bots/bot_desk_alpha?room_id=room_desk_01",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched_disabled["bot"]["status"], "disabled");
    assert_eq!(fetched_disabled["versions"].as_array().unwrap().len(), 2);

    // 6. Bot principal attempting POST /api/v1/bots -> 403 Forbidden.
    let bot_auth = AuthState::from_bootstrap_secret_for_principal(
        TEST_BOT_SECRET,
        Mode::Synthetic,
        SessionPrincipal {
            principal_id: "prn_bot_desk_alpha",
            kind: "bot",
            display_name: "Desk Analyst",
            role: "member",
            owner_principal_id: Some(LOCAL_OWNER_PRINCIPAL_ID),
        },
    );
    let bot_app = terminalq_api::routes::router(bot_auth.clone()).merge(runtime_router(
        RuntimeRoutesState::new(bot_auth, Some(pool.clone())),
    ));
    let bot_cookie = bootstrap_cookie(&bot_app, TEST_BOT_SECRET).await;
    let (status, headers, body) = send_req(
        &bot_app,
        Method::POST,
        "/api/v1/bots",
        Some(&bot_cookie),
        Some(valid_bot_create_payload(Some("bot_rogue"), "idem_rogue_bot_01").to_string()),
        &[],
    )
    .await;
    assert_standard_problem(status, &headers, &body, StatusCode::FORBIDDEN, "forbidden");

    // 7. Non-owner human principal attempting POST /api/v1/bots or PATCH /api/v1/bots/{bot_id} -> 403 Forbidden.
    let member_auth = AuthState::from_bootstrap_secret_for_principal(
        TEST_OTHER_SECRET,
        Mode::Synthetic,
        SessionPrincipal {
            principal_id: "prn_other_human",
            kind: "human",
            display_name: "Other Reviewer",
            role: "member",
            owner_principal_id: None,
        },
    );
    let member_app = terminalq_api::routes::router(member_auth.clone()).merge(runtime_router(
        RuntimeRoutesState::new(member_auth, Some(pool)),
    ));
    let member_cookie = bootstrap_cookie(&member_app, TEST_OTHER_SECRET).await;
    let (status, headers, body) = send_req(
        &member_app,
        Method::POST,
        "/api/v1/bots",
        Some(&member_cookie),
        Some(valid_bot_create_payload(Some("bot_non_owner"), "idem_member_bot_01").to_string()),
        &[],
    )
    .await;
    assert_standard_problem(status, &headers, &body, StatusCode::FORBIDDEN, "forbidden");

    let (status, headers, body) = send_req(
        &member_app,
        Method::PATCH,
        "/api/v1/bots/bot_desk_alpha",
        Some(&member_cookie),
        Some(
            json!({
                "expected_version": 2,
                "expected_revision": 3,
                "status": "active",
                "idempotency_key": "idem_member_patch_bot"
            })
            .to_string(),
        ),
        &[],
    )
    .await;
    assert_standard_problem(status, &headers, &body, StatusCode::FORBIDDEN, "forbidden");

    let _ = std::fs::remove_dir_all(&home);
}

// ============================================================================
// 4. Tool Manifests CRUD, Immutability, Disable & 409 Conflicts
// ============================================================================

#[tokio::test]
async fn tools_endpoints_enforce_immutability_isolation_and_conflicts() {
    let (home, config, pool) = setup_store("tools").await;
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let app = router_with_auth_and_runtime(
        config,
        LiveDependencies::default(),
        auth,
        PreferenceStore::new(pool.clone()),
        RuntimeCancellationRegistry::new(),
    );
    let cookie = bootstrap_cookie(&app, TEST_OWNER_SECRET).await;

    // 1. Register tool manifest v1.0.0 -> 201 Created.
    let payload = valid_tool_create_payload("document_retrieve", "1.0.0", "idem_tool_create_01");
    let (status, headers, created) = send_req(
        &app,
        Method::POST,
        "/api/v1/tools",
        Some(&cookie),
        Some(payload.to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body={created}");
    assert_no_store_headers(&headers);
    assert_eq!(created["tool_id"], "document_retrieve");
    assert_eq!(created["version"], "1.0.0");
    assert_eq!(created["revision"], 1);
    assert_eq!(created["status"], "enabled");
    assert_eq!(created["container_isolation_required"], true);
    assert!(created["disabled_at"].is_null());

    // 2. Duplicate (tool_id, version) with new key -> 409 version_already_exists.
    let dup = valid_tool_create_payload("document_retrieve", "1.0.0", "idem_tool_create_02");
    let (status, headers, body) = send_req(
        &app,
        Method::POST,
        "/api/v1/tools",
        Some(&cookie),
        Some(dup.to_string()),
        &[],
    )
    .await;
    assert_runtime_conflict(status, &headers, &body, "version_already_exists");

    // 3. Reject read_only_root_fs = false -> 400 ValidationProblem.
    let mut unsafe_tool =
        valid_tool_create_payload("unsafe_tool", "1.0.0", "idem_tool_create_unsafe");
    unsafe_tool["resource_limits"]["read_only_root_fs"] = json!(false);
    let (status, headers, body) = send_req(
        &app,
        Method::POST,
        "/api/v1/tools",
        Some(&cookie),
        Some(unsafe_tool.to_string()),
        &[],
    )
    .await;
    assert_standard_problem(
        status,
        &headers,
        &body,
        StatusCode::BAD_REQUEST,
        "validation_error",
    );

    // 4. PATCH disable -> revision 2, disabled_at populated; stale revision -> 409 stale_revision.
    let disable_req = json!({
        "status": "disabled",
        "expected_revision": 1,
        "reason": "Retired after v2 rollout",
        "idempotency_key": "idem_tool_disable_01"
    });
    let (status, headers, disabled) = send_req(
        &app,
        Method::PATCH,
        "/api/v1/tools/document_retrieve/versions/1.0.0",
        Some(&cookie),
        Some(disable_req.to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={disabled}");
    assert_no_store_headers(&headers);
    assert_eq!(disabled["status"], "disabled");
    assert_eq!(disabled["revision"], 2);
    assert!(disabled["disabled_at"].as_str().is_some());

    let stale_req = json!({
        "status": "enabled",
        "expected_revision": 1,
        "idempotency_key": "idem_tool_enable_stale"
    });
    let (status, headers, body) = send_req(
        &app,
        Method::PATCH,
        "/api/v1/tools/document_retrieve/versions/1.0.0",
        Some(&cookie),
        Some(stale_req.to_string()),
        &[],
    )
    .await;
    assert_runtime_conflict(status, &headers, &body, "stale_revision");

    // 5. Disabled version remains inspectable via GET /tools/{tool_id}/versions/{version} and GET /tools?status=disabled.
    let (status, _, fetched) = send_req(
        &app,
        Method::GET,
        "/api/v1/tools/document_retrieve/versions/1.0.0",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["status"], "disabled");

    let (status, _, list) = send_req(
        &app,
        Method::GET,
        "/api/v1/tools?status=disabled&effect_class=read_only",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["total"], 1);
    assert_eq!(list["items"][0]["tool_id"], "document_retrieve");

    // 6. Non-owner human principal cannot register or toggle global operator-approved tool manifests (403).
    let member_auth = AuthState::from_bootstrap_secret_for_principal(
        TEST_OTHER_SECRET,
        Mode::Synthetic,
        SessionPrincipal {
            principal_id: "prn_other_human",
            kind: "human",
            display_name: "Other Reviewer",
            role: "member",
            owner_principal_id: None,
        },
    );
    let member_app = terminalq_api::routes::router(member_auth.clone()).merge(runtime_router(
        RuntimeRoutesState::new(member_auth, Some(pool)),
    ));
    let member_cookie = bootstrap_cookie(&member_app, TEST_OTHER_SECRET).await;

    let (status, headers, body) = send_req(
        &member_app,
        Method::POST,
        "/api/v1/tools",
        Some(&member_cookie),
        Some(
            valid_tool_create_payload("member_unauthorized_tool", "1.0.0", "idem_member_tool_01")
                .to_string(),
        ),
        &[],
    )
    .await;
    assert_standard_problem(status, &headers, &body, StatusCode::FORBIDDEN, "forbidden");

    let (status, headers, body) = send_req(
        &member_app,
        Method::PATCH,
        "/api/v1/tools/document_retrieve/versions/1.0.0",
        Some(&member_cookie),
        Some(
            json!({
                "status": "enabled",
                "expected_revision": 2,
                "idempotency_key": "idem_member_tool_toggle"
            })
            .to_string(),
        ),
        &[],
    )
    .await;
    assert_standard_problem(status, &headers, &body, StatusCode::FORBIDDEN, "forbidden");

    let _ = std::fs::remove_dir_all(&home);
}

// ============================================================================
// 5. Room Runs Inspection & Reusable Runtime Cancellation Hook (Branch Isolation)
// ============================================================================

#[tokio::test]
async fn room_runs_and_runtime_cancellation_hook_stop_branch_handles_workers_and_approvals() {
    let (home, config, pool) = setup_store("runs-cancel").await;
    let cancellation_registry = RuntimeCancellationRegistry::new();
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let base_app = router_with_auth_and_runtime(
        config,
        LiveDependencies::default(),
        auth,
        PreferenceStore::new(pool.clone()),
        cancellation_registry.clone(),
    );

    // Mount a companion `terminalq-02-rooms`-style cancel route wired with the
    // reusable `RuntimeCancellationHook` without route duplication.
    let cancel_hook =
        RuntimeCancellationHook::new(Some(pool.clone()), cancellation_registry.clone());
    let cancel_route = Router::new()
        .route(
            "/api/v1/rooms/{room_id}/runs/{run_id}/cancel",
            post(
                |Path((room_id, run_id)): Path<(String, String)>,
                 Extension(hook): Extension<RuntimeCancellationHook>| async move {
                    let outcome = hook
                        .cancel_run_branch(
                            RoomId::parse(&room_id).expect("room_id"),
                            BotRunId::parse(&run_id).expect("run_id"),
                            Some(PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).unwrap()),
                            Some("User requested branch cancellation.".to_owned()),
                            FIXED_NOW.to_owned(),
                        )
                        .await
                        .expect("cancel_run_branch");
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "cancelled_runs": outcome.cancelled_run_ids.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
                            "cancelled_tool_calls": outcome.cancelled_tool_call_ids,
                            "cancelled_approvals": outcome.cancelled_approval_ids,
                            "signalled_harnesses": outcome.signalled_harness_run_ids.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
                            "signalled_workers": outcome.signalled_worker_ids,
                        })),
                    )
                        .into_response()
                },
            ),
        )
        .layer(Extension(cancel_hook));
    let app = base_app.merge(cancel_route);
    let cookie = bootstrap_cookie(&app, TEST_OWNER_SECRET).await;

    // Seed two bots and one tool manifest via the live HTTP routes!
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/api/v1/bots",
        Some(&cookie),
        Some(valid_bot_create_payload(Some("bot_lead"), "idem_seed_bot_lead").to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/api/v1/bots",
        Some(&cookie),
        Some(valid_bot_create_payload(Some("bot_helper"), "idem_seed_bot_helper").to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/api/v1/tools",
        Some(&cookie),
        Some(
            valid_tool_create_payload("portfolio_inspect", "1.0.0", "idem_seed_tool_port")
                .to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let room_id = RoomId::parse("room_desk_01").unwrap();
    let owner_id = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).unwrap();
    let turn_id = TurnId::parse("trn_cancel_001").unwrap();
    let run_store = BotRunStore::new(pool.clone());
    let tc_store = ToolCallStore::new(pool.clone());
    let approval_store = ApprovalStore::new(pool.clone());

    // Branch A: root run + child handoff run.
    let run_root = BotRunId::parse("run_branch_a_root").unwrap();
    let run_child = BotRunId::parse("run_branch_a_child").unwrap();
    // Branch B: independent sibling branch in the same turn.
    let run_sibling = BotRunId::parse("run_branch_b_sibling").unwrap();

    run_store
        .create_root_run(CreateRootRunCommand {
            run_id: run_root.clone(),
            turn_id: turn_id.clone(),
            room_id: room_id.clone(),
            bot_id: BotId::parse("bot_lead").unwrap(),
            bot_version: None,
            initiating_principal_id: owner_id.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::zero(),
            budget: TurnBudget::new(60_000, 10_000, 10, 4).unwrap(),
            cause_kind: EventCauseKind::Mutation,
            occurred_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("create root run");

    let context_receipt_json = json!({
        "input_cutoff_seq": 12,
        "policy_revision": 0,
        "bot_instructions_version": 1,
        "included_ref_count": 2,
        "omitted_ref_count": 0,
        "included_refs": ["msg_001", "ev_001"],
        "omitted_refs": [],
        "truncated": false,
        "untrusted_evidence_fenced": true
    })
    .to_string();

    run_store
        .transition_run(TransitionBotRunCommand {
            run_id: run_root.clone(),
            target_state: BotRunState::Running,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: Some(Revision::new(1).unwrap()),
            lease_owner: None,
            budget_usage: BudgetUsage {
                elapsed_ms: 0,
                tokens_used: 0,
                tool_calls_used: 0,
            },
            actual_harness_id: Some(HarnessId::parse("synthetic").unwrap()),
            actual_model_id: Some("synthetic-desk-v1".to_owned()),
            context_receipt_json: Some(context_receipt_json),
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: Some(owner_id.clone()),
            cause_kind: EventCauseKind::Mutation,
            occurred_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("transition root run to running");

    run_store
        .spawn_handoff_run(SpawnHandoffRunCommand {
            parent_run_id: run_root.clone(),
            expected_parent_generation: ExecutionGeneration::initial(),
            expected_parent_revision: Some(Revision::new(2).unwrap()),
            child_run_id: run_child.clone(),
            child_bot_id: BotId::parse("bot_helper").unwrap(),
            child_bot_version: None,
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            child_policy_revision: Revision::zero(),
            requested_budget: TurnBudget::new(30_000, 4_000, 4, 1).unwrap(),
            actor_principal_id: Some(owner_id.clone()),
            occurred_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("spawn child handoff");

    run_store
        .create_root_run(CreateRootRunCommand {
            run_id: run_sibling.clone(),
            turn_id: turn_id.clone(),
            room_id: room_id.clone(),
            bot_id: BotId::parse("bot_helper").unwrap(),
            bot_version: None,
            initiating_principal_id: owner_id.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::zero(),
            budget: TurnBudget::new(60_000, 10_000, 10, 4).unwrap(),
            cause_kind: EventCauseKind::Mutation,
            occurred_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("create sibling run");

    // Seed active tool calls and pending approvals on Branch A child AND Branch B sibling.
    let tc_child = ResourceId::parse("tc_branch_a_child").unwrap();
    let tc_sibling = ResourceId::parse("tc_branch_b_sibling").unwrap();
    for (tc_id, target_run) in [(&tc_child, &run_child), (&tc_sibling, &run_sibling)] {
        tc_store
            .create_tool_call(CreateToolCallCommand {
                tool_call_id: tc_id.clone(),
                run_id: target_run.clone(),
                turn_id: turn_id.clone(),
                room_id: room_id.clone(),
                bot_id: BotId::parse("bot_helper").unwrap(),
                bot_version: BotVersion::initial(),
                tool_id: ToolId::parse("portfolio_inspect").unwrap(),
                tool_version: ToolVersion::parse("1.0.0").unwrap(),
                initial_status: ToolCallStatus::AwaitingApproval,
                execution_generation: ExecutionGeneration::initial(),
                execution_mode: ExecutionMode::Synthetic,
                canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
                safe_input_summary: "Inspect portfolio summary for desk room.".to_owned(),
                outcome_summary: None,
                isolation: WorkerIsolationReceiptRecord::synthetic_default(),
                cost: ToolCallCostSummaryRecord::default(),
                warnings: Vec::new(),
                actor_principal_id: Some(owner_id.clone()),
                requested_at: FIXED_NOW.to_owned(),
            })
            .await
            .expect("create tool call");
    }

    let apr_child = ApprovalId::parse("apr_branch_a_child").unwrap();
    let apr_sibling = ApprovalId::parse("apr_branch_b_sibling").unwrap();
    for (apr_id, bind_ref, target_run, tc_id) in [
        (&apr_child, "bind_branch_a", &run_child, &tc_child),
        (&apr_sibling, "bind_branch_b", &run_sibling, &tc_sibling),
    ] {
        approval_store
            .request_approval(RequestApprovalCommand {
                approval_id: apr_id.clone(),
                binding_ref: bind_ref.to_owned(),
                room_id: room_id.clone(),
                turn_id: turn_id.clone(),
                run_id: target_run.clone(),
                tool_call_id: tc_id.clone(),
                requester_bot_id: BotId::parse("bot_helper").unwrap(),
                requester_bot_version: BotVersion::initial(),
                requester_display_name: "Desk Analyst".to_owned(),
                owner_principal_id: owner_id.clone(),
                acting_principal_id: owner_id.clone(),
                tool_id: ToolId::parse("portfolio_inspect").unwrap(),
                tool_version: ToolVersion::parse("1.0.0").unwrap(),
                canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
                target_resource_id: ResourceId::parse("svc_port_01").unwrap(),
                disclosure_audience: DisclosureAudience::Room(room_id.clone()),
                destination: ProcessingDestinationRecord::local_default(),
                policy_revision: Revision::zero(),
                max_uses: 1,
                purpose: "Inspect read-only holdings for synthesis.".to_owned(),
                action_summary: "Run portfolio_inspect@1.0.0".to_owned(),
                affected_resource_summary: "Demo synthetic portfolio".to_owned(),
                safe_input_summary: "Inspect portfolio summary".to_owned(),
                expires_at: FIXED_EXPIRES.to_owned(),
                created_at: FIXED_NOW.to_owned(),
            })
            .await
            .expect("request approval");
    }

    // Register live in-flight harness handles and worker cancellation tokens.
    let (h_root, tok_root) = cancel_pair();
    let (h_child, tok_child) = cancel_pair();
    let (h_sibling, tok_sibling) = cancel_pair();
    let w_child = WorkerCancellationToken::new();
    let w_sibling = WorkerCancellationToken::new();

    cancellation_registry.register_harness(ActiveHarnessEntry {
        run_id: run_root.clone(),
        root_run_id: run_root.clone(),
        turn_id: turn_id.clone(),
        room_id: room_id.clone(),
        bot_id: BotId::parse("bot_lead").unwrap(),
        handle: h_root,
    });
    cancellation_registry.register_harness(ActiveHarnessEntry {
        run_id: run_child.clone(),
        root_run_id: run_root.clone(),
        turn_id: turn_id.clone(),
        room_id: room_id.clone(),
        bot_id: BotId::parse("bot_helper").unwrap(),
        handle: h_child,
    });
    cancellation_registry.register_harness(ActiveHarnessEntry {
        run_id: run_sibling.clone(),
        root_run_id: run_sibling.clone(),
        turn_id: turn_id.clone(),
        room_id: room_id.clone(),
        bot_id: BotId::parse("bot_helper").unwrap(),
        handle: h_sibling,
    });
    cancellation_registry.register_worker(ActiveWorkerEntry {
        worker_id: "wrk_branch_a_child".to_owned(),
        tool_call_id: Some(tc_child.as_str().to_owned()),
        run_id: run_child.clone(),
        root_run_id: run_root.clone(),
        turn_id: turn_id.clone(),
        room_id: room_id.clone(),
        bot_id: BotId::parse("bot_helper").unwrap(),
        token: w_child.clone(),
    });
    cancellation_registry.register_worker(ActiveWorkerEntry {
        worker_id: "wrk_branch_b_sibling".to_owned(),
        tool_call_id: Some(tc_sibling.as_str().to_owned()),
        run_id: run_sibling.clone(),
        root_run_id: run_sibling.clone(),
        turn_id: turn_id.clone(),
        room_id: room_id.clone(),
        bot_id: BotId::parse("bot_helper").unwrap(),
        token: w_sibling.clone(),
    });

    // Verify GET /api/v1/rooms/{room_id}/runs & GET /api/v1/rooms/{room_id}/runs/{run_id}.
    let (status, headers, runs_list) = send_req(
        &app,
        Method::GET,
        "/api/v1/rooms/room_desk_01/runs?turn_id=trn_cancel_001",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={runs_list}");
    assert_no_store_headers(&headers);
    assert_eq!(runs_list["total"], 3);
    assert!(runs_list["watermark"]["event_seq"].as_u64().unwrap() >= 1);

    let (status, headers, run_detail) = send_req(
        &app,
        Method::GET,
        "/api/v1/rooms/room_desk_01/runs/run_branch_a_root",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={run_detail}");
    assert_no_store_headers(&headers);
    assert_eq!(run_detail["run"]["run_id"], "run_branch_a_root");
    assert_eq!(
        run_detail["context_receipt"]["untrusted_evidence_fenced"],
        true
    );
    assert!(run_detail["run"].get("initiating_principal_id").is_none());

    // Invoke companion cancel route -> stops Branch A handles, workers, runs, tool calls & approvals
    // while leaving sibling Branch B completely untouched!
    let (status, _, cancel_body) = send_req(
        &app,
        Method::POST,
        "/api/v1/rooms/room_desk_01/runs/run_branch_a_root/cancel",
        Some(&cookie),
        Some("{}".to_owned()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={cancel_body}");
    assert!(tok_root.is_cancelled(), "root harness must be cancelled");
    assert!(tok_child.is_cancelled(), "child harness must be cancelled");
    assert!(w_child.is_cancelled(), "child worker must be cancelled");
    assert!(
        !tok_sibling.is_cancelled(),
        "sibling harness must NOT be cancelled"
    );
    assert!(
        !w_sibling.is_cancelled(),
        "sibling worker must NOT be cancelled"
    );

    assert_eq!(
        run_store.get_run(&run_root).await.unwrap().status,
        BotRunState::Cancelled
    );
    assert_eq!(
        run_store.get_run(&run_child).await.unwrap().status,
        BotRunState::Cancelled
    );
    assert_eq!(
        run_store.get_run(&run_sibling).await.unwrap().status,
        BotRunState::Queued
    );
    assert_eq!(
        approval_store
            .get_approval(&apr_child)
            .await
            .unwrap()
            .status,
        "cancelled"
    );
    assert_eq!(
        approval_store
            .get_approval(&apr_sibling)
            .await
            .unwrap()
            .status,
        "pending"
    );
    assert_eq!(
        tc_store
            .get_receipt(&room_id, &tc_child)
            .await
            .unwrap()
            .status,
        ToolCallStatus::Cancelled
    );
    assert_eq!(
        tc_store
            .get_receipt(&room_id, &tc_sibling)
            .await
            .unwrap()
            .status,
        ToolCallStatus::AwaitingApproval
    );

    let _ = std::fs::remove_dir_all(&home);
}

// ============================================================================
// 6. Approvals: Bot 403 Denial, Binding Checks & Concurrent Exhausted-Allowance 409
// ============================================================================

#[tokio::test]
async fn approvals_enforce_bot_denial_and_concurrent_exhausted_allowance_conflict() {
    let (home, _config, pool) = setup_store("approvals").await;

    let owner_auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let owner_app = terminalq_api::routes::router(owner_auth.clone())
        .merge(runtime_router(
            RuntimeRoutesState::new(owner_auth.clone(), Some(pool.clone()))
                .with_clock(fixed_clock()),
        ))
        .merge(runtime_approval_router(
            RuntimeApprovalRoutesState::new(owner_auth, Some(pool.clone()))
                .with_clock(fixed_clock()),
        ));
    let owner_cookie = bootstrap_cookie(&owner_app, TEST_OWNER_SECRET).await;

    // Seed bot + tool via HTTP.
    let (status, _, bot_created) = send_req(
        &owner_app,
        Method::POST,
        "/api/v1/bots",
        Some(&owner_cookie),
        Some(valid_bot_create_payload(Some("bot_approver_test"), "idem_apr_bot_01").to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let bot_principal_str = bot_created["bot"]["principal_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let (status, _, _) = send_req(
        &owner_app,
        Method::POST,
        "/api/v1/tools",
        Some(&owner_cookie),
        Some(
            valid_tool_create_payload("portfolio_inspect", "1.0.0", "idem_apr_tool_01").to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let room_id = RoomId::parse("room_desk_01").unwrap();
    let owner_id = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).unwrap();
    let turn_id = TurnId::parse("trn_apr_001").unwrap();
    let run_id = BotRunId::parse("run_apr_001").unwrap();
    let run_store = BotRunStore::new(pool.clone());
    run_store
        .create_root_run(CreateRootRunCommand {
            run_id: run_id.clone(),
            turn_id: turn_id.clone(),
            room_id: room_id.clone(),
            bot_id: BotId::parse("bot_approver_test").unwrap(),
            bot_version: None,
            initiating_principal_id: owner_id.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::zero(),
            budget: TurnBudget::new(60_000, 10_000, 10, 4).unwrap(),
            cause_kind: EventCauseKind::Mutation,
            occurred_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("create run");

    let tc_store = ToolCallStore::new(pool.clone());
    let approval_store = ApprovalStore::new(pool.clone());
    for (idx, (tc_s, apr_s, bind_s)) in [
        ("tc_apr_01", "apr_single_use_01", "bind_apr_01"),
        ("tc_apr_02", "apr_race_02", "bind_apr_02"),
    ]
    .iter()
    .enumerate()
    {
        let tc_id = ResourceId::parse(*tc_s).unwrap();
        tc_store
            .create_tool_call(CreateToolCallCommand {
                tool_call_id: tc_id.clone(),
                run_id: run_id.clone(),
                turn_id: turn_id.clone(),
                room_id: room_id.clone(),
                bot_id: BotId::parse("bot_approver_test").unwrap(),
                bot_version: BotVersion::initial(),
                tool_id: ToolId::parse("portfolio_inspect").unwrap(),
                tool_version: ToolVersion::parse("1.0.0").unwrap(),
                initial_status: ToolCallStatus::AwaitingApproval,
                execution_generation: ExecutionGeneration::initial(),
                execution_mode: ExecutionMode::Synthetic,
                canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
                safe_input_summary: format!("Portfolio inspect request #{idx}"),
                outcome_summary: None,
                isolation: WorkerIsolationReceiptRecord::synthetic_default(),
                cost: ToolCallCostSummaryRecord::default(),
                warnings: Vec::new(),
                actor_principal_id: Some(owner_id.clone()),
                requested_at: FIXED_NOW.to_owned(),
            })
            .await
            .expect("create tool call");

        approval_store
            .request_approval(RequestApprovalCommand {
                approval_id: ApprovalId::parse(*apr_s).unwrap(),
                binding_ref: (*bind_s).to_owned(),
                room_id: room_id.clone(),
                turn_id: turn_id.clone(),
                run_id: run_id.clone(),
                tool_call_id: tc_id,
                requester_bot_id: BotId::parse("bot_approver_test").unwrap(),
                requester_bot_version: BotVersion::initial(),
                requester_display_name: "Desk Analyst".to_owned(),
                owner_principal_id: owner_id.clone(),
                acting_principal_id: owner_id.clone(),
                tool_id: ToolId::parse("portfolio_inspect").unwrap(),
                tool_version: ToolVersion::parse("1.0.0").unwrap(),
                canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
                target_resource_id: ResourceId::parse("svc_port_01").unwrap(),
                disclosure_audience: DisclosureAudience::Room(room_id.clone()),
                destination: ProcessingDestinationRecord::local_default(),
                policy_revision: Revision::zero(),
                max_uses: 1,
                purpose: "Inspect portfolio balances.".to_owned(),
                action_summary: "Run portfolio_inspect@1.0.0".to_owned(),
                affected_resource_summary: "Synthetic portfolio".to_owned(),
                safe_input_summary: "Inspect summary".to_owned(),
                expires_at: FIXED_EXPIRES.to_owned(),
                created_at: FIXED_NOW.to_owned(),
            })
            .await
            .expect("request approval");
    }

    // 1. GET /api/v1/me/approvals lists 2 pending approvals.
    let (status, headers, list) = send_req(
        &owner_app,
        Method::GET,
        "/api/v1/me/approvals?status=pending&room_id=room_desk_01",
        Some(&owner_cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={list}");
    assert_no_store_headers(&headers);
    assert_eq!(list["pending_count"], 2);
    assert_eq!(list["total"], 2);
    assert_eq!(list["items"][0]["binding"]["max_uses"], 1);

    // 2. Bot principal attempting to decide an approval over HTTP -> 403 ForbiddenProblem + durable audit record!
    let leaked_bot_principal: &'static str = Box::leak(bot_principal_str.into_boxed_str());
    let bot_auth = AuthState::from_bootstrap_secret_for_principal(
        TEST_BOT_SECRET,
        Mode::Synthetic,
        SessionPrincipal {
            principal_id: leaked_bot_principal,
            kind: "bot",
            display_name: "Desk Analyst",
            role: "member",
            owner_principal_id: Some(LOCAL_OWNER_PRINCIPAL_ID),
        },
    );
    let bot_app = terminalq_api::routes::router(bot_auth.clone()).merge(runtime_approval_router(
        RuntimeApprovalRoutesState::new(bot_auth, Some(pool.clone())).with_clock(fixed_clock()),
    ));
    let bot_cookie = bootstrap_cookie(&bot_app, TEST_BOT_SECRET).await;

    let bot_decide_body = json!({
        "decision": "approve",
        "expected_policy_revision": 0,
        "expected_canonical_args_digest": DIGEST_A,
        "idempotency_key": "idem_bot_self_approve"
    });
    let (status, headers, body) = send_req(
        &bot_app,
        Method::POST,
        "/api/v1/me/approvals/apr_single_use_01/decision",
        Some(&bot_cookie),
        Some(bot_decide_body.to_string()),
        &[],
    )
    .await;
    assert_standard_problem(status, &headers, &body, StatusCode::FORBIDDEN, "forbidden");

    // Verify durable `approval_rejected` audit entry was recorded for the bot self-approval attempt!
    let (status, _, audit_list) = send_req(
        &owner_app,
        Method::GET,
        "/api/v1/audit/events?action_kind=approval_rejected",
        Some(&owner_cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        audit_list["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["outcome_code"] == "bot_self_approval_forbidden"),
        "expected durable bot_self_approval_forbidden audit record: {audit_list}"
    );

    // 3. Non-owner human attempting to decide owner's approval -> 403 Forbidden.
    let other_auth = AuthState::from_bootstrap_secret_for_principal(
        TEST_OTHER_SECRET,
        Mode::Synthetic,
        SessionPrincipal {
            principal_id: "prn_other_human",
            kind: "human",
            display_name: "Other Reviewer",
            role: "member",
            owner_principal_id: None,
        },
    );
    let other_app =
        terminalq_api::routes::router(other_auth.clone()).merge(runtime_approval_router(
            RuntimeApprovalRoutesState::new(other_auth, Some(pool.clone()))
                .with_clock(fixed_clock()),
        ));
    let other_cookie = bootstrap_cookie(&other_app, TEST_OTHER_SECRET).await;
    let (status, headers, body) = send_req(
        &other_app,
        Method::POST,
        "/api/v1/me/approvals/apr_single_use_01/decision",
        Some(&other_cookie),
        Some(bot_decide_body.to_string()),
        &[],
    )
    .await;
    assert_standard_problem(status, &headers, &body, StatusCode::FORBIDDEN, "forbidden");

    // 4. Binding digest mismatch -> 409 binding_mismatch; stale policy revision -> 409 stale_policy_revision.
    let bad_digest = json!({
        "decision": "approve",
        "expected_policy_revision": 0,
        "expected_canonical_args_digest": DIGEST_C,
        "idempotency_key": "idem_bad_digest_01"
    });
    let (status, headers, body) = send_req(
        &owner_app,
        Method::POST,
        "/api/v1/me/approvals/apr_single_use_01/decision",
        Some(&owner_cookie),
        Some(bad_digest.to_string()),
        &[],
    )
    .await;
    assert_runtime_conflict(status, &headers, &body, "binding_mismatch");

    let stale_pol = json!({
        "decision": "approve",
        "expected_policy_revision": 9,
        "expected_canonical_args_digest": DIGEST_A,
        "idempotency_key": "idem_stale_pol_01"
    });
    let (status, headers, body) = send_req(
        &owner_app,
        Method::POST,
        "/api/v1/me/approvals/apr_single_use_01/decision",
        Some(&owner_cookie),
        Some(stale_pol.to_string()),
        &[],
    )
    .await;
    assert_runtime_conflict(status, &headers, &body, "stale_policy_revision");

    // 5. Approve once, replay idempotently, then consume allowance and send concurrent HTTP decisions -> 409 allowance_exhausted!
    let approve_body = json!({
        "decision": "approve",
        "expected_policy_revision": 0,
        "expected_canonical_args_digest": DIGEST_A,
        "note": "Approved for desk synthesis.",
        "idempotency_key": "idem_approve_ok_01"
    });
    let (status, headers, decided) = send_req(
        &owner_app,
        Method::POST,
        "/api/v1/me/approvals/apr_single_use_01/decision",
        Some(&owner_cookie),
        Some(approve_body.to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={decided}");
    assert_no_store_headers(&headers);
    assert_eq!(decided["idempotent_replay"], false);
    assert_eq!(decided["approval"]["status"], "approved");

    let (status, _, replayed) = send_req(
        &owner_app,
        Method::POST,
        "/api/v1/me/approvals/apr_single_use_01/decision",
        Some(&owner_cookie),
        Some(approve_body.to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replayed["idempotent_replay"], true);

    // Consume the single-use allowance (uses_consumed = 1 -> status = "consumed").
    let invoked_at_ms = u64::try_from(
        Utc.with_ymd_and_hms(2026, 6, 1, 12, 1, 0)
            .unwrap()
            .timestamp_millis(),
    )
    .unwrap();
    let invocation = ApprovalInvocation {
        run_id: run_id.clone(),
        tool_id: ToolId::parse("portfolio_inspect").unwrap(),
        tool_version: ToolVersion::parse("1.0.0").unwrap(),
        canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
        target: ResourceId::parse("svc_port_01").unwrap(),
        acting_principal: owner_id.clone(),
        disclosure_audience: DisclosureAudience::Room(room_id.clone()),
        destination: ProcessingDestination::local("local_anvil").unwrap(),
        policy_revision: Revision::zero(),
        invoked_at_epoch_ms: invoked_at_ms,
    };
    approval_store
        .verify_and_consume_approval(
            ConsumeApprovalCommand::from_invocation(
                ApprovalId::parse("apr_single_use_01").unwrap(),
                invocation,
                owner_id.clone(),
            )
            .unwrap(),
        )
        .await
        .expect("consume single-use allowance");

    // Concurrent HTTP decision attempts against exhausted approval must all return 409 allowance_exhausted.
    let exhausted_1 = json!({
        "decision": "approve",
        "expected_policy_revision": 0,
        "expected_canonical_args_digest": DIGEST_A,
        "idempotency_key": "idem_exhausted_c1"
    });
    let exhausted_2 = json!({
        "decision": "deny",
        "expected_policy_revision": 0,
        "expected_canonical_args_digest": DIGEST_A,
        "idempotency_key": "idem_exhausted_c2"
    });
    let (r1, r2) = tokio::join!(
        send_req(
            &owner_app,
            Method::POST,
            "/api/v1/me/approvals/apr_single_use_01/decision",
            Some(&owner_cookie),
            Some(exhausted_1.to_string()),
            &[],
        ),
        send_req(
            &owner_app,
            Method::POST,
            "/api/v1/me/approvals/apr_single_use_01/decision",
            Some(&owner_cookie),
            Some(exhausted_2.to_string()),
            &[],
        )
    );
    assert_runtime_conflict(r1.0, &r1.1, &r1.2, "allowance_exhausted");
    assert_runtime_conflict(r2.0, &r2.1, &r2.2, "allowance_exhausted");

    // 6. Concurrent race on fresh pending approval `apr_race_02`: exactly 1 wins with 200,
    //    all losing concurrent writers fail closed with 409 RuntimeConflictProblem.
    let race_reqs: Vec<String> = (1..=4)
        .map(|i| {
            json!({
                "decision": "approve",
                "expected_policy_revision": 0,
                "expected_canonical_args_digest": DIGEST_A,
                "idempotency_key": format!("idem_race_concurrent_{i:02}")
            })
            .to_string()
        })
        .collect();
    let (a, b, c, d) = tokio::join!(
        send_req(
            &owner_app,
            Method::POST,
            "/api/v1/me/approvals/apr_race_02/decision",
            Some(&owner_cookie),
            Some(race_reqs[0].clone()),
            &[],
        ),
        send_req(
            &owner_app,
            Method::POST,
            "/api/v1/me/approvals/apr_race_02/decision",
            Some(&owner_cookie),
            Some(race_reqs[1].clone()),
            &[],
        ),
        send_req(
            &owner_app,
            Method::POST,
            "/api/v1/me/approvals/apr_race_02/decision",
            Some(&owner_cookie),
            Some(race_reqs[2].clone()),
            &[],
        ),
        send_req(
            &owner_app,
            Method::POST,
            "/api/v1/me/approvals/apr_race_02/decision",
            Some(&owner_cookie),
            Some(race_reqs[3].clone()),
            &[],
        )
    );
    let results = [a, b, c, d];
    let wins = results
        .iter()
        .filter(|(s, _, _)| *s == StatusCode::OK)
        .count();
    assert_eq!(
        wins, 1,
        "exactly one concurrent approval decision must succeed"
    );
    for (status, headers, body) in &results {
        if *status != StatusCode::OK {
            assert_eq!(
                *status,
                StatusCode::CONFLICT,
                "losing race must be 409: {body}"
            );
            assert_no_store_headers(headers);
            assert_eq!(body["type"], PROBLEM_SAFE_TYPE_RUNTIME_CONFLICT);
            assert!(matches!(
                body["code"].as_str(),
                Some("approval_not_pending" | "stale_revision" | "allowance_exhausted")
            ));
        }
    }

    let _ = std::fs::remove_dir_all(&home);
}

// ============================================================================
// 7. Post-Revocation Receipt Redaction & Redacted Audit Endpoint
// ============================================================================

#[tokio::test]
async fn receipts_and_audit_omit_private_content_and_redact_after_revocation() {
    let (home, config, pool) = setup_store("revocation-audit").await;
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let app = router_with_auth_and_runtime(
        config,
        LiveDependencies::default(),
        auth,
        PreferenceStore::new(pool.clone()),
        RuntimeCancellationRegistry::new(),
    );
    let cookie = bootstrap_cookie(&app, TEST_OWNER_SECRET).await;

    // Seed bot + tool.
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/api/v1/bots",
        Some(&cookie),
        Some(valid_bot_create_payload(Some("bot_audit_spec"), "idem_aud_bot_01").to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/api/v1/tools",
        Some(&cookie),
        Some(
            valid_tool_create_payload("deterministic_calculate", "1.0.0", "idem_aud_tool_01")
                .to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let room_id = RoomId::parse("room_desk_01").unwrap();
    let owner_id = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).unwrap();
    let turn_id = TurnId::parse("trn_audit_001").unwrap();
    let run_id = BotRunId::parse("run_audit_001").unwrap();
    let tc_id = ResourceId::parse("tc_audit_001").unwrap();

    BotRunStore::new(pool.clone())
        .create_root_run(CreateRootRunCommand {
            run_id: run_id.clone(),
            turn_id: turn_id.clone(),
            room_id: room_id.clone(),
            bot_id: BotId::parse("bot_audit_spec").unwrap(),
            bot_version: None,
            initiating_principal_id: owner_id.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::zero(),
            budget: TurnBudget::new(60_000, 10_000, 10, 4).unwrap(),
            cause_kind: EventCauseKind::Mutation,
            occurred_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("create run");

    let tc_store = ToolCallStore::new(pool.clone());
    tc_store
        .create_tool_call(CreateToolCallCommand {
            tool_call_id: tc_id.clone(),
            run_id: run_id.clone(),
            turn_id: turn_id.clone(),
            room_id: room_id.clone(),
            bot_id: BotId::parse("bot_audit_spec").unwrap(),
            bot_version: BotVersion::initial(),
            tool_id: ToolId::parse("deterministic_calculate").unwrap(),
            tool_version: ToolVersion::parse("1.0.0").unwrap(),
            initial_status: ToolCallStatus::Requested,
            execution_generation: ExecutionGeneration::initial(),
            execution_mode: ExecutionMode::Synthetic,
            canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            safe_input_summary: "Compute net margin across Q1 filings.".to_owned(),
            outcome_summary: None,
            isolation: WorkerIsolationReceiptRecord {
                backend: WorkerIsolationBackend::Synthetic,
                network_egress: WorkerNetworkEgress::None,
                read_only_root_fs: true,
                limit_exceeded: None,
                vault_ref: Some("vlt_demo_portfolio_001".to_owned()),
            },
            cost: ToolCallCostSummaryRecord {
                tokens_used: 120,
                duration_ms: 45,
                estimated_cost_micros: 0,
                currency: "USD".to_owned(),
                quota_bucket: Some("local_readonly".to_owned()),
            },
            warnings: vec!["synthetic_fixture_mode".to_owned()],
            actor_principal_id: Some(owner_id.clone()),
            requested_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("create tool call");

    // Transition requested -> running -> completed with evidence & calculation lineage.
    for (exp_rev, next_status, evidence_ids, lineage, outcome) in [
        (1, ToolCallStatus::Running, vec![], None, None),
        (
            2,
            ToolCallStatus::Completed,
            vec![ResourceId::parse("ev_filing_q1").unwrap()],
            Some(CalculationLineageRecord {
                calculation_id: "calc_margin_01".to_owned(),
                calculation_name: "net_margin".to_owned(),
                calculation_version: "1.0.0".to_owned(),
                input_evidence_ids: vec!["ev_filing_q1".to_owned()],
                formula_summary: "net_income / revenue".to_owned(),
                inputs_digest: DIGEST_B.to_owned(),
                computed_at: FIXED_NOW.to_owned(),
            }),
            Some("Computed net margin = 18.4% from verified filing evidence.".to_owned()),
        ),
    ] {
        tc_store
            .transition_tool_call(TransitionToolCallCommand {
                room_id: room_id.clone(),
                tool_call_id: tc_id.clone(),
                expected_revision: Revision::new(exp_rev).unwrap(),
                expected_execution_generation: ExecutionGeneration::initial(),
                next_status,
                outcome_summary: outcome,
                approval_id: None,
                evidence_ids,
                calculation_lineage: lineage,
                isolation: None,
                cost: None,
                warnings: None,
                actor_principal_id: Some(owner_id.clone()),
                occurred_at: FIXED_NOW.to_owned(),
            })
            .await
            .expect("transition tool call");
    }

    // Before revocation: GET /api/v1/rooms/{room_id}/tool-calls/{tool_call_id} returns full safe receipt.
    let (status, headers, before) = send_req(
        &app,
        Method::GET,
        "/api/v1/rooms/room_desk_01/tool-calls/tc_audit_001",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={before}");
    assert_no_store_headers(&headers);
    assert_eq!(before["post_revocation_redacted"], false);
    assert_eq!(before["evidence_ids"], json!(["ev_filing_q1"]));
    assert_eq!(
        before["calculation_lineage"]["calculation_id"],
        "calc_margin_01"
    );
    assert_eq!(before["isolation"]["vault_ref"], "vlt_demo_portfolio_001");

    // Append a runtime audit record whose raw summary attempts to inject private reasoning + bearer credential.
    let audit_store = RuntimeAuditStore::new(pool.clone());
    audit_store
        .append(RecordRuntimeAuditCommand {
            audit_event_id: Some("aud_redact_check_01".to_owned()),
            room_id: Some(room_id.clone()),
            principal_id: owner_id.clone(),
            authorizer_principal_id: Some(owner_id.clone()),
            bot_id: Some(BotId::parse("bot_audit_spec").unwrap()),
            bot_version: Some(BotVersion::initial()),
            run_id: Some(run_id.clone()),
            execution_generation: Some(ExecutionGeneration::initial()),
            tool_id: Some(ToolId::parse("deterministic_calculate").unwrap()),
            tool_version: Some(ToolVersion::parse("1.0.0").unwrap()),
            tool_call_id: Some(tc_id.clone()),
            approval_id: None,
            action_kind: RuntimeAuditActionKind::ToolCallCompleted,
            policy_decision: RuntimePolicyDecision::Allow,
            policy_revision: Revision::zero(),
            outcome_code: "tool_call_completed".to_owned(),
            outcome_summary: "<thinking>secret chain of thought</thinking> Bearer sk-live-999999999 prompt_body=raw".to_owned(),
            occurred_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("append audit event");

    // Now revoke evidence on the tool call!
    tc_store
        .mark_post_revocation_redacted(MarkToolCallRedactedCommand {
            room_id: room_id.clone(),
            tool_call_id: tc_id.clone(),
            actor_principal_id: owner_id.clone(),
            expected_revision: None,
            reason: "Owner revoked underlying evidence.".to_owned(),
            occurred_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("mark post-revocation redacted");

    // After revocation: receipt retains permitted historical attribution while withholding restricted details.
    let (status, headers, after) = send_req(
        &app,
        Method::GET,
        "/api/v1/rooms/room_desk_01/tool-calls/tc_audit_001",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={after}");
    assert_no_store_headers(&headers);
    assert_eq!(after["post_revocation_redacted"], true);
    assert_eq!(after["tool_call_id"], "tc_audit_001");
    assert_eq!(after["run_id"], "run_audit_001");
    assert_eq!(after["bot_id"], "bot_audit_spec");
    assert_eq!(after["tool_id"], "deterministic_calculate");
    assert_eq!(after["tool_version"], "1.0.0");
    assert_eq!(after["safe_input_summary"], REDACTED_INPUT_SUMMARY);
    assert_eq!(after["outcome_summary"], WITHHELD_AFTER_REVOCATION_SUMMARY);
    assert_eq!(after["evidence_ids"], json!([]));
    assert!(after.get("calculation_lineage").is_none());
    assert!(after["isolation"]["vault_ref"].is_null());

    // Run detail also projects the post-revocation redacted tool receipt.
    let (status, _, run_after) = send_req(
        &app,
        Method::GET,
        "/api/v1/rooms/room_desk_01/runs/run_audit_001",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        run_after["tool_receipts"][0]["post_revocation_redacted"],
        true
    );
    assert_eq!(
        run_after["tool_receipts"][0]["safe_input_summary"],
        REDACTED_INPUT_SUMMARY
    );

    // Query GET /api/v1/audit/events: zero private reasoning, prompt bodies or credentials;
    // revoked tool-call audit record withholds restricted details while retaining attribution!
    let (status, headers, audit_body) = send_req(
        &app,
        Method::GET,
        "/api/v1/audit/events?room_id=room_desk_01&run_id=run_audit_001&tool_id=deterministic_calculate",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={audit_body}");
    assert_no_store_headers(&headers);
    let serialized = audit_body.to_string();
    for forbidden in [
        "<thinking>",
        "chain of thought",
        "sk-live-",
        "Bearer ",
        "PRIVATE PROMPT",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "audit output leaked forbidden content `{forbidden}`: {serialized}"
        );
    }
    let items = audit_body["items"].as_array().expect("audit items");
    assert!(!items.is_empty());
    let target = items
        .iter()
        .find(|item| item["audit_event_id"] == "aud_redact_check_01")
        .expect("redacted audit event must remain attributable");
    assert_eq!(target["redacted"], true);
    assert_eq!(target["principal_id"], LOCAL_OWNER_PRINCIPAL_ID);
    assert_eq!(target["bot_id"], "bot_audit_spec");
    assert_eq!(target["tool_id"], "deterministic_calculate");
    assert_eq!(target["tool_version"], "1.0.0");
    assert_eq!(target["outcome_summary"], WITHHELD_AFTER_REVOCATION_SUMMARY);

    let _ = std::fs::remove_dir_all(&home);
}
