//! End-to-end integration tests for `terminalq-02-rooms:T211`:
//! - Turn inspection, explicit bounded handoff, cycle/budget rejection, branch
//!   and full-turn cancellation, and versioned mandate re-brief routes
//!   (`rooms_turns.rs`).
//! - Mounting all six room sub-routers in `server.rs` alongside existing Night
//!   Wire, submission, runtime, approval, portfolio, and SSE routes with zero
//!   Axum route collisions.
//! - Wiring `RuntimeCancellationHook` and `RoomPromotionPrivacyHook`.
//! - History-bounded SSE replay (`history_visible_from_seq`) and immediate
//!   `reset` (`reason: "authorization_changed"`) termination on participant
//!   removal or temporary room expiry.
//! - Server restart, idempotent retry, `replay_expired` reset, and exact
//!   snapshot-polling + resumed-SSE convergence above `watermark.event_seq`.

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, Response, StatusCode};
use chrono::{DateTime, SecondsFormat, TimeZone, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use terminalq_api::auth::{AuthState, SessionPrincipal};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::rooms_lifecycle::{RoomPromotionHookContext, RoomPromotionPrivacyHook};
use terminalq_api::rooms_turns::{RoomsTurnsState, router_with_state as rooms_turns_router};
use terminalq_api::runtime_routes::ActiveHarnessEntry;
use terminalq_api::server::{
    PreparedServerServices, initialize_services_with_preferences, router_with_auth_and_services,
};
use terminalq_api::sse::{SseService, UtcClock};
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::{BotRunId, TurnId};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::room::RoomId;
use terminalq_finance::MandateConfig;
use terminalq_runtime::harness::cancel_pair;
use terminalq_runtime::rebrief::{MandateRebriefEngine, SaveMandateRequest};
use terminalq_store::dispatch::EventDispatcher;
use terminalq_store::events::EventStore;
use terminalq_store::preferences::PreferenceStore;
use terminalq_store::room_lifecycle::{RoomDetailRecord, RoomLifecycleStore};
use terminalq_store::turns::{StartRunCommand, TurnStore};
use terminalq_store::tx::AtomicMutationStore;
use tower::ServiceExt;

const LOOPBACK_HOST: &str = "127.0.0.1:7313";
const LOOPBACK_ORIGIN: &str = "http://127.0.0.1:7313";
const OWNER_ID: &str = "prn_owner_human";
const VIEWER_ID: &str = "prn_viewer_human";
const QUILL_ID: &str = "prn_bot_quill";
const VIGIL_ID: &str = "prn_bot_vigil";
const MARA_ID: &str = "prn_bot_mara";

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn scratch_dir(label: &str) -> PathBuf {
    let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "tq-rooms-int-{label}-{}-{n}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn synthetic_config(root: &std::path::Path) -> AppConfig {
    let config = AppConfig::new(root, Mode::Synthetic);
    std::fs::create_dir_all(config.active_root().join("data")).expect("active data dir");
    std::fs::create_dir_all(config.live_root.join("data")).expect("live data dir");
    config
}

async fn init_test_services(config: &AppConfig) -> (PreparedServerServices, SqlitePool) {
    let prefs = PreferenceStore::open(config.store_path())
        .await
        .expect("open store");
    let pool = prefs.pool().clone();
    let prepared = initialize_services_with_preferences(config, prefs)
        .await
        .expect("init services");
    (prepared, pool)
}

async fn obtain_cookie(app: &Router, secret: &str) -> String {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/session/bootstrap")
        .header(HOST, LOOPBACK_HOST)
        .header(ORIGIN, LOOPBACK_ORIGIN)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "secret": secret }).to_string()))
        .expect("bootstrap request");
    let res = app.clone().oneshot(req).await.expect("bootstrap response");
    assert_eq!(res.status(), StatusCode::OK, "bootstrap must succeed");
    let set_cookie = res
        .headers()
        .get(SET_COOKIE)
        .expect("Set-Cookie header")
        .to_str()
        .expect("utf-8 cookie");
    set_cookie
        .split(';')
        .next()
        .expect("tq_session=... pair")
        .to_owned()
}

async fn obtain_cookie_direct(auth: &AuthState, secret: &str) -> String {
    let app = terminalq_api::routes::router(auth.clone());
    obtain_cookie(&app, secret).await
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    body: Option<String>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(HOST, LOOPBACK_HOST);
    if method != Method::GET {
        builder = builder.header(ORIGIN, LOOPBACK_ORIGIN);
    }
    if let Some(cookie) = cookie {
        builder = builder.header(COOKIE, cookie);
    }
    let body_bytes = if let Some(raw) = body {
        builder = builder.header(CONTENT_TYPE, "application/json");
        Body::from(raw)
    } else {
        Body::empty()
    };
    let res = app
        .clone()
        .oneshot(builder.body(body_bytes).expect("build request"))
        .await
        .expect("router response");
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res
        .into_body()
        .collect()
        .await
        .expect("read body")
        .to_bytes();
    let parsed = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            panic!(
                "invalid JSON ({err}) for {method} {uri} (status {status}): {}",
                String::from_utf8_lossy(&bytes)
            )
        })
    };
    (status, headers, parsed)
}

async fn seed_test_principals(pool: &SqlitePool) {
    for (id, kind, name) in [
        (VIEWER_ID, "human", "Desk Reviewer"),
        (QUILL_ID, "bot", "QUILL"),
        (VIGIL_ID, "bot", "VIGIL"),
        (MARA_ID, "bot", "MARA"),
    ] {
        sqlx::query(
            "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
             VALUES (?, ?, ?, '2026-01-01T00:00:00Z')",
        )
        .bind(id)
        .bind(kind)
        .bind(name)
        .execute(pool)
        .await
        .expect("seed principal");
    }
}

async fn open_sse_response(
    app: &Router,
    room_id: &str,
    cookie: &str,
    last_event_id: Option<&str>,
) -> Response<Body> {
    let mut builder = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/v1/rooms/{room_id}/events"))
        .header(HOST, LOOPBACK_HOST)
        .header(COOKIE, cookie);
    if let Some(cursor) = last_event_id {
        builder = builder.header("Last-Event-ID", cursor);
    }
    app.clone()
        .oneshot(builder.body(Body::empty()).expect("sse request"))
        .await
        .expect("sse response")
}

#[derive(Debug, Clone)]
struct ParsedSseFrame {
    id: Option<i64>,
    event: String,
    data: Value,
}

fn parse_sse_frames(raw: &str) -> Vec<ParsedSseFrame> {
    let mut frames = Vec::new();
    for block in raw.split("\n\n") {
        let trimmed = block.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut id = None;
        let mut event = None;
        let mut data = None;
        for line in trimmed.lines() {
            if let Some(rest) = line.strip_prefix("id: ") {
                id = Some(rest.parse::<i64>().expect("numeric sse id"));
            } else if let Some(rest) = line.strip_prefix("event: ") {
                event = Some(rest.to_owned());
            } else if let Some(rest) = line.strip_prefix("data: ") {
                data = Some(serde_json::from_str::<Value>(rest).expect("valid sse JSON data"));
            }
        }
        if let (Some(event), Some(data)) = (event, data) {
            frames.push(ParsedSseFrame { id, event, data });
        }
    }
    frames
}

async fn read_sse_frames_until(
    body: &mut Body,
    expected_min_frames: usize,
    timeout: Duration,
) -> Vec<ParsedSseFrame> {
    let mut buffer = String::new();
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let parsed = parse_sse_frames(&buffer);
        if parsed.len() >= expected_min_frames {
            return parsed;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return parsed;
        }
        match tokio::time::timeout(remaining, body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    buffer.push_str(std::str::from_utf8(data).expect("utf-8 sse chunk"));
                }
            }
            Ok(None) => return parse_sse_frames(&buffer),
            Ok(Some(Err(err))) => panic!("sse body error: {err}"),
            Err(_) => return parse_sse_frames(&buffer),
        }
    }
}

#[derive(Debug)]
struct ControllableClock {
    epoch_secs: AtomicI64,
}

impl ControllableClock {
    fn new(dt: DateTime<Utc>) -> Self {
        Self {
            epoch_secs: AtomicI64::new(dt.timestamp()),
        }
    }

    fn set(&self, dt: DateTime<Utc>) {
        self.epoch_secs.store(dt.timestamp(), Ordering::Release);
    }

    fn now_dt(&self) -> DateTime<Utc> {
        Utc.timestamp_opt(self.epoch_secs.load(Ordering::Acquire), 0)
            .single()
            .expect("valid timestamp")
    }
}

impl UtcClock for ControllableClock {
    fn now(&self) -> DateTime<Utc> {
        self.now_dt()
    }
}

struct RecordingPromotionPrivacyHook {
    invoked: Arc<AtomicBool>,
    captured_room_id: Arc<Mutex<Option<String>>>,
}

impl RoomPromotionPrivacyHook for RecordingPromotionPrivacyHook {
    fn promote_room<'a>(
        &'a self,
        ctx: &'a RoomPromotionHookContext,
        room_store: &'a RoomLifecycleStore,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<RoomDetailRecord, Response<Body>>> + Send + 'a>,
    > {
        Box::pin(async move {
            self.invoked.store(true, Ordering::Release);
            *self.captured_room_id.lock().expect("room id lock") =
                Some(ctx.room_id.as_str().to_owned());
            let idempotency_key = ctx
                .idempotency_key
                .as_deref()
                .map(|raw| IdempotencyKey::parse(raw).expect("valid idempotency key"));
            room_store
                .promote_room(terminalq_store::room_lifecycle::PromoteRoomCommand {
                    room_id: ctx.room_id.clone(),
                    actor_principal_id: ctx.actor_principal_id.clone(),
                    confirm_promotion: ctx.confirm_promotion,
                    enable_durable_memory: ctx.enable_durable_memory,
                    retained_content_ids: ctx.retained_content_ids.clone(),
                    retained_memory_scope: ctx.retained_memory_scope.clone(),
                    audience_scope: ctx.audience_scope.clone(),
                    retention_policy: ctx.retention_policy.clone(),
                    expected_revision: ctx.expected_revision,
                    idempotency_key,
                    now: ctx.now.clone(),
                })
                .await
                .map_err(|_| {
                    Response::builder()
                        .status(StatusCode::CONFLICT)
                        .body(Body::empty())
                        .expect("conflict response")
                })
        })
    }
}

fn assert_room_conflict(
    status: StatusCode,
    headers: &axum::http::HeaderMap,
    body: &Value,
    expected_code: &str,
) {
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "expected 409 conflict, got {body}"
    );
    assert_eq!(
        headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        body["type"],
        "https://terminalq.local/problems/room-conflict"
    );
    assert_eq!(body["status"], 409);
    assert_eq!(body["code"], expected_code);
    assert!(body.get("errors").is_none());
}

// ============================================================================
// Test 1: Full server mounting, zero route collisions, turns/handoffs/cancel,
//         RuntimeCancellationHook, RoomPromotionPrivacyHook, security guards
// ============================================================================

#[tokio::test]
async fn server_mounts_all_six_room_routers_enforces_guards_handoffs_and_runtime_cancel_hook() {
    let dir = scratch_dir("server-all-routers");
    let config = synthetic_config(&dir);
    let (prepared, pool) = init_test_services(&config).await;
    seed_test_principals(&pool).await;

    let hook_invoked = Arc::new(AtomicBool::new(false));
    let hook_room_id = Arc::new(Mutex::new(None));
    let promo_hook = Arc::new(RecordingPromotionPrivacyHook {
        invoked: Arc::clone(&hook_invoked),
        captured_room_id: Arc::clone(&hook_room_id),
    });

    let services = prepared
        .with_auto_scheduler_enabled(false)
        .start_dispatcher()
        .with_promotion_privacy_hook(promo_hook);
    let cancel_registry = services.runtime_cancellation_registry().clone();

    let owner_secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let auth = AuthState::from_bootstrap_secret(owner_secret, Mode::Synthetic);
    let app = router_with_auth_and_services(config, LiveDependencies::default(), auth, services);
    let cookie = obtain_cookie(&app, owner_secret).await;

    // 1. Existing foundation & Night Wire routes stay intact alongside room routers.
    let (health_status, _, _) = send_json(&app, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(health_status, StatusCode::OK);
    let (nw_status, _, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/rooms/room_night_wire/snapshot",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(nw_status, StatusCode::OK);

    // 2. Host/Origin & cookieAuth & strict duplicate-key JSON enforcement.
    let bad_host = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/rooms")
                .header(HOST, "evil.example.test")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .expect("bad host"),
        )
        .await
        .expect("response");
    assert_eq!(bad_host.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        bad_host
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    let (unauth_status, _, _) = send_json(&app, Method::GET, "/api/v1/rooms", None, None).await;
    assert_eq!(unauth_status, StatusCode::UNAUTHORIZED);

    let (dup_status, dup_headers, dup_body) = send_json(
        &app,
        Method::POST,
        "/api/v1/rooms/room_night_wire/handoffs",
        Some(&cookie),
        Some(r#"{"turn_id":"trn_1","turn_id":"trn_2"}"#.to_owned()),
    )
    .await;
    assert_eq!(dup_status, StatusCode::BAD_REQUEST);
    assert_eq!(
        dup_headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(dup_body["code"], "validation_error");

    // 3. Create a persistent room via mounted rooms_lifecycle router.
    let (create_status, create_headers, created) = send_json(
        &app,
        Method::POST,
        "/api/v1/rooms",
        Some(&cookie),
        Some(
            json!({
                "title": "Earnings Panel",
                "purpose": "Verify turn, handoff, cancel and SSE integration",
                "profile": "general",
                "room_kind": "persistent",
                "initial_bot_principal_ids": [QUILL_ID, VIGIL_ID, MARA_ID],
                "reply_policy": {
                    "mode": "explicit_only",
                    "allow_broadcast": true,
                    "allow_handoffs": true
                },
                "idempotency_key": "idem-create-earnings-panel"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(create_status, StatusCode::CREATED, "create room: {created}");
    assert_eq!(
        create_headers
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let room_id = created["room"]["room_id"]
        .as_str()
        .expect("room_id")
        .to_owned();
    let roster_rev = created["policy"]["roster_revision"]
        .as_u64()
        .expect("roster_rev");
    let policy_rev = created["policy"]["policy_revision"]
        .as_u64()
        .expect("policy_rev");

    // 4. Open SSE stream on the new room BEFORE sending messages/handoffs/cancels.
    let mut sse_res = open_sse_response(&app, &room_id, &cookie, Some("0")).await;
    assert_eq!(sse_res.status(), StatusCode::OK);
    assert_eq!(
        sse_res
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // 5. Post a human message addressing QUILL and VIGIL via mounted rooms_messages router.
    let (msg_status, _, msg_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&cookie),
        Some(
            json!({
                "body": "Compare Q4 margin outlook",
                "addressing": {
                    "mode": "explicit_selection",
                    "selected_principal_ids": [QUILL_ID, VIGIL_ID]
                },
                "expected_roster_revision": roster_rev,
                "expected_policy_revision": policy_rev,
                "idempotency_key": "idem-msg-q4-margin-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        msg_status,
        StatusCode::CREATED,
        "create message: {msg_body}"
    );
    let trigger_id = msg_body["contribution"]["contribution_id"]
        .as_str()
        .expect("trigger contribution_id")
        .to_owned();
    let turn_id = msg_body["turn"]["turn_id"]
        .as_str()
        .expect("turn_id")
        .to_owned();
    let runs = msg_body["turn"]["runs"].as_array().expect("runs array");
    let quill_run_id = runs
        .iter()
        .find(|r| r["bot_principal_id"] == QUILL_ID)
        .expect("quill run")["run_id"]
        .as_str()
        .expect("quill run_id")
        .to_owned();
    let vigil_run_id = runs
        .iter()
        .find(|r| r["bot_principal_id"] == VIGIL_ID)
        .expect("vigil run")["run_id"]
        .as_str()
        .expect("vigil run_id")
        .to_owned();

    // 6. Inspect turns via mounted rooms_turns routes (`GET /turns` and `GET /turns/{turn_id}`).
    let (turns_status, _, turns_list) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/turns?status=queued&limit=10"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(turns_status, StatusCode::OK, "list turns: {turns_list}");
    assert_eq!(turns_list["turns"].as_array().expect("turns").len(), 1);

    let (turn_get_status, _, turn_detail) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/turns/{turn_id}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(turn_get_status, StatusCode::OK);
    assert_eq!(turn_detail["turn_id"], turn_id);

    // 7. Start QUILL's run so QUILL can issue an explicit handoff to MARA.
    let turn_store = TurnStore::new(pool.clone());
    let parsed_room_id = RoomId::parse(room_id.clone()).expect("room id");
    let now_str =
        DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Secs, true);
    turn_store
        .start_run(StartRunCommand {
            room_id: parsed_room_id.clone(),
            run_id: quill_run_id.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: now_str.clone(),
        })
        .await
        .expect("start quill run");

    let (handoff_status, handoff_headers, handoff_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/handoffs"),
        Some(&cookie),
        Some(
            json!({
                "turn_id": turn_id,
                "parent_run_id": quill_run_id,
                "target_principal_id": MARA_ID,
                "task": "Cross-check macro sensitivity on Q4 margins",
                "originating_message_id": trigger_id,
                "idempotency_key": "idem-handoff-quill-mara-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        handoff_status,
        StatusCode::CREATED,
        "handoff response: {handoff_body}"
    );
    assert_eq!(
        handoff_headers
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    // Exact 4-key RoomHandoffResult schema check (additionalProperties: false).
    assert_eq!(handoff_body.as_object().expect("obj").len(), 4);
    let mara_child_run_id = handoff_body["child_run"]["run_id"]
        .as_str()
        .expect("child_run.run_id")
        .to_owned();
    assert_eq!(handoff_body["handoff"]["hop_depth"], 1);
    assert_eq!(handoff_body["handoff"]["status"], "accepted");

    // Idempotent handoff retry returns identical result with zero duplicate rows/events.
    let seq_before_handoff_retry: i64 =
        sqlx::query_scalar("SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?")
            .bind(&room_id)
            .fetch_one(&pool)
            .await
            .expect("seq before handoff retry");
    let (handoff_retry_status, _, handoff_retry_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/handoffs"),
        Some(&cookie),
        Some(
            json!({
                "turn_id": turn_id,
                "parent_run_id": quill_run_id,
                "target_principal_id": MARA_ID,
                "task": "Cross-check macro sensitivity on Q4 margins",
                "originating_message_id": trigger_id,
                "idempotency_key": "idem-handoff-quill-mara-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(handoff_retry_status, StatusCode::CREATED);
    assert_eq!(
        handoff_retry_body["handoff"]["handoff_id"],
        handoff_body["handoff"]["handoff_id"]
    );
    let seq_after_handoff_retry: i64 =
        sqlx::query_scalar("SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?")
            .bind(&room_id)
            .fetch_one(&pool)
            .await
            .expect("seq after handoff retry");
    assert_eq!(
        seq_after_handoff_retry, seq_before_handoff_retry,
        "idempotent handoff retry must not append duplicate durable events"
    );

    // Conflicting idempotency key returns 409 conflicting_idempotency_key.
    let (idem_conflict_status, idem_conflict_headers, idem_conflict_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/handoffs"),
        Some(&cookie),
        Some(
            json!({
                "turn_id": turn_id,
                "parent_run_id": quill_run_id,
                "target_principal_id": MARA_ID,
                "task": "Different payload on same idempotency key",
                "originating_message_id": trigger_id,
                "idempotency_key": "idem-handoff-quill-mara-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_room_conflict(
        idem_conflict_status,
        &idem_conflict_headers,
        &idem_conflict_body,
        "conflicting_idempotency_key",
    );

    // Reciprocal cycle MARA -> QUILL fails closed with 409 cycle_rejected.
    turn_store
        .start_run(StartRunCommand {
            room_id: parsed_room_id.clone(),
            run_id: mara_child_run_id.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: now_str.clone(),
        })
        .await
        .expect("start mara child run");
    let (cycle_status, cycle_headers, cycle_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/handoffs"),
        Some(&cookie),
        Some(
            json!({
                "turn_id": turn_id,
                "parent_run_id": mara_child_run_id,
                "target_principal_id": QUILL_ID,
                "task": "Reciprocal handoff back to QUILL must fail",
                "originating_message_id": trigger_id,
                "idempotency_key": "idem-handoff-cycle-mara-quill"
            })
            .to_string(),
        ),
    )
    .await;
    assert_room_conflict(cycle_status, &cycle_headers, &cycle_body, "cycle_rejected");

    // 8. Register a live harness handle on RuntimeCancellationRegistry for QUILL's run,
    //    then cancel QUILL's branch via POST /runs/{run_id}/cancel.
    let (quill_cancel_handle, quill_cancel_token) = cancel_pair();
    let quill_bot_run_id = BotRunId::parse(&quill_run_id).expect("bot run id");
    cancel_registry.register_harness(ActiveHarnessEntry {
        run_id: quill_bot_run_id.clone(),
        root_run_id: quill_bot_run_id,
        turn_id: TurnId::parse(&turn_id).expect("turn id"),
        room_id: parsed_room_id.clone(),
        bot_id: BotId::parse("bot_quill").expect("bot id"),
        handle: quill_cancel_handle,
    });

    // Wrong expected_revision returns 409 stale_revision.
    let (stale_status, stale_headers, stale_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/runs/{quill_run_id}/cancel"),
        Some(&cookie),
        Some(
            json!({
                "reason": "Stop slow branch",
                "expected_revision": 999,
                "idempotency_key": "idem-cancel-stale-rev"
            })
            .to_string(),
        ),
    )
    .await;
    assert_room_conflict(stale_status, &stale_headers, &stale_body, "stale_revision");
    assert!(!quill_cancel_token.is_cancelled());

    // Valid branch cancellation stops QUILL + descendant MARA, leaves sibling VIGIL unaffected,
    // AND invokes RuntimeCancellationHook!
    let (branch_status, branch_headers, branch_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/runs/{quill_run_id}/cancel"),
        Some(&cookie),
        Some(
            json!({
                "reason": "Stop slow branch",
                "idempotency_key": "idem-cancel-quill-branch-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        branch_status,
        StatusCode::OK,
        "branch cancel: {branch_body}"
    );
    assert_eq!(
        branch_headers
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    // Exact 5-key BotRunCancelResult schema check.
    assert_eq!(branch_body.as_object().expect("obj").len(), 5);
    let cancelled_ids: Vec<&str> = branch_body["cancelled_run_ids"]
        .as_array()
        .expect("cancelled_run_ids")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let unaffected_ids: Vec<&str> = branch_body["unaffected_run_ids"]
        .as_array()
        .expect("unaffected_run_ids")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(cancelled_ids.contains(&quill_run_id.as_str()));
    assert!(cancelled_ids.contains(&mara_child_run_id.as_str()));
    assert!(unaffected_ids.contains(&vigil_run_id.as_str()));
    assert!(branch_body["invalidated_generation"].as_u64().unwrap_or(0) >= 2);
    assert!(
        quill_cancel_token.is_cancelled(),
        "RuntimeCancellationHook must signal registered in-flight harness handles"
    );

    // 9. Cancel remaining turn via POST /turns/{turn_id}/cancel.
    let (turn_cancel_status, _, turn_cancel_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/turns/{turn_id}/cancel"),
        Some(&cookie),
        Some(
            json!({
                "reason": "Owner cancelled turn",
                "idempotency_key": "idem-cancel-turn-all-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        turn_cancel_status,
        StatusCode::OK,
        "turn cancel: {turn_cancel_body}"
    );
    assert_eq!(turn_cancel_body["status"], "cancelled");

    // 10. Exercise mounted rooms_search_pins and rooms_state routes and confirm committed SSE events
    //     arrive in strict contiguous room_seq order.
    let (pin_status, _, pin_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/pins"),
        Some(&cookie),
        Some(
            json!({
                "scope": "room",
                "target_kind": "contribution",
                "target_id": trigger_id,
                "label": "Key margin question",
                "idempotency_key": "idem-pin-room-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(pin_status, StatusCode::CREATED, "pin: {pin_body}");

    let (read_status, _, read_body) = send_json(
        &app,
        Method::PUT,
        &format!("/api/v1/rooms/{room_id}/read-state"),
        Some(&cookie),
        Some(json!({ "last_read_seq": 1, "mark_all_read": true }).to_string()),
    )
    .await;
    assert_eq!(read_status, StatusCode::OK, "read state: {read_body}");

    let expected_event_count: i64 =
        sqlx::query_scalar("SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?")
            .bind(&room_id)
            .fetch_one(&pool)
            .await
            .expect("last_event_sequence");
    let frames = read_sse_frames_until(
        sse_res.body_mut(),
        usize::try_from(expected_event_count).expect("positive count"),
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(
        frames.len(),
        usize::try_from(expected_event_count).expect("positive count"),
        "expected all {expected_event_count} committed room SSE frames, got {}: {frames:?}",
        frames.len()
    );
    let mut prev_seq = 0_i64;
    let mut seen_types = std::collections::BTreeSet::new();
    for frame in &frames {
        let id = frame.id.expect("durable frame must carry id");
        assert_eq!(
            id,
            prev_seq + 1,
            "SSE frames must be strictly contiguous room_seq order: {frames:?}"
        );
        assert_eq!(frame.data["room_seq"].as_i64(), Some(id));
        assert_eq!(frame.data["room_id"].as_str(), Some(room_id.as_str()));
        seen_types.insert(frame.event.clone());
        prev_seq = id;
    }
    assert!(seen_types.contains("room.updated"));
    assert!(seen_types.contains("message.created"));
    assert!(seen_types.contains("turn.updated"));
    assert!(seen_types.contains("bot.run.updated"));
    assert!(seen_types.contains("handoff.created"));
    assert!(seen_types.contains("pin.updated"));
    assert!(seen_types.contains("read.state.updated"));

    // 11. Archive room and verify write on archived room returns 409 room_read_only.
    let (_, _, room_detail_before_archive) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}"),
        Some(&cookie),
        None,
    )
    .await;
    let rev_before_archive = room_detail_before_archive["room"]["revision"]
        .as_u64()
        .expect("room revision");
    let (arch_status, _, arch_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/archive"),
        Some(&cookie),
        Some(
            json!({
                "expected_revision": rev_before_archive,
                "idempotency_key": "idem-archive-earnings-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(arch_status, StatusCode::OK, "archive: {arch_body}");

    let (ro_status, ro_headers, ro_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/turns/{turn_id}/cancel"),
        Some(&cookie),
        Some(
            json!({
                "reason": "Attempt cancel on archived room",
                "idempotency_key": "idem-cancel-archived-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_room_conflict(ro_status, &ro_headers, &ro_body, "room_read_only");

    // 12. Verify RoomPromotionPrivacyHook is wired into server.rs's RoomsLifecycleState.
    let (temp_status, _, temp_created) = send_json(
        &app,
        Method::POST,
        "/api/v1/rooms",
        Some(&cookie),
        Some(
            json!({
                "title": "Scratch Temp Room",
                "profile": "general",
                "room_kind": "temporary",
                "ttl_hours": 24,
                "acknowledge_temporary_exceptions": true,
                "idempotency_key": "idem-create-temp-hook-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        temp_status,
        StatusCode::CREATED,
        "temp room: {temp_created}"
    );
    let temp_room_id = temp_created["room"]["room_id"]
        .as_str()
        .expect("temp room id")
        .to_owned();
    let temp_rev = temp_created["room"]["revision"].as_u64().expect("temp rev");
    let (promo_status, _, promo_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{temp_room_id}/promote"),
        Some(&cookie),
        Some(
            json!({
                "confirm_promotion": true,
                "enable_durable_memory": false,
                "expected_revision": temp_rev,
                "idempotency_key": "idem-promote-temp-hook-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(promo_status, StatusCode::OK, "promote: {promo_body}");
    assert_eq!(promo_body["policy"]["room_kind"], "persistent");
    assert!(
        hook_invoked.load(Ordering::Acquire),
        "RoomPromotionPrivacyHook wired in server.rs must be invoked on promote"
    );
    assert_eq!(
        hook_room_id.lock().expect("lock").as_deref(),
        Some(temp_room_id.as_str())
    );
}

// ============================================================================
// Test 2: Mandate versions list & linked briefing re-brief routes
// ============================================================================

#[tokio::test]
async fn mandate_versions_and_briefing_rebrief_routes_preserve_history_and_emit_sse() {
    let dir = scratch_dir("mandate-rebrief");
    let config = synthetic_config(&dir);
    let (_prepared, pool) = init_test_services(&config).await;
    seed_test_principals(&pool).await;

    let owner_secret = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
    let auth = AuthState::from_bootstrap_secret(owner_secret, Mode::Synthetic);
    let cookie = obtain_cookie_direct(&auth, owner_secret).await;

    let lifecycle = RoomLifecycleStore::new(pool.clone());
    let owner_pid = PrincipalId::parse(OWNER_ID).expect("owner");
    let room_id = RoomId::parse("room_night_wire").expect("night wire room");

    // Seed v1 and v2 mandates on room_night_wire through MandateRebriefEngine.
    let rebrief_engine = Arc::new(
        MandateRebriefEngine::new(AtomicMutationStore::new(pool.clone()))
            .with_lifecycle_store(lifecycle.clone())
            .with_turn_store(TurnStore::new(pool.clone())),
    );
    let v1 = rebrief_engine
        .seed_initial_mandate(
            &room_id,
            &owner_pid,
            MandateConfig::default(),
            &IdempotencyKey::parse("idem-seed-mandate-v1").expect("key"),
        )
        .await
        .expect("seed v1 mandate");
    let v1_briefing_id = v1
        .briefing_artifact_id
        .clone()
        .expect("v1 briefing artifact id");
    let v2 = rebrief_engine
        .save_mandate(SaveMandateRequest {
            room_id: room_id.clone(),
            actor_principal_id: owner_pid.clone(),
            risk_band: Some("conservative".to_owned()),
            horizon: Some("5y".to_owned()),
            coverage: None,
            expected_revision: None,
            idempotency_key: IdempotencyKey::parse("idem-save-mandate-v2").expect("key"),
            planned_bot_principal_ids: Vec::new(),
        })
        .await
        .expect("save v2 mandate");
    let v2_mandate_id = v2.mandate_version.artifact_id.clone();

    let turns_state =
        RoomsTurnsState::new(auth.clone(), pool.clone()).with_rebrief(Arc::clone(&rebrief_engine));
    let sse = SseService::new(EventStore::new(pool.clone()));
    let _dispatcher = EventDispatcher::start(
        pool.clone(),
        Arc::new(sse.clone()),
        Duration::from_millis(25),
    );
    let app = rooms_turns_router(turns_state).merge(terminalq_api::sse::router(auth, sse));

    // 1. GET /mandate/versions returns descending version order [v2, v1].
    let (versions_status, versions_headers, versions_body) = send_json(
        &app,
        Method::GET,
        "/api/v1/rooms/room_night_wire/mandate/versions",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(versions_status, StatusCode::OK, "versions: {versions_body}");
    assert_eq!(
        versions_headers
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(versions_body["current_artifact_id"], v2_mandate_id);
    let versions = versions_body["versions"]
        .as_array()
        .expect("versions array");
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["version"], 2);
    assert_eq!(versions[0]["status"], "current");
    assert_eq!(versions[1]["version"], 1);
    assert_eq!(versions[1]["status"], "superseded");

    // 2. Stale expected_revision fails closed with 409 stale_revision.
    let (stale_status, stale_headers, stale_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/room_night_wire/briefings/{v1_briefing_id}/rebrief"),
        Some(&cookie),
        Some(
            json!({
                "mandate_artifact_id": v2_mandate_id,
                "expected_revision": 9999,
                "idempotency_key": "idem-rebrief-stale-rev"
            })
            .to_string(),
        ),
    )
    .await;
    assert_room_conflict(stale_status, &stale_headers, &stale_body, "stale_revision");

    // 3. Valid POST /briefings/{artifact_id}/rebrief creates linked turn and emits turn.updated.
    let (rebrief_status, rebrief_headers, rebrief_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/room_night_wire/briefings/{v1_briefing_id}/rebrief"),
        Some(&cookie),
        Some(
            json!({
                "mandate_artifact_id": v2_mandate_id,
                "idempotency_key": "idem-rebrief-v1-under-v2"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        rebrief_status,
        StatusCode::CREATED,
        "rebrief: {rebrief_body}"
    );
    assert_eq!(
        rebrief_headers
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    // Exact 5-key RoomRebriefResult schema check.
    assert_eq!(rebrief_body.as_object().expect("obj").len(), 5);
    assert_eq!(rebrief_body["source_briefing_artifact_id"], v1_briefing_id);
    assert_eq!(rebrief_body["mandate_artifact_id"], v2_mandate_id);
    assert!(
        !rebrief_body["changed_inputs"]
            .as_array()
            .expect("changed_inputs")
            .is_empty()
    );
    let rebrief_turn_id = rebrief_body["turn"]["turn_id"]
        .as_str()
        .expect("rebrief turn id")
        .to_owned();

    // Idempotent re-brief retry returns identical turn without emitting duplicate durable events.
    let seq_before_rebrief_retry: i64 = sqlx::query_scalar(
        "SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = 'room_night_wire'",
    )
    .fetch_one(&pool)
    .await
    .expect("seq before rebrief retry");
    let (rebrief_retry_status, _, rebrief_retry_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/room_night_wire/briefings/{v1_briefing_id}/rebrief"),
        Some(&cookie),
        Some(
            json!({
                "mandate_artifact_id": v2_mandate_id,
                "idempotency_key": "idem-rebrief-v1-under-v2"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(rebrief_retry_status, StatusCode::CREATED);
    assert_eq!(rebrief_retry_body["turn"]["turn_id"], rebrief_turn_id);
    let seq_after_rebrief_retry: i64 = sqlx::query_scalar(
        "SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = 'room_night_wire'",
    )
    .fetch_one(&pool)
    .await
    .expect("seq after rebrief retry");
    assert_eq!(
        seq_after_rebrief_retry, seq_before_rebrief_retry,
        "idempotent rebrief retry must not emit duplicate turn.updated events"
    );

    // Linked re-brief turn is readable via GET /turns/{turn_id}.
    let (get_turn_status, _, get_turn_body) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/rooms/room_night_wire/turns/{rebrief_turn_id}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(get_turn_status, StatusCode::OK);
    assert_eq!(get_turn_body["rebrief_of_artifact_id"], v1_briefing_id);
    assert_eq!(get_turn_body["mandate_version_id"], v2_mandate_id);
}

// ============================================================================
// Test 3: History-bounded SSE replay + immediate removal & expiry resets
// ============================================================================

#[tokio::test]
async fn sse_omits_events_below_history_boundary_and_immediately_resets_on_removal_and_expiry() {
    let dir = scratch_dir("sse-history-revocation");
    let config = synthetic_config(&dir);
    let (prepared, pool) = init_test_services(&config).await;
    seed_test_principals(&pool).await;

    let owner_secret = "1111111111111111111111111111111111111111111111111111111111111111";
    let viewer_secret = "2222222222222222222222222222222222222222222222222222222222222222";
    let owner_auth = AuthState::from_bootstrap_secret(owner_secret, Mode::Synthetic);
    let viewer_auth = AuthState::from_bootstrap_secret_for_principal(
        viewer_secret,
        Mode::Synthetic,
        SessionPrincipal {
            principal_id: VIEWER_ID,
            kind: "human",
            display_name: "Desk Reviewer",
            role: "viewer",
            owner_principal_id: Some(OWNER_ID),
        },
    );
    let services = prepared.start_dispatcher();
    let app = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        owner_auth.clone(),
        services.clone(),
    );
    let viewer_app =
        router_with_auth_and_services(config, LiveDependencies::default(), viewer_auth, services);
    let owner_cookie = obtain_cookie(&app, owner_secret).await;
    let viewer_cookie = obtain_cookie(&viewer_app, viewer_secret).await;

    // 1. Owner creates a persistent room and enables shared human rooms for testing multi-principal isolation.
    let (create_status, _, created) = send_json(
        &app,
        Method::POST,
        "/api/v1/rooms",
        Some(&owner_cookie),
        Some(
            json!({
                "title": "Confidential Research Room",
                "profile": "general",
                "room_kind": "persistent",
                "initial_bot_principal_ids": [QUILL_ID],
                "idempotency_key": "idem-create-conf-room-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(create_status, StatusCode::CREATED);
    let room_id = created["room"]["room_id"]
        .as_str()
        .expect("room_id")
        .to_owned();
    sqlx::query("UPDATE room_settings SET shared_human_rooms_enabled = 1 WHERE room_id = ?")
        .bind(&room_id)
        .execute(&pool)
        .await
        .expect("enable shared human rooms for test");

    // 2. Owner posts two pre-join messages BEFORE inviting the viewer.
    let roster_rev = created["policy"]["roster_revision"]
        .as_u64()
        .expect("roster_rev");
    let policy_rev = created["policy"]["policy_revision"]
        .as_u64()
        .expect("policy_rev");
    let (pre1_status, _, pre1) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&owner_cookie),
        Some(
            json!({
                "body": "SECRET_PRE_JOIN_ANALYSIS_ALPHA",
                "addressing": { "mode": "default_policy" },
                "expected_roster_revision": roster_rev,
                "expected_policy_revision": policy_rev,
                "idempotency_key": "idem-prejoin-msg-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(pre1_status, StatusCode::CREATED, "pre1: {pre1}");
    let pre1_seq = pre1["watermark"]["event_seq"].as_i64().expect("pre1 seq");

    let (pre2_status, _, pre2) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&owner_cookie),
        Some(
            json!({
                "body": "SECRET_PRE_JOIN_ANALYSIS_BETA",
                "addressing": { "mode": "default_policy" },
                "expected_roster_revision": roster_rev,
                "expected_policy_revision": policy_rev,
                "idempotency_key": "idem-prejoin-msg-02"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(pre2_status, StatusCode::CREATED, "pre2: {pre2}");
    let pre2_seq = pre2["watermark"]["event_seq"].as_i64().expect("pre2 seq");

    // 3. Owner invites viewer with future_only visibility; viewer accepts.
    let (inv_status, _, inv_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/invitations"),
        Some(&owner_cookie),
        Some(
            json!({
                "invitee_principal_id": VIEWER_ID,
                "invitee_kind": "human",
                "room_role": "viewer",
                "history_mode": "future_only",
                "idempotency_key": "idem-invite-viewer-future-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(inv_status, StatusCode::CREATED, "invite: {inv_body}");
    let invitation_id = inv_body["invitation_id"]
        .as_str()
        .expect("invitation_id")
        .to_owned();
    let invitation_code = inv_body["invitation_code"]
        .as_str()
        .expect("invitation_code")
        .to_owned();

    let (acc_status, _, acc_body) = send_json(
        &viewer_app,
        Method::POST,
        &format!("/api/v1/invitations/{invitation_id}/accept"),
        Some(&viewer_cookie),
        Some(
            json!({
                "confirm_role_and_boundary": true,
                "invitation_code": invitation_code,
                "idempotency_key": "idem-accept-viewer-future-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(acc_status, StatusCode::OK, "accept: {acc_body}");
    let viewer_boundary = acc_body["member"]["history_visible_from_seq"]
        .as_i64()
        .expect("history_visible_from_seq");
    assert!(
        viewer_boundary > pre2_seq,
        "future-only boundary ({viewer_boundary}) must be strictly above pre-join seq ({pre2_seq})"
    );
    let post_join_roster_rev = acc_body["roster_revision"].as_u64().expect("roster rev");

    // Viewer can read room lifecycle detail before removal.
    let (viewer_room_status, _, _) = send_json(
        &viewer_app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}"),
        Some(&viewer_cookie),
        None,
    )
    .await;
    assert_eq!(viewer_room_status, StatusCode::OK);

    // 4. Owner posts one post-join message above viewer's history boundary.
    let (post_status, _, post_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&owner_cookie),
        Some(
            json!({
                "body": "POST_JOIN_PUBLIC_UPDATE",
                "addressing": { "mode": "default_policy" },
                "expected_roster_revision": post_join_roster_rev,
                "expected_policy_revision": policy_rev,
                "idempotency_key": "idem-postjoin-msg-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(post_status, StatusCode::CREATED, "post msg: {post_body}");
    let post_msg_seq = post_body["watermark"]["event_seq"]
        .as_i64()
        .expect("post seq");
    assert!(post_msg_seq >= viewer_boundary);

    // 5. Viewer opens SSE with Last-Event-ID below boundary (e.g. `pre1_seq` and absent):
    //    MUST omit ALL events < history_visible_from_seq and deliver ONLY >= history_visible_from_seq!
    let mut viewer_sse = open_sse_response(
        &viewer_app,
        &room_id,
        &viewer_cookie,
        Some(&pre1_seq.to_string()),
    )
    .await;
    assert_eq!(viewer_sse.status(), StatusCode::OK);
    let initial_frames =
        read_sse_frames_until(viewer_sse.body_mut(), 3, Duration::from_secs(2)).await;
    assert!(
        !initial_frames.is_empty(),
        "viewer should receive post-join event(s)"
    );
    for frame in &initial_frames {
        let seq = frame.id.expect("durable frame id");
        assert!(
            seq >= viewer_boundary,
            "SSE leaked pre-boundary event seq {seq} < history_visible_from_seq {viewer_boundary}: {frame:?}"
        );
    }
    assert!(
        initial_frames
            .iter()
            .any(|f| f.event == "message.created" && f.id == Some(post_msg_seq)),
        "viewer must receive the post-join message.created event: {initial_frames:?}"
    );

    // 6. While viewer's SSE stream is STILL OPEN, owner removes viewer!
    let (rem_status, _, rem_body) = send_json(
        &app,
        Method::DELETE,
        &format!("/api/v1/rooms/{room_id}/members/{VIEWER_ID}"),
        Some(&owner_cookie),
        Some(
            json!({
                "expected_roster_revision": post_join_roster_rev,
                "reason": "Review window ended",
                "idempotency_key": "idem-remove-viewer-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(rem_status, StatusCode::OK, "remove viewer: {rem_body}");

    // Active SSE stream MUST immediately emit `reset` (`reason: "authorization_changed"`) and close!
    let revocation_frames =
        read_sse_frames_until(viewer_sse.body_mut(), 1, Duration::from_secs(2)).await;
    assert_eq!(
        revocation_frames.len(),
        1,
        "expected single terminal reset frame after removal, got {revocation_frames:?}"
    );
    assert_eq!(revocation_frames[0].event, "reset");
    assert_eq!(revocation_frames[0].id, None);
    assert_eq!(revocation_frames[0].data["required"], true);
    assert_eq!(revocation_frames[0].data["reason"], "authorization_changed");
    assert_eq!(
        revocation_frames[0].data["snapshot_url"],
        format!("/api/v1/rooms/{room_id}/snapshot")
    );
    // Stream must be closed after reset.
    let trailing = tokio::time::timeout(Duration::from_millis(250), viewer_sse.body_mut().frame())
        .await
        .expect("stream must close promptly");
    assert!(trailing.is_none(), "SSE stream must terminate after reset");

    // Subsequent SSE, room lifecycle detail, message, and turn reads are ALL blocked!
    let reconnect = open_sse_response(&viewer_app, &room_id, &viewer_cookie, None).await;
    assert_eq!(reconnect.status(), StatusCode::FORBIDDEN);
    let (room_read_status, _, _) = send_json(
        &viewer_app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}"),
        Some(&viewer_cookie),
        None,
    )
    .await;
    assert_eq!(room_read_status, StatusCode::FORBIDDEN);
    let (msg_read_status, _, _) = send_json(
        &viewer_app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&viewer_cookie),
        None,
    )
    .await;
    assert_eq!(msg_read_status, StatusCode::FORBIDDEN);
    let (turns_read_status, _, _) = send_json(
        &viewer_app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/turns"),
        Some(&viewer_cookie),
        None,
    )
    .await;
    assert_eq!(turns_read_status, StatusCode::FORBIDDEN);

    // 7. Temporary room expiry during an active SSE connection immediately emits
    //    `reset` (`reason: "authorization_changed"`) and closes, blocking subsequent reads.
    let (temp_status, _, temp_created) = send_json(
        &app,
        Method::POST,
        "/api/v1/rooms",
        Some(&owner_cookie),
        Some(
            json!({
                "title": "Ephemeral Desk Scratchpad",
                "profile": "general",
                "room_kind": "temporary",
                "ttl_hours": 1,
                "acknowledge_temporary_exceptions": true,
                "idempotency_key": "idem-create-temp-expiry-sse"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(temp_status, StatusCode::CREATED);
    let temp_room_id = temp_created["room"]["room_id"]
        .as_str()
        .expect("temp room id")
        .to_owned();
    let expires_at_str = temp_created["policy"]["expires_at"]
        .as_str()
        .expect("expires_at")
        .to_owned();
    let expires_at_dt = DateTime::parse_from_rfc3339(&expires_at_str)
        .expect("valid expires_at")
        .with_timezone(&Utc);

    // Test both explicit expiry via RoomLifecycleStore::expire_temporary_room (dispatched to SSE)
    // and deterministic wall-clock expiry via SseService::with_timing.
    let mut active_temp_sse = open_sse_response(&app, &temp_room_id, &owner_cookie, None).await;
    assert_eq!(active_temp_sse.status(), StatusCode::OK);
    // Drain initial room.updated frame.
    let initial_temp_frames =
        read_sse_frames_until(active_temp_sse.body_mut(), 1, Duration::from_secs(2)).await;
    assert_eq!(initial_temp_frames.len(), 1);

    let after_expiry_str =
        (expires_at_dt + chrono::Duration::seconds(5)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let lifecycle_store = RoomLifecycleStore::new(pool.clone());
    let parsed_temp_room_id = RoomId::parse(temp_room_id.clone()).expect("temp room id");
    lifecycle_store
        .expire_temporary_room(&parsed_temp_room_id, &after_expiry_str, None)
        .await
        .expect("expire temporary room");

    // Active SSE stream receives `reset (reason: authorization_changed)` and closes!
    let expiry_frames =
        read_sse_frames_until(active_temp_sse.body_mut(), 1, Duration::from_secs(2)).await;
    assert_eq!(expiry_frames.len(), 1, "expiry frames: {expiry_frames:?}");
    assert_eq!(expiry_frames[0].event, "reset");
    assert_eq!(expiry_frames[0].data["reason"], "authorization_changed");
    let expiry_end = tokio::time::timeout(
        Duration::from_millis(250),
        active_temp_sse.body_mut().frame(),
    )
    .await
    .expect("temp stream closes");
    assert!(expiry_end.is_none());

    // Subsequent SSE subscribe and message reads fail closed with 403, while tombstone is readable.
    let expired_sse_reconnect = open_sse_response(&app, &temp_room_id, &owner_cookie, None).await;
    assert_eq!(expired_sse_reconnect.status(), StatusCode::FORBIDDEN);
    let (expired_msgs, _, _) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/rooms/{temp_room_id}/messages"),
        Some(&owner_cookie),
        None,
    )
    .await;
    assert_eq!(expired_msgs, StatusCode::FORBIDDEN);
    let (tomb_status, _, tomb_body) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/rooms/{temp_room_id}/tombstone"),
        Some(&owner_cookie),
        None,
    )
    .await;
    assert_eq!(tomb_status, StatusCode::OK, "tombstone: {tomb_body}");
    assert_eq!(tomb_body["room_id"], temp_room_id);

    // Also verify clock-driven expiry on an active RoomEventStream even before sweep runs.
    let (temp2_status, _, temp2_created) = send_json(
        &app,
        Method::POST,
        "/api/v1/rooms",
        Some(&owner_cookie),
        Some(
            json!({
                "title": "Clock Expiry Room",
                "profile": "general",
                "room_kind": "temporary",
                "ttl_hours": 1,
                "acknowledge_temporary_exceptions": true,
                "idempotency_key": "idem-create-temp-clock-02"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(temp2_status, StatusCode::CREATED);
    let temp2_id = RoomId::parse(
        temp2_created["room"]["room_id"]
            .as_str()
            .expect("temp2 id")
            .to_owned(),
    )
    .expect("room id");
    let temp2_exp = DateTime::parse_from_rfc3339(
        temp2_created["policy"]["expires_at"]
            .as_str()
            .expect("expires_at"),
    )
    .expect("parse expires_at")
    .with_timezone(&Utc);
    let clock = Arc::new(ControllableClock::new(
        temp2_exp - chrono::Duration::seconds(30),
    ));
    let clock_sse = SseService::with_timing(
        EventStore::new(pool.clone()),
        Duration::from_millis(40),
        clock.clone(),
    );
    let owner_pid = PrincipalId::parse(OWNER_ID).expect("owner");
    let mut stream = clock_sse
        .subscribe(&owner_pid, &temp2_id, None)
        .await
        .expect("subscribe before expiry");
    // Drain initial room.updated event.
    let first = stream.next_frame().await.expect("initial event");
    assert_eq!(first.event(), "room.updated");
    // Advance clock past expires_at!
    clock.set(temp2_exp + chrono::Duration::seconds(1));
    let reset = tokio::time::timeout(Duration::from_secs(2), stream.next_frame())
        .await
        .expect("timely clock expiry reset")
        .expect("reset frame");
    assert_eq!(reset.event(), "reset");
    assert_eq!(reset.data()["reason"], "authorization_changed");
    assert!(stream.next_frame().await.is_none());
}

// ============================================================================
// Test 4: Server restart + idempotent retry + replay_expired reset +
//         snapshot polling & resumed SSE convergence above watermark.event_seq
// ============================================================================

#[tokio::test]
async fn restart_idempotent_retry_and_replay_expired_converge_identically_without_duplicates() {
    let dir = scratch_dir("restart-convergence");
    let config = synthetic_config(&dir);
    let owner_secret_1 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let owner_secret_2 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    // --- Server Instance 1 ---
    let (room_id, roster_rev, policy_rev, m1_id, m1_turn_id, m1_run_id, m2_id, seq_after_m2) = {
        let (prepared, pool) = init_test_services(&config).await;
        seed_test_principals(&pool).await;
        let services = prepared
            .with_auto_scheduler_enabled(false)
            .start_dispatcher();
        let auth = AuthState::from_bootstrap_secret(owner_secret_1, Mode::Synthetic);
        let app = router_with_auth_and_services(
            config.clone(),
            LiveDependencies::default(),
            auth,
            services,
        );
        let cookie = obtain_cookie(&app, owner_secret_1).await;

        let (create_status, _, created) = send_json(
            &app,
            Method::POST,
            "/api/v1/rooms",
            Some(&cookie),
            Some(
                json!({
                    "title": "Restart Convergence Room",
                    "profile": "general",
                    "room_kind": "persistent",
                    "initial_bot_principal_ids": [QUILL_ID],
                    "idempotency_key": "idem-restart-room-01"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(create_status, StatusCode::CREATED);
        let room_id = created["room"]["room_id"]
            .as_str()
            .expect("room_id")
            .to_owned();
        let roster_rev = created["policy"]["roster_revision"]
            .as_u64()
            .expect("roster_rev");
        let policy_rev = created["policy"]["policy_revision"]
            .as_u64()
            .expect("policy_rev");

        // Send M1 addressing QUILL (creates 1 message + 1 turn + 1 bot run).
        let (m1_status, _, m1_body) = send_json(
            &app,
            Method::POST,
            &format!("/api/v1/rooms/{room_id}/messages"),
            Some(&cookie),
            Some(
                json!({
                    "body": "Summarize Q3 revenue quality",
                    "addressing": {
                        "mode": "explicit_selection",
                        "selected_principal_ids": [QUILL_ID]
                    },
                    "expected_roster_revision": roster_rev,
                    "expected_policy_revision": policy_rev,
                    "idempotency_key": "idem-restart-send-m1"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(m1_status, StatusCode::CREATED, "m1: {m1_body}");
        let m1_id = m1_body["contribution"]["contribution_id"]
            .as_str()
            .expect("m1 id")
            .to_owned();
        let m1_turn_id = m1_body["turn"]["turn_id"]
            .as_str()
            .expect("m1 turn")
            .to_owned();
        let m1_run_id = m1_body["turn"]["runs"][0]["run_id"]
            .as_str()
            .expect("m1 run")
            .to_owned();

        // Mark M1 read, then send M2 (no bots) so unread counts are deterministic.
        let m1_seq = m1_body["watermark"]["event_seq"].as_u64().expect("m1 seq");
        let (rs_status, _, _) = send_json(
            &app,
            Method::PUT,
            &format!("/api/v1/rooms/{room_id}/read-state"),
            Some(&cookie),
            Some(json!({ "last_read_seq": m1_seq }).to_string()),
        )
        .await;
        assert_eq!(rs_status, StatusCode::OK);

        let (m2_status, _, m2_body) = send_json(
            &app,
            Method::POST,
            &format!("/api/v1/rooms/{room_id}/messages"),
            Some(&cookie),
            Some(
                json!({
                    "body": "Follow-up note before restart",
                    "addressing": { "mode": "default_policy" },
                    "expected_roster_revision": roster_rev,
                    "expected_policy_revision": policy_rev,
                    "idempotency_key": "idem-restart-send-m2"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(m2_status, StatusCode::CREATED);
        let m2_id = m2_body["contribution"]["contribution_id"]
            .as_str()
            .expect("m2 id")
            .to_owned();
        let seq_after_m2 = m2_body["watermark"]["event_seq"]
            .as_i64()
            .expect("seq after m2");
        // Wait briefly for Instance 1's dispatcher to advance its durable cursor through M2
        // before shutdown (retention pruning in production only prunes already-dispatched history).
        for _ in 0..40 {
            let dispatched: Option<i64> = sqlx::query_scalar(
                "SELECT last_dispatched_sequence FROM event_dispatch_cursors WHERE room_id = ?",
            )
            .bind(&room_id)
            .fetch_optional(&pool)
            .await
            .expect("dispatch cursor");
            if dispatched.unwrap_or(0) >= seq_after_m2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        pool.close().await;
        (
            room_id,
            roster_rev,
            policy_rev,
            m1_id,
            m1_turn_id,
            m1_run_id,
            m2_id,
            seq_after_m2,
        )
    };

    // --- Simulate Server Restart + Replay Retention Expiry ---
    let (prepared2, pool2) = init_test_services(&config).await;
    // Prune durable_events up to seq_after_m2 - 1 so Last-Event-ID: 1 triggers `replay_expired`.
    sqlx::query("DELETE FROM durable_events WHERE room_id = ? AND room_sequence < ?")
        .bind(&room_id)
        .bind(seq_after_m2)
        .execute(&pool2)
        .await
        .expect("prune expired replay history");

    let services2 = prepared2
        .with_auto_scheduler_enabled(false)
        .start_dispatcher();
    let auth2 = AuthState::from_bootstrap_secret(owner_secret_2, Mode::Synthetic);
    let app2 = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        auth2,
        services2,
    );
    let cookie2 = obtain_cookie(&app2, owner_secret_2).await;

    // 1. Client retries idempotent send M1 after server restart -> ZERO duplicates!
    let (retry_status, _, retry_body) = send_json(
        &app2,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&cookie2),
        Some(
            json!({
                "body": "Summarize Q3 revenue quality",
                "addressing": {
                    "mode": "explicit_selection",
                    "selected_principal_ids": [QUILL_ID]
                },
                "expected_roster_revision": roster_rev,
                "expected_policy_revision": policy_rev,
                "idempotency_key": "idem-restart-send-m1"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        retry_status,
        StatusCode::CREATED,
        "idempotent replay must return 201 Created with idempotent_replay=true: {retry_body}"
    );
    assert_eq!(retry_body["idempotent_replay"], true);
    assert_eq!(retry_body["contribution"]["contribution_id"], m1_id);
    assert_eq!(retry_body["turn"]["turn_id"], m1_turn_id);
    assert_eq!(retry_body["turn"]["runs"][0]["run_id"], m1_run_id);

    // 2. Client reconnects SSE with stale Last-Event-ID: 1 -> receives `reset (replay_expired)`.
    let mut expired_sse = open_sse_response(&app2, &room_id, &cookie2, Some("1")).await;
    assert_eq!(expired_sse.status(), StatusCode::OK);
    let reset_frames =
        read_sse_frames_until(expired_sse.body_mut(), 1, Duration::from_secs(2)).await;
    assert_eq!(reset_frames.len(), 1);
    assert_eq!(reset_frames[0].event, "reset");
    assert_eq!(reset_frames[0].data["required"], true);
    assert_eq!(reset_frames[0].data["reason"], "replay_expired");
    assert_eq!(
        reset_frames[0].data["snapshot_url"],
        format!("/api/v1/rooms/{room_id}/snapshot")
    );
    let closed = tokio::time::timeout(Duration::from_millis(250), expired_sse.body_mut().frame())
        .await
        .expect("reset closes");
    assert!(closed.is_none());

    // 3. Client falls back to authoritative snapshot polling (`messages`, `turns`, `read-state`),
    //    captures `watermark.event_seq`, and resumes SSE above that watermark!
    let (poll_msgs_status, _, poll_msgs) = send_json(
        &app2,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&cookie2),
        None,
    )
    .await;
    assert_eq!(poll_msgs_status, StatusCode::OK);
    let poll_items = poll_msgs["items"].as_array().expect("items");
    assert_eq!(poll_items.len(), 2, "zero duplicate messages after retry");
    assert_eq!(poll_items[0]["contribution_id"], m1_id);
    assert_eq!(poll_items[1]["contribution_id"], m2_id);
    let watermark_seq = poll_msgs["watermark"]["event_seq"]
        .as_i64()
        .expect("watermark.event_seq");

    let (poll_turns_status, _, poll_turns) = send_json(
        &app2,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/turns"),
        Some(&cookie2),
        None,
    )
    .await;
    assert_eq!(poll_turns_status, StatusCode::OK);
    assert_eq!(
        poll_turns["turns"].as_array().expect("turns").len(),
        1,
        "zero duplicate turns/executions after retry"
    );
    let polled_turn_status = poll_turns["turns"][0]["status"]
        .as_str()
        .expect("status")
        .to_owned();

    let (poll_rs_status, _, poll_rs) = send_json(
        &app2,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/read-state"),
        Some(&cookie2),
        None,
    )
    .await;
    assert_eq!(poll_rs_status, StatusCode::OK);
    let unread_before_m3 = (
        poll_rs["unread_counts"]["unread_replies"]
            .as_u64()
            .expect("unread_replies"),
        poll_rs["unread_counts"]["unread_mentions"]
            .as_u64()
            .expect("unread_mentions"),
        poll_rs["unread_counts"]["unread_approvals"]
            .as_u64()
            .expect("unread_approvals"),
    );

    // Resume SSE strictly above `watermark.event_seq`.
    let mut resumed_sse =
        open_sse_response(&app2, &room_id, &cookie2, Some(&watermark_seq.to_string())).await;
    assert_eq!(resumed_sse.status(), StatusCode::OK);

    // Commit M3 after resume; verify resumed SSE delivers ONLY seq > watermark_seq.
    let (m3_status, _, m3_body) = send_json(
        &app2,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&cookie2),
        Some(
            json!({
                "body": "Post-recovery live message M3",
                "addressing": { "mode": "default_policy" },
                "expected_roster_revision": roster_rev,
                "expected_policy_revision": policy_rev,
                "idempotency_key": "idem-restart-send-m3"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(m3_status, StatusCode::CREATED, "m3: {m3_body}");
    let m3_id = m3_body["contribution"]["contribution_id"]
        .as_str()
        .expect("m3 id")
        .to_owned();
    let m3_seq = m3_body["watermark"]["event_seq"].as_i64().expect("m3 seq");

    let live_frames =
        read_sse_frames_until(resumed_sse.body_mut(), 1, Duration::from_secs(2)).await;
    assert_eq!(
        live_frames.len(),
        1,
        "expected 1 live frame above watermark"
    );
    assert_eq!(live_frames[0].id, Some(m3_seq));
    assert!(m3_seq > watermark_seq);
    assert_eq!(live_frames[0].event, "message.created");
    assert_eq!(live_frames[0].data["payload"]["contribution_id"], m3_id);

    // 4. Reconcile client state (snapshot at watermark + live SSE above watermark) and
    //    assert exact convergence with fresh snapshot polling!
    let mut converged_ids: Vec<String> = poll_items
        .iter()
        .map(|item| item["contribution_id"].as_str().expect("id").to_owned())
        .collect();
    for frame in &live_frames {
        if frame.event == "message.created" {
            let cid = frame.data["payload"]["contribution_id"]
                .as_str()
                .expect("cid")
                .to_owned();
            if !converged_ids.contains(&cid) {
                converged_ids.push(cid);
            }
        }
    }

    let (_, _, final_msgs) = send_json(
        &app2,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&cookie2),
        None,
    )
    .await;
    let final_ids: Vec<String> = final_msgs["items"]
        .as_array()
        .expect("final items")
        .iter()
        .map(|item| item["contribution_id"].as_str().expect("id").to_owned())
        .collect();
    assert_eq!(
        converged_ids, final_ids,
        "snapshot polling + resumed SSE must converge on the exact ordered transcript"
    );
    assert_eq!(final_ids, vec![m1_id, m2_id, m3_id]);

    let (_, _, final_turns) = send_json(
        &app2,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/turns"),
        Some(&cookie2),
        None,
    )
    .await;
    assert_eq!(final_turns["turns"].as_array().expect("turns").len(), 1);
    assert_eq!(final_turns["turns"][0]["status"], polled_turn_status);

    let (_, _, final_rs) = send_json(
        &app2,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/read-state"),
        Some(&cookie2),
        None,
    )
    .await;
    let unread_after_m3 = (
        final_rs["unread_counts"]["unread_replies"]
            .as_u64()
            .expect("unread_replies"),
        final_rs["unread_counts"]["unread_mentions"]
            .as_u64()
            .expect("unread_mentions"),
        final_rs["unread_counts"]["unread_approvals"]
            .as_u64()
            .expect("unread_approvals"),
    );
    // Owner authored M3 themselves so unread counts must not spuriously increment.
    assert_eq!(
        unread_after_m3, unread_before_m3,
        "separated unread counts must stay exact with zero duplicate increments"
    );
}
