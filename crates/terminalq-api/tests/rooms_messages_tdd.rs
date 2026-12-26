//! Authenticated HTTP contract TDD suite for room message preview, atomic
//! commit, one-level root/parent threading, addressing resolution, broadcast
//! bounds, history boundaries, and strict RFC 9457 error handling
//! (`terminalq-02-rooms:T206`).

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
    PROBLEM_SAFE_DETAIL_ROOM_CONFLICT, PROBLEM_SAFE_TITLE_ROOM_CONFLICT,
    PROBLEM_SAFE_TYPE_ROOM_CONFLICT, RoomsLifecycleState,
    router_with_state as lifecycle_router_with_state,
};
use terminalq_api::rooms_membership::{
    RoomsMembershipState, router_with_state as membership_router_with_state,
};
use terminalq_api::rooms_messages::{
    RoomsMessagesState, router_with_state as messages_router_with_state,
};
use terminalq_api::routes;
use terminalq_domain::addressing::ContributionId;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_store::membership::MembershipStore;
use terminalq_store::messages::{
    BotContributionKind, ContributionStance, MessageStore, PersistBotMessageCommand,
};
use terminalq_store::room_lifecycle::RoomLifecycleStore;
use terminalq_store::startup;
use tower::ServiceExt;

const SECRET_OWNER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECRET_MEMBER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SECRET_VIEWER: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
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

fn bot_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_quill_bot",
        kind: "bot",
        display_name: "QUILL",
        role: "bot",
        owner_principal_id: Some("prn_owner_human"),
    }
}

struct MessagesHarness {
    app: Router,
    pool: SqlitePool,
    messages_store: MessageStore,
    owner_cookie: String,
    member_cookie: String,
    viewer_cookie: String,
    outsider_cookie: String,
    bot_cookie: String,
    clock_epoch: Arc<AtomicI64>,
    root: PathBuf,
}

impl Drop for MessagesHarness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn boot_harness(label: &str, initial_iso: &str) -> MessagesHarness {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-rooms-messages-{label}-{}-{seq}",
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
             ('prn_vigil_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z'),
             ('prn_atlas_bot', 'bot', 'ATLAS', '2026-01-10T09:00:00Z'),
             ('prn_mara_bot', 'bot', 'MARA', '2026-01-10T09:00:00Z'),
             ('prn_observer_bot', 'bot', 'OBSERVER', '2026-01-10T09:00:00Z');",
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
    let member_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_MEMBER,
        Mode::Synthetic,
        member_principal(),
    );
    let viewer_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_VIEWER,
        Mode::Synthetic,
        viewer_principal(),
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

    let owner_cookie = bootstrap_cookie(owner_auth.clone(), SECRET_OWNER).await;
    let member_cookie = bootstrap_cookie(member_auth.clone(), SECRET_MEMBER).await;
    let viewer_cookie = bootstrap_cookie(viewer_auth.clone(), SECRET_VIEWER).await;
    let outsider_cookie = bootstrap_cookie(outsider_auth.clone(), SECRET_OUTSIDER).await;
    let bot_cookie = bootstrap_cookie(bot_auth.clone(), SECRET_BOT).await;

    let clock_a = Arc::clone(&clock_epoch);
    let lifecycle_state =
        RoomsLifecycleState::new(owner_auth.clone(), RoomLifecycleStore::new(pool.clone()))
            .with_clock(move || {
                DateTime::<Utc>::from_timestamp(clock_a.load(Ordering::SeqCst), 0)
                    .expect("valid ts")
            });

    let clock_b = Arc::clone(&clock_epoch);
    let membership_store = MembershipStore::new(pool.clone()).with_shared_human_rooms_enabled(true);
    let membership_state = RoomsMembershipState::new(owner_auth.clone(), membership_store)
        .with_additional_auth(member_auth.clone())
        .with_additional_auth(viewer_auth.clone())
        .with_additional_auth(outsider_auth.clone())
        .with_clock(move || {
            DateTime::<Utc>::from_timestamp(clock_b.load(Ordering::SeqCst), 0).expect("valid ts")
        });

    let clock_c = Arc::clone(&clock_epoch);
    let messages_store = MessageStore::new(pool.clone());
    let messages_state = RoomsMessagesState::new(owner_auth, messages_store.clone())
        .with_additional_auth(member_auth)
        .with_additional_auth(viewer_auth)
        .with_additional_auth(outsider_auth)
        .with_additional_auth(bot_auth)
        .with_clock(move || {
            DateTime::<Utc>::from_timestamp(clock_c.load(Ordering::SeqCst), 0).expect("valid ts")
        });

    let app = lifecycle_router_with_state(lifecycle_state)
        .merge(membership_router_with_state(membership_state))
        .merge(messages_router_with_state(messages_state));

    MessagesHarness {
        app,
        pool,
        messages_store,
        owner_cookie,
        member_cookie,
        viewer_cookie,
        outsider_cookie,
        bot_cookie,
        clock_epoch,
        root,
    }
}

async fn bootstrap_cookie(auth: AuthState, secret: &str) -> String {
    let app = routes::router(auth);
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/session/bootstrap")
        .header(HOST, LOOPBACK_HOST)
        .header(ORIGIN, LOOPBACK_ORIGIN)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "secret": secret }).to_string()))
        .expect("bootstrap req");
    let res = app.oneshot(req).await.expect("bootstrap response");
    assert_eq!(res.status(), StatusCode::OK);
    let set_cookie = res
        .headers()
        .get(SET_COOKIE)
        .expect("set-cookie header")
        .to_str()
        .expect("ascii cookie");
    set_cookie
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned()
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
    extra_header: Option<(&str, &str)>,
    body: Option<String>,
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
    if let Some((k, v)) = extra_header {
        builder = builder.header(k, v);
    }
    let req = builder
        .body(Body::from(body.unwrap_or_default()))
        .expect("request");
    let res = app.clone().oneshot(req).await.expect("response");
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = to_bytes(res.into_body(), 1024 * 1024)
        .await
        .expect("body bytes");
    let json_val: Value = serde_json::from_slice(&bytes).expect("valid json response");
    (status, headers, json_val)
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: &str,
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let origin = if method == Method::GET {
        None
    } else {
        Some(LOOPBACK_ORIGIN)
    };
    let ct = body.as_ref().map(|_| "application/json");
    let payload = body.map(|v| v.to_string());
    send_raw(
        app,
        method,
        uri,
        Some(cookie),
        LOOPBACK_HOST,
        origin,
        ct,
        None,
        payload,
    )
    .await
}

fn assert_no_store_headers(headers: &axum::http::HeaderMap) {
    assert_eq!(
        headers.get(CACHE_CONTROL),
        Some(&HeaderValue::from_static("no-store"))
    );
    assert_eq!(
        headers.get(X_CONTENT_TYPE_OPTIONS),
        Some(&HeaderValue::from_static("nosniff"))
    );
}

fn assert_room_conflict(
    status: StatusCode,
    headers: &axum::http::HeaderMap,
    body: &Value,
    expected_code: &str,
) {
    assert_eq!(status, StatusCode::CONFLICT);
    assert_no_store_headers(headers);
    assert_eq!(
        headers.get(CONTENT_TYPE),
        Some(&HeaderValue::from_static("application/problem+json"))
    );
    assert_eq!(body["type"], PROBLEM_SAFE_TYPE_ROOM_CONFLICT);
    assert_eq!(body["title"], PROBLEM_SAFE_TITLE_ROOM_CONFLICT);
    assert_eq!(body["status"], 409);
    assert_eq!(body["detail"], PROBLEM_SAFE_DETAIL_ROOM_CONFLICT);
    assert_eq!(body["code"], expected_code);
    assert!(body.get("errors").is_none());
}

async fn create_room_http(
    harness: &MessagesHarness,
    title: &str,
    bots: Vec<&str>,
    kind: &str,
    key: &str,
) -> Value {
    let mut payload = json!({
        "title": title,
        "profile": "night_wire",
        "room_kind": kind,
        "initial_bot_principal_ids": bots,
        "idempotency_key": key,
    });
    if kind == "temporary" {
        payload["ttl_hours"] = json!(24);
        payload["acknowledge_temporary_exceptions"] = json!(true);
    }
    let (status, headers, body) = send_json(
        &harness.app,
        Method::POST,
        "/api/v1/rooms",
        &harness.owner_cookie,
        Some(payload),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "room create failed: {body}");
    assert_no_store_headers(&headers);
    body
}

#[tokio::test]
async fn preview_and_create_http_enforce_explicit_defaults_coordinator_override_broadcast_and_display_filter_invariance()
 {
    let harness = boot_harness("preview_create", "2026-01-15T12:00:00Z").await;
    let room = create_room_http(
        &harness,
        "Night Desk",
        vec!["prn_quill_bot", "prn_vigil_bot"],
        "persistent",
        "idem_http_room_01",
    )
    .await;
    let room_id = room["room"]["room_id"].as_str().unwrap();

    sqlx::query(
        "UPDATE room_member_details SET handle = '@quill' WHERE room_id = ? AND principal_id = 'prn_quill_bot';
         UPDATE room_member_details SET handle = '@vigil' WHERE room_id = ? AND principal_id = 'prn_vigil_bot';",
    )
    .bind(room_id)
    .bind(room_id)
    .execute(&harness.pool)
    .await
    .unwrap();

    let preview_uri = format!("/api/v1/rooms/{room_id}/messages/preview");
    let messages_uri = format!("/api/v1/rooms/{room_id}/messages");

    // 1. Default explicit_only policy: unaddressed post yields silence; display filter ignored.
    let (s1, h1, p_unfiltered) = send_json(
        &harness.app,
        Method::POST,
        &preview_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Baseline desk note without mentions.",
            "addressing": { "mode": "default_policy" }
        })),
    )
    .await;
    assert_eq!(s1, StatusCode::OK);
    assert_no_store_headers(&h1);
    assert_eq!(p_unfiltered["room_id"], room_id);
    assert_eq!(p_unfiltered["roster_revision"], 0);
    assert_eq!(p_unfiltered["policy_revision"], 0);
    assert_eq!(p_unfiltered["audience"].as_array().unwrap().len(), 3);
    assert_eq!(p_unfiltered["responders"].as_array().unwrap().len(), 0);
    assert_eq!(p_unfiltered["estimated_bot_runs"], 0);
    assert_eq!(p_unfiltered["display_filter_ignored"], true);
    assert_eq!(p_unfiltered["broadcast_bound_exceeded"], false);
    assert!(p_unfiltered.get("parent_summary").is_none());

    let (s2, _, p_filtered) = send_json(
        &harness.app,
        Method::POST,
        &preview_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Baseline desk note without mentions.",
            "addressing": { "mode": "default_policy" },
            "active_display_filter_principal_ids": ["prn_quill_bot"]
        })),
    )
    .await;
    assert_eq!(s2, StatusCode::OK);
    assert_eq!(p_filtered, p_unfiltered);

    // 2. Commit unaddressed silent post -> 201 Created, omits `turn` property entirely.
    let (sc, hc, silent_created) = send_json(
        &harness.app,
        Method::POST,
        &messages_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Baseline desk note without mentions.",
            "addressing": { "mode": "default_policy" },
            "expected_roster_revision": 0,
            "expected_policy_revision": 0,
            "idempotency_key": "idem_http_silent_01"
        })),
    )
    .await;
    assert_eq!(sc, StatusCode::CREATED);
    assert_no_store_headers(&hc);
    assert_eq!(silent_created["idempotent_replay"], false);
    assert!(silent_created.get("turn").is_none());
    assert_eq!(silent_created["contribution"]["order"], 1);
    assert_eq!(
        silent_created["contribution"]["addressed_principal_ids"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // 3. Opt in to coordinator_opt_in via PATCH /api/v1/rooms/{id}, verify coordinator routing & override.
    let (su, _, updated) = send_json(
        &harness.app,
        Method::PATCH,
        &format!("/api/v1/rooms/{room_id}"),
        &harness.owner_cookie,
        Some(json!({
            "reply_policy": {
                "mode": "coordinator_opt_in",
                "coordinator_principal_id": "prn_quill_bot",
                "allow_broadcast": true,
                "allow_handoffs": true
            },
            "expected_revision": silent_created["room_revision"],
            "expected_policy_revision": 0,
            "idempotency_key": "idem_http_coord_optin"
        })),
    )
    .await;
    assert_eq!(su, StatusCode::OK, "patch failed: {updated}");
    let policy_rev = updated["policy"]["policy_revision"].as_u64().unwrap();
    let roster_rev = updated["policy"]["roster_revision"].as_u64().unwrap();

    let (sp, _, coord_preview) = send_json(
        &harness.app,
        Method::POST,
        &preview_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Summarize overnight risks.",
            "addressing": { "mode": "default_policy" }
        })),
    )
    .await;
    assert_eq!(sp, StatusCode::OK);
    assert_eq!(coord_preview["policy_revision"], policy_rev);
    assert_eq!(coord_preview["responders"].as_array().unwrap().len(), 1);
    assert_eq!(
        coord_preview["responders"][0]["principal_id"],
        "prn_quill_bot"
    );
    assert_eq!(
        coord_preview["responders"][0]["reason"],
        "coordinator_policy"
    );

    // Explicit @vigil mention overrides coordinator default!
    let (sm, _, mention_preview) = send_json(
        &harness.app,
        Method::POST,
        &preview_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Ask @vigil about leverage.",
            "addressing": { "mode": "default_policy" },
            "active_display_filter_principal_ids": ["prn_quill_bot"]
        })),
    )
    .await;
    assert_eq!(sm, StatusCode::OK);
    assert_eq!(mention_preview["responders"].as_array().unwrap().len(), 1);
    assert_eq!(
        mention_preview["responders"][0]["principal_id"],
        "prn_vigil_bot"
    );
    assert_eq!(mention_preview["responders"][0]["reason"], "mention");

    // 4. Broadcast preview & confirmed commit + identical idempotent replay.
    let (sb, _, bcast_preview) = send_json(
        &harness.app,
        Method::POST,
        &preview_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Full desk check on Q4 margins.",
            "addressing": { "mode": "broadcast", "broadcast_confirmed": false }
        })),
    )
    .await;
    assert_eq!(sb, StatusCode::OK);
    assert_eq!(bcast_preview["broadcast_bound_exceeded"], false);
    assert_eq!(bcast_preview["responders"].as_array().unwrap().len(), 2);
    assert_eq!(bcast_preview["estimated_bot_runs"], 2);

    let create_payload = json!({
        "body": "Full desk check on Q4 margins.",
        "addressing": { "mode": "broadcast", "broadcast_confirmed": true },
        "expected_roster_revision": roster_rev,
        "expected_policy_revision": policy_rev,
        "idempotency_key": "idem_http_bcast_01"
    });
    let (sbc, hbc, bcast_created) = send_json(
        &harness.app,
        Method::POST,
        &messages_uri,
        &harness.owner_cookie,
        Some(create_payload.clone()),
    )
    .await;
    assert_eq!(sbc, StatusCode::CREATED);
    assert_no_store_headers(&hbc);
    assert_eq!(bcast_created["idempotent_replay"], false);
    assert_eq!(bcast_created["turn"]["status"], "queued");
    assert_eq!(bcast_created["turn"]["runs"].as_array().unwrap().len(), 2);

    // Identical retry returns exact original response with idempotent_replay: true.
    let (srep, _, replayed) = send_json(
        &harness.app,
        Method::POST,
        &messages_uri,
        &harness.owner_cookie,
        Some(create_payload),
    )
    .await;
    assert_eq!(srep, StatusCode::CREATED);
    assert_eq!(replayed["idempotent_replay"], true);
    assert_eq!(
        replayed["contribution"]["contribution_id"],
        bcast_created["contribution"]["contribution_id"]
    );
    assert_eq!(
        replayed["turn"]["turn_id"],
        bcast_created["turn"]["turn_id"]
    );
}

#[tokio::test]
async fn conflicts_return_closed_409_room_conflict_problem_and_never_broaden_recipients() {
    let harness = boot_harness("conflicts", "2026-01-15T12:10:00Z").await;
    let room = create_room_http(
        &harness,
        "Conflict Room",
        vec![
            "prn_quill_bot",
            "prn_vigil_bot",
            "prn_atlas_bot",
            "prn_mara_bot",
        ],
        "persistent",
        "idem_http_conflict_room",
    )
    .await;
    let room_id = room["room"]["room_id"].as_str().unwrap();
    let messages_uri = format!("/api/v1/rooms/{room_id}/messages");
    let preview_uri = format!("/api/v1/rooms/{room_id}/messages/preview");

    // 1. Stale roster revision -> 409 stale_roster_revision.
    let (s, h, b) = send_json(
        &harness.app,
        Method::POST,
        &messages_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Check stale roster.",
            "addressing": { "mode": "default_policy" },
            "expected_roster_revision": 99,
            "expected_policy_revision": 0,
            "idempotency_key": "idem_conflict_roster_1"
        })),
    )
    .await;
    assert_room_conflict(s, &h, &b, "stale_roster_revision");

    // 2. Stale policy revision (including huge integer > u64::MAX) -> 409 stale_policy_revision.
    let (s, h, b) = send_raw(
        &harness.app,
        Method::POST,
        &messages_uri,
        Some(&harness.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        None,
        Some(
            r#"{"body":"Check huge policy rev.","addressing":{"mode":"default_policy"},"expected_roster_revision":0,"expected_policy_revision":999999999999999999999999,"idempotency_key":"idem_conflict_policy_1"}"#.to_owned(),
        ),
    )
    .await;
    assert_room_conflict(s, &h, &b, "stale_policy_revision");

    // 3. Broadcast exceeding 3-bot ceiling (4 active bots): preview flags bound_exceeded, create fails 409 budget_exceeded.
    let (sp, _, bp) = send_json(
        &harness.app,
        Method::POST,
        &preview_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Broadcast to 4 bots.",
            "addressing": { "mode": "broadcast", "broadcast_confirmed": true }
        })),
    )
    .await;
    assert_eq!(sp, StatusCode::OK);
    assert_eq!(bp["broadcast_bound_exceeded"], true);
    assert_eq!(bp["estimated_bot_runs"], 0);

    let (s, h, b) = send_json(
        &harness.app,
        Method::POST,
        &messages_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Broadcast to 4 bots.",
            "addressing": { "mode": "broadcast", "broadcast_confirmed": true },
            "expected_roster_revision": 0,
            "expected_policy_revision": 0,
            "idempotency_key": "idem_conflict_budget_1"
        })),
    )
    .await;
    assert_room_conflict(s, &h, &b, "budget_exceeded");

    // 4. Ambiguous @mention fails closed with 409 stale_roster_revision on commit.
    sqlx::query(
        "UPDATE room_member_details SET handle = '@dup' WHERE room_id = ? AND principal_id IN ('prn_quill_bot', 'prn_vigil_bot');",
    )
    .bind(room_id)
    .execute(&harness.pool)
    .await
    .unwrap();

    let (sp, _, ap) = send_json(
        &harness.app,
        Method::POST,
        &preview_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Ask @dup for numbers.",
            "addressing": { "mode": "default_policy" }
        })),
    )
    .await;
    assert_eq!(sp, StatusCode::OK);
    assert_eq!(ap["ambiguous_mentions"], json!(["@dup"]));
    assert_eq!(ap["responders"].as_array().unwrap().len(), 0);

    let (s, h, b) = send_json(
        &harness.app,
        Method::POST,
        &messages_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Ask @dup for numbers.",
            "addressing": { "mode": "default_policy" },
            "expected_roster_revision": 0,
            "expected_policy_revision": 0,
            "idempotency_key": "idem_conflict_ambig_1"
        })),
    )
    .await;
    assert_room_conflict(s, &h, &b, "stale_roster_revision");

    // 5. Conflicting idempotency key -> 409 conflicting_idempotency_key.
    let (sc, _, _) = send_json(
        &harness.app,
        Method::POST,
        &messages_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Original message.",
            "addressing": { "mode": "default_policy" },
            "expected_roster_revision": 0,
            "expected_policy_revision": 0,
            "idempotency_key": "idem_conflict_key_01"
        })),
    )
    .await;
    assert_eq!(sc, StatusCode::CREATED);

    let (s, h, b) = send_json(
        &harness.app,
        Method::POST,
        &messages_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Mutated payload reusing key.",
            "addressing": { "mode": "default_policy" },
            "expected_roster_revision": 0,
            "expected_policy_revision": 0,
            "idempotency_key": "idem_conflict_key_01"
        })),
    )
    .await;
    assert_room_conflict(s, &h, &b, "conflicting_idempotency_key");

    // 6. Archived room -> 409 room_read_only on preview & create.
    let (sd, _, detail) = send_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}"),
        &harness.owner_cookie,
        None,
    )
    .await;
    assert_eq!(sd, StatusCode::OK);
    let (sa, _, _) = send_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/archive"),
        &harness.owner_cookie,
        Some(json!({
            "expected_revision": detail["room"]["revision"],
            "idempotency_key": "idem_http_archive_01"
        })),
    )
    .await;
    assert_eq!(sa, StatusCode::OK);

    let (s, h, b) = send_json(
        &harness.app,
        Method::POST,
        &preview_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Preview archived.",
            "addressing": { "mode": "default_policy" }
        })),
    )
    .await;
    assert_room_conflict(s, &h, &b, "room_read_only");

    let (s, h, b) = send_json(
        &harness.app,
        Method::POST,
        &messages_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Post archived.",
            "addressing": { "mode": "default_policy" },
            "expected_roster_revision": 0,
            "expected_policy_revision": 0,
            "idempotency_key": "idem_archived_post_1"
        })),
    )
    .await;
    assert_room_conflict(s, &h, &b, "room_read_only");

    // 7. Expired temporary room -> 409 room_expired on preview & create, 403 on GET list.
    let temp = create_room_http(
        &harness,
        "Temp Room",
        vec!["prn_quill_bot"],
        "temporary",
        "idem_http_temp_01",
    )
    .await;
    let temp_id = temp["room"]["room_id"].as_str().unwrap();
    // Advance clock past 24h TTL.
    harness.clock_epoch.fetch_add(25 * 3600, Ordering::SeqCst);

    let (s, h, b) = send_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{temp_id}/messages/preview"),
        &harness.owner_cookie,
        Some(json!({
            "body": "Preview expired.",
            "addressing": { "mode": "default_policy" }
        })),
    )
    .await;
    assert_room_conflict(s, &h, &b, "room_expired");

    let (s, h, b) = send_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{temp_id}/messages"),
        &harness.owner_cookie,
        Some(json!({
            "body": "Post expired.",
            "addressing": { "mode": "default_policy" },
            "expected_roster_revision": 0,
            "expected_policy_revision": 0,
            "idempotency_key": "idem_expired_post_1"
        })),
    )
    .await;
    assert_room_conflict(s, &h, &b, "room_expired");

    let (sg, hg, _) = send_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/rooms/{temp_id}/messages"),
        &harness.owner_cookie,
        None,
    )
    .await;
    assert_eq!(sg, StatusCode::FORBIDDEN);
    assert_no_store_headers(&hg);
}

#[tokio::test]
async fn one_level_threading_history_boundary_pagination_and_role_enforcement() {
    let harness = boot_harness("threading_http", "2026-01-15T12:20:00Z").await;
    let room = create_room_http(
        &harness,
        "Thread HTTP Room",
        vec!["prn_quill_bot"],
        "persistent",
        "idem_http_thread_room",
    )
    .await;
    let room_id = room["room"]["room_id"].as_str().unwrap();
    let messages_uri = format!("/api/v1/rooms/{room_id}/messages");
    let preview_uri = format!("/api/v1/rooms/{room_id}/messages/preview");

    // 1. Owner posts root message M1.
    let (s1, _, m1) = send_json(
        &harness.app,
        Method::POST,
        &messages_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Pre-join root question: private earnings model.",
            "addressing": { "mode": "default_policy" },
            "expected_roster_revision": 0,
            "expected_policy_revision": 0,
            "idempotency_key": "idem_http_thr_m1"
        })),
    )
    .await;
    assert_eq!(s1, StatusCode::CREATED);
    let m1_id = m1["contribution"]["contribution_id"].as_str().unwrap();

    // 2. Invite peer member (future_only) and viewer (future_only) via HTTP.
    for (invitee, role, key_prefix) in [
        ("prn_member_human", "member", "peer"),
        ("prn_viewer_human", "viewer", "view"),
    ] {
        let (si, _, inv) = send_json(
            &harness.app,
            Method::POST,
            &format!("/api/v1/rooms/{room_id}/invitations"),
            &harness.owner_cookie,
            Some(json!({
                "invitee_principal_id": invitee,
                "invitee_kind": "human",
                "room_role": role,
                "history_mode": "future_only",
                "idempotency_key": format!("idem_http_{key_prefix}_inv")
            })),
        )
        .await;
        assert_eq!(si, StatusCode::CREATED, "invite failed: {inv}");
        let inv_id = inv["invitation_id"].as_str().unwrap();
        let inv_code = inv["invitation_code"].as_str().unwrap();
        let cookie = if role == "member" {
            &harness.member_cookie
        } else {
            &harness.viewer_cookie
        };
        let (sa, _, acc) = send_json(
            &harness.app,
            Method::POST,
            &format!("/api/v1/invitations/{inv_id}/accept"),
            cookie,
            Some(json!({
                "confirm_role_and_boundary": true,
                "invitation_code": inv_code,
                "idempotency_key": format!("idem_http_{key_prefix}_acc")
            })),
        )
        .await;
        assert_eq!(sa, StatusCode::OK, "accept failed: {acc}");
    }

    // 3. Persist bot dispatch D2 replying to M1 (post-join).
    let d2 = harness
        .messages_store
        .persist_bot_message(PersistBotMessageCommand {
            room_id: RoomId::parse(room_id).unwrap(),
            bot_principal_id: PrincipalId::parse("prn_quill_bot").unwrap(),
            kind: BotContributionKind::Dispatch,
            title: "Post-join Dispatch".to_owned(),
            summary: "Earnings takeaway.".to_owned(),
            body: "Gross margin expanded 120bps YoY.".to_owned(),
            stance: Some(ContributionStance::Supports),
            dissent: false,
            evidence_ids: vec!["evd_10q_margin".to_owned()],
            linked_contribution_ids: vec![ContributionId::parse(m1_id).unwrap()],
            latency_ms: Some(1200),
            latency_display: Some("1s".to_owned()),
            query: None,
            parent_contribution_id: Some(ContributionId::parse(m1_id).unwrap()),
            turn_id: None,
            bot_run_id: None,
            handoff_id: None,
            now: "2026-01-15T12:21:00Z".to_owned(),
        })
        .await
        .expect("persist D2");

    // 4. Peer member previews reply to pre-boundary M1 -> restricted_by_history_boundary = true, no author/excerpt.
    let (sp, _, r_prev) = send_json(
        &harness.app,
        Method::POST,
        &preview_uri,
        &harness.member_cookie,
        Some(json!({
            "body": "Peer reply.",
            "parent_contribution_id": m1_id,
            "addressing": { "mode": "default_policy" }
        })),
    )
    .await;
    assert_eq!(sp, StatusCode::OK);
    let ps = &r_prev["parent_summary"];
    assert_eq!(ps["restricted_by_history_boundary"], true);
    assert!(ps.get("author").is_none());
    assert!(ps["excerpt"].is_null());

    // 5. Peer member replies to reply D2 -> stays under original root M1, immediate parent D2.
    let roster_rev = r_prev["roster_revision"].as_u64().unwrap();
    let policy_rev = r_prev["policy_revision"].as_u64().unwrap();
    let (s3, _, m3) = send_json(
        &harness.app,
        Method::POST,
        &messages_uri,
        &harness.member_cookie,
        Some(json!({
            "body": "Follow-up under the same root thread.",
            "parent_contribution_id": d2.contribution_id,
            "addressing": { "mode": "default_policy" },
            "expected_roster_revision": roster_rev,
            "expected_policy_revision": policy_rev,
            "idempotency_key": "idem_http_thr_m3"
        })),
    )
    .await;
    assert_eq!(s3, StatusCode::CREATED, "reply to reply failed: {m3}");
    assert_eq!(m3["contribution"]["root_contribution_id"], m1_id);
    assert_eq!(
        m3["contribution"]["parent_contribution_id"],
        d2.contribution_id
    );

    // 6. Peer member lists messages with pagination (limit=1): sees D2 and M3 only (never M1!), M1 stripped from D2.linked_contribution_ids.
    let (sl1, hl1, page1) = send_json(
        &harness.app,
        Method::GET,
        &format!("{messages_uri}?root_contribution_id={m1_id}&limit=1"),
        &harness.member_cookie,
        None,
    )
    .await;
    assert_eq!(sl1, StatusCode::OK);
    assert_no_store_headers(&hl1);
    assert_eq!(page1["total_visible"], 2);
    assert_eq!(page1["items"].as_array().unwrap().len(), 1);
    assert_eq!(page1["items"][0]["contribution_id"], d2.contribution_id);
    assert!(page1["items"][0].get("linked_contribution_ids").is_none());
    let cursor = page1["next_cursor"].as_str().expect("next_cursor present");

    let (sl2, _, page2) = send_json(
        &harness.app,
        Method::GET,
        &format!("{messages_uri}?root_contribution_id={m1_id}&limit=1&cursor={cursor}"),
        &harness.member_cookie,
        None,
    )
    .await;
    assert_eq!(sl2, StatusCode::OK);
    assert_eq!(page2["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        page2["items"][0]["contribution_id"],
        m3["contribution"]["contribution_id"]
    );
    assert!(page2["next_cursor"].is_null());

    // 7. Viewer rejected with 403 on preview & create, allowed 200 on list; outsider rejected 403 on all.
    let (sv1, hv1, _) = send_json(
        &harness.app,
        Method::POST,
        &preview_uri,
        &harness.viewer_cookie,
        Some(json!({
            "body": "Viewer write.",
            "addressing": { "mode": "default_policy" }
        })),
    )
    .await;
    assert_eq!(sv1, StatusCode::FORBIDDEN);
    assert_no_store_headers(&hv1);

    let (sv2, _, _) = send_json(
        &harness.app,
        Method::POST,
        &messages_uri,
        &harness.viewer_cookie,
        Some(json!({
            "body": "Viewer write.",
            "addressing": { "mode": "default_policy" },
            "expected_roster_revision": roster_rev,
            "expected_policy_revision": policy_rev,
            "idempotency_key": "idem_http_viewer_deny"
        })),
    )
    .await;
    assert_eq!(sv2, StatusCode::FORBIDDEN);

    let (sv3, _, vlist) = send_json(
        &harness.app,
        Method::GET,
        &messages_uri,
        &harness.viewer_cookie,
        None,
    )
    .await;
    assert_eq!(sv3, StatusCode::OK);
    assert_eq!(vlist["total_visible"], 2);

    for (method, uri, body) in [
        (
            Method::POST,
            preview_uri.as_str(),
            Some(json!({"body":"Outsider.","addressing":{"mode":"default_policy"}})),
        ),
        (
            Method::POST,
            messages_uri.as_str(),
            Some(json!({
                "body":"Outsider.",
                "addressing":{"mode":"default_policy"},
                "expected_roster_revision":0,
                "expected_policy_revision":0,
                "idempotency_key":"idem_http_outsider_1"
            })),
        ),
        (Method::GET, messages_uri.as_str(), None),
    ] {
        let (so, _, _) = send_json(&harness.app, method, uri, &harness.outsider_cookie, body).await;
        assert_eq!(so, StatusCode::FORBIDDEN);
    }

    // 8. Bot principal cannot initiate human turns (403 on preview & create) but can read permitted history (200 on GET).
    let (sb1, _, _) = send_json(
        &harness.app,
        Method::POST,
        &preview_uri,
        &harness.bot_cookie,
        Some(json!({"body":"Bot attempt.","addressing":{"mode":"default_policy"}})),
    )
    .await;
    assert_eq!(sb1, StatusCode::FORBIDDEN);
    let (sb2, _, _) = send_json(
        &harness.app,
        Method::POST,
        &messages_uri,
        &harness.bot_cookie,
        Some(json!({
            "body":"Bot attempt.",
            "addressing":{"mode":"default_policy"},
            "expected_roster_revision":roster_rev,
            "expected_policy_revision":policy_rev,
            "idempotency_key":"idem_http_bot_denied"
        })),
    )
    .await;
    assert_eq!(sb2, StatusCode::FORBIDDEN);
    let (sb3, _, blist) = send_json(
        &harness.app,
        Method::GET,
        &messages_uri,
        &harness.bot_cookie,
        None,
    )
    .await;
    assert_eq!(sb3, StatusCode::OK);
    assert_eq!(blist["total_visible"], 3);
}

#[tokio::test]
async fn security_auth_loopback_duplicate_json_keys_and_strict_400_validation() {
    let harness = boot_harness("security", "2026-01-15T12:30:00Z").await;
    let room = create_room_http(
        &harness,
        "Security Room",
        vec!["prn_quill_bot"],
        "persistent",
        "idem_http_sec_room",
    )
    .await;
    let room_id = room["room"]["room_id"].as_str().unwrap();
    let messages_uri = format!("/api/v1/rooms/{room_id}/messages");
    let preview_uri = format!("/api/v1/rooms/{room_id}/messages/preview");

    // 1. Missing cookie -> 401 UnauthorizedProblem.
    let (s, h, b) = send_raw(
        &harness.app,
        Method::POST,
        &preview_uri,
        None,
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        None,
        Some(r#"{"body":"Hi","addressing":{"mode":"default_policy"}}"#.to_owned()),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_no_store_headers(&h);
    assert_eq!(b["code"], "unauthorized");

    // 2. Spoofed principal header -> 403 Forbidden.
    let (s, h, b) = send_raw(
        &harness.app,
        Method::GET,
        &messages_uri,
        Some(&harness.owner_cookie),
        LOOPBACK_HOST,
        None,
        None,
        Some(("x-principal-id", "prn_other_human")),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_no_store_headers(&h);
    assert_eq!(b["code"], "forbidden");

    // 3. Non-loopback Host -> 403 forbidden_host.
    let (s, h, b) = send_raw(
        &harness.app,
        Method::GET,
        &messages_uri,
        Some(&harness.owner_cookie),
        "attacker.example.test:7313",
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_no_store_headers(&h);
    assert_eq!(b["code"], "forbidden_host");

    // 4. Cross-origin Origin on POST -> 403 forbidden_origin.
    let (s, h, b) = send_raw(
        &harness.app,
        Method::POST,
        &preview_uri,
        Some(&harness.owner_cookie),
        LOOPBACK_HOST,
        Some("http://attacker.example.test"),
        Some("application/json"),
        None,
        Some(r#"{"body":"Hi","addressing":{"mode":"default_policy"}}"#.to_owned()),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_no_store_headers(&h);
    assert_eq!(b["code"], "forbidden_origin");

    // 5. Duplicate JSON keys (top-level and nested) -> HTTP 400 (NEVER 422!).
    for dup_payload in [
        r#"{"body":"first","body":"second","addressing":{"mode":"default_policy"}}"#,
        r#"{"body":"nested","addressing":{"mode":"default_policy","mode":"broadcast"}}"#,
    ] {
        let (s, h, b) = send_raw(
            &harness.app,
            Method::POST,
            &preview_uri,
            Some(&harness.owner_cookie),
            LOOPBACK_HOST,
            Some(LOOPBACK_ORIGIN),
            Some("application/json"),
            None,
            Some(dup_payload.to_owned()),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "expected 400, got {s}: {b}");
        assert_no_store_headers(&h);
        assert_eq!(b["code"], "validation_error");
        assert_eq!(b["errors"][0]["code"], "duplicate_key");
    }

    // 6. Unknown field, null non-nullable array, negative revision, bad query param -> HTTP 400 (never 422).
    for bad_payload in [
        r#"{"body":"hi","extra":1,"addressing":{"mode":"default_policy"}}"#,
        r#"{"body":"hi","addressing":{"mode":"default_policy","selected_principal_ids":null}}"#,
        r#"{"body":"hi","addressing":{"mode":"default_policy","selected_principal_ids":["prn_quill_bot","prn_quill_bot"]}}"#,
    ] {
        let (s, _, b) = send_raw(
            &harness.app,
            Method::POST,
            &preview_uri,
            Some(&harness.owner_cookie),
            LOOPBACK_HOST,
            Some(LOOPBACK_ORIGIN),
            Some("application/json"),
            None,
            Some(bad_payload.to_owned()),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "expected 400: {b}");
        assert_eq!(b["code"], "validation_error");
    }

    let (s, _, b) = send_raw(
        &harness.app,
        Method::POST,
        &messages_uri,
        Some(&harness.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some("application/json"),
        None,
        Some(
            r#"{"body":"hi","addressing":{"mode":"default_policy"},"expected_roster_revision":-1,"expected_policy_revision":0,"idempotency_key":"idem_bad_neg_rev"}"#.to_owned(),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(b["code"], "validation_error");

    let (s, _, b) = send_json(
        &harness.app,
        Method::GET,
        &format!("{messages_uri}?limit=201"),
        &harness.owner_cookie,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(b["code"], "validation_error");

    let (s, _, b) = send_json(
        &harness.app,
        Method::GET,
        &format!("{messages_uri}?unknown=1"),
        &harness.owner_cookie,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(b["code"], "validation_error");

    // Missing Content-Type: application/json and unexpected query params on POST -> 400.
    let (s, _, b) = send_raw(
        &harness.app,
        Method::POST,
        &preview_uri,
        Some(&harness.owner_cookie),
        LOOPBACK_HOST,
        Some(LOOPBACK_ORIGIN),
        Some("text/plain"),
        None,
        Some(r#"{"body":"Hi","addressing":{"mode":"default_policy"}}"#.to_owned()),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(b["code"], "validation_error");

    let (s, _, b) = send_json(
        &harness.app,
        Method::POST,
        &format!("{messages_uri}?unexpected=1"),
        &harness.owner_cookie,
        Some(json!({
            "body": "Hi",
            "addressing": { "mode": "default_policy" },
            "expected_roster_revision": 0,
            "expected_policy_revision": 0,
            "idempotency_key": "idem_bad_query_post"
        })),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(b["code"], "validation_error");

    // Nonexistent parent returns 404 not_found.
    let (s, _, b) = send_json(
        &harness.app,
        Method::POST,
        &preview_uri,
        &harness.owner_cookie,
        Some(json!({
            "body": "Replying to missing parent.",
            "parent_contribution_id": "ctb_missing_0001",
            "addressing": { "mode": "default_policy" }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(b["code"], "not_found");
}
