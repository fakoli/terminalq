//! Authenticated HTTP contract TDD suite for server-side `@mention` / `@desk`
//! addressing preview (`unknown_mentions`, `convened_via_desk`,
//! `display_filter_ignored`), `CollapsedThreadSummary` (`default_collapsed: true`,
//! parallel `wall_time_ms`), `ActionMode` on starters, `summary_pill` on pins,
//! and row-aligned `RebriefComparisonSummary` on mandate updates
//! (`terminalq-09-runtime-live-wiring:T906`, `R006`, `D-C1`, `D-C2`).

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use terminalq_api::auth::{AuthState, SessionPrincipal};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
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
use terminalq_api::rooms_state::{
    RoomsStateRouterState, router_with_state as rooms_state_router_with_state,
};
use terminalq_api::rooms_turns::{RoomsTurnsState, router_with_state as turns_router_with_state};
use terminalq_api::routes;
use terminalq_api::server::{initialize_services, router_with_auth_and_services};
use terminalq_domain::room::RoomId;
use terminalq_store::membership::MembershipStore;
use terminalq_store::messages::{BotContributionKind, ContributionStance, MessageStore};
use terminalq_store::room_lifecycle::RoomLifecycleStore;
use terminalq_store::search_pins::{SearchPinsStore, format_pin_summary_pill};
use terminalq_store::startup::{self, SEED_ROOM_ID};
use terminalq_store::turns::{
    CompleteRunAndPublishCommand, SettleTurnCommand, StartRunCommand, TurnStore,
};
use terminalq_store::user_room_state::UserRoomStateStore;
use tower::ServiceExt;

const SECRET_OWNER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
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

struct RoomsTestHarness {
    app: Router,
    pool: SqlitePool,
    turn_store: TurnStore,
    owner_cookie: String,
    root: PathBuf,
}

impl Drop for RoomsTestHarness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn boot_rooms_harness(label: &str, initial_iso: &str) -> RoomsTestHarness {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-chat-threads-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create test root");
    let db_path = root.join("store.sqlite3");
    let pool: SqlitePool = startup::open_local(&db_path, false)
        .await
        .expect("open migrated sqlite store");

    sqlx::raw_sql(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner_human', 'human', 'Demo Owner', '2026-01-10T09:00:00Z'),
             ('prn_vigil_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z'),
             ('prn_mara_bot', 'bot', 'MARA', '2026-01-10T09:00:00Z'),
             ('prn_quill_bot', 'bot', 'QUILL', '2026-01-10T09:00:00Z');",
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
    let owner_cookie = bootstrap_cookie(owner_auth.clone(), SECRET_OWNER).await;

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
        .with_clock(move || {
            DateTime::<Utc>::from_timestamp(clock_b.load(Ordering::SeqCst), 0).expect("valid ts")
        });

    let clock_c = Arc::clone(&clock_epoch);
    let messages_state = RoomsMessagesState::new(
        owner_auth.clone(),
        MessageStore::new(pool.clone()),
    )
    .with_clock(move || {
        DateTime::<Utc>::from_timestamp(clock_c.load(Ordering::SeqCst), 0).expect("valid ts")
    });

    let clock_d = Arc::clone(&clock_epoch);
    let turn_store = TurnStore::new(pool.clone());
    let turns_state =
        RoomsTurnsState::new(owner_auth.clone(), pool.clone()).with_clock(move || {
            DateTime::<Utc>::from_timestamp(clock_d.load(Ordering::SeqCst), 0).expect("valid ts")
        });

    let clock_e = Arc::clone(&clock_epoch);
    let pins_state =
        RoomsSearchPinsState::new(owner_auth.clone(), SearchPinsStore::new(pool.clone()))
            .with_clock(move || {
                DateTime::<Utc>::from_timestamp(clock_e.load(Ordering::SeqCst), 0)
                    .expect("valid ts")
            });

    let clock_f = Arc::clone(&clock_epoch);
    let rooms_state = RoomsStateRouterState::new(owner_auth, UserRoomStateStore::new(pool.clone()))
        .with_clock(move || {
            DateTime::<Utc>::from_timestamp(clock_f.load(Ordering::SeqCst), 0).expect("valid ts")
        });

    let app = lifecycle_router_with_state(lifecycle_state)
        .merge(membership_router_with_state(membership_state))
        .merge(messages_router_with_state(messages_state))
        .merge(turns_router_with_state(turns_state))
        .merge(search_pins_router_with_state(pins_state))
        .merge(rooms_state_router_with_state(rooms_state));

    RoomsTestHarness {
        app,
        pool,
        turn_store,
        owner_cookie,
        root,
    }
}

struct NightWireApp {
    app: Router,
    cookie: String,
    root: PathBuf,
}

impl Drop for NightWireApp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn boot_night_wire_app(label: &str) -> NightWireApp {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-chat-threads-nw-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let config = AppConfig::new(&root, Mode::Synthetic);
    std::fs::create_dir_all(&config.synthetic_root).expect("create synthetic root");
    std::fs::create_dir_all(&config.live_root).expect("create live root");
    let services = initialize_services(&config)
        .await
        .expect("initialize services")
        .start_dispatcher();
    let auth = AuthState::from_bootstrap_secret(SECRET_OWNER, Mode::Synthetic);
    let app = router_with_auth_and_services(config, LiveDependencies::default(), auth, services);
    let cookie = bootstrap_cookie_from_router(&app, SECRET_OWNER).await;
    NightWireApp { app, cookie, root }
}

async fn bootstrap_cookie(auth: AuthState, secret: &str) -> String {
    let app = routes::router(auth);
    bootstrap_cookie_from_router(&app, secret).await
}

async fn bootstrap_cookie_from_router(app: &Router, secret: &str) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, LOOPBACK_HOST)
                .header(ORIGIN, LOOPBACK_ORIGIN)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "secret": secret }).to_string()))
                .expect("bootstrap req"),
        )
        .await
        .expect("bootstrap response");
    assert_eq!(response.status(), StatusCode::OK);
    response
        .headers()
        .get(SET_COOKIE)
        .expect("set-cookie header")
        .to_str()
        .expect("ascii cookie")
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned()
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: &str,
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(HOST, LOOPBACK_HOST)
        .header(COOKIE, cookie);
    if method != Method::GET {
        builder = builder.header(ORIGIN, LOOPBACK_ORIGIN);
    }
    let payload = match body {
        Some(val) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            val.to_string()
        }
        None => String::new(),
    };
    let res = app
        .clone()
        .oneshot(builder.body(Body::from(payload)).expect("request"))
        .await
        .expect("response");
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = to_bytes(res.into_body(), 1024 * 1024)
        .await
        .expect("response bytes");
    let json_val: Value = serde_json::from_slice(&bytes).expect("valid JSON response");
    (status, headers, json_val)
}

async fn create_room_with_three_bots(h: &RoomsTestHarness, title: &str) -> (String, u64, u64) {
    let (status, _, created) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/rooms",
        &h.owner_cookie,
        Some(json!({
            "title": title,
            "profile": "general",
            "room_kind": "persistent",
            "purpose": "T906 contract verification",
            "initial_bot_principal_ids": ["prn_vigil_bot", "prn_mara_bot", "prn_quill_bot"],
            "idempotency_key": format!("t906-create-room-{}", TEST_COUNTER.fetch_add(1, Ordering::Relaxed))
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create room failed: {created}");
    let room_id = created["room"]["room_id"]
        .as_str()
        .expect("room_id")
        .to_owned();

    sqlx::query(
        "UPDATE room_member_details SET handle = '@vigil' WHERE room_id = ? AND principal_id = 'prn_vigil_bot';
         UPDATE room_member_details SET handle = '@mara' WHERE room_id = ? AND principal_id = 'prn_mara_bot';
         UPDATE room_member_details SET handle = '@quill' WHERE room_id = ? AND principal_id = 'prn_quill_bot';",
    )
    .bind(&room_id)
    .bind(&room_id)
    .bind(&room_id)
    .execute(&h.pool)
    .await
    .expect("assign bot handles");

    let roster_rev = created["policy"]["roster_revision"].as_u64().unwrap_or(0);
    let policy_rev = created["policy"]["policy_revision"].as_u64().unwrap_or(0);

    (room_id, roster_rev, policy_rev)
}

#[tokio::test]
async fn preview_returns_unknown_mentions_direct_bot_only_and_ignores_emails_and_display_filter() {
    let h = boot_rooms_harness("preview-mentions", "2026-12-22T22:41:00Z").await;
    let (room_id, roster_rev, policy_rev) =
        create_room_with_three_bots(&h, "Mention Preview Desk").await;

    // 1. Preview `@VIGIL @macro_typo` with an email address and an active display filter.
    let (status, headers, preview) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages/preview"),
        &h.owner_cookie,
        Some(json!({
            "body": "Contact ops@example.test or alerts+desk@example.test; @VIGIL @macro_typo check AAPL concentration.",
            "addressing": {
                "mode": "explicit_selection",
                "mention_handles": ["@VIGIL", "@macro_typo"]
            },
            "active_display_filter_principal_ids": ["prn_mara_bot"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "preview failed: {preview}");
    assert_eq!(
        headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(preview["display_filter_ignored"], json!(true));
    assert_eq!(preview["convened_via_desk"], json!(false));
    assert_eq!(preview["unknown_mentions"], json!(["@macro_typo"]));
    assert_eq!(preview["ambiguous_mentions"], json!([]));
    assert_eq!(preview["estimated_bot_runs"], json!(1));
    let responders = preview["responders"].as_array().expect("responders array");
    assert_eq!(responders.len(), 1);
    assert_eq!(responders[0]["principal_id"], "prn_vigil_bot");
    assert_eq!(responders[0]["display_name"], "VIGIL");
    assert_eq!(responders[0]["reason"], "mention");

    // 2. Sending `@VIGIL @macro_typo` succeeds, ignores `@macro_typo`, and targets ONLY VIGIL
    // (1-on-1 reply in main chat without convening the entire desk).
    let (create_status, _, created) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        &h.owner_cookie,
        Some(json!({
            "body": "Contact ops@example.test; @VIGIL @macro_typo check AAPL concentration.",
            "addressing": {
                "mode": "default_policy"
            },
            "expected_roster_revision": roster_rev,
            "expected_policy_revision": policy_rev,
            "idempotency_key": "msg-direct-vigil-0001"
        })),
    )
    .await;
    assert_eq!(
        create_status,
        StatusCode::CREATED,
        "direct @VIGIL create failed: {created}"
    );
    assert_eq!(
        created["contribution"]["addressed_principal_ids"],
        json!(["prn_vigil_bot"])
    );
    assert_eq!(
        created["turn"]["planned_bot_principal_ids"],
        json!(["prn_vigil_bot"])
    );
    assert!(
        created["turn"].get("thread_summary").is_none(),
        "1-on-1 direct @VIGIL turn must not collapse into a multi-specialist desk thread: {created}"
    );

    // 3. Plain message containing only an email address produces zero unknown mentions.
    let (email_status, _, email_preview) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages/preview"),
        &h.owner_cookie,
        Some(json!({
            "body": "Forward the statement to ops@example.test before market close.",
            "addressing": {
                "mode": "default_policy"
            }
        })),
    )
    .await;
    assert_eq!(email_status, StatusCode::OK);
    assert_eq!(email_preview["unknown_mentions"], json!([]));
    assert_eq!(email_preview["display_filter_ignored"], json!(true));
    assert_eq!(email_preview["responders"], json!([]));

    // 4. Body-only mentions deduplicate case-insensitively (`uniqueItems: true`) and invalid
    //    `addressing.desk_convened` type returns strict HTTP 400 ValidationProblem (never 422).
    let (dedup_status, _, dedup_preview) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages/preview"),
        &h.owner_cookie,
        Some(json!({
            "body": "@VIGIL please check @macro_typo and @MACRO_TYPO for ops@example.test",
            "addressing": {
                "mode": "default_policy"
            }
        })),
    )
    .await;
    assert_eq!(dedup_status, StatusCode::OK);
    assert_eq!(dedup_preview["unknown_mentions"], json!(["@macro_typo"]));
    assert_eq!(
        dedup_preview["responders"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        dedup_preview["responders"][0]["principal_id"],
        "prn_vigil_bot"
    );
    assert_eq!(dedup_preview["display_filter_ignored"], json!(true));

    let (bad_type_status, _, bad_type_body) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages/preview"),
        &h.owner_cookie,
        Some(json!({
            "body": "@desk check",
            "addressing": {
                "mode": "default_policy",
                "desk_convened": "yes"
            }
        })),
    )
    .await;
    assert_eq!(bad_type_status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_type_body["code"], "validation_error");
    assert_eq!(
        bad_type_body["errors"][0]["field"],
        json!("addressing.desk_convened")
    );
}

#[tokio::test]
async fn parallel_wall_time_fallback_uses_max_run_elapsed_ms_and_starter_modes_match_room_scope() {
    use terminalq_finance::{StarterActionMode, night_wire_starters_for_room};

    // Personal rooms submit starters directly; shared multi-human rooms populate draft first.
    let personal_starters = night_wire_starters_for_room(false);
    assert!(
        personal_starters
            .iter()
            .all(|s| s.action_mode == StarterActionMode::Submit)
    );
    let shared_starters = night_wire_starters_for_room(true);
    assert!(
        shared_starters
            .iter()
            .all(|s| s.action_mode == StarterActionMode::PopulateDraft)
    );

    // When all run timestamps coincide at the same second, parallel wall_time_ms falls back to
    // max(run.elapsed_ms) (2200ms) rather than naive sum (4500ms).
    let h = boot_rooms_harness("parallel-elapsed-fallback", "2026-12-22T22:41:00Z").await;
    let (room_id, roster_rev, policy_rev) =
        create_room_with_three_bots(&h, "Same-Second Parallel Room").await;

    let (create_status, _, created) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        &h.owner_cookie,
        Some(json!({
            "body": "@desk Fast parallel specialist check",
            "addressing": {
                "mode": "default_policy",
                "desk_convened": true
            },
            "expected_roster_revision": roster_rev,
            "expected_policy_revision": policy_rev,
            "idempotency_key": "msg-fast-parallel-0001"
        })),
    )
    .await;
    assert_eq!(create_status, StatusCode::CREATED);
    let turn_id = created["turn"]["turn_id"].as_str().unwrap().to_owned();
    let parsed_room = RoomId::parse(&room_id).unwrap();
    let runs = created["turn"]["runs"].as_array().unwrap();

    for (bot_pid, elapsed_ms, dissent) in [
        ("prn_mara_bot", 1_400_u64, false),
        ("prn_vigil_bot", 2_200_u64, true),
        ("prn_quill_bot", 900_u64, false),
    ] {
        let run_id = runs
            .iter()
            .find(|r| r["bot_principal_id"] == bot_pid)
            .unwrap()["run_id"]
            .as_str()
            .unwrap()
            .to_owned();
        h.turn_store
            .start_run(StartRunCommand {
                room_id: parsed_room.clone(),
                run_id: run_id.clone(),
                expected_execution_generation: Some(1),
                disclosure: None,
                now: "2026-12-22T22:41:00Z".to_owned(),
            })
            .await
            .unwrap();
        h.turn_store
            .complete_run_and_publish(CompleteRunAndPublishCommand {
                room_id: parsed_room.clone(),
                run_id,
                expected_execution_generation: 1,
                kind: BotContributionKind::Dispatch,
                title: format!("{bot_pid} note"),
                summary: "Parallel check".to_owned(),
                body: "Parallel check".to_owned(),
                stance: Some(ContributionStance::Neutral),
                dissent,
                evidence_ids: Vec::new(),
                linked_contribution_ids: Vec::new(),
                latency_ms: Some(elapsed_ms),
                latency_display: None,
                query: None,
                tool_calls_used: 1,
                tokens_used: 100,
                elapsed_ms,
                requires_private_disclosure: false,
                disclosure: None,
                now: "2026-12-22T22:41:00Z".to_owned(),
            })
            .await
            .unwrap();
    }
    h.turn_store
        .settle_turn(SettleTurnCommand {
            room_id: parsed_room,
            turn_id: turn_id.clone(),
            now: "2026-12-22T22:41:00Z".to_owned(),
        })
        .await
        .unwrap();

    let (st, _, turn_json) = send_json(
        &h.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/turns/{turn_id}"),
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(turn_json["wall_time_ms"], json!(2_200));
    assert_eq!(turn_json["convened_display"], json!("Convened in 2.2s"));
    assert_eq!(turn_json["thread_summary"]["wall_time_ms"], json!(2_200));
    assert_eq!(turn_json["thread_summary"]["dissent_count"], json!(1));
    assert_eq!(
        turn_json["thread_summary"]["default_collapsed"],
        json!(true)
    );
}

#[tokio::test]
async fn desk_addressing_emits_collapsed_thread_summary_with_parallel_wall_time_ms() {
    let h = boot_rooms_harness("desk-thread-summary", "2026-12-22T22:41:00Z").await;
    let (room_id, roster_rev, policy_rev) =
        create_room_with_three_bots(&h, "Parallel Desk Room").await;

    // 1. Preview `@desk` addressing.
    let (prev_status, _, preview) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages/preview"),
        &h.owner_cookie,
        Some(json!({
            "body": "@desk Should I add to AAPL ahead of Thursday's earnings?",
            "addressing": {
                "mode": "default_policy",
                "desk_convened": true
            }
        })),
    )
    .await;
    assert_eq!(
        prev_status,
        StatusCode::OK,
        "desk preview failed: {preview}"
    );
    assert_eq!(preview["convened_via_desk"], json!(true));
    assert_eq!(preview["unknown_mentions"], json!([]));
    assert_eq!(preview["display_filter_ignored"], json!(true));
    assert_eq!(preview["estimated_bot_runs"], json!(3));

    // 2. Create the `@desk` turn.
    let (create_status, _, created) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        &h.owner_cookie,
        Some(json!({
            "body": "@desk Should I add to AAPL ahead of Thursday's earnings?",
            "addressing": {
                "mode": "default_policy",
                "desk_convened": true
            },
            "expected_roster_revision": roster_rev,
            "expected_policy_revision": policy_rev,
            "idempotency_key": "msg-desk-convene-0001"
        })),
    )
    .await;
    assert_eq!(
        create_status,
        StatusCode::CREATED,
        "desk create failed: {created}"
    );
    let turn_id = created["turn"]["turn_id"]
        .as_str()
        .expect("turn_id")
        .to_owned();
    let trigger_id = created["contribution"]["contribution_id"]
        .as_str()
        .expect("trigger contribution_id")
        .to_owned();
    assert_eq!(
        created["turn"]["thread_summary"]["default_collapsed"],
        json!(true)
    );
    assert_eq!(created["turn"]["thread_summary"]["turn_id"], json!(turn_id));
    assert_eq!(
        created["turn"]["thread_summary"]["trigger_contribution_id"],
        json!(trigger_id)
    );

    // 3. Execute all 3 bot runs in parallel with overlapping wall-clock intervals:
    //    MARA:  22:41:00Z -> 22:41:14Z (14_000 ms)
    //    VIGIL: 22:41:01Z -> 22:41:12Z (11_000 ms, dissent = challenges)
    //    QUILL: 22:41:00Z -> 22:41:22Z (22_000 ms)
    //    Naive sum = 47_000 ms; true parallel wall_time_ms = 22_000 ms!
    let parsed_room = RoomId::parse(&room_id).expect("room id");
    let runs = created["turn"]["runs"].as_array().expect("runs");
    assert_eq!(runs.len(), 3);

    let run_specs = [
        (
            "prn_mara_bot",
            "2026-12-22T22:41:00Z",
            "2026-12-22T22:41:14Z",
            14_000_u64,
            ContributionStance::Supports,
            false,
            "10Y at 4.02% supports multiple stability.",
        ),
        (
            "prn_vigil_bot",
            "2026-12-22T22:41:01Z",
            "2026-12-22T22:41:12Z",
            11_000_u64,
            ContributionStance::Challenges,
            true,
            "AAPL is 7.1 pts above the 15% single-name cap.",
        ),
        (
            "prn_quill_bot",
            "2026-12-22T22:41:00Z",
            "2026-12-22T22:41:22Z",
            22_000_u64,
            ContributionStance::Supports,
            false,
            "10-K page 14 flags single-source display component.",
        ),
    ];

    for (bot_pid, start_ts, end_ts, elapsed_ms, stance, dissent, body_text) in run_specs {
        let run = runs
            .iter()
            .find(|r| r["bot_principal_id"] == bot_pid)
            .expect("scheduled run for bot");
        let run_id = run["run_id"].as_str().expect("run_id").to_owned();

        h.turn_store
            .start_run(StartRunCommand {
                room_id: parsed_room.clone(),
                run_id: run_id.clone(),
                expected_execution_generation: Some(1),
                disclosure: None,
                now: start_ts.to_owned(),
            })
            .await
            .expect("start parallel run");

        h.turn_store
            .complete_run_and_publish(CompleteRunAndPublishCommand {
                room_id: parsed_room.clone(),
                run_id,
                expected_execution_generation: 1,
                kind: BotContributionKind::Dispatch,
                title: format!("{bot_pid} dispatch"),
                summary: body_text.to_owned(),
                body: body_text.to_owned(),
                stance: Some(stance),
                dissent,
                evidence_ids: Vec::new(),
                linked_contribution_ids: Vec::new(),
                latency_ms: Some(elapsed_ms),
                latency_display: Some(format!("{}s", elapsed_ms / 1000)),
                query: None,
                tool_calls_used: 1,
                tokens_used: 400,
                elapsed_ms,
                requires_private_disclosure: false,
                disclosure: None,
                now: end_ts.to_owned(),
            })
            .await
            .expect("complete parallel run");
    }

    h.turn_store
        .settle_turn(SettleTurnCommand {
            room_id: parsed_room.clone(),
            turn_id: turn_id.clone(),
            now: "2026-12-22T22:41:22Z".to_owned(),
        })
        .await
        .expect("settle turn");

    // 4. Fetch GET /api/v1/rooms/{room_id}/turns/{turn_id} and verify parallel wall_time_ms.
    let (turn_status, _, turn_json) = send_json(
        &h.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/turns/{turn_id}"),
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(turn_status, StatusCode::OK, "get turn failed: {turn_json}");
    assert_eq!(turn_json["status"], "complete");
    assert_eq!(
        turn_json["wall_time_ms"],
        json!(22_000),
        "wall_time_ms must reflect parallel wall clock (22s), never naive sum (47s)"
    );
    assert_eq!(turn_json["convened_display"], json!("Convened in 22s"));

    let summary = &turn_json["thread_summary"];
    assert_eq!(summary["turn_id"], json!(turn_id));
    assert_eq!(summary["trigger_contribution_id"], json!(trigger_id));
    assert_eq!(summary["default_collapsed"], json!(true));
    assert_eq!(summary["wall_time_ms"], json!(22_000));
    assert_eq!(summary["convened_display"], json!("Convened in 22s"));
    assert_eq!(summary["reply_count"], json!(3));
    assert_eq!(summary["handoff_count"], json!(0));
    assert_eq!(summary["dissent_count"], json!(1));
    assert_eq!(summary["summary_label"], json!("3 specialist replies"));
    assert_eq!(summary["status"], json!("complete"));

    let dispatch_ids = summary["dispatch_contribution_ids"]
        .as_array()
        .expect("dispatch_contribution_ids");
    assert_eq!(dispatch_ids.len(), 3);
    let unique_ids: BTreeSet<&str> = dispatch_ids.iter().filter_map(Value::as_str).collect();
    assert_eq!(unique_ids.len(), 3);

    let marks = summary["participant_marks"]
        .as_array()
        .expect("participant_marks");
    assert_eq!(marks.len(), 3);
    let vigil_mark = marks
        .iter()
        .find(|m| m["principal_id"] == "prn_vigil_bot")
        .expect("VIGIL mark");
    assert_eq!(vigil_mark["callsign"], "VIGIL");
    assert_eq!(vigil_mark["mark"], "V");
    assert_eq!(vigil_mark["dissent"], true);

    // 5. Verify GET /api/v1/rooms/{room_id}/messages marks dispatches as in_collapsed_thread.
    let (list_status, _, msg_list) = send_json(
        &h.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/messages"),
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(list_status, StatusCode::OK);
    let items = msg_list["items"].as_array().expect("items");
    assert_eq!(items.len(), 4);
    for item in items {
        if item["kind"] == "dispatch" {
            assert_eq!(item["in_collapsed_thread"], json!(true));
        } else {
            assert_eq!(item["in_collapsed_thread"], json!(false));
        }
    }

    // 6. Verify room pins emit server-authored `summary_pill`.
    let (pin_status, _, pin_res) = send_json(
        &h.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/pins"),
        &h.owner_cookie,
        Some(json!({
            "scope": "room",
            "target_kind": "contribution",
            "target_id": trigger_id,
            "label": "Trim 40 AAPL (v1)",
            "idempotency_key": "pin-summary-pill-0001"
        })),
    )
    .await;
    assert_eq!(
        pin_status,
        StatusCode::CREATED,
        "pin create failed: {pin_res}"
    );
    assert_eq!(pin_res["summary_pill"], json!("PINNED · Trim 40 AAPL (v1)"));

    let (pins_list_status, _, pins_list) = send_json(
        &h.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/pins"),
        &h.owner_cookie,
        None,
    )
    .await;
    assert_eq!(pins_list_status, StatusCode::OK);
    assert_eq!(
        pins_list["room_pins"][0]["summary_pill"],
        json!("PINNED · Trim 40 AAPL (v1)")
    );
}

#[tokio::test]
async fn night_wire_snapshot_emits_action_mode_summary_pill_thread_summary_and_rebrief_comparison()
{
    let nw = boot_night_wire_app("snapshot-and-rebrief").await;

    // 1. File AAPL earnings starter (`v1`, Balanced 15% cap).
    let (sub_status, _, sub_res) = send_json(
        &nw.app,
        Method::POST,
        &format!("/api/v1/rooms/{SEED_ROOM_ID}/submissions"),
        &nw.cookie,
        Some(json!({
            "prompt": "How exposed am I to AAPL into the earnings print?",
            "idempotency_key": "t906-seed-aapl:0001",
            "starter_id": "str_aapl_earnings"
        })),
    )
    .await;
    assert_eq!(
        sub_status,
        StatusCode::OK,
        "starter submit failed: {sub_res}"
    );
    let rev_v1 = sub_res["revision"].as_u64().expect("v1 revision");

    // 2. Inspect Night Wire v1 snapshot: ActionMode on starters, summary_pill on pins,
    //    and CollapsedThreadSummary with parallel wall_time_ms.
    let (snap1_status, _, snap1) = send_json(
        &nw.app,
        Method::GET,
        &format!("/api/v1/rooms/{SEED_ROOM_ID}/snapshot"),
        &nw.cookie,
        None,
    )
    .await;
    assert_eq!(snap1_status, StatusCode::OK);

    let starters = snap1["starters"].as_array().expect("starters array");
    assert_eq!(starters.len(), 3);
    for starter in starters {
        assert_eq!(
            starter["action_mode"],
            json!("submit"),
            "personal Night Wire starters must emit OpenAPI ActionMode 'submit': {starter}"
        );
    }

    let pins = snap1["pins"].as_array().expect("snapshot pins");
    assert!(
        !pins.is_empty(),
        "Night Wire snapshot must emit pinned brief"
    );
    let first_pill = pins[0]["summary_pill"]
        .as_str()
        .expect("pin summary_pill must be present");
    assert!(
        first_pill.starts_with("PINNED · ") && first_pill.chars().count() <= 120,
        "unexpected summary_pill: {first_pill}"
    );

    let summaries = snap1["thread_summaries"]
        .as_array()
        .expect("snapshot thread_summaries");
    assert_eq!(summaries.len(), 1);
    let ts = &summaries[0];
    assert_eq!(ts["default_collapsed"], json!(true));
    assert_eq!(ts["status"], json!("complete"));
    assert_eq!(ts["reply_count"], json!(5));
    assert_eq!(ts["summary_label"], json!("5 specialist replies"));
    let dispatches_sum_ms: u64 = snap1["contributions"]
        .as_array()
        .expect("contributions")
        .iter()
        .filter(|c| c["kind"] == "dispatch")
        .filter_map(|c| c["latency_ms"].as_u64())
        .sum();
    let dispatches_max_ms: u64 = snap1["contributions"]
        .as_array()
        .expect("contributions")
        .iter()
        .filter(|c| c["kind"] == "dispatch")
        .filter_map(|c| c["latency_ms"].as_u64())
        .max()
        .expect("at least one dispatch latency_ms");
    let wall_ms = ts["wall_time_ms"].as_u64().expect("wall_time_ms");
    assert_eq!(wall_ms, dispatches_max_ms);
    assert!(
        wall_ms < dispatches_sum_ms,
        "parallel wall_time_ms ({wall_ms}) must be strictly less than sum ({dispatches_sum_ms})"
    );
    assert!(
        ts["convened_display"]
            .as_str()
            .is_some_and(|s| s.starts_with("Convened in "))
    );

    let v1_brief = snap1["artifacts"]
        .as_array()
        .expect("artifacts")
        .iter()
        .find(|a| a["kind"] == "briefing" && a["version"] == 1)
        .expect("v1 briefing")
        .clone();
    let v1_brief_id = v1_brief["artifact_id"]
        .as_str()
        .expect("v1 brief id")
        .to_owned();

    // 3. PATCH /mandate from Balanced (15%) -> Conservative (10%):
    //    preserves v1 immutably, advances to v2, and returns row-aligned RebriefComparisonSummary.
    let (patch_status, _, patch_body) = send_json(
        &nw.app,
        Method::PATCH,
        &format!("/api/v1/rooms/{SEED_ROOM_ID}/mandate"),
        &nw.cookie,
        Some(json!({
            "risk_band": "conservative",
            "expected_revision": rev_v1,
            "idempotency_key": "t906-mandate-v2:0001"
        })),
    )
    .await;
    assert_eq!(
        patch_status,
        StatusCode::OK,
        "PATCH /mandate failed: {patch_body}"
    );
    assert_eq!(patch_body["changed"], json!(true));
    assert_eq!(patch_body["rebrief_status"], json!("completed"));
    let v2_brief_id = patch_body["briefing_artifact_id"]
        .as_str()
        .expect("v2 brief id")
        .to_owned();
    let mandate_v2_id = patch_body["mandate"]["artifact_id"]
        .as_str()
        .expect("mandate v2 id")
        .to_owned();

    let cmp = &patch_body["comparison"];
    assert!(
        cmp.is_object(),
        "PATCH /mandate v1->v2 must return RebriefComparisonSummary: {patch_body}"
    );
    assert_eq!(cmp["room_id"], json!(SEED_ROOM_ID));
    assert_eq!(cmp["previous_briefing_artifact_id"], json!(v1_brief_id));
    assert_eq!(cmp["current_briefing_artifact_id"], json!(v2_brief_id));
    assert_eq!(cmp["previous_version"], json!(1));
    assert_eq!(cmp["current_version"], json!(2));
    assert_eq!(cmp["mandate_artifact_id"], json!(mandate_v2_id));
    assert!(
        cmp["comparison_id"]
            .as_str()
            .is_some_and(|s| s.starts_with("cmp_"))
    );

    let rows = cmp["rows"].as_array().expect("comparison rows");
    let field_keys: Vec<&str> = rows
        .iter()
        .map(|r| r["field_key"].as_str().expect("field_key"))
        .collect();
    assert_eq!(
        field_keys,
        vec![
            "mandate",
            "stance",
            "move",
            "window",
            "cap_breach",
            "dissent"
        ]
    );
    let mandate_row = rows.iter().find(|r| r["field_key"] == "mandate").unwrap();
    assert_eq!(mandate_row["changed"], json!(true));
    assert_eq!(mandate_row["delta_badge"], json!("tighter cap"));
    let stance_row = rows.iter().find(|r| r["field_key"] == "stance").unwrap();
    assert_eq!(stance_row["changed"], json!(true));
    assert_eq!(stance_row["previous_value"], json!("HOLD & TRIM"));
    assert_eq!(stance_row["current_value"], json!("CAP NOW"));
    let cap_row = rows
        .iter()
        .find(|r| r["field_key"] == "cap_breach")
        .unwrap();
    assert_eq!(cap_row["changed"], json!(true));
    assert_eq!(cap_row["delta_badge"], json!("+5.0 pts"));

    // 4. Idempotent replay preserves the exact `comparison` without creating a v3.
    let (replay_status, _, replay_body) = send_json(
        &nw.app,
        Method::PATCH,
        &format!("/api/v1/rooms/{SEED_ROOM_ID}/mandate"),
        &nw.cookie,
        Some(json!({
            "risk_band": "conservative",
            "expected_revision": rev_v1,
            "idempotency_key": "t906-mandate-v2:0001"
        })),
    )
    .await;
    assert_eq!(replay_status, StatusCode::OK);
    assert_eq!(replay_body, patch_body);

    // 5. Updated snapshot preserves v1 immutably alongside v2 and includes `rebrief_comparisons`.
    let (snap2_status, _, snap2) = send_json(
        &nw.app,
        Method::GET,
        &format!("/api/v1/rooms/{SEED_ROOM_ID}/snapshot"),
        &nw.cookie,
        None,
    )
    .await;
    assert_eq!(snap2_status, StatusCode::OK);
    let artifacts = snap2["artifacts"].as_array().expect("artifacts");
    let v1_after = artifacts
        .iter()
        .find(|a| a["kind"] == "briefing" && a["artifact_id"] == v1_brief_id)
        .expect("v1 briefing preserved immutably");
    assert_eq!(v1_after["status"], "superseded");
    assert_eq!(v1_after["title"], v1_brief["title"]);
    assert_eq!(v1_after["lede"], v1_brief["lede"]);
    assert_eq!(v1_after["version"], json!(1));

    let v2_after = artifacts
        .iter()
        .find(|a| a["kind"] == "briefing" && a["artifact_id"] == v2_brief_id)
        .expect("v2 briefing current");
    assert_eq!(v2_after["status"], "current");
    assert_eq!(v2_after["version"], json!(2));
    assert_eq!(v2_after["supersedes"], json!(v1_brief_id));

    let comparisons = snap2["rebrief_comparisons"]
        .as_array()
        .expect("snapshot rebrief_comparisons");
    assert_eq!(comparisons.len(), 1);
    assert_eq!(&comparisons[0], cmp);

    // 6. No-op mandate save emits changed=false, rebrief_status=unchanged, and omits comparison.
    let rev_v2 = patch_body["room_revision"].as_u64().expect("v2 revision");
    let (noop_status, _, noop_body) = send_json(
        &nw.app,
        Method::PATCH,
        &format!("/api/v1/rooms/{SEED_ROOM_ID}/mandate"),
        &nw.cookie,
        Some(json!({
            "risk_band": "conservative",
            "expected_revision": rev_v2,
            "idempotency_key": "t906-mandate-noop:0001"
        })),
    )
    .await;
    assert_eq!(noop_status, StatusCode::OK);
    assert_eq!(noop_body["changed"], json!(false));
    assert_eq!(noop_body["rebrief_status"], json!("unchanged"));
    assert!(noop_body.get("comparison").is_none());

    // 7. A second mandate change (v2 -> v3) preserves BOTH v1->v2 and v2->v3 comparisons.
    let (v3_status, _, v3_body) = send_json(
        &nw.app,
        Method::PATCH,
        &format!("/api/v1/rooms/{SEED_ROOM_ID}/mandate"),
        &nw.cookie,
        Some(json!({
            "risk_band": "active",
            "expected_revision": rev_v2,
            "idempotency_key": "t906-mandate-v3:0001"
        })),
    )
    .await;
    assert_eq!(
        v3_status,
        StatusCode::OK,
        "PATCH /mandate v2->v3 failed: {v3_body}"
    );
    let cmp_v3 = &v3_body["comparison"];
    assert_eq!(cmp_v3["previous_version"], json!(2));
    assert_eq!(cmp_v3["current_version"], json!(3));

    let (snap3_status, _, snap3) = send_json(
        &nw.app,
        Method::GET,
        &format!("/api/v1/rooms/{SEED_ROOM_ID}/snapshot"),
        &nw.cookie,
        None,
    )
    .await;
    assert_eq!(snap3_status, StatusCode::OK);
    let comparisons_v3 = snap3["rebrief_comparisons"]
        .as_array()
        .expect("v3 snapshot rebrief_comparisons");
    assert_eq!(
        comparisons_v3.len(),
        2,
        "v1->v2 comparison must be preserved alongside v2->v3: {comparisons_v3:?}"
    );
    assert_eq!(comparisons_v3[0]["previous_version"], json!(1));
    assert_eq!(comparisons_v3[0]["current_version"], json!(2));
    assert_eq!(comparisons_v3[1]["previous_version"], json!(2));
    assert_eq!(comparisons_v3[1]["current_version"], json!(3));
}

#[tokio::test]
async fn draft_invalid_desk_convened_reports_correct_field_and_pin_prefix_respects_word_boundary() {
    let harness = boot_rooms_harness("draft-pin-regression", "2026-12-22T23:30:00Z").await;
    let (room_id, _, _) = create_room_with_three_bots(&harness, "Desk Draft Check").await;

    // Invalid string for addressing.desk_convened on PUT /draft must blame
    // `addressing.desk_convened`, never `mark_all_read` (F001).
    let (bad_str_status, _, bad_str_body) = send_json(
        &harness.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_id}/draft"),
        &harness.owner_cookie,
        Some(json!({
            "body": "Draft check",
            "addressing": {
                "mode": "explicit_selection",
                "desk_convened": "yes"
            }
        })),
    )
    .await;
    assert_eq!(bad_str_status, StatusCode::BAD_REQUEST);
    let str_fields: Vec<&str> = bad_str_body["errors"]
        .as_array()
        .expect("validation errors")
        .iter()
        .filter_map(|e| e["field"].as_str())
        .collect();
    assert_eq!(str_fields, vec!["addressing.desk_convened"]);

    // Explicit JSON null for addressing.desk_convened must also report `addressing.desk_convened`.
    let (bad_null_status, _, bad_null_body) = send_json(
        &harness.app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_id}/draft"),
        &harness.owner_cookie,
        Some(json!({
            "body": "Draft check",
            "addressing": {
                "mode": "explicit_selection",
                "desk_convened": null
            }
        })),
    )
    .await;
    assert_eq!(bad_null_status, StatusCode::BAD_REQUEST);
    let null_fields: Vec<&str> = bad_null_body["errors"]
        .as_array()
        .expect("validation errors")
        .iter()
        .filter_map(|e| e["field"].as_str())
        .collect();
    assert_eq!(null_fields, vec!["addressing.desk_convened"]);

    // Word-boundary check on pin summary_pill prefix (F008).
    assert_eq!(
        format_pin_summary_pill(Some("pinned_note"), "contribution", "ctb_1"),
        "PINNED · pinned_note"
    );
    assert_eq!(
        format_pin_summary_pill(Some("PINNED · Trim 40 AAPL (v1)"), "artifact", "brief_1"),
        "PINNED · Trim 40 AAPL (v1)"
    );
    assert_eq!(
        format_pin_summary_pill(Some("pinned: Desk brief"), "artifact", "brief_1"),
        "pinned: Desk brief"
    );
    assert_eq!(
        format_pin_summary_pill(Some("PINNED"), "artifact", "brief_1"),
        "PINNED"
    );
}

#[tokio::test]
async fn handoff_escalated_single_bot_turn_agrees_between_turns_and_messages_endpoints() {
    let harness = boot_rooms_harness("handoff-collapsed", "2026-12-22T23:40:00Z").await;
    let (room_id, roster_rev, policy_rev) =
        create_room_with_three_bots(&harness, "Handoff Thread Check").await;
    let parsed_room = RoomId::parse(&room_id).expect("room id");

    // 1. Start a direct single-bot turn (@VIGIL only, not @desk).
    let (create_status, _, created) = send_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        &harness.owner_cookie,
        Some(json!({
            "body": "@VIGIL check AAPL concentration and pull macro if needed.",
            "addressing": {
                "mode": "explicit_selection",
                "selected_principal_ids": ["prn_vigil_bot"]
            },
            "expected_roster_revision": roster_rev,
            "expected_policy_revision": policy_rev,
            "idempotency_key": "t906-handoff-single-0001"
        })),
    )
    .await;
    assert_eq!(
        create_status,
        StatusCode::CREATED,
        "create single-bot turn failed: {created}"
    );
    let trigger_id = created["contribution"]["contribution_id"]
        .as_str()
        .expect("trigger id")
        .to_owned();
    let turn_id = created["turn"]["turn_id"]
        .as_str()
        .expect("turn id")
        .to_owned();
    let parent_run_id = created["turn"]["runs"][0]["run_id"]
        .as_str()
        .expect("parent run id")
        .to_owned();

    // Start VIGIL's run so an explicit handoff can be created from it.
    harness
        .turn_store
        .start_run(StartRunCommand {
            room_id: parsed_room.clone(),
            run_id: parent_run_id.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-12-22T23:40:01Z".to_owned(),
        })
        .await
        .expect("start vigil run");

    // 2. Escalate the single-bot turn via an explicit handoff to MARA.
    let (handoff_status, _, handoff_body) = send_json(
        &harness.app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/handoffs"),
        &harness.owner_cookie,
        Some(json!({
            "turn_id": turn_id,
            "parent_run_id": parent_run_id,
            "target_principal_id": "prn_mara_bot",
            "task": "Verify macro rate sensitivity for AAPL.",
            "originating_message_id": trigger_id,
            "idempotency_key": "t906-handoff-esc-0001"
        })),
    )
    .await;
    assert_eq!(
        handoff_status,
        StatusCode::CREATED,
        "handoff create failed: {handoff_body}"
    );
    let child_run_id = handoff_body["child_run"]["run_id"]
        .as_str()
        .expect("child run id")
        .to_owned();

    // 3. Complete both runs and settle the turn.
    harness
        .turn_store
        .start_run(StartRunCommand {
            room_id: parsed_room.clone(),
            run_id: child_run_id.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: "2026-12-22T23:40:02Z".to_owned(),
        })
        .await
        .expect("start mara child run");

    harness
        .turn_store
        .complete_run_and_publish(CompleteRunAndPublishCommand {
            room_id: parsed_room.clone(),
            run_id: parent_run_id,
            expected_execution_generation: 1,
            kind: BotContributionKind::Dispatch,
            title: "VIGIL cap check".to_owned(),
            summary: "Over cap by 7.1 pts; escalated macro check".to_owned(),
            body: "Position breaches 15% cap.".to_owned(),
            stance: Some(ContributionStance::Challenges),
            dissent: true,
            evidence_ids: vec![],
            linked_contribution_ids: vec![],
            latency_ms: Some(1_100),
            latency_display: None,
            query: None,
            tool_calls_used: 0,
            tokens_used: 180,
            elapsed_ms: 1_100,
            requires_private_disclosure: false,
            disclosure: None,
            now: "2026-12-22T23:40:03Z".to_owned(),
        })
        .await
        .expect("complete vigil run");

    harness
        .turn_store
        .complete_run_and_publish(CompleteRunAndPublishCommand {
            room_id: parsed_room.clone(),
            run_id: child_run_id,
            expected_execution_generation: 1,
            kind: BotContributionKind::Dispatch,
            title: "MARA macro check".to_owned(),
            summary: "Rates steady into earnings".to_owned(),
            body: "Real yields unchanged.".to_owned(),
            stance: Some(ContributionStance::Neutral),
            dissent: false,
            evidence_ids: vec![],
            linked_contribution_ids: vec![],
            latency_ms: Some(1_400),
            latency_display: None,
            query: None,
            tool_calls_used: 0,
            tokens_used: 160,
            elapsed_ms: 1_400,
            requires_private_disclosure: false,
            disclosure: None,
            now: "2026-12-22T23:40:04Z".to_owned(),
        })
        .await
        .expect("complete mara run");

    harness
        .turn_store
        .settle_turn(SettleTurnCommand {
            room_id: parsed_room,
            turn_id: turn_id.clone(),
            now: "2026-12-22T23:40:04Z".to_owned(),
        })
        .await
        .expect("settle handoff turn");

    // 4. Both GET /turns/{turn_id} and GET /messages must agree the turn is collapsed (F005).
    let (turn_status, _, turn_json) = send_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/turns/{turn_id}"),
        &harness.owner_cookie,
        None,
    )
    .await;
    assert_eq!(turn_status, StatusCode::OK);
    assert_eq!(
        turn_json["thread_summary"]["default_collapsed"],
        json!(true)
    );
    assert_eq!(turn_json["thread_summary"]["handoff_count"], json!(1));

    let (msgs_status, _, msgs_json) = send_json(
        &harness.app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/messages"),
        &harness.owner_cookie,
        None,
    )
    .await;
    assert_eq!(msgs_status, StatusCode::OK);
    let items = msgs_json["items"].as_array().expect("message items");
    let trigger_item = items
        .iter()
        .find(|m| m["contribution_id"] == trigger_id)
        .expect("trigger contribution");
    assert_eq!(trigger_item["in_collapsed_thread"], json!(false));
    let dispatch_items: Vec<&Value> = items
        .iter()
        .filter(|m| m["turn_id"] == turn_id && m["kind"] == "dispatch")
        .collect();
    assert_eq!(dispatch_items.len(), 2);
    for dispatch in dispatch_items {
        assert_eq!(
            dispatch["in_collapsed_thread"],
            json!(true),
            "handoff-escalated dispatch must set in_collapsed_thread=true: {dispatch}"
        );
    }
}
