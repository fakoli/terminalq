//! Authenticated HTTP contract TDD suite for room membership, identity-bound
//! invitations, bot capability disclosure, participant removal and history
//! boundaries (`terminalq-02-rooms:T205`).

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Path, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use terminalq_api::auth::{AuthState, SessionPrincipal};
use terminalq_api::config::Mode;
use terminalq_api::rooms_lifecycle::{
    PROBLEM_SAFE_DETAIL_ROOM_CONFLICT, PROBLEM_SAFE_TITLE_ROOM_CONFLICT,
    PROBLEM_SAFE_TYPE_ROOM_CONFLICT, RoomsLifecycleState,
    router_with_state as lifecycle_router_with_state,
};
use terminalq_api::rooms_membership::{
    RoomsMembershipState, authorize_room_http_action,
    router_with_state as membership_router_with_state,
};
use terminalq_api::routes;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::membership::RoomAction;
use terminalq_domain::room::RoomId;
use terminalq_store::membership::MembershipStore;
use terminalq_store::room_lifecycle::RoomLifecycleStore;
use terminalq_store::startup;
use tower::ServiceExt;

const SECRET_OWNER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECRET_VIEWER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SECRET_MEMBER: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const SECRET_OUTSIDER: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const SECRET_BOT: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

const LOOPBACK_HOST: &str = "127.0.0.1:7313";
const LOOPBACK_ORIGIN: &str = "http://127.0.0.1:7313";
static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

fn owner_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_owner_human",
        kind: "human",
        display_name: "Demo Owner",
        role: "owner",
        owner_principal_id: None,
    }
}

fn viewer_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_viewer_human",
        kind: "human",
        display_name: "Invited Reviewer",
        role: "member",
        owner_principal_id: None,
    }
}

fn member_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_member_human",
        kind: "human",
        display_name: "Peer Analyst",
        role: "member",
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

fn bot_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_quill_bot",
        kind: "bot",
        display_name: "QUILL",
        role: "bot",
        owner_principal_id: Some("prn_owner_human"),
    }
}

struct MultiPrincipalHarness {
    app: Router,
    pool: SqlitePool,
    store: MembershipStore,
    owner_cookie: String,
    viewer_cookie: String,
    member_cookie: String,
    outsider_cookie: String,
    bot_cookie: String,
    clock_epoch: Arc<AtomicI64>,
    root: PathBuf,
}

impl Drop for MultiPrincipalHarness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[derive(Clone)]
struct GuardProbeState {
    membership_state: RoomsMembershipState,
}

async fn probe_post_message(
    State(state): State<GuardProbeState>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    probe_room_action(&state, &room_id, &headers, RoomAction::PostMessage).await
}

async fn probe_initiate_turn(
    State(state): State<GuardProbeState>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    probe_room_action(&state, &room_id, &headers, RoomAction::InitiateTurn).await
}

async fn probe_room_action(
    state: &GuardProbeState,
    raw_room_id: &str,
    headers: &HeaderMap,
    action: RoomAction,
) -> Response {
    let instance = format!("/api/v1/rooms/{raw_room_id}/messages");
    let actor = match state
        .membership_state
        .authenticate_headers(headers, &instance)
    {
        Ok(actor) => actor,
        Err(mut response) => {
            response
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
                .headers_mut()
                .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
            return response;
        }
    };
    let room_id = RoomId::parse(raw_room_id).expect("valid room id");
    let now = state.membership_state.now_utc_string();
    match authorize_room_http_action(
        state.membership_state.store(),
        &actor,
        &room_id,
        action,
        &now,
        &instance,
    )
    .await
    {
        Ok(auth) => {
            let mut response = (
                StatusCode::OK,
                axum::Json(json!({
                    "allowed": true,
                    "role": auth.role.as_str(),
                    "history_visible_from_seq": auth.history_boundary.visible_from_seq(),
                })),
            )
                .into_response();
            response
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
                .headers_mut()
                .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
            response
        }
        Err(mut response) => {
            response
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
                .headers_mut()
                .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
            response
        }
    }
}

async fn boot_harness(
    label: &str,
    shared_human_rooms_enabled: bool,
    initial_iso: &str,
) -> MultiPrincipalHarness {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-rooms-membership-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create test root");
    let db_path = root.join("store.sqlite3");
    let pool = startup::open_local(&db_path, false)
        .await
        .expect("open migrated sqlite store");

    sqlx::raw_sql(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner_human', 'human', 'Demo Owner', '2026-01-10T09:00:00Z'),
             ('prn_viewer_human', 'human', 'Invited Reviewer', '2026-01-10T09:00:00Z'),
             ('prn_member_human', 'human', 'Peer Analyst', '2026-01-10T09:00:00Z'),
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

    let owner_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_OWNER,
        Mode::Synthetic,
        owner_principal(),
    );
    let viewer_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_VIEWER,
        Mode::Synthetic,
        viewer_principal(),
    );
    let member_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_MEMBER,
        Mode::Synthetic,
        member_principal(),
    );
    let outsider_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_OUTSIDER,
        Mode::Synthetic,
        outsider_principal(),
    );
    let bot_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_BOT,
        Mode::Synthetic,
        bot_principal(),
    );

    let owner_cookie = bootstrap_cookie(&routes::router(owner_auth.clone()), SECRET_OWNER).await;
    let viewer_cookie = bootstrap_cookie(&routes::router(viewer_auth.clone()), SECRET_VIEWER).await;
    let member_cookie = bootstrap_cookie(&routes::router(member_auth.clone()), SECRET_MEMBER).await;
    let outsider_cookie =
        bootstrap_cookie(&routes::router(outsider_auth.clone()), SECRET_OUTSIDER).await;
    let bot_cookie = bootstrap_cookie(&routes::router(bot_auth.clone()), SECRET_BOT).await;

    let clock_lifecycle = Arc::clone(&clock_epoch);
    let lifecycle_store = RoomLifecycleStore::new(pool.clone());
    let lifecycle_state =
        RoomsLifecycleState::new(owner_auth.clone(), lifecycle_store).with_clock(move || {
            DateTime::<Utc>::from_timestamp(clock_lifecycle.load(Ordering::SeqCst), 0)
                .expect("valid clock")
        });

    let clock_membership = Arc::clone(&clock_epoch);
    let membership_store = MembershipStore::new(pool.clone())
        .with_shared_human_rooms_enabled(shared_human_rooms_enabled);
    let membership_state = RoomsMembershipState::new(owner_auth.clone(), membership_store.clone())
        .with_additional_auth(viewer_auth.clone())
        .with_additional_auth(member_auth.clone())
        .with_additional_auth(outsider_auth.clone())
        .with_additional_auth(bot_auth.clone())
        .with_clock(move || {
            DateTime::<Utc>::from_timestamp(clock_membership.load(Ordering::SeqCst), 0)
                .expect("valid clock")
        });

    let probe_state = GuardProbeState {
        membership_state: membership_state.clone(),
    };

    let probe_router = Router::new()
        .route(
            "/api/v1/test-probe/rooms/{room_id}/post",
            post(probe_post_message),
        )
        .route(
            "/api/v1/test-probe/rooms/{room_id}/turn",
            post(probe_initiate_turn),
        )
        .with_state(probe_state);

    let app = routes::router(owner_auth)
        .merge(lifecycle_router_with_state(lifecycle_state))
        .merge(membership_router_with_state(membership_state))
        .merge(probe_router);

    MultiPrincipalHarness {
        app,
        pool,
        store: membership_store,
        owner_cookie,
        viewer_cookie,
        member_cookie,
        outsider_cookie,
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

async fn create_room_via_http(harness: &MultiPrincipalHarness, title: &str, key: &str) -> String {
    let (status, headers, body) = api_json(
        &harness.app,
        Method::POST,
        "/api/v1/rooms",
        &harness.owner_cookie,
        Some(json!({
            "title": title,
            "profile": "general",
            "room_kind": "persistent",
            "idempotency_key": key,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_no_store_headers(&headers);
    body["room"]["room_id"]
        .as_str()
        .expect("room_id")
        .to_owned()
}

#[tokio::test]
async fn security_headers_auth_duplicate_keys_and_d001_disabled_fail_closed() {
    let harness = boot_harness("security_d001", false, "2026-01-10T10:00:00Z").await;
    let room_id = create_room_via_http(&harness, "Security Desk", "idem_sec_room_1").await;
    let inv_url = format!("/api/v1/rooms/{room_id}/invitations");
    let members_url = format!("/api/v1/rooms/{room_id}/members");

    // 1. Missing cookie -> 401 + no-store.
    let (status, headers, body) = send_raw(
        &harness.app,
        RawRequest {
            method: Method::GET,
            uri: &members_url,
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

    // 2. Non-loopback Host -> 403 forbidden_host.
    let (status, headers, body) = send_raw(
        &harness.app,
        RawRequest {
            method: Method::GET,
            uri: &members_url,
            host: "attacker.example.test:7313",
            origin: None,
            cookie: Some(&harness.owner_cookie),
            content_type: None,
            extra_header: None,
            body: Body::empty(),
        },
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "forbidden_host");

    // 3. Missing or cross-origin Origin on POST -> 403 forbidden_origin.
    for bad_origin in [None, Some("http://attacker.example.test:7313")] {
        let (status, headers, body) = send_raw(
            &harness.app,
            RawRequest {
                method: Method::POST,
                uri: &inv_url,
                host: LOOPBACK_HOST,
                origin: bad_origin,
                cookie: Some(&harness.owner_cookie),
                content_type: Some("application/json"),
                extra_header: None,
                body: Body::from("{}"),
            },
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_no_store_headers(&headers);
        assert_eq!(body["code"], "forbidden_origin");
    }

    // 4. Spoofed principal header -> 403 forbidden.
    let (status, headers, body) = send_raw(
        &harness.app,
        RawRequest {
            method: Method::GET,
            uri: &members_url,
            host: LOOPBACK_HOST,
            origin: None,
            cookie: Some(&harness.owner_cookie),
            content_type: None,
            extra_header: Some(("x-principal-id", "prn_outsider_human")),
            body: Body::empty(),
        },
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "forbidden");

    // 5. Duplicate JSON keys -> HTTP 400 (never 422!) with duplicate_key.
    let dup_payload = r#"{"invitee_principal_id":"prn_quill_bot","invitee_principal_id":"prn_vigil_bot","invitee_kind":"bot","room_role":"member","history_mode":"future_only","confirm_bot_disclosure":true,"idempotency_key":"idem_dup_key_1"}"#;
    let (status, headers, body) = send_raw(
        &harness.app,
        RawRequest {
            method: Method::POST,
            uri: &inv_url,
            host: LOOPBACK_HOST,
            origin: Some(LOOPBACK_ORIGIN),
            cookie: Some(&harness.owner_cookie),
            content_type: Some("application/json"),
            extra_header: None,
            body: Body::from(dup_payload),
        },
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_ne!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "validation_error");
    assert_eq!(body["errors"][0]["code"], "duplicate_key");

    // 6. D001 launch sharing flag disabled -> human invitation fails closed with HTTP 403.
    let (status, headers, body) = api_json(
        &harness.app,
        Method::POST,
        &inv_url,
        &harness.owner_cookie,
        Some(json!({
            "invitee_principal_id": "prn_viewer_human",
            "invitee_kind": "human",
            "room_role": "viewer",
            "history_mode": "future_only",
            "idempotency_key": "idem_d001_http_block",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "forbidden");

    // 7. Bot invitation works even while D001 human sharing is disabled; preview shows disclosure.
    let (status, headers, bot_inv) = api_json(
        &harness.app,
        Method::POST,
        &inv_url,
        &harness.owner_cookie,
        Some(json!({
            "invitee_principal_id": "prn_quill_bot",
            "invitee_kind": "bot",
            "room_role": "member",
            "history_mode": "future_only",
            "expires_in_hours": 12,
            "confirm_bot_disclosure": true,
            "idempotency_key": "idem_bot_http_1",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_no_store_headers(&headers);
    assert_eq!(bot_inv["invitee_kind"], "bot");
    assert_eq!(bot_inv["owner_confirmed_disclosure"], true);
    assert_eq!(
        bot_inv["bot_disclosure"]["personal_resource_access_granted"],
        false
    );
    assert_eq!(
        bot_inv["bot_disclosure"]["private_publish_permission_granted"],
        false
    );

    let inv_id = bot_inv["invitation_id"].as_str().expect("invitation_id");
    let (status, headers, preview) = api_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/invitations/{inv_id}"),
        &harness.bot_cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(preview["can_accept"], true);
    assert_eq!(preview["personal_resource_access_granted"], false);
    assert_eq!(preview["private_publish_permission_granted"], false);
    assert!(preview["invitation"]["bot_disclosure"]["operator_name"].is_string());
    assert!(preview["invitation"]["bot_disclosure"]["processing_destination"].is_string());
    assert!(preview["invitation"]["bot_disclosure"]["requested_capabilities"].is_array());
    assert!(preview["invitation"]["bot_disclosure"]["effective_permissions"].is_array());
}

#[tokio::test]
async fn expired_and_revoked_invitations_return_409_invitation_unavailable_over_http() {
    let harness = boot_harness("expiry_revoke_http", true, "2026-01-10T10:00:00Z").await;
    let room_id = create_room_via_http(&harness, "Expiry Desk", "idem_exp_room_http").await;
    let inv_url = format!("/api/v1/rooms/{room_id}/invitations");

    // 1. Issue a 1-hour invitation and advance the clock past expiry.
    let (status, _, exp_inv) = api_json(
        &harness.app,
        Method::POST,
        &inv_url,
        &harness.owner_cookie,
        Some(json!({
            "invitee_principal_id": "prn_viewer_human",
            "invitee_kind": "human",
            "room_role": "viewer",
            "history_mode": "future_only",
            "expires_in_hours": 1,
            "idempotency_key": "idem_http_exp_inv",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let exp_inv_id = exp_inv["invitation_id"].as_str().expect("inv id");

    // Advance clock by 2 hours.
    harness.clock_epoch.fetch_add(7200, Ordering::SeqCst);

    // Accepting expired invitation returns HTTP 409 invitation_unavailable.
    let (status, headers, body) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/invitations/{exp_inv_id}/accept"),
        &harness.viewer_cookie,
        Some(json!({
            "confirm_role_and_boundary": true,
            "invitation_code": exp_inv["invitation_code"],
            "idempotency_key": "idem_http_exp_accept",
        })),
    )
    .await;
    assert_room_conflict_problem(status, &headers, &body, "invitation_unavailable");

    // Viewer still has zero access to room members.
    let (status, headers, _) = api_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/members"),
        &harness.viewer_cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_no_store_headers(&headers);

    // 2. Issue a fresh invitation, revoke it, and verify HTTP 409 invitation_unavailable on accept.
    let (status, _, rev_inv) = api_json(
        &harness.app,
        Method::POST,
        &inv_url,
        &harness.owner_cookie,
        Some(json!({
            "invitee_principal_id": "prn_viewer_human",
            "invitee_kind": "human",
            "room_role": "viewer",
            "history_mode": "future_only",
            "expires_in_hours": 24,
            "idempotency_key": "idem_http_rev_inv",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let rev_inv_id = rev_inv["invitation_id"].as_str().expect("inv id");

    // Unrelated principal attempting to accept or inspect gets 403 Forbidden.
    let (status, headers, _) = api_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/invitations/{rev_inv_id}"),
        &harness.outsider_cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_no_store_headers(&headers);

    let (status, headers, _) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/invitations/{rev_inv_id}/accept"),
        &harness.outsider_cookie,
        Some(json!({
            "confirm_role_and_boundary": true,
            "idempotency_key": "idem_outsider_try",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_no_store_headers(&headers);

    // Owner revokes invitation -> 200 OK.
    let (status, headers, revoked) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/invitations/{rev_inv_id}/revoke"),
        &harness.owner_cookie,
        Some(json!({
            "reason": "Revoked prior to join",
            "idempotency_key": "idem_http_rev_act",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(revoked["status"], "revoked");

    // Bound invitee attempting to accept revoked invitation -> HTTP 409 invitation_unavailable.
    let (status, headers, body) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/invitations/{rev_inv_id}/accept"),
        &harness.viewer_cookie,
        Some(json!({
            "confirm_role_and_boundary": true,
            "invitation_code": rev_inv["invitation_code"],
            "idempotency_key": "idem_http_rev_accept",
        })),
    )
    .await;
    assert_room_conflict_problem(status, &headers, &body, "invitation_unavailable");
}

#[tokio::test]
async fn multi_principal_viewer_boundaries_403_writes_and_atomic_removal_over_http() {
    let harness = boot_harness("full_multi_http", true, "2026-01-10T10:00:00Z").await;
    let room_id = create_room_via_http(&harness, "Multi-Principal Desk", "idem_mp_room").await;

    // Seed pre-join message and artifact before inviting viewer.
    sqlx::query(
        "INSERT INTO room_messages ( \
             contribution_id, room_id, room_seq, message_order, revision, \
             author_principal_id, contribution_kind, title, body, summary, status, \
             addressing_mode, audience_json, addressed_principal_ids_json, created_at \
         ) VALUES ( \
             'ctb_prejoin_1', ?, 2, 1, 1, 'prn_owner_human', 'message', '', \
             'Pre-join private research note [cit: 10-K]', 'Pre-join note', 'filed', \
             'explicit_selection', '[]', '[]', '2026-01-10T10:00:30Z' \
         )",
    )
    .bind(&room_id)
    .execute(&harness.pool)
    .await
    .expect("seed pre-join message");

    // 1. Owner invites human viewer (future_only).
    let (status, _, inv) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/invitations"),
        &harness.owner_cookie,
        Some(json!({
            "invitee_principal_id": "prn_viewer_human",
            "invitee_kind": "human",
            "room_role": "viewer",
            "history_mode": "future_only",
            "idempotency_key": "idem_mp_viewer_inv",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(inv.get("bot_disclosure").is_none());
    let inv_id = inv["invitation_id"].as_str().expect("inv_id");

    // Viewer inspects preview before joining.
    let (status, headers, preview) = api_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/invitations/{inv_id}"),
        &harness.viewer_cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(preview["can_accept"], true);
    assert_eq!(preview["invitation"]["room_role"], "viewer");
    assert_eq!(
        preview["invitation"]["history_boundary"]["mode"],
        "future_only"
    );
    assert_eq!(preview["personal_resource_access_granted"], false);
    assert_eq!(preview["private_publish_permission_granted"], false);

    // Viewer accepts invitation.
    let (status, headers, accepted) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/invitations/{inv_id}/accept"),
        &harness.viewer_cookie,
        Some(json!({
            "confirm_role_and_boundary": true,
            "invitation_code": inv["invitation_code"],
            "idempotency_key": "idem_mp_viewer_acc",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(accepted["member"]["room_role"], "viewer");
    assert!(accepted["member"].get("bot_disclosure").is_none());
    let viewer_floor = accepted["member"]["history_visible_from_seq"]
        .as_u64()
        .expect("visible_from_seq");
    assert!(viewer_floor > 2);

    // Viewer can read members list (200), but posting and turn initiation fail with HTTP 403!
    let (status, headers, members_body) = api_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/members"),
        &harness.viewer_cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(
        members_body["members"].as_array().expect("members").len(),
        2
    );

    for denied_probe in [
        format!("/api/v1/test-probe/rooms/{room_id}/post"),
        format!("/api/v1/test-probe/rooms/{room_id}/turn"),
    ] {
        let (status, headers, body) = api_json(
            &harness.app,
            Method::POST,
            &denied_probe,
            &harness.viewer_cookie,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_no_store_headers(&headers);
        assert_eq!(body["code"], "forbidden");
    }

    // Owner posting & turn initiation succeed (200).
    let (status, _, _) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/test-probe/rooms/{room_id}/turn"),
        &harness.owner_cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 2. Admit human member + bot, seed active work by member, then remove member via HTTP DELETE.
    let (status, _, mem_inv) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/invitations"),
        &harness.owner_cookie,
        Some(json!({
            "invitee_principal_id": "prn_member_human",
            "invitee_kind": "human",
            "room_role": "member",
            "history_mode": "explicit_range",
            "history_visible_from_seq": 0,
            "idempotency_key": "idem_mp_member_inv",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let mem_inv_id = mem_inv["invitation_id"].as_str().expect("inv_id");
    let (status, _, mem_acc) = api_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/invitations/{mem_inv_id}/accept"),
        &harness.member_cookie,
        Some(json!({
            "confirm_role_and_boundary": true,
            "idempotency_key": "idem_mp_member_acc",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let roster_rev = mem_acc["roster_revision"].as_u64().expect("roster rev");

    // Seed message authored by `prn_member_human` + active turn/run initiated by `prn_member_human`.
    sqlx::query(
        "INSERT INTO room_messages ( \
             contribution_id, room_id, room_seq, message_order, revision, \
             author_principal_id, contribution_kind, title, body, summary, status, \
             addressing_mode, audience_json, addressed_principal_ids_json, created_at \
         ) VALUES ( \
             'ctb_member_msg_1', ?, 20, 2, 1, 'prn_member_human', 'message', '', \
             'Member authored analysis', 'Member analysis', 'filed', \
             'explicit_selection', '[]', '[]', '2026-01-10T10:02:00Z' \
         )",
    )
    .bind(&room_id)
    .execute(&harness.pool)
    .await
    .expect("seed member message");

    sqlx::query(
        "INSERT INTO room_turns ( \
             turn_id, room_id, revision, initiator_principal_id, trigger_contribution_id, \
             root_contribution_id, status, input_cutoff_seq, policy_revision, roster_revision, \
             planned_bot_principal_ids_json, max_bot_replies, max_handoff_hops, max_runs, \
             max_tool_calls, token_budget, run_timeout_seconds, created_at, updated_at \
         ) VALUES ( \
             'trn_http_member', ?, 1, 'prn_member_human', 'ctb_member_msg_1', 'ctb_member_msg_1', \
             'running', 20, 0, ?, '[\"prn_quill_bot\"]', 3, 2, 6, 16, 32000, 60, \
             '2026-01-10T10:02:01Z', '2026-01-10T10:02:01Z' \
         )",
    )
    .bind(&room_id)
    .bind(roster_rev as i64)
    .execute(&harness.pool)
    .await
    .expect("seed member turn");

    sqlx::query(
        "INSERT INTO room_bot_runs ( \
             run_id, turn_id, room_id, bot_principal_id, status, revision, \
             execution_generation, hop_depth, input_cutoff_seq, created_at \
         ) VALUES ( \
             'run_http_member', 'trn_http_member', ?, 'prn_quill_bot', 'running', 1, 1, 0, 20, \
             '2026-01-10T10:02:02Z' \
         )",
    )
    .bind(&room_id)
    .execute(&harness.pool)
    .await
    .expect("seed member run");

    // Stale expected_roster_revision on DELETE (including > u64::MAX) fails closed with 409 stale_roster_revision.
    for bad_rev in ["0", "99999999999999999999999999999"] {
        let (status, headers, body) = api_json(
            &harness.app,
            Method::DELETE,
            &format!("/api/v1/rooms/{room_id}/members/prn_member_human?expected_roster_revision={bad_rev}"),
            &harness.owner_cookie,
            None,
        )
        .await;
        assert_room_conflict_problem(status, &headers, &body, "stale_roster_revision");
    }

    // Valid DELETE removes participant, cancels work atomically, commits member.removed,
    // denies subsequent reads, and preserves prior authorship.
    let (status, headers, rem_body) = api_json(
        &harness.app,
        Method::DELETE,
        &format!(
            "/api/v1/rooms/{room_id}/members/prn_member_human?expected_roster_revision={roster_rev}"
        ),
        &harness.owner_cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(rem_body["removed"], true);
    assert_eq!(rem_body["authorship_retained"], true);
    assert_eq!(rem_body["cancelled_turn_ids"], json!(["trn_http_member"]));
    assert_eq!(rem_body["cancelled_run_ids"], json!(["run_http_member"]));

    // Subsequent read by removed participant is denied (403).
    let (status, headers, _) = api_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/members"),
        &harness.member_cookie,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_no_store_headers(&headers);

    // Prior committed message authored by `prn_member_human` still retains full authorship.
    let parsed_room_id = RoomId::parse(&room_id).expect("room id");
    let visible = harness
        .store
        .list_visible_messages(
            &PrincipalId::parse("prn_owner_human").expect("owner"),
            &parsed_room_id,
            "2026-01-10T10:05:00Z",
        )
        .await
        .expect("list owner visible messages");
    assert!(
        visible
            .iter()
            .any(|m| m.contribution_id == "ctb_member_msg_1"
                && m.author.principal_id == "prn_member_human"
                && m.author.display_name == "Peer Analyst")
    );
}
