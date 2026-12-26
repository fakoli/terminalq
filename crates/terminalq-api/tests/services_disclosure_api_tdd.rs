//! Authenticated HTTP, SSE and OpenAPI contract TDD tests for
//! `/api/v1/me/services*`, `/api/v1/me/disclosures*`,
//! `/api/v1/rooms/{room_id}/privacy-policy`, the `POST /api/v1/rooms/{room_id}/promote`
//! privacy-confirmation hook, and per-principal authorized SSE delivery/replay
//! (`terminalq-04-memory-services:T405`).

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use terminalq_api::auth::{AuthState, SessionPrincipal};
use terminalq_api::config::Mode;
use terminalq_api::rooms_lifecycle::{
    RoomsLifecycleState, router_with_state as rooms_router_with_state,
};
use terminalq_api::routes;
use terminalq_api::services_disclosure_routes::{
    AuthorizedPrivacySseService, PROBLEM_SAFE_DETAIL_PRIVACY_CONFLICT,
    PROBLEM_SAFE_TITLE_PRIVACY_CONFLICT, PROBLEM_SAFE_TYPE_PRIVACY_CONFLICT,
    ServicesDisclosureState, compose_privacy_router, router as privacy_rest_router,
    router_with_authorized_sse, temporary_room_privacy_rules_preview,
};
use terminalq_api::sse::{SseService, router as legacy_sse_router};
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyMode,
    PolicyService, PrincipalRole, ProtectedSurface, ResolvedCaller, ServiceScope,
};
use terminalq_domain::room::RoomId;
use terminalq_runtime::auth_cache::{
    AuthPartitionedCache, CacheAccessDescriptor, CacheLookup, EffectiveAuthContext,
    EffectiveAuthContextSpec,
};
use terminalq_runtime::revocation_bus::{
    AccountRef, AuthorizationGrantSpec, DisclosureAudienceScope as BusAudienceScope, RevocationBus,
};
use terminalq_store::disclosures::{
    CreateDisclosureProposalRequest, DisclosureAudienceScope, DisclosureStore,
    ReviseDisclosureProposalRequest, compute_content_sha256,
};
use terminalq_store::events::EventStore;
use terminalq_store::room_lifecycle::RoomLifecycleStore;
use terminalq_store::service_bindings::ServiceBindingStore;
use terminalq_store::startup;
use tower::ServiceExt;

const OPENAPI_YAML: &str = include_str!("../../../contracts/openapi.yaml");
const SECRET: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECRET_OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SECRET_BOT: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const LOOPBACK_HOST: &str = "127.0.0.1:7313";
const LOOPBACK_ORIGIN: &str = "http://127.0.0.1:7313";
static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct PrivacyApiHarness {
    app: Router,
    other_app: Router,
    bot_app: Router,
    state: ServicesDisclosureState,
    pool: sqlx::SqlitePool,
    owner_cookie: String,
    other_cookie: String,
    bot_cookie: String,
    clock_epoch: Arc<AtomicI64>,
    root: PathBuf,
}

impl Drop for PrivacyApiHarness {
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
        principal_id: "prn_other_human",
        kind: "human",
        display_name: "Other Member",
        role: "member",
        owner_principal_id: None,
    }
}

fn vigil_bot_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "bot_vigil",
        kind: "bot",
        display_name: "VIGIL",
        role: "member",
        owner_principal_id: Some("prn_owner_human"),
    }
}

async fn boot_harness(label: &str, initial_iso: &str) -> PrivacyApiHarness {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-services-disclosure-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create test root");
    let db_path = root.join("store.sqlite3");
    let pool = startup::open_local(&db_path, false)
        .await
        .expect("open v6 store");

    sqlx::raw_sql(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner_human', 'human', 'Demo Owner', '2026-01-10T09:00:00Z'),
             ('prn_other_human', 'human', 'Other Member', '2026-01-10T09:00:00Z'),
             ('bot_vigil', 'bot', 'VIGIL', '2026-01-10T09:00:00Z'),
             ('bot_quill', 'bot', 'QUILL', '2026-01-10T09:00:00Z');",
    )
    .execute(&pool)
    .await
    .expect("seed principals");

    let initial_ts = DateTime::parse_from_rfc3339(initial_iso)
        .expect("valid iso")
        .timestamp();
    let clock_epoch = Arc::new(AtomicI64::new(initial_ts));

    let service_store = ServiceBindingStore::new(pool.clone(), PolicyMode::Synthetic);
    let disclosure_store = DisclosureStore::new(pool.clone(), PolicyMode::Synthetic);
    let room_store = RoomLifecycleStore::new(pool.clone());
    let revocation_bus = RevocationBus::new();

    let build_app = |auth: AuthState,
                     svc: ServiceBindingStore,
                     dsc: DisclosureStore,
                     rm: RoomLifecycleStore,
                     bus: Arc<RevocationBus>,
                     clk: Arc<AtomicI64>| {
        let clk1 = Arc::clone(&clk);
        let state =
            ServicesDisclosureState::new(auth.clone(), svc, dsc, bus).with_clock(move || {
                DateTime::<Utc>::from_timestamp(clk1.load(Ordering::SeqCst), 0)
                    .expect("valid clock")
            });
        let clk2 = Arc::clone(&clk);
        let rooms_state = RoomsLifecycleState::new(auth.clone(), rm)
            .with_clock(move || {
                DateTime::<Utc>::from_timestamp(clk2.load(Ordering::SeqCst), 0)
                    .expect("valid clock")
            })
            .with_promotion_privacy_hook(state.promotion_privacy_hook());
        let app = routes::router(auth)
            .merge(rooms_router_with_state(rooms_state))
            .merge(router_with_authorized_sse(state.clone()));
        (app, state)
    };

    let owner_auth =
        AuthState::from_bootstrap_secret_for_principal(SECRET, Mode::Synthetic, owner_principal());
    let (app, state) = build_app(
        owner_auth,
        service_store.clone(),
        disclosure_store.clone(),
        room_store.clone(),
        Arc::clone(&revocation_bus),
        Arc::clone(&clock_epoch),
    );
    let owner_cookie = bootstrap_cookie(&app, SECRET).await;

    let other_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_OTHER,
        Mode::Synthetic,
        member_principal(),
    );
    let (other_app, _) = build_app(
        other_auth,
        service_store.clone(),
        disclosure_store.clone(),
        room_store.clone(),
        Arc::clone(&revocation_bus),
        Arc::clone(&clock_epoch),
    );
    let other_cookie = bootstrap_cookie(&other_app, SECRET_OTHER).await;

    let bot_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_BOT,
        Mode::Synthetic,
        vigil_bot_principal(),
    );
    let (bot_app, _) = build_app(
        bot_auth,
        service_store,
        disclosure_store,
        room_store,
        revocation_bus,
        Arc::clone(&clock_epoch),
    );
    let bot_cookie = bootstrap_cookie(&bot_app, SECRET_BOT).await;

    PrivacyApiHarness {
        app,
        other_app,
        bot_app,
        state,
        pool,
        owner_cookie,
        other_cookie,
        bot_cookie,
        clock_epoch,
        root,
    }
}

async fn bootstrap_cookie(app: &Router, secret: &str) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, LOOPBACK_HOST)
                .header(ORIGIN, LOOPBACK_ORIGIN)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"secret":"{secret}"}}"#)))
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

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let raw = body.map(|v| serde_json::to_string(&v).unwrap());
    send_raw_str(
        app,
        method,
        uri,
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        cookie,
        raw,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn send_raw_str(
    app: &Router,
    method: Method,
    uri: &str,
    host: &str,
    origin: Option<&str>,
    cookie: Option<&str>,
    body: Option<String>,
    extra_header: Option<(&str, &str)>,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(HOST, host);
    if let Some(o) = origin {
        builder = builder.header(ORIGIN, o);
    }
    if let Some(c) = cookie {
        builder = builder.header(COOKIE, c);
    }
    if let Some((k, v)) = extra_header {
        builder = builder.header(k, v);
    }
    let req = match body {
        Some(raw) => builder
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(raw))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.clone().oneshot(req).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    assert_eq!(
        headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "every API response must carry Cache-Control: no-store"
    );
    assert_eq!(
        headers
            .get(X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff"),
        "every API response must carry X-Content-Type-Options: nosniff"
    );
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .expect("read body");
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, value)
}

fn vigil_bot_caller(room_id: &str, run_id: &str) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let bot = Principal::new(
        PrincipalId::parse("bot_vigil").unwrap(),
        PrincipalKind::Bot,
        "VIGIL",
    )
    .unwrap();
    let owner = Principal::new(
        PrincipalId::parse("prn_owner_human").unwrap(),
        PrincipalKind::Human,
        "Demo Owner",
    )
    .unwrap();
    let attr = BotActionAttribution::new(
        bot,
        BotId::parse("bot_vigil").unwrap(),
        owner,
        "ses_owner_01",
        PrincipalRole::Owner,
        RoomId::parse(room_id).unwrap(),
        BotRunId::parse(run_id).unwrap(),
    )
    .unwrap();
    policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(CallerIdentity::Bot(attr)),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Write,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: 1_768_487_400_000,
        })
        .unwrap()
        .0
}

fn assert_privacy_conflict(status: StatusCode, headers: &HeaderMap, body: &Value, code: &str) {
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );
    assert_eq!(body["type"], PROBLEM_SAFE_TYPE_PRIVACY_CONFLICT);
    assert_eq!(body["title"], PROBLEM_SAFE_TITLE_PRIVACY_CONFLICT);
    assert_eq!(body["status"], 409);
    assert_eq!(body["detail"], PROBLEM_SAFE_DETAIL_PRIVACY_CONFLICT);
    assert_eq!(body["code"], code);
    assert!(body.get("errors").is_none());
}

/// Validates `DisclosureList` strictly against `contracts/openapi.yaml#/components/schemas/DisclosureList`.
fn assert_openapi_disclosure_list(value: &Value) {
    assert!(
        OPENAPI_YAML.contains("    DisclosureList:\n"),
        "contracts/openapi.yaml missing DisclosureList schema"
    );
    assert!(
        OPENAPI_YAML.contains("    DisclosureProposal:\n"),
        "contracts/openapi.yaml missing DisclosureProposal schema"
    );
    let obj = value.as_object().expect("DisclosureList must be object");
    let expected_keys: BTreeSet<&str> = [
        "principal_id",
        "items",
        "pending_count",
        "next_cursor",
        "total",
    ]
    .into_iter()
    .collect();
    let actual_keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(
        actual_keys, expected_keys,
        "DisclosureList keys must exactly match contracts/openapi.yaml"
    );
    assert!(obj["principal_id"].as_str().is_some());
    assert!(obj["pending_count"].as_u64().is_some());
    assert!(obj["total"].as_u64().is_some());
    assert!(obj["next_cursor"].is_null() || obj["next_cursor"].is_string());

    let items = obj["items"].as_array().expect("items array");
    let allowed_proposal_keys: BTreeSet<&str> = [
        "disclosure_id",
        "owner_principal_id",
        "requester_bot_id",
        "requester_display_name",
        "initiating_principal_id",
        "source_binding_id",
        "source_run_id",
        "destination_room_id",
        "audience_scope",
        "proposed_summary",
        "content_sha256",
        "non_recallable_notice",
        "processing_destination",
        "policy_version",
        "status",
        "revision",
        "expires_at",
        "decision",
        "published_contribution_id",
        "invalidation_reason",
        "created_at",
        "updated_at",
    ]
    .into_iter()
    .collect();
    let required_proposal_keys: BTreeSet<&str> = [
        "disclosure_id",
        "owner_principal_id",
        "requester_bot_id",
        "requester_display_name",
        "initiating_principal_id",
        "source_run_id",
        "destination_room_id",
        "audience_scope",
        "proposed_summary",
        "content_sha256",
        "non_recallable_notice",
        "processing_destination",
        "policy_version",
        "status",
        "revision",
        "expires_at",
        "created_at",
        "updated_at",
    ]
    .into_iter()
    .collect();

    for item in items {
        let p = item.as_object().expect("DisclosureProposal must be object");
        let p_keys: BTreeSet<&str> = p.keys().map(String::as_str).collect();
        for req in &required_proposal_keys {
            assert!(
                p_keys.contains(req),
                "DisclosureProposal missing required field {req}"
            );
        }
        for key in &p_keys {
            assert!(
                allowed_proposal_keys.contains(key),
                "DisclosureProposal has unexpected field {key} (additionalProperties: false)"
            );
        }
        assert_eq!(p["content_sha256"].as_str().unwrap().len(), 64);
        assert!(p["policy_version"].as_u64().unwrap() >= 1);
        assert!(p["revision"].as_u64().unwrap() >= 1);
        if let Some(decision) = p.get("decision") {
            let d = decision
                .as_object()
                .expect("decision must be object when present");
            let d_keys: BTreeSet<&str> = d.keys().map(String::as_str).collect();
            let expected_d: BTreeSet<&str> = [
                "decider_principal_id",
                "decision",
                "policy_version",
                "non_recallable_acknowledged",
                "note",
                "decided_at",
            ]
            .into_iter()
            .collect();
            assert_eq!(d_keys, expected_d);
        }
    }
}

/// Validates `RoomPrivacyPolicy` strictly against `contracts/openapi.yaml#/components/schemas/RoomPrivacyPolicy`.
fn assert_openapi_room_privacy_policy(value: &Value, expect_temporary: bool) {
    assert!(
        OPENAPI_YAML.contains("    RoomPrivacyPolicy:\n"),
        "contracts/openapi.yaml missing RoomPrivacyPolicy schema"
    );
    assert!(
        OPENAPI_YAML.contains("    TemporaryRoomPrivacyRules:\n"),
        "contracts/openapi.yaml missing TemporaryRoomPrivacyRules schema"
    );
    let obj = value.as_object().expect("RoomPrivacyPolicy must be object");
    let mut expected_keys: BTreeSet<&str> = [
        "room_id",
        "room_kind",
        "policy_version",
        "memory_capture_mode",
        "memory_recall_enabled",
        "allow_service_invocations",
        "allowed_service_providers",
        "default_disclosure_requires_approval",
        "local_only_processing",
        "paid_ai_disabled_in_v1",
        "updated_by_principal_id",
        "updated_at",
    ]
    .into_iter()
    .collect();
    if expect_temporary {
        expected_keys.insert("temporary_room_rules");
    }
    let actual_keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(
        actual_keys, expected_keys,
        "RoomPrivacyPolicy keys must match contracts/openapi.yaml (temporary={expect_temporary})"
    );
    assert_eq!(obj["default_disclosure_requires_approval"], json!(true));
    assert_eq!(obj["paid_ai_disabled_in_v1"], json!(true));
    assert!(obj["policy_version"].as_u64().unwrap() >= 1);
    if expect_temporary {
        assert_eq!(obj["room_kind"], json!("temporary"));
        let rules = obj["temporary_room_rules"]
            .as_object()
            .expect("temporary_room_rules required for temporary rooms");
        let rule_keys: BTreeSet<&str> = rules.keys().map(String::as_str).collect();
        let expected_rules: BTreeSet<&str> = [
            "default_ttl_hours",
            "renewable",
            "excluded_from_backups",
            "purge_target_minutes",
            "tombstone_retained",
            "survival_notice",
        ]
        .into_iter()
        .collect();
        assert_eq!(rule_keys, expected_rules);
        assert_eq!(rules["excluded_from_backups"], json!(true));
        assert_eq!(rules["tombstone_retained"], json!(true));
    } else {
        assert_eq!(obj["room_kind"], json!("persistent"));
        assert!(obj.get("temporary_room_rules").is_none());
    }
}

#[tokio::test]
async fn services_rest_lifecycle_revocation_cache_invalidation_and_per_principal_sse() {
    let h = boot_harness("services-sse", "2026-01-15T14:00:00Z").await;

    // Create persistent room and add prn_other_human as a room member.
    let (st, _, created_room) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/rooms",
        Some(&h.owner_cookie),
        Some(json!({
            "title": "Portfolio Desk",
            "profile": "general",
            "room_kind": "persistent",
            "idempotency_key": "room-svc-sse-0001"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let room_id = created_room["room"]["room_id"].as_str().unwrap().to_owned();
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES (?, 'prn_other_human', 'member')",
    )
    .bind(&room_id)
    .execute(&h.pool)
    .await
    .unwrap();

    // Invalid write/trading scopes fail closed with HTTP 400 (NEVER 422!).
    let (st, _, body) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/me/services",
        Some(&h.owner_cookie),
        Some(json!({
            "provider": "portfolio",
            "account_ref": "acct-01",
            "account_label": "Bad Trade Scope",
            "granted_scopes": ["trade:execute"],
            "vault_ref": "vlt_bad_trade_01"
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "invalid write scope must return 400, not 422"
    );
    assert_eq!(body["status"], 400);

    // Duplicate JSON keys fail closed with HTTP 400.
    let (st, _, dup_body) = send_raw_str(
        &h.app,
        Method::POST,
        "/api/v1/me/services",
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(&h.owner_cookie),
        Some(r#"{"provider":"portfolio","provider":"watchlist","account_ref":"a1","account_label":"Dup","granted_scopes":["portfolio:read"],"vault_ref":"vlt_dup_01"}"#.to_owned()),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(dup_body["errors"][0]["code"], "duplicate_key");

    // Loopback Host/Origin and cookieAuth enforcement.
    let (st, _, _) = send_json(&h.app, Method::GET, "/api/v1/me/services", None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _) = send_raw_str(
        &h.app,
        Method::GET,
        "/api/v1/me/services",
        "evil.example.test",
        None,
        Some(&h.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = send_raw_str(
        &h.app,
        Method::POST,
        "/api/v1/me/services",
        LOOPBACK_HOST,
        Some("http://127.0.0.1:9999"),
        Some(&h.owner_cookie),
        Some("{}".to_owned()),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Spoofed x-user-id rejected with 403.
    let (st, _, _) = send_raw_str(
        &h.app,
        Method::GET,
        "/api/v1/me/services",
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(&h.owner_cookie),
        None,
        Some(("x-user-id", "prn_other_human")),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Connect read-only portfolio service -> zero automatic bot/room grants!
    let (st, _, connected) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/me/services",
        Some(&h.owner_cookie),
        Some(json!({
            "provider": "portfolio",
            "account_ref": "acct-core-01",
            "account_label": "Core Portfolio RO",
            "granted_scopes": ["portfolio:read", "portfolio:positions:read"],
            "vault_ref": "vlt_core_portfolio_01",
            "idempotency_key": "connect-core-0001"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(connected["read_only"], json!(true));
    assert_eq!(connected["permitted_bot_ids"], json!([]));
    assert_eq!(connected["permitted_room_ids"], json!([]));
    assert_eq!(connected["vault_ref"], json!("vlt_core_portfolio_01"));
    assert_eq!(connected["vault_status"], json!("available"));
    assert_eq!(connected["revision"], json!(1));
    let binding_id = connected["binding_id"].as_str().unwrap().to_owned();

    // Cross-principal read fails closed (403) without leaking previews.
    let (st, _, cross_body) = send_json(
        &h.other_app,
        Method::GET,
        &format!("/api/v1/me/services/{binding_id}"),
        Some(&h.other_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(!cross_body.to_string().contains("Core Portfolio RO"));

    // PATCH grants VIGIL + room_id; stale expected_revision -> 409 PrivacyConflictProblem.
    let (st, headers, stale) = send_json(
        &h.app,
        Method::PATCH,
        &format!("/api/v1/me/services/{binding_id}"),
        Some(&h.owner_cookie),
        Some(json!({
            "expected_revision": 99,
            "permitted_bot_ids": ["bot_vigil"]
        })),
    )
    .await;
    assert_privacy_conflict(st, &headers, &stale, "stale_revision");

    let (st, _, updated) = send_json(
        &h.app,
        Method::PATCH,
        &format!("/api/v1/me/services/{binding_id}"),
        Some(&h.owner_cookie),
        Some(json!({
            "expected_revision": 1,
            "permitted_bot_ids": ["bot_vigil"],
            "permitted_room_ids": [room_id]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(updated["revision"], json!(2));
    assert_eq!(updated["permitted_bot_ids"], json!(["bot_vigil"]));
    assert_eq!(updated["permitted_room_ids"], json!([room_id]));

    // Attach an AuthPartitionedCache entry bound to this service binding to verify <=1s eviction.
    let bus = Arc::clone(h.state.revocation_bus());
    let cache: AuthPartitionedCache<String> =
        AuthPartitionedCache::new(Arc::clone(&bus), 64).expect("create cache");
    let owner_pid = PrincipalId::parse("prn_owner_human").unwrap();
    let other_pid = PrincipalId::parse("prn_other_human").unwrap();
    let room_id_typed = RoomId::parse(&room_id).unwrap();
    let now_dt = DateTime::parse_from_rfc3339("2026-01-15T14:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let scope_set = BTreeSet::from([ServiceScope::parse("portfolio.read").unwrap()]);
    let grant = bus
        .register_grant(AuthorizationGrantSpec {
            grant_id: "grt_vigil_01".to_owned(),
            owner_principal_id: owner_pid.clone(),
            acting_bot_id: Some(BotId::parse("bot_vigil").unwrap()),
            room_id: Some(room_id_typed.clone()),
            binding_id: Some(binding_id.clone()),
            account_ref: AccountRef::parse("acct-core-01").unwrap(),
            scopes: scope_set.clone(),
            policy_version: updated["policy_version"].as_u64().unwrap(),
            issued_at: now_dt,
            expires_at: now_dt + ChronoDuration::hours(2),
        })
        .expect("register grant");
    let ctx = EffectiveAuthContext::new(EffectiveAuthContextSpec {
        principal_id: owner_pid.clone(),
        acting_bot_id: Some(BotId::parse("bot_vigil").unwrap()),
        room_id: Some(room_id_typed.clone()),
        binding_id: Some(binding_id.clone()),
        grant_id: Some(grant.grant_id.clone()),
        effective_scopes: scope_set,
        audience_scope: Some(BusAudienceScope::OwnerOnly),
    })
    .unwrap();
    let descriptor = CacheAccessDescriptor::new(
        AccountRef::parse("acct-core-01").unwrap(),
        ctx,
        updated["policy_version"].as_u64().unwrap(),
        "positions:summary",
    )
    .unwrap();
    cache
        .put(
            &descriptor,
            "cached_owner_holdings".to_owned(),
            now_dt,
            std::time::Duration::from_secs(1800),
        )
        .expect("cache put");
    assert_eq!(
        cache.get(&descriptor, now_dt),
        CacheLookup::Hit("cached_owner_holdings".to_owned())
    );

    // Create a pending disclosure bound to this service binding.
    let vigil_caller = vigil_bot_caller(&room_id, "run_vigil_sse_01");
    let dsc = h
        .state
        .disclosure_store()
        .create_proposal(
            &vigil_caller,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_before_revoke".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: Some(binding_id.clone()),
                source_run_id: "run_vigil_sse_01".to_owned(),
                destination_room_id: room_id_typed.clone(),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                proposed_summary: "Private holdings summary".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2026-01-15T16:00:00Z".to_owned(),
                now: "2026-01-15T14:00:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_400_000,
            },
        )
        .await
        .expect("create pending disclosure");
    let pre_revoke_seq = dsc.event.room_sequence();

    // Open two live SSE streams on the same room: owner vs other room member.
    let mut owner_stream = h
        .state
        .sse()
        .subscribe(
            &owner_pid,
            &room_id_typed,
            Some(&pre_revoke_seq.to_string()),
            "2026-01-15T14:00:00Z",
        )
        .await
        .expect("owner subscribe");
    let mut other_stream = h
        .state
        .sse()
        .subscribe(
            &other_pid,
            &room_id_typed,
            Some(&pre_revoke_seq.to_string()),
            "2026-01-15T14:00:00Z",
        )
        .await
        .expect("other subscribe");

    // Revoke service binding via HTTP POST /api/v1/me/services/{binding_id}/revoke.
    let started = std::time::Instant::now();
    let (st, _, revoke_res) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/me/services/{binding_id}/revoke"),
        Some(&h.owner_cookie),
        Some(json!({
            "expected_revision": 2,
            "reason": "Owner revoked access"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        started.elapsed() <= std::time::Duration::from_secs(1),
        "revocation must propagate within <=1s"
    );
    assert_eq!(revoke_res["binding"]["status"], json!("revoked"));
    assert_eq!(revoke_res["binding"]["vault_status"], json!("revoked"));
    assert_eq!(revoke_res["invalidated_disclosure_count"], json!(1));
    assert_eq!(revoke_res["invalidated_cache_entries"], json!(1));
    assert!(revoke_res["revocation_epoch"].as_u64().unwrap() >= 1);

    // Cache entry is immediately revoked/absent!
    assert!(matches!(
        cache.get(&descriptor, now_dt),
        CacheLookup::Revoked(_)
    ));

    // Owner's live stream receives the authorized `service.revoked` notification.
    let owner_frame = owner_stream
        .next_frame()
        .await
        .expect("owner receives service.revoked");
    assert_eq!(owner_frame.event, "service.revoked");
    assert_eq!(owner_frame.data["payload"]["binding_id"], json!(binding_id));

    // Non-owner's live stream NEVER receives owner's `service.revoked`; it receives `reset (reason: authorization_changed)` and closes.
    let other_frame = other_stream
        .next_frame()
        .await
        .expect("other receives reset");
    assert_eq!(other_frame.event, "reset");
    assert_eq!(other_frame.data["reason"], json!("authorization_changed"));
    assert_eq!(
        other_frame.data["snapshot_url"],
        json!(format!("/api/v1/rooms/{room_id}/snapshot"))
    );
    assert!(other_stream.next_frame().await.is_none());

    // HTTP SSE replay with pre-revocation Last-Event-ID emits `reset (reason: authorization_changed)` without exposing revoked resources!
    let replay_resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(&format!("/api/v1/rooms/{room_id}/events"))
                .header(HOST, LOOPBACK_HOST)
                .header(COOKIE, &h.owner_cookie)
                .header("Last-Event-ID", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("sse replay response");
    assert_eq!(replay_resp.status(), StatusCode::OK);
    assert_eq!(
        replay_resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    assert_eq!(
        replay_resp
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let sse_bytes = to_bytes(replay_resp.into_body(), 1024 * 1024)
        .await
        .expect("sse body");
    let sse_text = String::from_utf8(sse_bytes.to_vec()).unwrap();
    assert!(sse_text.contains("event: reset\n"));
    assert!(sse_text.contains(r#""reason":"authorization_changed""#));
    assert!(!sse_text.contains("dsc_before_revoke"));
}

#[tokio::test]
async fn disclosure_rest_routes_openapi_validation_bot_403_and_drift_409() {
    let h = boot_harness("disclosure-api", "2026-01-15T14:00:00Z").await;

    let (st, _, created_room) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/rooms",
        Some(&h.owner_cookie),
        Some(json!({
            "title": "Disclosure Room",
            "profile": "general",
            "room_kind": "persistent",
            "idempotency_key": "room-dsc-api-0001"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let room_id = created_room["room"]["room_id"].as_str().unwrap().to_owned();
    let room_id_typed = RoomId::parse(&room_id).unwrap();

    // VIGIL creates a pending disclosure proposal.
    let summary = "VIGIL private portfolio risk summary: beta 1.05, max sector 18%.";
    let sha = compute_content_sha256(summary);
    let vigil = vigil_bot_caller(&room_id, "run_vigil_api_01");
    h.state
        .disclosure_store()
        .create_proposal(
            &vigil,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_api_0001".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_vigil_api_01".to_owned(),
                destination_room_id: room_id_typed.clone(),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                proposed_summary: summary.to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2026-01-15T16:00:00Z".to_owned(),
                now: "2026-01-15T14:00:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_400_000,
            },
        )
        .await
        .expect("create proposal");

    // GET /api/v1/me/disclosures validates strictly against OpenAPI DisclosureList.
    let (st, _, list) = send_json(
        &h.app,
        Method::GET,
        "/api/v1/me/disclosures?status=pending",
        Some(&h.owner_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_openapi_disclosure_list(&list);
    assert_eq!(list["pending_count"], json!(1));
    assert_eq!(list["items"][0]["disclosure_id"], json!("dsc_api_0001"));

    // Non-owner sees empty list (never owner's proposals).
    let (st, _, other_list) = send_json(
        &h.other_app,
        Method::GET,
        "/api/v1/me/disclosures",
        Some(&h.other_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_openapi_disclosure_list(&other_list);
    assert_eq!(other_list["total"], json!(0));

    // Bot attempting self-approval over HTTP fails closed with 403!
    let (st, _, _) = send_json(
        &h.bot_app,
        Method::POST,
        "/api/v1/me/disclosures/dsc_api_0001/decide",
        Some(&h.bot_cookie),
        Some(json!({
            "decision": "approve_once",
            "expected_revision": 1,
            "expected_content_sha256": sha,
            "expected_destination_room_id": room_id,
            "expected_audience_scope": "room_members",
            "expected_policy_version": 1,
            "acknowledge_non_recallable": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Changed content / wrong digest returns 409 PrivacyConflictProblem (approval_invalidated).
    let (st, headers, body) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/me/disclosures/dsc_api_0001/decide",
        Some(&h.owner_cookie),
        Some(json!({
            "decision": "approve_once",
            "expected_revision": 1,
            "expected_content_sha256": compute_content_sha256("tampered summary"),
            "expected_destination_room_id": room_id,
            "expected_audience_scope": "room_members",
            "expected_policy_version": 1,
            "acknowledge_non_recallable": true
        })),
    )
    .await;
    assert_privacy_conflict(st, &headers, &body, "approval_invalidated");

    // Revise proposal summary -> prior sha/rev fails with 409; updated sha/rev approves cleanly.
    let owner_caller = {
        let p = PolicyService::new(PolicyMode::Synthetic);
        let pr = Principal::new(
            PrincipalId::parse("prn_owner_human").unwrap(),
            PrincipalKind::Human,
            "Demo Owner",
        )
        .unwrap();
        p.resolve_caller(CallerResolutionInput {
            authenticated_session: Some(
                CallerIdentity::authenticated_human(pr, "ses_01", PrincipalRole::Owner).unwrap(),
            ),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Write,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: 1_768_487_400_000,
        })
        .unwrap()
        .0
    };
    let revised = h
        .state
        .disclosure_store()
        .revise_pending_proposal(
            &owner_caller,
            "dsc_api_0001",
            ReviseDisclosureProposalRequest {
                replacement_disclosure_id: "dsc_api_0002".to_owned(),
                proposed_summary: Some("VIGIL revised summary: beta 1.02.".to_owned()),
                destination_room_id: None,
                audience_scope: None,
                now: "2026-01-15T14:05:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_700_000,
            },
        )
        .await
        .unwrap();

    // Prior proposal is now invalidated (409 approval_invalidated).
    let (st, headers, inv_body) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/me/disclosures/dsc_api_0001/decide",
        Some(&h.owner_cookie),
        Some(json!({
            "decision": "approve_once",
            "expected_revision": 1,
            "expected_content_sha256": sha,
            "expected_destination_room_id": room_id,
            "expected_audience_scope": "room_members",
            "expected_policy_version": 1,
            "acknowledge_non_recallable": true
        })),
    )
    .await;
    assert_privacy_conflict(st, &headers, &inv_body, "approval_invalidated");

    // Owner approves revised replacement proposal.
    let (st, _, decided) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/me/disclosures/dsc_api_0002/decide",
        Some(&h.owner_cookie),
        Some(json!({
            "decision": "approve_once",
            "expected_revision": revised.revision,
            "expected_content_sha256": revised.content_sha256,
            "expected_destination_room_id": room_id,
            "expected_audience_scope": "room_members",
            "expected_policy_version": revised.policy_version,
            "acknowledge_non_recallable": true,
            "note": "Looks good"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(decided["disclosure"]["status"], json!("approved"));
    assert!(decided["published_contribution_id"].as_str().is_some());

    // List again after approval and validate DisclosureList with populated decision record!
    let (st, _, list_after) = send_json(
        &h.app,
        Method::GET,
        "/api/v1/me/disclosures?status=approved",
        Some(&h.owner_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_openapi_disclosure_list(&list_after);
    assert_eq!(list_after["pending_count"], json!(0));
    assert_eq!(
        list_after["items"][0]["decision"]["decision"],
        json!("approve_once")
    );
}

#[tokio::test]
async fn temporary_room_privacy_policy_expiry_refusal_and_promote_hook_retention() {
    let h = boot_harness("temp-room-api", "2026-01-15T14:00:00Z").await;

    // Pre-creation survival rules surfaced before creating a temporary room.
    let rules = temporary_room_privacy_rules_preview(Some(24)).expect("preview rules");
    assert_eq!(rules.default_ttl_hours, 24);
    assert!(rules.renewable);
    assert!(rules.excluded_from_backups);
    assert!(rules.tombstone_retained);

    // Create two temporary rooms: Room A (to promote before expiry), Room B (to expire).
    let (st, _, room_a_json) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/rooms",
        Some(&h.owner_cookie),
        Some(json!({
            "title": "Temp Room A",
            "profile": "general",
            "room_kind": "temporary",
            "ttl_hours": 24,
            "acknowledge_temporary_exceptions": true,
            "idempotency_key": "temp-room-a-0001"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let room_a = room_a_json["room"]["room_id"].as_str().unwrap().to_owned();

    let (st, _, room_b_json) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/rooms",
        Some(&h.owner_cookie),
        Some(json!({
            "title": "Temp Room B",
            "profile": "general",
            "room_kind": "temporary",
            "ttl_hours": 24,
            "acknowledge_temporary_exceptions": true,
            "idempotency_key": "temp-room-b-0001"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let room_b = room_b_json["room"]["room_id"].as_str().unwrap().to_owned();

    // GET /api/v1/rooms/{room_a}/privacy-policy validates strictly against OpenAPI RoomPrivacyPolicy.
    let (st, _, policy_a) = send_json(
        &h.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_a}/privacy-policy"),
        Some(&h.owner_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_openapi_room_privacy_policy(&policy_a, true);
    assert_eq!(policy_a["memory_capture_mode"], json!("disabled"));
    assert_eq!(policy_a["memory_recall_enabled"], json!(true));

    // Disable recall via PUT /privacy-policy; stale expected_policy_version -> 409.
    let (st, _, updated_policy) = send_json(
        &h.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_a}/privacy-policy"),
        Some(&h.owner_cookie),
        Some(json!({
            "expected_policy_version": 1,
            "memory_capture_mode": "disabled",
            "memory_recall_enabled": false,
            "allow_service_invocations": false,
            "allowed_service_providers": [],
            "local_only_processing": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_openapi_room_privacy_policy(&updated_policy, true);
    assert_eq!(updated_policy["policy_version"], json!(2));
    assert_eq!(updated_policy["memory_recall_enabled"], json!(false));

    let (st, headers, stale_pol) = send_json(
        &h.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_a}/privacy-policy"),
        Some(&h.owner_cookie),
        Some(json!({
            "expected_policy_version": 1,
            "memory_capture_mode": "disabled",
            "memory_recall_enabled": true,
            "allow_service_invocations": false,
            "allowed_service_providers": []
        })),
    )
    .await;
    assert_privacy_conflict(st, &headers, &stale_pol, "stale_revision");

    // Seed two messages in Room A; promote via rooms_lifecycle hook WITHOUT privacy confirmation -> 400!
    sqlx::raw_sql(&format!(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, revision,
             author_principal_id, contribution_kind, title, body, summary,
             status, audience_json, created_at
         ) VALUES
             ('ctb_keep_hook', '{room_a}', 2, 1, 1, 'prn_owner_human', 'message', 'Keep', 'Retained finding', 'Keep', 'filed', '[]', '2026-01-15T14:10:00Z'),
             ('ctb_drop_hook', '{room_a}', 3, 2, 1, 'prn_owner_human', 'message', 'Drop', 'Temporary scratch', 'Drop', 'filed', '[]', '2026-01-15T14:11:00Z');",
    ))
    .execute(&h.pool)
    .await
    .unwrap();

    let (st, _, _) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_a}/promote"),
        Some(&h.owner_cookie),
        Some(json!({
            "confirm_promotion": true,
            "expected_revision": 1
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "privacy hook must require retained_content_ids, audience_scope and retention_policy"
    );

    // Promote Room A with explicit retained_content_ids, audience_scope, retention_policy!
    let (st, _, promoted) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_a}/promote"),
        Some(&h.owner_cookie),
        Some(json!({
            "confirm_promotion": true,
            "enable_durable_memory": true,
            "expected_revision": 1,
            "retained_content_ids": ["ctb_keep_hook"],
            "retained_memory_scope": "room_shared",
            "audience_scope": "room_members",
            "retention_policy": "days_90",
            "idempotency_key": "promote-hook-0001"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(promoted["policy"]["room_kind"], json!("persistent"));

    // Only explicitly confirmed contribution remains in room_messages!
    let kept: Vec<String> = sqlx::query_scalar(
        "SELECT contribution_id FROM room_messages WHERE room_id = ? ORDER BY contribution_id",
    )
    .bind(&room_a)
    .fetch_all(&h.pool)
    .await
    .unwrap();
    assert_eq!(kept, vec!["ctb_keep_hook"]);

    // Room A privacy policy is now persistent without temporary_room_rules and validates against OpenAPI!
    let (st, _, promoted_policy) = send_json(
        &h.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_a}/privacy-policy"),
        Some(&h.owner_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_openapi_room_privacy_policy(&promoted_policy, false);
    assert_eq!(
        promoted_policy["memory_capture_mode"],
        json!("explicit_only")
    );

    // Advance clock past Room B's 24h expiry -> GET/PUT/promote/SSE all refused!
    let after_25h = DateTime::parse_from_rfc3339("2026-01-16T15:00:00Z")
        .unwrap()
        .timestamp();
    h.clock_epoch.store(after_25h, Ordering::SeqCst);

    let (st, _, _) = send_json(
        &h.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_b}/privacy-policy"),
        Some(&h.owner_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, headers, exp_put) = send_json(
        &h.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_b}/privacy-policy"),
        Some(&h.owner_cookie),
        Some(json!({
            "expected_policy_version": 1,
            "memory_capture_mode": "disabled",
            "memory_recall_enabled": false,
            "allow_service_invocations": false,
            "allowed_service_providers": []
        })),
    )
    .await;
    assert_privacy_conflict(st, &headers, &exp_put, "policy_changed");

    let (st, _, _) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_b}/promote"),
        Some(&h.owner_cookie),
        Some(json!({
            "confirm_promotion": true,
            "expected_revision": 1,
            "retained_content_ids": [],
            "audience_scope": "owner_only",
            "retention_policy": "room_lifetime"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let (st, _, _) = send_json(
        &h.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_b}/events"),
        Some(&h.owner_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn round1_regression_api_security_sse_idempotency_and_composition_f01_to_f11() {
    let h = boot_harness("round1-api-reg", "2026-01-15T14:00:00Z").await;
    let owner_pid = PrincipalId::parse("prn_owner_human").unwrap();
    let other_pid = PrincipalId::parse("prn_other_human").unwrap();

    // Create Room 1 (persistent) and Room 2 (temporary) and add prn_other_human to Room 1.
    let (st, _, r1_json) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/rooms",
        Some(&h.owner_cookie),
        Some(json!({
            "title": "Regression Persistent Room",
            "profile": "general",
            "room_kind": "persistent",
            "idempotency_key": "reg-api-r1-0001"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let room1 = r1_json["room"]["room_id"].as_str().unwrap().to_owned();
    let room1_id = RoomId::parse(&room1).unwrap();
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES (?, 'prn_other_human', 'member')",
    )
    .bind(&room1)
    .execute(&h.pool)
    .await
    .unwrap();

    let (st, _, r2_json) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/rooms",
        Some(&h.owner_cookie),
        Some(json!({
            "title": "Regression Temp Room",
            "profile": "general",
            "room_kind": "temporary",
            "ttl_hours": 24,
            "acknowledge_temporary_exceptions": true,
            "idempotency_key": "reg-api-r2-0001"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let room2 = r2_json["room"]["room_id"].as_str().unwrap().to_owned();

    // F01: Bot session is denied GET /rooms/{room_id}/events AND GET /rooms/{room_id}/privacy-policy.
    let (st, _, _) = send_json(
        &h.bot_app,
        Method::GET,
        &format!("/api/v1/rooms/{room1}/events"),
        Some(&h.bot_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = send_json(
        &h.bot_app,
        Method::GET,
        &format!("/api/v1/rooms/{room1}/privacy-policy"),
        Some(&h.bot_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // F02: Bot session missing owner_principal_id fails closed (403), never falls back to prn_owner_human.
    let orphan_bot_secret = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    let orphan_bot_auth = AuthState::from_bootstrap_secret_for_principal(
        orphan_bot_secret,
        Mode::Synthetic,
        SessionPrincipal {
            principal_id: "bot_vigil",
            kind: "bot",
            display_name: "Orphan Bot",
            role: "member",
            owner_principal_id: None,
        },
    );
    let orphan_state = ServicesDisclosureState::new(
        orphan_bot_auth.clone(),
        ServiceBindingStore::new(h.pool.clone(), PolicyMode::Synthetic),
        DisclosureStore::new(h.pool.clone(), PolicyMode::Synthetic),
        Arc::clone(h.state.revocation_bus()),
    );
    let orphan_app =
        routes::router(orphan_bot_auth).merge(router_with_authorized_sse(orphan_state));
    let orphan_cookie = bootstrap_cookie(&orphan_app, orphan_bot_secret).await;
    for path in [
        "/api/v1/me/services".to_owned(),
        "/api/v1/me/disclosures".to_owned(),
        format!("/api/v1/rooms/{room1}/privacy-policy"),
    ] {
        let (st, _, _) =
            send_json(&orphan_app, Method::GET, &path, Some(&orphan_cookie), None).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "orphan bot session without owner_principal_id must fail closed on {path}"
        );
    }

    // F03: HTTP POST /promote with invalid retained_content_ids returns 400 and leaves room temporary + untouched.
    sqlx::raw_sql(&format!(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, revision,
             author_principal_id, contribution_kind, title, body, summary,
             status, audience_json, created_at
         ) VALUES
             ('ctb_r2_keep', '{room2}', 2, 1, 1, 'prn_owner_human', 'message', 'Keep', 'Keep', 'Keep', 'filed', '[]', '2026-01-15T14:01:00Z');",
    ))
    .execute(&h.pool)
    .await
    .unwrap();
    let (st, _, _) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/rooms/{room2}/promote"),
        Some(&h.owner_cookie),
        Some(json!({
            "confirm_promotion": true,
            "expected_revision": 1,
            "retained_content_ids": ["ctb_missing_999"],
            "audience_scope": "room_members",
            "retention_policy": "days_90"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, r2_pol_still_temp) = send_json(
        &h.app,
        Method::GET,
        &format!("/api/v1/rooms/{room2}/privacy-policy"),
        Some(&h.owner_cookie),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(r2_pol_still_temp["room_kind"], json!("temporary"));

    // F04: Merging privacy_rest_router alongside legacy sse::router succeeds with zero Axum route collision,
    // AND compose_privacy_router composes cleanly end-to-end.
    {
        let comp_auth = AuthState::from_bootstrap_secret_for_principal(
            SECRET,
            Mode::Synthetic,
            owner_principal(),
        );
        let comp_svc = ServiceBindingStore::new(h.pool.clone(), PolicyMode::Synthetic);
        let comp_dsc = DisclosureStore::new(h.pool.clone(), PolicyMode::Synthetic);
        let comp_rm = RoomLifecycleStore::new(h.pool.clone());
        let comp_bus = RevocationBus::new();
        let comp_priv = ServicesDisclosureState::new(
            comp_auth.clone(),
            comp_svc.clone(),
            comp_dsc.clone(),
            Arc::clone(&comp_bus),
        );
        let comp_rooms = RoomsLifecycleState::new(comp_auth.clone(), comp_rm.clone());
        let merged_with_legacy = routes::router(comp_auth.clone())
            .merge(rooms_router_with_state(comp_rooms))
            .merge(privacy_rest_router(comp_priv))
            .merge(legacy_sse_router(
                comp_auth.clone(),
                SseService::new(EventStore::new(h.pool.clone())),
            ));
        let cookie_m = bootstrap_cookie(&merged_with_legacy, SECRET).await;
        let (st, _, _) = send_json(
            &merged_with_legacy,
            Method::GET,
            "/api/v1/me/services",
            Some(&cookie_m),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let comp_auth_2 = AuthState::from_bootstrap_secret_for_principal(
            SECRET,
            Mode::Synthetic,
            owner_principal(),
        );
        let composed = compose_privacy_router(
            comp_auth_2.clone(),
            RoomsLifecycleState::new(comp_auth_2.clone(), comp_rm),
            ServicesDisclosureState::new(comp_auth_2, comp_svc, comp_dsc, comp_bus),
        );
        let cookie_c = bootstrap_cookie(&composed, SECRET).await;
        let (st, _, _) = send_json(
            &composed,
            Method::GET,
            "/api/v1/me/disclosures",
            Some(&cookie_c),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // F06: Global owner policy_version synced to RevocationBus across Room 1 and Room 2 updates.
    let (st, _, _) = send_json(
        &h.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room1}/privacy-policy"),
        Some(&h.owner_cookie),
        Some(json!({
            "expected_policy_version": 1,
            "memory_capture_mode": "explicit_only",
            "memory_recall_enabled": false,
            "allow_service_invocations": false,
            "allowed_service_providers": []
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let bus_v_after_r1 = h.state.revocation_bus().min_policy_version(&owner_pid);
    assert!(bus_v_after_r1 >= 2);
    let (st, _, _) = send_json(
        &h.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room2}/privacy-policy"),
        Some(&h.owner_cookie),
        Some(json!({
            "expected_policy_version": 1,
            "memory_capture_mode": "disabled",
            "memory_recall_enabled": false,
            "allow_service_invocations": false,
            "allowed_service_providers": []
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let bus_v_after_r2 = h.state.revocation_bus().min_policy_version(&owner_pid);
    assert!(
        bus_v_after_r2 > bus_v_after_r1,
        "global owner policy_version must strictly advance across distinct rooms ({bus_v_after_r2} > {bus_v_after_r1})"
    );

    // F07: PATCH /me/services idempotency detects processing_policy and expires_at differences -> 409!
    let (st, _, svc_conn) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/me/services",
        Some(&h.owner_cookie),
        Some(json!({
            "provider": "watchlist",
            "account_ref": "watch-f07-01",
            "account_label": "Watchlist F07",
            "granted_scopes": ["watchlist:read"],
            "vault_ref": "vlt_watch_f07_01"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let binding_id = svc_conn["binding_id"].as_str().unwrap().to_owned();

    let (st, _, _) = send_json(
        &h.app,
        Method::PATCH,
        &format!("/api/v1/me/services/{binding_id}"),
        Some(&h.owner_cookie),
        Some(json!({
            "expected_revision": 1,
            "expires_at": "2026-06-01T00:00:00Z",
            "idempotency_key": "patch-f07-0001"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Replaying exact same request returns 200.
    let (st, _, _) = send_json(
        &h.app,
        Method::PATCH,
        &format!("/api/v1/me/services/{binding_id}"),
        Some(&h.owner_cookie),
        Some(json!({
            "expected_revision": 1,
            "expires_at": "2026-06-01T00:00:00Z",
            "idempotency_key": "patch-f07-0001"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Same idempotency_key with different expires_at -> 409 conflicting_idempotency_key!
    let (st, headers, conflict_exp) = send_json(
        &h.app,
        Method::PATCH,
        &format!("/api/v1/me/services/{binding_id}"),
        Some(&h.owner_cookie),
        Some(json!({
            "expected_revision": 1,
            "expires_at": null,
            "idempotency_key": "patch-f07-0001"
        })),
    )
    .await;
    assert_privacy_conflict(st, &headers, &conflict_exp, "conflicting_idempotency_key");

    // Same idempotency_key with added processing_policy -> 409 conflicting_idempotency_key!
    let (st, headers, conflict_pol) = send_json(
        &h.app,
        Method::PATCH,
        &format!("/api/v1/me/services/{binding_id}"),
        Some(&h.owner_cookie),
        Some(json!({
            "expected_revision": 1,
            "expires_at": "2026-06-01T00:00:00Z",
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
            "idempotency_key": "patch-f07-0001"
        })),
    )
    .await;
    assert_privacy_conflict(st, &headers, &conflict_pol, "conflicting_idempotency_key");

    // Revoke binding to test F05 (fresh connect without Last-Event-ID does NOT reset-loop)
    // and F10 (fresh AuthorizedPrivacySseService / restart honors durable service.revoked watermark).
    let (st, _, _) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/me/services/{binding_id}/revoke"),
        Some(&h.owner_cookie),
        Some(json!({
            "expected_revision": 2,
            "reason": "Revoke for F05/F10 test"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // F10: Fresh SSE service (empty in-memory auth_watermarks, simulating restart) still emits
    // reset(authorization_changed) when replaying from Last-Event-ID: 1 across durable service.revoked.
    let restarted_sse = AuthorizedPrivacySseService::new(
        EventStore::new(h.pool.clone()),
        DisclosureStore::new(h.pool.clone(), PolicyMode::Synthetic),
    );
    let mut restarted_stream = restarted_sse
        .subscribe(&other_pid, &room1_id, Some("1"), "2026-01-15T14:00:00Z")
        .await
        .expect("restarted subscribe");
    let reset_frame = restarted_stream.next_frame().await.expect("reset frame");
    assert_eq!(reset_frame.event, "reset");
    assert_eq!(reset_frame.data["reason"], json!("authorization_changed"));
    assert!(restarted_stream.next_frame().await.is_none());

    // F05 + F10: Fresh subscribe with Last-Event-ID = None after revocation stays open,
    // emits heartbeats (short interval), and delivers live events (F09 + F11)!
    let fast_hb_sse = h.state.sse().clone().with_heartbeat_timing(
        std::time::Duration::from_millis(25),
        Arc::new(|| {
            DateTime::parse_from_rfc3339("2026-01-15T14:00:00Z")
                .unwrap()
                .with_timezone(&Utc)
        }),
    );
    let mut owner_fresh = fast_hb_sse
        .subscribe(&owner_pid, &room1_id, None, "2026-01-15T14:00:00Z")
        .await
        .expect("owner fresh subscribe without Last-Event-ID");
    // Drain initial retained replay frames (must NOT emit reset(authorization_changed) on None cursor),
    // then confirm the live stream stays open and emits a heartbeat!
    let mut saw_heartbeat = false;
    for _ in 0..8 {
        let frame =
            tokio::time::timeout(std::time::Duration::from_secs(2), owner_fresh.next_frame())
                .await
                .expect("frame arrived in time")
                .expect("stream stayed open");
        assert_ne!(
            frame.event, "reset",
            "fresh subscribe without Last-Event-ID after revocation must not reset-loop"
        );
        if frame.event == "heartbeat" {
            saw_heartbeat = true;
            break;
        }
    }
    assert!(
        saw_heartbeat,
        "fresh subscribe without Last-Event-ID after revocation must stay live and emit heartbeat"
    );

    // F11: Member subscribed live receives `contribution.created` on ApproveOnce, and owner receives
    // `contribution.created` followed by `disclosure.resolved`.
    let vigil = vigil_bot_caller(&room1, "run_f11_api_01");
    let dsc_f11 = h
        .state
        .disclosure_store()
        .create_proposal(
            &vigil,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_f11_api_01".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_f11_api_01".to_owned(),
                destination_room_id: room1_id.clone(),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                proposed_summary: "Approved room contribution".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2026-01-15T16:00:00Z".to_owned(),
                now: "2026-01-15T14:00:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_400_000,
            },
        )
        .await
        .unwrap();

    let watermark_before_f11 = dsc_f11.event.room_sequence().to_string();
    let mut owner_live = h
        .state
        .sse()
        .subscribe(
            &owner_pid,
            &room1_id,
            Some(&watermark_before_f11),
            "2026-01-15T14:00:00Z",
        )
        .await
        .unwrap();
    let mut member_live = h
        .state
        .sse()
        .subscribe(
            &other_pid,
            &room1_id,
            Some(&watermark_before_f11),
            "2026-01-15T14:00:00Z",
        )
        .await
        .unwrap();

    let (st, _, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/me/disclosures/dsc_f11_api_01/decide",
        Some(&h.owner_cookie),
        Some(json!({
            "decision": "approve_once",
            "expected_revision": 1,
            "expected_content_sha256": dsc_f11.proposal.content_sha256,
            "expected_destination_room_id": room1,
            "expected_audience_scope": "room_members",
            "expected_policy_version": dsc_f11.proposal.policy_version,
            "acknowledge_non_recallable": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let owner_f1 = owner_live.next_frame().await.expect("owner contribution");
    let owner_f2 = owner_live.next_frame().await.expect("owner resolved");
    assert_eq!(owner_f1.event, "contribution.created");
    assert_eq!(owner_f2.event, "disclosure.resolved");
    assert_eq!(owner_f1.id.unwrap() + 1, owner_f2.id.unwrap());

    let member_f1 = member_live.next_frame().await.expect("member contribution");
    assert_eq!(member_f1.event, "contribution.created");
    assert_eq!(member_f1.id, owner_f1.id);

    // F09 + F10: Create an expiring proposal, advance clock, call decide -> HTTP 409 AND owner receives
    // committed `disclosure.resolved` (status: expired) on live SSE!
    let dsc_f09 = h
        .state
        .disclosure_store()
        .create_proposal(
            &vigil,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_f09_api_01".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_f09_api_01".to_owned(),
                destination_room_id: room1_id.clone(),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                proposed_summary: "Soon to expire".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2026-01-15T14:10:00Z".to_owned(),
                now: "2026-01-15T14:00:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_400_000,
            },
        )
        .await
        .unwrap();
    h.state.sse().publish_authorized(&dsc_f09.event);
    // Advance clock to 14:20:00Z (past 14:10:00Z expiry).
    h.clock_epoch.store(
        DateTime::parse_from_rfc3339("2026-01-15T14:20:00Z")
            .unwrap()
            .timestamp(),
        Ordering::SeqCst,
    );
    let watermark_before_f09 = dsc_f09.event.room_sequence().to_string();
    let mut owner_f09_live = h
        .state
        .sse()
        .subscribe(
            &owner_pid,
            &room1_id,
            Some(&watermark_before_f09),
            "2026-01-15T14:20:00Z",
        )
        .await
        .unwrap();
    let (st, headers, exp_body) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/me/disclosures/dsc_f09_api_01/decide",
        Some(&h.owner_cookie),
        Some(json!({
            "decision": "approve_once",
            "expected_revision": 1,
            "expected_content_sha256": dsc_f09.proposal.content_sha256,
            "expected_destination_room_id": room1,
            "expected_audience_scope": "room_members",
            "expected_policy_version": dsc_f09.proposal.policy_version,
            "acknowledge_non_recallable": true
        })),
    )
    .await;
    assert_privacy_conflict(st, &headers, &exp_body, "approval_invalidated");
    let exp_sse_frame = owner_f09_live
        .next_frame()
        .await
        .expect("owner receives committed disclosure.resolved on expiry conflict");
    assert_eq!(exp_sse_frame.event, "disclosure.resolved");
    assert_eq!(exp_sse_frame.data["payload"]["status"], json!("expired"));

    // B1 (API/SSE): Approving an `owner_only` disclosure MUST NOT broadcast `contribution.created`
    // or leak `proposed_summary` to non-owner live subscribers OR omitted-cursor replays!
    let dsc_owner_only = h
        .state
        .disclosure_store()
        .create_proposal(
            &vigil,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_b1_owner_only_api".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_b1_api_01".to_owned(),
                destination_room_id: room1_id.clone(),
                audience_scope: DisclosureAudienceScope::OwnerOnly,
                proposed_summary: "TOP_SECRET_OWNER_ONLY_HOLDING".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2026-01-15T18:00:00Z".to_owned(),
                now: "2026-01-15T14:20:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_600_000,
            },
        )
        .await
        .unwrap();
    h.state.sse().publish_authorized(&dsc_owner_only.event);

    let (st, _, owner_only_res) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/me/disclosures/dsc_b1_owner_only_api/decide",
        Some(&h.owner_cookie),
        Some(json!({
            "decision": "approve_once",
            "expected_revision": 1,
            "expected_content_sha256": dsc_owner_only.proposal.content_sha256,
            "expected_destination_room_id": room1,
            "expected_audience_scope": "owner_only",
            "expected_policy_version": dsc_owner_only.proposal.policy_version,
            "acknowledge_non_recallable": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        owner_only_res["published_contribution_id"]
            .as_str()
            .is_some()
    );

    // B2 (Live): Now create + approve a room-visible `room_members` disclosure.
    // `member_live` MUST cleanly skip the preceding owner-private events (`disclosure.requested`,
    // `disclosure.resolved`) without any spurious `reset(authorization_changed)`, NEVER see
    // `"TOP_SECRET_OWNER_ONLY_HOLDING"`, and receive ONLY the room-visible `contribution.created`!
    let dsc_visible = h
        .state
        .disclosure_store()
        .create_proposal(
            &vigil,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_b2_visible_01".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_b2_vis_01".to_owned(),
                destination_room_id: room1_id.clone(),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                proposed_summary: "Public room synthesis after private events".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2026-01-15T18:00:00Z".to_owned(),
                now: "2026-01-15T14:21:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_660_000,
            },
        )
        .await
        .unwrap();
    h.state.sse().publish_authorized(&dsc_visible.event);

    let (st, _, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/me/disclosures/dsc_b2_visible_01/decide",
        Some(&h.owner_cookie),
        Some(json!({
            "decision": "approve_once",
            "expected_revision": 1,
            "expected_content_sha256": dsc_visible.proposal.content_sha256,
            "expected_destination_room_id": room1,
            "expected_audience_scope": "room_members",
            "expected_policy_version": dsc_visible.proposal.policy_version,
            "acknowledge_non_recallable": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let member_next_frame =
        tokio::time::timeout(std::time::Duration::from_secs(2), member_live.next_frame())
            .await
            .expect("member received room-visible event without hang")
            .expect("member stream stayed open across hidden owner-private events");
    assert_eq!(member_next_frame.event, "contribution.created");
    assert_eq!(
        member_next_frame.data["payload"]["summary"],
        json!("Public room synthesis after private events")
    );
    assert!(
        !member_next_frame
            .encode()
            .contains("TOP_SECRET_OWNER_ONLY_HOLDING")
    );

    // B2 + B1 (Omitted Last-Event-ID replay for NON-OWNER):
    // Non-owner connecting with `Last-Event-ID: None` after owner-private events (`service.revoked`,
    // `disclosure.requested`, `disclosure.resolved`) followed by room-visible `contribution.created`
    // MUST NOT enter a `reset(authorization_changed)` loop, MUST NEVER see owner-private events or
    // `TOP_SECRET_OWNER_ONLY_HOLDING`, and MUST stay live and emit a heartbeat!
    let mut member_fresh = fast_hb_sse
        .subscribe(&other_pid, &room1_id, None, "2026-01-15T14:21:00Z")
        .await
        .expect("non-owner fresh subscribe without Last-Event-ID");
    let mut member_saw_visible_contribution = false;
    let mut member_saw_heartbeat = false;
    for _ in 0..16 {
        let frame =
            tokio::time::timeout(std::time::Duration::from_secs(2), member_fresh.next_frame())
                .await
                .expect("member fresh frame arrived")
                .expect("member fresh stream stayed open");
        assert_ne!(
            frame.event, "reset",
            "non-owner fresh subscribe without Last-Event-ID must not hit a reset loop"
        );
        assert_ne!(frame.event, "service.revoked");
        assert_ne!(frame.event, "disclosure.requested");
        assert_ne!(frame.event, "disclosure.resolved");
        assert!(
            !frame.encode().contains("TOP_SECRET_OWNER_ONLY_HOLDING"),
            "owner_only summary must never leak on replay"
        );
        if frame.event == "contribution.created"
            && frame.data["payload"]["summary"]
                == json!("Public room synthesis after private events")
        {
            member_saw_visible_contribution = true;
        }
        if frame.event == "heartbeat" {
            member_saw_heartbeat = true;
            break;
        }
    }
    assert!(
        member_saw_visible_contribution,
        "non-owner fresh replay must receive room-visible contributions"
    );
    assert!(
        member_saw_heartbeat,
        "non-owner fresh stream must stay open and emit heartbeat"
    );
}
