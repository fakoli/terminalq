//! Authenticated HTTP contract TDD suite for authorized FTS5 room search and
//! personal or owner-curated shared room pins (`terminalq-02-rooms:T209`).

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderValue, Method, Request, StatusCode};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use terminalq_api::auth::{AuthState, SessionPrincipal};
use terminalq_api::config::Mode;
use terminalq_api::rooms_lifecycle::{
    RoomsLifecycleState, router_with_state as lifecycle_router_with_state,
};
use terminalq_api::rooms_membership::{
    RoomsMembershipState, router_with_state as membership_router_with_state,
};
use terminalq_api::rooms_messages::{
    RoomsMessagesState, router_with_state as messages_router_with_state,
};
use terminalq_api::rooms_search_pins::{
    RoomsSearchPinsState, router_with_state as search_pins_router_with_state,
};
use terminalq_api::routes;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_store::membership::MembershipStore;
use terminalq_store::messages::{
    BotContributionKind, ContributionStance, MessageStore, PersistBotMessageCommand,
};
use terminalq_store::room_lifecycle::RoomLifecycleStore;
use terminalq_store::search_pins::{
    IndexSearchDocumentCommand, SearchDocumentKind, SearchPinsStore,
};
use terminalq_store::startup;
use tower::ServiceExt;

const SECRET_OWNER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECRET_MEMBER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SECRET_VIEWER: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const SECRET_OUTSIDER: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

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

fn member_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_member_human",
        kind: "human",
        display_name: "Peer Analyst",
        role: "member",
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

fn outsider_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_outsider_human",
        kind: "human",
        display_name: "Outsider",
        role: "member",
        owner_principal_id: None,
    }
}

struct ApiFixture {
    pool: SqlitePool,
    app: Router,
    membership_store: MembershipStore,
    messages_store: MessageStore,
    search_pins_store: SearchPinsStore,
    owner_cookie: String,
    member_cookie: String,
    viewer_cookie: String,
    outsider_cookie: String,
    clock_epoch: Arc<AtomicI64>,
    root: PathBuf,
}

impl Drop for ApiFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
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
        .body(Body::from(
            serde_json::to_vec(&json!({ "secret": secret })).unwrap(),
        ))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let set_cookie = res
        .headers()
        .get(SET_COOKIE)
        .expect("set-cookie header")
        .to_str()
        .unwrap();
    set_cookie
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned()
}

async fn open_api_fixture(label: &str) -> ApiFixture {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-search-pins-{label}-{}-{seq}",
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
             ('prn_member_human', 'human', 'Peer Analyst', '2026-01-10T09:00:00Z'),
             ('prn_viewer_human', 'human', 'Invited Reviewer', '2026-01-10T09:00:00Z'),
             ('prn_outsider_human', 'human', 'Outsider', '2026-01-10T09:00:00Z'),
             ('prn_quill_bot', 'bot', 'QUILL', '2026-01-10T09:00:00Z'),
             ('prn_vigil_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z');",
    )
    .execute(&pool)
    .await
    .expect("seed principals");

    let auth_owner = AuthState::from_bootstrap_secret_for_principal(
        SECRET_OWNER,
        Mode::Synthetic,
        owner_principal(),
    );
    let auth_member = AuthState::from_bootstrap_secret_for_principal(
        SECRET_MEMBER,
        Mode::Synthetic,
        member_principal(),
    );
    let auth_viewer = AuthState::from_bootstrap_secret_for_principal(
        SECRET_VIEWER,
        Mode::Synthetic,
        viewer_principal(),
    );
    let auth_outsider = AuthState::from_bootstrap_secret_for_principal(
        SECRET_OUTSIDER,
        Mode::Synthetic,
        outsider_principal(),
    );

    let owner_cookie = bootstrap_cookie(&auth_owner, SECRET_OWNER).await;
    let member_cookie = bootstrap_cookie(&auth_member, SECRET_MEMBER).await;
    let viewer_cookie = bootstrap_cookie(&auth_viewer, SECRET_VIEWER).await;
    let outsider_cookie = bootstrap_cookie(&auth_outsider, SECRET_OUTSIDER).await;

    let clock_epoch = Arc::new(AtomicI64::new(
        DateTime::parse_from_rfc3339("2026-03-01T10:00:00Z")
            .unwrap()
            .timestamp(),
    ));
    let clock_fn = {
        let clock_epoch = Arc::clone(&clock_epoch);
        move || {
            DateTime::<Utc>::from_timestamp(clock_epoch.load(Ordering::SeqCst), 0)
                .expect("valid timestamp")
        }
    };

    let lifecycle_store = RoomLifecycleStore::new(pool.clone());
    let membership_store = MembershipStore::new(pool.clone()).with_shared_human_rooms_enabled(true);
    let messages_store = MessageStore::new(pool.clone());
    let search_pins_store = SearchPinsStore::new(pool.clone());

    let lifecycle_state =
        RoomsLifecycleState::new(auth_owner.clone(), lifecycle_store).with_clock(clock_fn.clone());
    let membership_state = RoomsMembershipState::new(auth_owner.clone(), membership_store.clone())
        .with_additional_auth(auth_member.clone())
        .with_additional_auth(auth_viewer.clone())
        .with_additional_auth(auth_outsider.clone())
        .with_clock(clock_fn.clone());
    let messages_state = RoomsMessagesState::new(auth_owner.clone(), messages_store.clone())
        .with_additional_auth(auth_member.clone())
        .with_additional_auth(auth_viewer.clone())
        .with_additional_auth(auth_outsider.clone())
        .with_clock(clock_fn.clone());
    let search_pins_state =
        RoomsSearchPinsState::new(auth_owner.clone(), search_pins_store.clone())
            .with_additional_auth(auth_member.clone())
            .with_additional_auth(auth_viewer.clone())
            .with_additional_auth(auth_outsider.clone())
            .with_clock(clock_fn);

    let app = lifecycle_router_with_state(lifecycle_state)
        .merge(membership_router_with_state(membership_state))
        .merge(messages_router_with_state(messages_state))
        .merge(search_pins_router_with_state(search_pins_state));

    ApiFixture {
        pool,
        app,
        membership_store,
        messages_store,
        search_pins_store,
        owner_cookie,
        member_cookie,
        viewer_cookie,
        outsider_cookie,
        clock_epoch,
        root,
    }
}

#[allow(clippy::too_many_arguments)]
async fn send_raw(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    host: &str,
    origin: Option<&str>,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(HOST, host);
    if let Some(origin) = origin {
        builder = builder.header(ORIGIN, origin);
    }
    if let Some(cookie) = cookie {
        builder = builder.header(COOKIE, cookie);
    }
    if let Some(ct) = content_type {
        builder = builder.header(CONTENT_TYPE, ct);
    }
    let req = builder.body(Body::from(body)).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).expect("valid JSON response");
    (status, headers, json)
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    payload: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let is_mutation = matches!(method, Method::POST | Method::PUT | Method::DELETE);
    let origin = if is_mutation {
        Some(LOOPBACK_ORIGIN)
    } else {
        None
    };
    let (ct, bytes) = match payload {
        Some(val) => (Some("application/json"), serde_json::to_vec(&val).unwrap()),
        None => (None, Vec::new()),
    };
    let (status, headers, json) =
        send_raw(app, method, uri, cookie, LOOPBACK_HOST, origin, ct, bytes).await;
    assert_eq!(
        headers.get(CACHE_CONTROL),
        Some(&HeaderValue::from_static("no-store")),
        "every response must carry Cache-Control: no-store"
    );
    assert_eq!(
        headers.get(X_CONTENT_TYPE_OPTIONS),
        Some(&HeaderValue::from_static("nosniff")),
        "every response must carry X-Content-Type-Options: nosniff"
    );
    (status, headers, json)
}

async fn invite_and_accept_human(
    fx: &ApiFixture,
    room_id: &str,
    invitee: &str,
    role: terminalq_domain::membership::RoomMembershipRole,
    visible_from_seq: u64,
    key_prefix: &str,
) {
    let rid = RoomId::parse(room_id).unwrap();
    let inv = fx
        .membership_store
        .create_invitation(terminalq_store::membership::CreateInvitationCommand {
            room_id: rid,
            actor_principal_id: PrincipalId::parse("prn_owner_human").unwrap(),
            invitee_principal_id: PrincipalId::parse(invitee).unwrap(),
            invitee_kind: terminalq_domain::identity::PrincipalKind::Human,
            room_role: role,
            history_mode: terminalq_domain::membership::HistoryBoundaryMode::ExplicitRange,
            history_visible_from_seq: Some(visible_from_seq),
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: Some(false),
            expected_roster_revision: None,
            idempotency_key: terminalq_domain::ids::IdempotencyKey::parse(format!(
                "{key_prefix}-inv"
            ))
            .unwrap(),
            now: "2026-03-01T10:01:00Z".to_owned(),
        })
        .await
        .expect("create human invitation");
    let inv_id = terminalq_domain::membership::InvitationId::parse(&inv.invitation_id).unwrap();
    fx.membership_store
        .accept_invitation(terminalq_store::membership::AcceptInvitationCommand {
            invitation_id: inv_id,
            actor_principal_id: PrincipalId::parse(invitee).unwrap(),
            confirm_role_and_boundary: true,
            invitation_code: Some(inv.invitation_code),
            idempotency_key: terminalq_domain::ids::IdempotencyKey::parse(format!(
                "{key_prefix}-acc"
            ))
            .unwrap(),
            now: "2026-03-01T10:01:05Z".to_owned(),
        })
        .await
        .expect("accept human invitation");
}

async fn current_revisions(pool: &SqlitePool, room_id: &str) -> (u64, u64) {
    let (roster, policy): (i64, i64) = sqlx::query_as(
        "SELECT roster_revision, policy_revision FROM room_settings WHERE room_id = ?",
    )
    .bind(room_id)
    .fetch_one(pool)
    .await
    .expect("load revisions");
    (roster as u64, policy as u64)
}

async fn create_room_and_members(fx: &ApiFixture) -> String {
    let (status, _, room) = send_json(
        &fx.app,
        Method::POST,
        "/api/v1/rooms",
        Some(&fx.owner_cookie),
        Some(json!({
            "title": "Semiconductor Search Desk",
            "room_kind": "persistent",
            "profile": "night_wire",
            "initial_bot_principal_ids": ["prn_quill_bot"],
            "idempotency_key": "idem-api-room-search-01"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "room create failed: {room}");
    let room_id = room["room"]["room_id"].as_str().unwrap().to_owned();

    sqlx::query(
        "UPDATE room_member_details SET handle = '@quill' \
         WHERE room_id = ? AND principal_id = 'prn_quill_bot'",
    )
    .bind(&room_id)
    .execute(&fx.pool)
    .await
    .expect("set quill handle");

    invite_and_accept_human(
        fx,
        &room_id,
        "prn_member_human",
        terminalq_domain::membership::RoomMembershipRole::Member,
        0,
        "idem-api-mem",
    )
    .await;

    room_id
}

#[tokio::test]
async fn http_search_enforces_auth_loopback_filters_history_boundary_and_expiry() {
    let fx = open_api_fixture("http-search").await;
    let room_id = create_room_and_members(&fx).await;

    // Seed early message + QUILL reply before viewer joins
    let (roster_rev, policy_rev) = current_revisions(&fx.pool, &room_id).await;
    let (status, _, _) = send_json(
        &fx.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&fx.owner_cookie),
        Some(json!({
            "body": "Early guidance check on lithography backlog.",
            "addressing": { "mode": "default_policy" },
            "expected_roster_revision": roster_rev,
            "expected_policy_revision": policy_rev,
            "idempotency_key": "idem-api-msg-01"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let rid = RoomId::parse(&room_id).unwrap();
    let early_bot = fx
        .messages_store
        .persist_bot_message(PersistBotMessageCommand {
            room_id: rid.clone(),
            bot_principal_id: PrincipalId::parse("prn_quill_bot").unwrap(),
            kind: BotContributionKind::Dispatch,
            title: "Early Lithography Note".to_owned(),
            body: "Early lithography backlog expanding rapidly.".to_owned(),
            summary: "Early note".to_owned(),
            stance: Some(ContributionStance::Supports),
            parent_contribution_id: None,
            turn_id: None,
            bot_run_id: None,
            handoff_id: None,
            evidence_ids: vec![],
            linked_contribution_ids: vec![],
            latency_ms: Some(90),
            latency_display: None,
            dissent: false,
            query: None,
            now: "2026-03-01T10:05:00Z".to_owned(),
        })
        .await
        .expect("persist early bot msg");

    let viewer_boundary: u64 = u64::try_from(
        sqlx::query_scalar::<_, i64>(
            "SELECT MAX(room_seq) FROM room_search_documents WHERE room_id = ?",
        )
        .bind(&room_id)
        .fetch_one(&fx.pool)
        .await
        .unwrap(),
    )
    .unwrap()
        + 1;

    // Invite viewer with explicit boundary strictly above early messages
    invite_and_accept_human(
        &fx,
        &room_id,
        "prn_viewer_human",
        terminalq_domain::membership::RoomMembershipRole::Viewer,
        viewer_boundary,
        "idem-api-vwr-search",
    )
    .await;

    // Post-boundary artifact authored by QUILL
    fx.search_pins_store
        .index_document(IndexSearchDocumentCommand {
            room_id: rid.clone(),
            kind: SearchDocumentKind::Artifact,
            entity_id: "art_litho_brief_01".to_owned(),
            room_seq: viewer_boundary + 1,
            author_principal_id: Some(PrincipalId::parse("prn_quill_bot").unwrap()),
            author_display_name: "QUILL".to_owned(),
            title: "Lithography Demand Briefing".to_owned(),
            body: "Post-boundary lithography demand forecast.".to_owned(),
            created_at: "2026-03-01T11:30:00Z".to_owned(),
        })
        .await
        .expect("index post-boundary artifact");

    // 1. Unauthenticated -> 401
    let (status, _, _) = send_json(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/search?q=lithography"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 2. Non-loopback Host -> 403
    let (status, headers, _) = send_raw(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/search?q=lithography"),
        Some(&fx.owner_cookie),
        "evil.example.test:7313",
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        headers.get(CACHE_CONTROL),
        Some(&HeaderValue::from_static("no-store"))
    );

    // 3. Outsider -> 403 with zero leaked snippets or counts
    let (status, _, body) = send_json(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/search?q=lithography"),
        Some(&fx.outsider_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.get("hits").is_none());
    assert!(body.get("total_hits").is_none());

    // 4. Nonexistent room -> 404
    let (status, _, _) = send_json(
        &fx.app,
        Method::GET,
        "/api/v1/rooms/room_does_not_exist/search?q=lithography",
        Some(&fx.owner_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 5. Missing q / invalid limit -> 400 (never 422)
    let (status, _, _) = send_json(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/search"),
        Some(&fx.owner_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _, _) = send_json(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/search?q=lithography&limit=101"),
        Some(&fx.owner_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 6. Owner search with bot_name=QUILL and UTC date range
    let (status, _, res) = send_json(
        &fx.app,
        Method::GET,
        &format!(
            "/api/v1/rooms/{room_id}/search?q=lithography&bot_name=QUILL&from_utc=2026-03-01T11:00:00Z&to_utc=2026-03-01T12:00:00Z"
        ),
        Some(&fx.owner_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(res["total_hits"], 1);
    assert_eq!(res["hits"][0]["entity_id"], "art_litho_brief_01");
    assert_eq!(res["hits"][0]["kind"], "artifact");

    // 7. Viewer search enforces history_visible_from_seq (only post-boundary hit, total_hits = 1)
    let (status, _, vwr_res) = send_json(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/search?q=lithography"),
        Some(&fx.viewer_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(vwr_res["history_visible_from_seq"], viewer_boundary);
    assert_eq!(vwr_res["total_hits"], 1);
    assert_eq!(vwr_res["hits"].as_array().unwrap().len(), 1);
    assert_eq!(vwr_res["hits"][0]["entity_id"], "art_litho_brief_01");
    assert_ne!(vwr_res["hits"][0]["entity_id"], early_bot.contribution_id);

    // 8. Expired temporary room returns 403 with zero leaked snippets or counts
    let (status, _, temp_room) = send_json(
        &fx.app,
        Method::POST,
        "/api/v1/rooms",
        Some(&fx.owner_cookie),
        Some(json!({
            "title": "Temp Search Room",
            "room_kind": "temporary",
            "profile": "general",
            "ttl_hours": 24,
            "acknowledge_temporary_exceptions": true,
            "idempotency_key": "idem-api-temp-search-01"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "temp room create failed: {temp_room}"
    );
    let temp_id = temp_room["room"]["room_id"].as_str().unwrap();

    // Advance clock past 24h expiry
    let expired_ts = DateTime::parse_from_rfc3339("2026-03-03T12:00:00Z")
        .unwrap()
        .timestamp();
    fx.clock_epoch.store(expired_ts, Ordering::SeqCst);

    let (status, _, body) = send_json(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{temp_id}/search?q=anything"),
        Some(&fx.owner_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.get("hits").is_none());
    assert!(body.get("total_hits").is_none());
}

#[tokio::test]
async fn http_pins_enforce_strict_json_privacy_ownership_history_boundaries_and_events() {
    let fx = open_api_fixture("http-pins").await;
    let room_id = create_room_and_members(&fx).await;

    // Early message (below viewer's boundary)
    let (roster_rev, policy_rev) = current_revisions(&fx.pool, &room_id).await;
    let (status, _, m1) = send_json(
        &fx.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&fx.owner_cookie),
        Some(json!({
            "body": "Early owner thesis.",
            "addressing": { "mode": "default_policy" },
            "expected_roster_revision": roster_rev,
            "expected_policy_revision": policy_rev,
            "idempotency_key": "idem-api-pin-m1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let m1_id = m1["contribution"]["contribution_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let viewer_boundary: u64 = u64::try_from(
        sqlx::query_scalar::<_, i64>("SELECT MAX(room_seq) FROM room_messages WHERE room_id = ?")
            .bind(&room_id)
            .fetch_one(&fx.pool)
            .await
            .unwrap(),
    )
    .unwrap()
        + 1;

    // Invite viewer with boundary strictly after m1
    invite_and_accept_human(
        &fx,
        &room_id,
        "prn_viewer_human",
        terminalq_domain::membership::RoomMembershipRole::Viewer,
        viewer_boundary,
        "idem-api-vwr-pins",
    )
    .await;

    // Late message (visible to viewer)
    let (roster_rev, policy_rev) = current_revisions(&fx.pool, &room_id).await;
    let (status, _, m2) = send_json(
        &fx.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&fx.member_cookie),
        Some(json!({
            "body": "Post-boundary update.",
            "addressing": { "mode": "default_policy" },
            "expected_roster_revision": roster_rev,
            "expected_policy_revision": policy_rev,
            "idempotency_key": "idem-api-pin-m2"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let m2_id = m2["contribution"]["contribution_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 1. Duplicate JSON key rejected with HTTP 400 (never 422)
    let dup_json = format!(
        "{{\"scope\":\"personal\",\"scope\":\"personal\",\"target_kind\":\"contribution\",\"target_id\":\"{m2_id}\"}}"
    );
    let (status, headers, dup_err) = send_raw(
        &fx.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/pins"),
        Some(&fx.member_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        dup_json.into_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        headers.get(CACHE_CONTROL),
        Some(&HeaderValue::from_static("no-store"))
    );
    assert_eq!(dup_err["errors"][0]["code"], "duplicate_key");

    // 2. Non-loopback Origin rejected with HTTP 403
    let (status, _, _) = send_raw(
        &fx.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/pins"),
        Some(&fx.member_cookie),
        LOOPBACK_HOST,
        Some("https://evil.example.test"),
        Some("application/json"),
        serde_json::to_vec(&json!({
            "scope": "personal",
            "target_kind": "contribution",
            "target_id": m2_id
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 3. Member creates personal pin -> 201 Created, private to member
    let (status, _, personal_pin) = send_json(
        &fx.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/pins"),
        Some(&fx.member_cookie),
        Some(json!({
            "scope": "personal",
            "target_kind": "contribution",
            "target_id": m2_id,
            "label": "My note",
            "idempotency_key": "idem-api-pers-pin-01"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let personal_pin_id = personal_pin["pin_id"].as_str().unwrap().to_owned();

    // Owner cannot see member's personal pin
    let (status, _, owner_pins) = send_json(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/pins"),
        Some(&fx.owner_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(owner_pins["personal_pins"].as_array().unwrap().is_empty());

    // 4. Non-owner attempt to create shared room pin -> 403 Forbidden
    let (status, _, _) = send_json(
        &fx.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/pins"),
        Some(&fx.member_cookie),
        Some(json!({
            "scope": "room",
            "target_kind": "contribution",
            "target_id": m2_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 5. Owner creates shared room pins on m1 (pre-boundary) and m2 (post-boundary)
    let (status, _, _) = send_json(
        &fx.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/pins"),
        Some(&fx.owner_cookie),
        Some(json!({
            "scope": "room",
            "target_kind": "contribution",
            "target_id": m1_id,
            "label": "Early baseline"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _, shared_m2) = send_json(
        &fx.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/pins"),
        Some(&fx.owner_cookie),
        Some(json!({
            "scope": "room",
            "target_kind": "contribution",
            "target_id": m2_id,
            "label": "Current update"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let shared_m2_id = shared_m2["pin_id"].as_str().unwrap().to_owned();

    // Viewer sees ONLY shared_m2 (m1 is withheld below viewer_boundary)
    let (status, _, viewer_pins) = send_json(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/pins"),
        Some(&fx.viewer_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(viewer_pins["history_visible_from_seq"], viewer_boundary);
    assert_eq!(viewer_pins["room_pins"].as_array().unwrap().len(), 1);
    assert_eq!(viewer_pins["room_pins"][0]["pin_id"], shared_m2_id);

    // 6. Non-owner attempt to delete shared room pin -> 403 Forbidden
    let (status, _, _) = send_json(
        &fx.app,
        Method::DELETE,
        &format!("/api/v1/rooms/{room_id}/pins/{shared_m2_id}"),
        Some(&fx.member_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 7. Owner deletes shared room pin -> 200 OK + durable pin.updated (unpinned)
    let (status, _, deleted) = send_json(
        &fx.app,
        Method::DELETE,
        &format!("/api/v1/rooms/{room_id}/pins/{shared_m2_id}"),
        Some(&fx.owner_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["removed"], true);
    assert_eq!(deleted["revision"], 2);
    assert_eq!(deleted["scope"], "room");

    let unpinned_events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM durable_events \
         WHERE room_id = ? AND event_type = 'pin.updated' AND entity_id = ? AND entity_revision = 2",
    )
    .bind(&room_id)
    .bind(&shared_m2_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(unpinned_events, 1);

    // 8. Member deletes own personal pin -> 200 OK
    let (status, _, deleted_personal) = send_json(
        &fx.app,
        Method::DELETE,
        &format!("/api/v1/rooms/{room_id}/pins/{personal_pin_id}"),
        Some(&fx.member_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted_personal["removed"], true);
    assert_eq!(deleted_personal["scope"], "personal");
}
