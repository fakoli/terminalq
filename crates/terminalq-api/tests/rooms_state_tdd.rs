//! Authenticated HTTP contract TDD suite for per-user read state, separated
//! unread counters, drafts and ephemeral presence (`terminalq-02-rooms:T210`).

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
use terminalq_api::rooms_state::{
    RoomsStateRouterState, router_with_state as state_router_with_state,
};
use terminalq_api::routes;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_store::membership::MembershipStore;
use terminalq_store::messages::{
    BotContributionKind, ContributionStance, MessageStore, PersistBotMessageCommand,
};
use terminalq_store::room_lifecycle::RoomLifecycleStore;
use terminalq_store::startup;
use terminalq_store::user_room_state::UserRoomStateStore;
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
    app: Router,
    pool: SqlitePool,
    messages: MessageStore,
    clock_epoch: Arc<AtomicI64>,
    owner_cookie: String,
    member_cookie: String,
    viewer_cookie: String,
    outsider_cookie: String,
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
        .body(Body::from(json!({ "secret": secret }).to_string()))
        .expect("bootstrap request");
    let res = app.oneshot(req).await.expect("bootstrap response");
    assert_eq!(res.status(), StatusCode::OK);
    let set_cookie = res
        .headers()
        .get(SET_COOKIE)
        .expect("Set-Cookie header")
        .to_str()
        .expect("ascii Set-Cookie");
    set_cookie
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned()
}

async fn open_fixture(label: &str) -> ApiFixture {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-rooms-state-{label}-{}-{seq}",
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
        DateTime::parse_from_rfc3339("2026-01-10T10:00:00Z")
            .expect("valid start ts")
            .timestamp(),
    ));
    let clock = {
        let clock_epoch = Arc::clone(&clock_epoch);
        move || {
            DateTime::<Utc>::from_timestamp(clock_epoch.load(Ordering::SeqCst), 0)
                .expect("valid timestamp")
        }
    };

    let lifecycle_store = RoomLifecycleStore::new(pool.clone());
    let membership_store = MembershipStore::new(pool.clone()).with_shared_human_rooms_enabled(true);
    let messages_store = MessageStore::new(pool.clone());
    let user_state_store = UserRoomStateStore::new(pool.clone());

    let lifecycle_router = lifecycle_router_with_state(
        RoomsLifecycleState::new(auth_owner.clone(), lifecycle_store).with_clock(clock.clone()),
    );
    let membership_router = membership_router_with_state(
        RoomsMembershipState::new(auth_owner.clone(), membership_store)
            .with_additional_auth(auth_member.clone())
            .with_additional_auth(auth_viewer.clone())
            .with_additional_auth(auth_outsider.clone())
            .with_clock(clock.clone()),
    );
    let messages_router = messages_router_with_state(
        RoomsMessagesState::new(auth_owner.clone(), messages_store.clone())
            .with_additional_auth(auth_member.clone())
            .with_additional_auth(auth_viewer.clone())
            .with_additional_auth(auth_outsider.clone())
            .with_clock(clock.clone()),
    );
    let state_router = state_router_with_state(
        RoomsStateRouterState::new(auth_owner, user_state_store)
            .with_additional_auth(auth_member)
            .with_additional_auth(auth_viewer)
            .with_additional_auth(auth_outsider)
            .with_clock(clock),
    );

    let app = lifecycle_router
        .merge(membership_router)
        .merge(messages_router)
        .merge(state_router);

    ApiFixture {
        app,
        pool,
        messages: messages_store,
        clock_epoch,
        owner_cookie,
        member_cookie,
        viewer_cookie,
        outsider_cookie,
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
    body: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(HOST, host);
    if let Some(origin_val) = origin {
        builder = builder.header(ORIGIN, origin_val);
    }
    if let Some(cookie_val) = cookie {
        builder = builder.header(COOKIE, cookie_val);
    }
    for (k, v) in extra_headers {
        builder = builder.header(*k, *v);
    }
    let request = if let Some(raw_body) = body {
        builder
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(raw_body.to_owned()))
            .expect("request with body")
    } else {
        builder.body(Body::empty()).expect("request without body")
    };
    let response = app
        .clone()
        .oneshot(request)
        .await
        .expect("oneshot response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .expect("read response bytes");
    let json = serde_json::from_slice(&bytes).expect("response must be valid JSON");
    (status, headers, json)
}

fn assert_no_store(headers: &axum::http::HeaderMap) {
    assert_eq!(
        headers.get(CACHE_CONTROL),
        Some(&HeaderValue::from_static("no-store"))
    );
    assert_eq!(
        headers.get(X_CONTENT_TYPE_OPTIONS),
        Some(&HeaderValue::from_static("nosniff"))
    );
}

async fn create_room(fx: &ApiFixture, title: &str, kind: &str, key: &str) -> String {
    let mut payload = json!({
        "title": title,
        "profile": "general",
        "room_kind": kind,
        "initial_bot_principal_ids": ["prn_quill_bot", "prn_vigil_bot"],
        "idempotency_key": key
    });
    if kind == "temporary" {
        payload["acknowledge_temporary_exceptions"] = json!(true);
    }
    let (status, _, body) = send_raw(
        &fx.app,
        Method::POST,
        "/api/v1/rooms",
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(&payload.to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create room failed: {body}");
    body["room"]["room_id"]
        .as_str()
        .expect("room_id")
        .to_owned()
}

#[allow(clippy::too_many_arguments)]
async fn invite_and_accept(
    fx: &ApiFixture,
    room_id: &str,
    invitee_id: &str,
    invitee_cookie: &str,
    role: &str,
    history_mode: &str,
    history_from_seq: Option<u64>,
    key: &str,
) {
    let mut req = json!({
        "invitee_principal_id": invitee_id,
        "invitee_kind": "human",
        "room_role": role,
        "history_mode": history_mode,
        "idempotency_key": key
    });
    if let Some(seq) = history_from_seq {
        req["history_visible_from_seq"] = json!(seq);
    }
    let (status, _, inv) = send_raw(
        &fx.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/invitations"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(&req.to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "invite failed: {inv}");
    let inv_id = inv["invitation_id"].as_str().expect("invitation_id");
    let inv_code = inv["invitation_code"].as_str().expect("invitation_code");

    let accept_body = json!({
        "invitation_code": inv_code,
        "confirm_role_and_boundary": true,
        "idempotency_key": format!("{key}-acc")
    });
    let (status, _, acc) = send_raw(
        &fx.app,
        Method::POST,
        &format!("/api/v1/invitations/{inv_id}/accept"),
        Some(invitee_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(&accept_body.to_string()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "accept failed: {acc}");
}

#[tokio::test]
async fn read_state_http_contract_persists_cursor_and_separates_history_bounded_unread_counts() {
    let fx = open_fixture("http_read_state").await;
    let room_id = create_room(&fx, "HTTP Read State", "persistent", "idem_http_rs_1").await;

    // Owner posts early message before reviewer joins.
    let (roster_rev, policy_rev): (i64, i64) = sqlx::query_as(
        "SELECT roster_revision, policy_revision FROM room_settings WHERE room_id = ?",
    )
    .bind(&room_id)
    .fetch_one(&fx.pool)
    .await
    .expect("revisions");
    let (st, _, early_msg) = send_raw(
        &fx.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(
            &json!({
                "body": "Pre-invite owner note",
                "addressing": { "mode": "default_policy" },
                "expected_roster_revision": roster_rev,
                "expected_policy_revision": policy_rev,
                "idempotency_key": "idem_http_rs_m1"
            })
            .to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "early msg failed: {early_msg}");
    let early_id = early_msg["contribution"]["contribution_id"]
        .as_str()
        .expect("early contribution_id");

    // Invite reviewer with future_only boundary.
    invite_and_accept(
        &fx,
        &room_id,
        "prn_viewer_human",
        &fx.viewer_cookie,
        "viewer",
        "future_only",
        None,
        "idem_http_rs_inv1",
    )
    .await;

    // Post a message after reviewer joins mentioning reviewer.
    sqlx::query(
        "UPDATE room_member_details SET handle = '@reviewer' WHERE room_id = ? AND principal_id = 'prn_viewer_human'",
    )
    .bind(&room_id)
    .execute(&fx.pool)
    .await
    .expect("set reviewer handle");
    let (roster_rev, policy_rev): (i64, i64) = sqlx::query_as(
        "SELECT roster_revision, policy_revision FROM room_settings WHERE room_id = ?",
    )
    .bind(&room_id)
    .fetch_one(&fx.pool)
    .await
    .expect("revisions");
    let (st, _, post_msg) = send_raw(
        &fx.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(
            &json!({
                "body": "Post-invite briefing for @reviewer",
                "addressing": {
                    "mode": "explicit_selection",
                    "selected_principal_ids": ["prn_viewer_human"]
                },
                "expected_roster_revision": roster_rev,
                "expected_policy_revision": policy_rev,
                "idempotency_key": "idem_http_rs_m2"
            })
            .to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "post msg failed: {post_msg}");
    let post_id = post_msg["contribution"]["contribution_id"]
        .as_str()
        .expect("post contribution_id");
    let post_seq = post_msg["watermark"]["event_seq"]
        .as_u64()
        .expect("post seq");

    // GET read-state for reviewer: bounded to 1 reply, 1 mention, 0 approvals.
    let (st, hdrs, rs) = send_raw(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/read-state"),
        Some(&fx.viewer_cookie),
        LOOPBACK_HOST,
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "get read state failed: {rs}");
    assert_no_store(&hdrs);
    assert_eq!(rs["unread_counts"]["unread_replies"], 1);
    assert_eq!(rs["unread_counts"]["unread_mentions"], 1);
    assert_eq!(rs["unread_counts"]["unread_approvals"], 0);

    // PUT read-state targeting pre-boundary contribution returns 404 (never leaks restricted history).
    let (st, hdrs, _) = send_raw(
        &fx.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_id}/read-state"),
        Some(&fx.viewer_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(
            &json!({
                "last_read_seq": post_seq,
                "reading_position_contribution_id": early_id
            })
            .to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_no_store(&hdrs);

    // PUT read-state advancing to post_seq & saving reading position succeeds.
    let (st, hdrs, updated) = send_raw(
        &fx.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_id}/read-state"),
        Some(&fx.viewer_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(
            &json!({
                "last_read_seq": post_seq,
                "reading_position_contribution_id": post_id,
                "expected_revision": 0
            })
            .to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "put read state failed: {updated}");
    assert_no_store(&hdrs);
    assert_eq!(updated["last_read_seq"], post_seq);
    assert_eq!(updated["reading_position_contribution_id"], post_id);
    assert_eq!(updated["revision"], 1);
    assert_eq!(updated["unread_counts"]["unread_replies"], 0);
    assert_eq!(updated["unread_counts"]["unread_mentions"], 0);

    // Stale expected_revision returns 409 RoomConflictProblem(stale_revision).
    let (st, hdrs, conflict) = send_raw(
        &fx.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_id}/read-state"),
        Some(&fx.viewer_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(
            &json!({
                "last_read_seq": post_seq,
                "expected_revision": 0
            })
            .to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_no_store(&hdrs);
    assert_eq!(conflict["code"], "stale_revision");
}

#[tokio::test]
async fn draft_http_contract_persists_per_user_per_room_without_cross_principal_leakage() {
    let fx = open_fixture("http_draft").await;
    let room_id = create_room(&fx, "HTTP Draft Room", "persistent", "idem_http_dr_1").await;
    invite_and_accept(
        &fx,
        &room_id,
        "prn_member_human",
        &fx.member_cookie,
        "member",
        "explicit_range",
        Some(0),
        "idem_http_dr_inv1",
    )
    .await;

    // Initial GET draft returns draft: null.
    let (st, hdrs, initial) = send_raw(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/draft"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_no_store(&hdrs);
    assert_eq!(initial["draft"], Value::Null);

    // Owner PUTs a draft.
    let (st, hdrs, saved) = send_raw(
        &fx.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_id}/draft"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(
            &json!({
                "body": "Owner private draft text",
                "addressing": {
                    "mode": "explicit_selection",
                    "selected_principal_ids": ["prn_quill_bot"],
                    "mention_handles": ["@quill"],
                    "broadcast_confirmed": false
                },
                "starter_id": "str_brief_1"
            })
            .to_string(),
        ),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "put draft failed: {saved}");
    assert_no_store(&hdrs);
    assert_eq!(saved["body"], "Owner private draft text");
    assert_eq!(saved["principal_id"], "prn_owner_human");

    // Member GETs draft in the same room -> sees null (zero leakage).
    let (st, _, member_draft) = send_raw(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/draft"),
        Some(&fx.member_cookie),
        LOOPBACK_HOST,
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(member_draft["draft"], Value::Null);

    // Owner DELETEs draft -> cleared: true, subsequent DELETE -> cleared: false.
    let (st, hdrs, del1) = send_raw(
        &fx.app,
        Method::DELETE,
        &format!("/api/v1/rooms/{room_id}/draft"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_no_store(&hdrs);
    assert_eq!(del1["cleared"], true);

    let (st, _, del2) = send_raw(
        &fx.app,
        Method::DELETE,
        &format!("/api/v1/rooms/{room_id}/draft"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del2["cleared"], false);
}

#[tokio::test]
async fn presence_http_contract_separates_ephemeral_human_presence_from_bot_availability_and_dissent()
 {
    let fx = open_fixture("http_presence").await;
    let room_id = create_room(&fx, "HTTP Presence Room", "persistent", "idem_http_pr_1").await;

    // VIGIL posts a DISSENT contribution (`challenges`).
    fx.messages
        .persist_bot_message(PersistBotMessageCommand {
            room_id: RoomId::parse(&room_id).expect("room id"),
            bot_principal_id: PrincipalId::parse("prn_vigil_bot").expect("bot id"),
            kind: BotContributionKind::Dispatch,
            title: "Dissenting view".to_owned(),
            body: "Counter-thesis on margin trajectory.".to_owned(),
            summary: "Margin dissent".to_owned(),
            stance: Some(ContributionStance::Challenges),
            parent_contribution_id: None,
            turn_id: None,
            bot_run_id: None,
            handoff_id: None,
            evidence_ids: vec![],
            linked_contribution_ids: vec![],
            latency_ms: Some(120),
            latency_display: None,
            dissent: true,
            query: None,
            now: "2026-01-10T10:01:00Z".to_owned(),
        })
        .await
        .expect("persist dissent");

    let head_before: (i64, i64) = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(&room_id)
    .fetch_one(&fx.pool)
    .await
    .expect("head before");

    // Heartbeat owner presence online + typing.
    let (st, hdrs, snap) = send_raw(
        &fx.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_id}/presence"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(&json!({ "status": "online", "typing": true }).to_string()),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "put presence failed: {snap}");
    assert_no_store(&hdrs);
    assert_eq!(snap["durable"], false);
    assert_eq!(snap["human_presence"][0]["principal_id"], "prn_owner_human");
    assert_eq!(snap["human_presence"][0]["status"], "online");
    assert_eq!(snap["human_presence"][0]["typing"], true);

    // VIGIL availability remains "available" / "Available" despite DISSENT contribution.
    let bots = snap["bot_availability"].as_array().expect("bot array");
    let vigil = bots
        .iter()
        .find(|b| b["principal_id"] == "prn_vigil_bot")
        .expect("vigil entry");
    assert_eq!(vigil["availability_status"], "available");
    assert_eq!(vigil["status_text"], "Available");

    // room_seq never advanced.
    let head_after: (i64, i64) = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(&room_id)
    .fetch_one(&fx.pool)
    .await
    .expect("head after");
    assert_eq!(head_before, head_after);
}

#[tokio::test]
async fn security_loopback_auth_duplicate_keys_and_strict_validation_return_400_401_403_409() {
    let fx = open_fixture("http_security").await;
    let room_id = create_room(&fx, "Security Room", "temporary", "idem_http_sec_1").await;

    // 1. Missing cookie -> 401 Unauthorized + no-store.
    let (st, hdrs, _) = send_raw(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/read-state"),
        None,
        LOOPBACK_HOST,
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_no_store(&hdrs);

    // 2. Client-supplied principal spoofing header -> 403 Forbidden.
    let (st, hdrs, _) = send_raw(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/draft"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        None,
        None,
        &[("x-principal-id", "prn_member_human")],
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_no_store(&hdrs);

    // 3. Non-loopback Host -> 403 Forbidden.
    let (st, hdrs, _) = send_raw(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/presence"),
        Some(&fx.owner_cookie),
        "evil.example.test",
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_no_store(&hdrs);

    // 4. Cross-origin Origin on PUT -> 403 Forbidden.
    let (st, hdrs, _) = send_raw(
        &fx.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_id}/presence"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        Some("https://evil.example.test"),
        Some(&json!({ "status": "online", "typing": false }).to_string()),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_no_store(&hdrs);

    // 5. Duplicate JSON keys -> HTTP 400 (NEVER 422!).
    let (st, hdrs, dup_rs) = send_raw(
        &fx.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_id}/read-state"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(r#"{"last_read_seq": 0, "last_read_seq": 0}"#),
        &[],
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "duplicate key must be 400: {dup_rs}"
    );
    assert_no_store(&hdrs);

    let (st, _, _) = send_raw(
        &fx.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_id}/draft"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(r#"{"body":"a","body":"b","addressing":{"mode":"default_policy"}}"#),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _, _) = send_raw(
        &fx.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_id}/presence"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(r#"{"status":"online","status":"away","typing":false}"#),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 6. Query parameters rejected with 400.
    let (st, _, _) = send_raw(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/presence?foo=bar"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 7. Outsider gets 403 Forbidden.
    let (st, _, _) = send_raw(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/read-state"),
        Some(&fx.outsider_cookie),
        LOOPBACK_HOST,
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 8. Advance clock past 24h temporary room expiry -> PUT returns 409 room_expired, GET returns 403.
    fx.clock_epoch.fetch_add(25 * 3600, Ordering::SeqCst);
    let (st, _, exp_put) = send_raw(
        &fx.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_id}/presence"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some(&json!({ "status": "online", "typing": false }).to_string()),
        &[],
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "expired PUT must be 409: {exp_put}"
    );
    assert_eq!(exp_put["code"], "room_expired");

    let (st, _, _) = send_raw(
        &fx.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/presence"),
        Some(&fx.owner_cookie),
        LOOPBACK_HOST,
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}
