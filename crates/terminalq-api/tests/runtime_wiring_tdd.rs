//! End-to-end TDD suite for `terminalq-09-runtime-live-wiring:T901`
//! (`TQ-104`, `TQ-113`, `TQ-129`).
//!
//! Proves:
//! 1. Starting the full `server.rs` application in synthetic mode wires real
//!    `TurnScheduler`, `RunExecutor` (`ContextAssembler`, `ToolBroker`,
//!    `ReadOnlyToolSuite`, `SyntheticHarnessAdapter`, `OutputValidator`,
//!    `CompletionPolicy`), and live `RuntimeCancellationRegistry` handles so
//!    `POST /api/v1/rooms/{room_id}/messages` transitions `BotRun`
//!    `queued -> running -> completed` and delivers the committed contribution
//!    over SSE.
//! 2. When a scheduled run times out (or is cancelled via
//!    `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel`), the scheduler
//!    actively cancels the in-flight future & worker tokens, fences stale late
//!    writes via `execution_generation`, and settles the turn deterministically.
//! 3. Startup recovery (`RunRecoveryStore::recover_on_restart`) transitions
//!    pre-existing `running` `bot_runs` and stale `bot_run_leases` to
//!    `interrupted`/`uncertain` on boot without initiating executions.
//! 4. Bounded background lifecycle sweeps (temporary-room expiry, `PurgeWorker`
//!    across all 7 surfaces, and `idempotency_records` TTL pruning) execute
//!    concurrently without blocking live API requests and shut down cleanly
//!    when the server stops.

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::Body;
use axum::http::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, SecondsFormat, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use terminalq_api::auth::{AuthState, LOCAL_OWNER_PRINCIPAL_ID};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::runtime_routes::{
    ActiveHarnessEntry, ActiveWorkerEntry, RuntimeCancellationRegistry,
};
use terminalq_api::runtime_wiring::{
    LifecycleMaintenanceConfig, run_maintenance_tick, run_startup_recovery,
};
use terminalq_api::server::{
    PreparedServerServices, bind, initialize_services_with_preferences,
    router_with_auth_and_services, serve_on_with_auth_and_services_graceful,
};
use terminalq_domain::bot::{
    BotCapability, BotId, BotOutputType, HarnessId, ModelSelection, ToolId,
};
use terminalq_domain::bot_run::{BotRunId, TurnBudget, TurnId};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::PolicyMode;
use terminalq_domain::room::RoomId;
use terminalq_runtime::harness::{
    DEFAULT_LOCAL_ANVIL_HARNESS_ID, DEFAULT_SYNTHETIC_HARNESS_ID, default_synthetic_model,
};
use terminalq_runtime::scheduler::{
    BotExecutionOutcome, BoxedExecutionFuture, CoordinatorSynthesisPolicy, IsolatedRunContext,
    RunLifecycleHandle, ScheduledBotExecutor, SchedulerConfig,
};
use terminalq_runtime::tools::{
    TOOL_ID_DETERMINISTIC_CALCULATE, TOOL_ID_DOCUMENT_RETRIEVE, TOOL_ID_PORTFOLIO_INSPECT,
};
use terminalq_store::bot_runs::{
    AcquireLeaseCommand, BotRunStore, CreateRootRunCommand, EventCauseKind, ExecutionMode,
    TransitionBotRunCommand,
};
use terminalq_store::preferences::PreferenceStore;
use terminalq_store::runtime_bots::{
    ProcessingDestinationKind, ProcessingDestinationRecord, ProcessingPolicyRecord,
    RegisterBotCommand, RuntimeBotStore, UpsertBotRoomGrantCommand,
};
use terminalq_store::startup;
use terminalq_store::turns::{CompleteRunAndPublishCommand, TurnStore, TurnStoreError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, oneshot};
use tower::ServiceExt;

const QUILL_ID: &str = "prn_bot_quill";
const VIGIL_ID: &str = "prn_bot_vigil";

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new(label: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "terminalq-runtime-wiring-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create scratch dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn synthetic_config(root: &Path) -> AppConfig {
    let config = AppConfig::new(root, Mode::Synthetic);
    std::fs::create_dir_all(config.active_root()).expect("create synthetic root");
    config
}

async fn init_test_services(config: &AppConfig) -> (PreparedServerServices, SqlitePool) {
    let pool = startup::open_local(&config.store_path(), true)
        .await
        .expect("open synthetic store");
    let prefs = PreferenceStore::new(pool.clone());
    let prepared = initialize_services_with_preferences(config, prefs)
        .await
        .expect("initialize_services_with_preferences");
    (prepared, pool)
}

async fn seed_bot_principals(pool: &SqlitePool) {
    sqlx::raw_sql(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_bot_quill', 'bot', 'QUILL', '2026-01-10T08:00:00Z'),
             ('prn_bot_vigil', 'bot', 'VIGIL', '2026-01-10T08:00:00Z');",
    )
    .execute(pool)
    .await
    .expect("seed bot principals");
}

async fn obtain_cookie(app: &Router, secret: &str) -> String {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/session/bootstrap")
        .header(HOST, "127.0.0.1:8787")
        .header(ORIGIN, "http://127.0.0.1:8787")
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "secret": secret }).to_string()))
        .expect("bootstrap request");
    let resp = app.clone().oneshot(req).await.expect("bootstrap response");
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp
        .headers()
        .get(SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("set-cookie header");
    raw.split(';').next().expect("cookie kv").to_owned()
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    body: Option<String>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(HOST, "127.0.0.1:8787");
    if !matches!(method, Method::GET | Method::HEAD) {
        builder = builder.header(ORIGIN, "http://127.0.0.1:8787");
    }
    if let Some(c) = cookie {
        builder = builder.header(COOKIE, c);
    }
    let req = match body {
        Some(payload) => builder
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(payload))
            .expect("json request"),
        None => builder.body(Body::empty()).expect("empty request"),
    };
    let resp = app.clone().oneshot(req).await.expect("http response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    (status, value)
}

#[derive(Debug, Clone)]
struct SseFrame {
    event: String,
    data: Value,
}

async fn open_sse(app: &Router, room_id: &str, cookie: &str) -> axum::response::Response {
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/v1/rooms/{room_id}/events"))
        .header(HOST, "127.0.0.1:8787")
        .header(COOKIE, cookie)
        .body(Body::empty())
        .expect("sse request");
    app.clone().oneshot(req).await.expect("sse response")
}

async fn read_sse_until_event_matching<F>(
    body: &mut Body,
    timeout: Duration,
    mut predicate: F,
) -> Vec<SseFrame>
where
    F: FnMut(&[SseFrame]) -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = String::new();
    let mut frames = Vec::new();
    while !predicate(&frames) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Some(chunk) = frame.data_ref() {
                    buf.push_str(&String::from_utf8_lossy(chunk));
                    while let Some(idx) = buf.find("\n\n") {
                        let raw_block = buf[..idx].to_owned();
                        buf.drain(..idx + 2);
                        let mut event = String::new();
                        let mut data_lines = Vec::new();
                        for line in raw_block.lines() {
                            if let Some(val) = line.strip_prefix("event:") {
                                event = val.trim().to_owned();
                            } else if let Some(val) = line.strip_prefix("data:") {
                                data_lines.push(val.trim().to_owned());
                            }
                        }
                        if !event.is_empty() && !data_lines.is_empty() {
                            if let Ok(data) = serde_json::from_str::<Value>(&data_lines.join("\n"))
                            {
                                frames.push(SseFrame { event, data });
                            }
                        }
                    }
                }
            }
            Ok(Some(Err(_))) | Ok(None) | Err(_) => break,
        }
    }
    frames
}

// ============================================================================
// Test 1: Full synthetic server wires TurnScheduler + RunExecutor -> SSE
// ============================================================================

#[tokio::test]
async fn synthetic_server_wires_turn_scheduler_run_executor_and_streams_bot_reply_over_sse() {
    let scratch = ScratchDir::new("e2e-synthetic");
    let config = synthetic_config(scratch.path());
    let (prepared, pool) = init_test_services(&config).await;
    seed_bot_principals(&pool).await;

    let services = prepared.start_dispatcher();
    let secret = "1111111111111111111111111111111111111111111111111111111111111111";
    let auth = AuthState::from_bootstrap_secret(secret, Mode::Synthetic);
    let app =
        router_with_auth_and_services(config, LiveDependencies::default(), auth, services.clone());
    let cookie = obtain_cookie(&app, secret).await;

    let (create_status, created) = send_json(
        &app,
        Method::POST,
        "/api/v1/rooms",
        Some(&cookie),
        Some(
            json!({
                "title": "Live Runtime Desk",
                "profile": "general",
                "room_kind": "persistent",
                "initial_bot_principal_ids": [QUILL_ID],
                "idempotency_key": "idem-wiring-room-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(create_status, StatusCode::CREATED, "create room: {created}");
    let room_id = created["room"]["room_id"]
        .as_str()
        .expect("room_id")
        .to_owned();
    let roster_rev = created["policy"]["roster_revision"]
        .as_u64()
        .expect("roster_revision");
    let policy_rev = created["policy"]["policy_revision"]
        .as_u64()
        .expect("policy_revision");

    // Subscribe to live room SSE before posting the message.
    let mut sse_resp = open_sse(&app, &room_id, &cookie).await;
    assert_eq!(sse_resp.status(), StatusCode::OK);

    // Post a message addressing QUILL. Zero manual TurnScheduler/RunExecutor calls!
    let (msg_status, msg_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&cookie),
        Some(
            json!({
                "body": "Review the latest room context and publish a grounded brief.",
                "addressing": {
                    "mode": "explicit_selection",
                    "selected_principal_ids": [QUILL_ID]
                },
                "expected_roster_revision": roster_rev,
                "expected_policy_revision": policy_rev,
                "idempotency_key": "idem-wiring-msg-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(msg_status, StatusCode::CREATED, "post message: {msg_body}");
    let turn_id = msg_body["turn"]["turn_id"]
        .as_str()
        .expect("turn_id")
        .to_owned();
    let run_id = msg_body["turn"]["runs"][0]["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();

    // Wait for the wired TurnScheduler + RunExecutor to settle the turn to `complete`.
    let mut settled_turn = Value::Null;
    for _ in 0..80 {
        let (st, turn_json) = send_json(
            &app,
            Method::GET,
            &format!("/api/v1/rooms/{room_id}/turns/{turn_id}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        if turn_json["status"].as_str() == Some("complete") {
            settled_turn = turn_json;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        settled_turn["status"].as_str(),
        Some("complete"),
        "wired TurnScheduler must complete the turn automatically: {settled_turn}"
    );
    assert_eq!(
        settled_turn["runs"][0]["status"].as_str(),
        Some("completed")
    );
    let bot_contribution_id = settled_turn["runs"][0]["contribution_id"]
        .as_str()
        .expect("committed bot contribution_id")
        .to_owned();

    // Verify the PRD-03 BotRunStore record executed via RunExecutor with synthetic harness.
    let (run_st, run_detail) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/runs/{run_id}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(run_st, StatusCode::OK, "get runtime bot run: {run_detail}");
    assert_eq!(run_detail["run"]["status"].as_str(), Some("completed"));
    assert_eq!(
        run_detail["run"]["selected_harness_id"].as_str(),
        Some(DEFAULT_SYNTHETIC_HARNESS_ID)
    );
    assert_eq!(
        run_detail["run"]["actual_harness_id"].as_str(),
        Some(DEFAULT_SYNTHETIC_HARNESS_ID)
    );

    // Verify the committed bot contribution arrived over the live SSE stream.
    let sse_frames =
        read_sse_until_event_matching(sse_resp.body_mut(), Duration::from_secs(3), |frames| {
            frames.iter().any(|frame| {
                frame.event == "message.created"
                    && frame.data.to_string().contains(&bot_contribution_id)
            })
        })
        .await;
    assert!(
        sse_frames.iter().any(|frame| {
            frame.event == "message.created"
                && frame.data.to_string().contains(&bot_contribution_id)
        }),
        "SSE stream must deliver committed bot contribution {bot_contribution_id}; observed: {sse_frames:?}"
    );

    // Clean shutdown stops all background tasks without panics or leaked handles.
    services.shutdown().await;
    assert!(services.background_workers_stopped());
}

// ============================================================================
// Test 2: Timeout active cancellation, generation fencing, and API cancel
// ============================================================================

struct InstrumentedCancelExecutor {
    registry: RuntimeCancellationRegistry,
    harness_cancelled: Arc<AtomicBool>,
    worker_cancelled: Arc<AtomicBool>,
    detached_stopped: Arc<Notify>,
    captured_run: Arc<Mutex<Option<(RoomId, String, u64)>>>,
}

impl ScheduledBotExecutor for InstrumentedCancelExecutor {
    fn execute(
        &self,
        ctx: IsolatedRunContext,
        lifecycle: RunLifecycleHandle,
    ) -> BoxedExecutionFuture {
        let registry = self.registry.clone();
        let harness_cancelled = Arc::clone(&self.harness_cancelled);
        let worker_cancelled = Arc::clone(&self.worker_cancelled);
        let detached_stopped = Arc::clone(&self.detached_stopped);
        let captured_run = Arc::clone(&self.captured_run);
        Box::pin(async move {
            let run_id = BotRunId::parse(&ctx.run_id).expect("run_id");
            let turn_id = TurnId::parse(&ctx.turn_id).expect("turn_id");
            let bot_id = BotId::parse("bot_quill").expect("bot_id");
            let worker_id = format!("wrk_{}", ctx.run_id);

            registry.register_harness(ActiveHarnessEntry {
                run_id: run_id.clone(),
                root_run_id: run_id.clone(),
                turn_id: turn_id.clone(),
                room_id: ctx.room_id.clone(),
                bot_id: bot_id.clone(),
                handle: lifecycle.cancel_handle().clone(),
            });
            registry.register_worker(ActiveWorkerEntry {
                worker_id: worker_id.clone(),
                tool_call_id: None,
                run_id: run_id.clone(),
                root_run_id: run_id.clone(),
                turn_id,
                room_id: ctx.room_id.clone(),
                bot_id,
                token: lifecycle.worker_cancel_token(),
            });

            struct UnregGuard {
                registry: RuntimeCancellationRegistry,
                run_id: BotRunId,
                worker_id: String,
            }
            impl Drop for UnregGuard {
                fn drop(&mut self) {
                    self.registry.unregister_harness(&self.run_id);
                    self.registry.unregister_worker(&self.worker_id);
                }
            }
            let _guard = UnregGuard {
                registry,
                run_id,
                worker_id,
            };

            *captured_run.lock().unwrap() = Some((
                ctx.room_id.clone(),
                ctx.run_id.clone(),
                ctx.execution_generation,
            ));

            let mut cancel_token = lifecycle.cancel_token();
            let worker_token = lifecycle.worker_cancel_token();
            tokio::spawn(async move {
                let _reason = cancel_token.cancelled().await;
                harness_cancelled.store(true, Ordering::SeqCst);
                if worker_token.is_cancelled() {
                    worker_cancelled.store(true, Ordering::SeqCst);
                }
                detached_stopped.notify_waiters();
            });

            let reason = lifecycle.cancelled().await;
            BotExecutionOutcome::Cancelled { detail: reason }
        })
    }
}

#[tokio::test]
async fn server_timeout_cancels_in_flight_future_fences_stale_writes_and_handles_api_cancel() {
    let scratch = ScratchDir::new("timeout-and-cancel");
    let config = synthetic_config(scratch.path());
    let (prepared, pool) = init_test_services(&config).await;
    seed_bot_principals(&pool).await;

    let harness_cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = Arc::new(AtomicBool::new(false));
    let detached_stopped = Arc::new(Notify::new());
    let captured_run = Arc::new(Mutex::new(None));

    let executor = Arc::new(InstrumentedCancelExecutor {
        registry: prepared.runtime_cancellation_registry().clone(),
        harness_cancelled: Arc::clone(&harness_cancelled),
        worker_cancelled: Arc::clone(&worker_cancelled),
        detached_stopped: Arc::clone(&detached_stopped),
        captured_run: Arc::clone(&captured_run),
    });

    // Part A: Short wall-clock timeout cancels in-flight future & fences stale writes.
    let services = prepared
        .with_runtime_executor(executor)
        .with_scheduler_config(SchedulerConfig {
            wall_timeout_override: Some(Duration::from_millis(80)),
            coordinator_synthesis_policy: CoordinatorSynthesisPolicy::OnlyWhenCoordinatorPlanned,
        })
        .start_dispatcher();

    let secret = "2222222222222222222222222222222222222222222222222222222222222222";
    let auth = AuthState::from_bootstrap_secret(secret, Mode::Synthetic);
    let app = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        auth,
        services.clone(),
    );
    let cookie = obtain_cookie(&app, secret).await;

    let (room_st, room_body) = send_json(
        &app,
        Method::POST,
        "/api/v1/rooms",
        Some(&cookie),
        Some(
            json!({
                "title": "Timeout Fencing Desk",
                "profile": "general",
                "room_kind": "persistent",
                "initial_bot_principal_ids": [QUILL_ID],
                "idempotency_key": "idem-timeout-room-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(room_st, StatusCode::CREATED);
    let room_id = room_body["room"]["room_id"]
        .as_str()
        .expect("room_id")
        .to_owned();
    let roster_rev = room_body["policy"]["roster_revision"]
        .as_u64()
        .expect("roster_rev");
    let policy_rev = room_body["policy"]["policy_revision"]
        .as_u64()
        .expect("policy_rev");

    let (msg_st, msg_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&cookie),
        Some(
            json!({
                "body": "Trigger a run that exceeds wall timeout.",
                "addressing": {
                    "mode": "explicit_selection",
                    "selected_principal_ids": [QUILL_ID]
                },
                "expected_roster_revision": roster_rev,
                "expected_policy_revision": policy_rev,
                "idempotency_key": "idem-timeout-msg-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(msg_st, StatusCode::CREATED);
    let turn_id = msg_body["turn"]["turn_id"]
        .as_str()
        .expect("turn_id")
        .to_owned();

    // Wait for the turn to settle deterministically as `failed` (`timed_out`).
    let mut settled_turn = Value::Null;
    for _ in 0..80 {
        let (st, turn_json) = send_json(
            &app,
            Method::GET,
            &format!("/api/v1/rooms/{room_id}/turns/{turn_id}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        if turn_json["status"].as_str() == Some("failed") {
            settled_turn = turn_json;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(settled_turn["status"].as_str(), Some("failed"));
    assert_eq!(
        settled_turn["runs"][0]["status"].as_str(),
        Some("timed_out")
    );
    assert_eq!(
        settled_turn["runs"][0]["execution_generation"].as_u64(),
        Some(2)
    );
    assert_eq!(
        settled_turn["missing_contributions"][0]["reason"].as_str(),
        Some("timed_out")
    );

    // Detached worker observed both harness and worker cancellation signals.
    if !harness_cancelled.load(Ordering::SeqCst) || !worker_cancelled.load(Ordering::SeqCst) {
        tokio::time::timeout(Duration::from_secs(2), detached_stopped.notified())
            .await
            .expect("timeout must actively cancel in-flight harness and worker tokens");
    }
    assert!(harness_cancelled.load(Ordering::SeqCst));
    assert!(worker_cancelled.load(Ordering::SeqCst));

    // Stale late write with pre-timeout generation (1) is fenced fail-closed.
    let (cap_room, cap_run_id, stale_gen) = captured_run
        .lock()
        .unwrap()
        .clone()
        .expect("captured timed-out run");
    assert_eq!(stale_gen, 1);
    let now_rfc3339 =
        DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Secs, true);
    let stale_result = TurnStore::new(pool.clone())
        .complete_run_and_publish(CompleteRunAndPublishCommand {
            room_id: cap_room,
            run_id: cap_run_id,
            expected_execution_generation: stale_gen,
            kind: terminalq_store::messages::BotContributionKind::Dispatch,
            title: "Stale Late Output".to_owned(),
            summary: "Must be rejected".to_owned(),
            body: "Stale output after timeout must never be persisted.".to_owned(),
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: Some(120),
            latency_display: None,
            query: None,
            tool_calls_used: 0,
            tokens_used: 12,
            elapsed_ms: 120,
            requires_private_disclosure: false,
            disclosure: None,
            now: now_rfc3339,
        })
        .await;
    assert!(
        matches!(
            stale_result,
            Err(TurnStoreError::StaleExecutionGeneration {
                expected: 1,
                actual: 2,
                ..
            })
        ),
        "stale write after timeout must fail with StaleExecutionGeneration: {stale_result:?}"
    );

    // Confirm zero phantom bot replies exist in room messages.
    let (msgs_st, msgs_body) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/messages"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(msgs_st, StatusCode::OK);
    assert_eq!(
        msgs_body["items"].as_array().expect("items").len(),
        1,
        "only the triggering human message may exist after fenced timeout"
    );

    services.shutdown().await;
    assert!(services.background_workers_stopped());

    // Part B: Active API cancellation via `POST /runs/{run_id}/cancel` signals
    // registered harness/worker handles and settles cleanly without orphans.
    let scratch_b = ScratchDir::new("api-cancel");
    let config_b = synthetic_config(scratch_b.path());
    let (prepared_b, pool_b) = init_test_services(&config_b).await;
    seed_bot_principals(&pool_b).await;

    let harness_cancelled_b = Arc::new(AtomicBool::new(false));
    let worker_cancelled_b = Arc::new(AtomicBool::new(false));
    let detached_stopped_b = Arc::new(Notify::new());
    let captured_b = Arc::new(Mutex::new(None));

    let executor_b = Arc::new(InstrumentedCancelExecutor {
        registry: prepared_b.runtime_cancellation_registry().clone(),
        harness_cancelled: Arc::clone(&harness_cancelled_b),
        worker_cancelled: Arc::clone(&worker_cancelled_b),
        detached_stopped: Arc::clone(&detached_stopped_b),
        captured_run: Arc::clone(&captured_b),
    });

    let services_b = prepared_b
        .with_runtime_executor(executor_b)
        .with_scheduler_config(SchedulerConfig {
            wall_timeout_override: Some(Duration::from_secs(30)),
            coordinator_synthesis_policy: CoordinatorSynthesisPolicy::OnlyWhenCoordinatorPlanned,
        })
        .start_dispatcher();

    let secret_b = "3333333333333333333333333333333333333333333333333333333333333333";
    let auth_b = AuthState::from_bootstrap_secret(secret_b, Mode::Synthetic);
    let app_b = router_with_auth_and_services(
        config_b,
        LiveDependencies::default(),
        auth_b,
        services_b.clone(),
    );
    let cookie_b = obtain_cookie(&app_b, secret_b).await;

    let (_, room_b) = send_json(
        &app_b,
        Method::POST,
        "/api/v1/rooms",
        Some(&cookie_b),
        Some(
            json!({
                "title": "API Cancel Desk",
                "profile": "general",
                "room_kind": "persistent",
                "initial_bot_principal_ids": [VIGIL_ID],
                "idempotency_key": "idem-cancel-room-01"
            })
            .to_string(),
        ),
    )
    .await;
    let room_b_id = room_b["room"]["room_id"].as_str().unwrap().to_owned();
    let roster_b = room_b["policy"]["roster_revision"].as_u64().unwrap();
    let policy_b = room_b["policy"]["policy_revision"].as_u64().unwrap();

    let (_, msg_b) = send_json(
        &app_b,
        Method::POST,
        &format!("/api/v1/rooms/{room_b_id}/messages"),
        Some(&cookie_b),
        Some(
            json!({
                "body": "Long running task to be cancelled via API.",
                "addressing": {
                    "mode": "explicit_selection",
                    "selected_principal_ids": [VIGIL_ID]
                },
                "expected_roster_revision": roster_b,
                "expected_policy_revision": policy_b,
                "idempotency_key": "idem-cancel-msg-01"
            })
            .to_string(),
        ),
    )
    .await;
    let turn_b_id = msg_b["turn"]["turn_id"].as_str().unwrap().to_owned();
    let run_b_id = msg_b["turn"]["runs"][0]["run_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Wait until the executor is actively running and registered in RuntimeCancellationRegistry.
    tokio::time::timeout(Duration::from_secs(2), async {
        while captured_b.lock().unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("in-flight run started");

    // Fetch current turn revision, then call POST /runs/{run_id}/cancel.
    let (_, turn_before) = send_json(
        &app_b,
        Method::GET,
        &format!("/api/v1/rooms/{room_b_id}/turns/{turn_b_id}"),
        Some(&cookie_b),
        None,
    )
    .await;
    let current_rev = turn_before["revision"].as_u64().expect("turn revision");

    let (cancel_st, cancel_body) = send_json(
        &app_b,
        Method::POST,
        &format!("/api/v1/rooms/{room_b_id}/runs/{run_b_id}/cancel"),
        Some(&cookie_b),
        Some(
            json!({
                "reason": "Owner cancelled active run",
                "expected_revision": current_rev,
                "idempotency_key": "idem-cancel-run-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(cancel_st, StatusCode::OK, "cancel run: {cancel_body}");

    if !harness_cancelled_b.load(Ordering::SeqCst) || !worker_cancelled_b.load(Ordering::SeqCst) {
        tokio::time::timeout(Duration::from_secs(2), detached_stopped_b.notified())
            .await
            .expect("API cancel must actively signal registered harness & worker handles");
    }
    assert!(harness_cancelled_b.load(Ordering::SeqCst));
    assert!(worker_cancelled_b.load(Ordering::SeqCst));

    let (_, turn_after) = send_json(
        &app_b,
        Method::GET,
        &format!("/api/v1/rooms/{room_b_id}/turns/{turn_b_id}"),
        Some(&cookie_b),
        None,
    )
    .await;
    assert_eq!(turn_after["status"].as_str(), Some("cancelled"));

    services_b.shutdown().await;
    assert!(services_b.background_workers_stopped());
}

// ============================================================================
// Test 3: Startup recovery reconciles pre-existing running BotRuns and leases
// ============================================================================

#[tokio::test]
async fn startup_recovery_reconciles_running_bot_runs_and_stale_leases_on_server_boot() {
    let scratch = ScratchDir::new("startup-recovery");
    let config = synthetic_config(scratch.path());

    // Pre-populate store with a crashed `running` BotRun and active lease BEFORE boot.
    let pool = startup::open_local(&config.store_path(), true)
        .await
        .expect("open store");
    let prefs = PreferenceStore::new(pool.clone());
    prefs.initialize().await.expect("init prefs");
    let owner_pid = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).expect("owner pid");
    prefs
        .provision_owner_principal(&owner_pid, "Local Owner", startup::SEED_CREATED_AT)
        .await
        .expect("provision owner");
    seed_bot_principals(&pool).await;

    let room_id = RoomId::parse("rm_recovery_boot").expect("room id");
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES (?, ?, 'Recovery Room', '2026-01-10T08:00:00Z')",
    )
    .bind(room_id.as_str())
    .bind(owner_pid.as_str())
    .execute(&pool)
    .await
    .expect("seed room");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role) VALUES (?, ?, 'owner')",
    )
    .bind(room_id.as_str())
    .bind(owner_pid.as_str())
    .execute(&pool)
    .await
    .expect("seed room member");

    let bot_id = BotId::parse("bot_recovery_quill").expect("bot id");
    let bot_pid = PrincipalId::parse(QUILL_ID).expect("bot pid");
    let mut proc_policy = ProcessingPolicyRecord::local_default();
    proc_policy.default_destination = ProcessingDestinationRecord {
        kind: ProcessingDestinationKind::Local,
        endpoint_id: Some("synthetic".to_owned()),
        destination_id: None,
        provider_id: None,
    };
    proc_policy.allowed_local_endpoints = vec!["synthetic".to_owned()];

    let bot_store = RuntimeBotStore::new(pool.clone());
    let caps = BTreeSet::from([
        BotCapability::ReadRoomContext,
        BotCapability::PublishContribution,
    ]);
    let tools = BTreeSet::from([
        ToolId::parse(TOOL_ID_DOCUMENT_RETRIEVE).unwrap(),
        ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).unwrap(),
        ToolId::parse(TOOL_ID_DETERMINISTIC_CALCULATE).unwrap(),
    ]);
    bot_store
        .register_bot(RegisterBotCommand {
            bot_id: bot_id.clone(),
            principal_id: Some(bot_pid),
            operator_principal_id: owner_pid.clone(),
            display_name: "QUILL".to_owned(),
            role: "Recovery Specialist".to_owned(),
            instructions: "Grounded specialist.".to_owned(),
            instructions_summary: "Grounded specialist".to_owned(),
            harness_id: HarnessId::parse(DEFAULT_SYNTHETIC_HARNESS_ID).unwrap(),
            model_selection: default_synthetic_model(),
            declared_capabilities: caps.clone(),
            required_tools: tools.clone(),
            supported_output_types: BTreeSet::from([BotOutputType::Contribution]),
            processing_policy: proc_policy.clone(),
            occurred_at: "2026-01-10T08:00:00Z".to_owned(),
        })
        .await
        .expect("register bot");
    bot_store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            granted_by_principal_id: owner_pid.clone(),
            policy_revision: Revision::new(1).unwrap(),
            expected_policy_revision: None,
            allowed_capabilities: caps,
            allowed_tool_ids: tools,
            room_processing_policy: proc_policy.clone(),
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: "2026-01-10T08:00:00Z".to_owned(),
        })
        .await
        .expect("upsert grant");

    let run_id = BotRunId::parse("run_crashed_before_boot").expect("run id");
    let turn_id = TurnId::parse("trn_crashed_before_boot").expect("turn id");
    let bot_run_store = BotRunStore::new(pool.clone());
    bot_run_store
        .create_root_run(CreateRootRunCommand {
            run_id: run_id.clone(),
            turn_id,
            room_id: room_id.clone(),
            bot_id,
            bot_version: None,
            initiating_principal_id: owner_pid.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: Some(HarnessId::parse(DEFAULT_SYNTHETIC_HARNESS_ID).unwrap()),
            selected_model_id: Some(default_synthetic_model().model_id().to_owned()),
            destination: proc_policy.default_destination,
            policy_revision: Revision::new(1).unwrap(),
            budget: TurnBudget::new(60_000, 8_000, 4, 1).unwrap(),
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-01-10T08:01:00Z".to_owned(),
        })
        .await
        .expect("create root run");
    bot_run_store
        .acquire_lease(AcquireLeaseCommand {
            run_id: run_id.clone(),
            lease_owner: "crashed_worker_pid_999".to_owned(),
            expected_generation: None,
            take_over_expired: false,
            now: "2026-01-10T08:01:01Z".to_owned(),
            expires_at: "2026-01-10T08:05:00Z".to_owned(),
        })
        .await
        .expect("acquire stale lease");
    bot_run_store
        .transition_run(TransitionBotRunCommand {
            run_id: run_id.clone(),
            target_state: terminalq_domain::bot_run::BotRunState::Running,
            expected_generation: terminalq_domain::bot_run::ExecutionGeneration::new(1).unwrap(),
            expected_revision: None,
            lease_owner: Some("crashed_worker_pid_999".to_owned()),
            budget_usage: Default::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: Some(owner_pid),
            cause_kind: EventCauseKind::System,
            occurred_at: "2026-01-10T08:01:02Z".to_owned(),
        })
        .await
        .expect("transition to running");

    // Boot server initialization (exact path invoked by `tq start`).
    let prepared = initialize_services_with_preferences(&config, prefs)
        .await
        .expect("server boot with startup recovery");
    let report = prepared.recovery_report();
    assert_eq!(report.executions_initiated, 0);
    assert_eq!(report.recovered_runs.len(), 1);
    assert!(report.released_lease_count >= 1);

    let recovered = bot_run_store
        .get_run(&run_id)
        .await
        .expect("load recovered run");
    assert_eq!(
        recovered.status,
        terminalq_domain::bot_run::BotRunState::Interrupted
    );
    assert!(recovered.has_uncertain_external_effect);
    assert_eq!(
        recovered.completion_outcome,
        Some(terminalq_store::bot_runs::CompletionOutcome::InterruptedUncertain)
    );
    assert_eq!(recovered.execution_generation.get(), 2);

    let remaining_leases: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM bot_run_leases")
        .fetch_one(&pool)
        .await
        .expect("count leases");
    assert_eq!(remaining_leases, 0, "all stale leases must be cleared");
}

// ============================================================================
// Test 4: Bounded temp-room expiry, PurgeWorker, idempotency pruning,
//         non-blocking API serving, and clean graceful shutdown
// ============================================================================

async fn http_get_status(addr: std::net::SocketAddr, path: &str, cookie: Option<&str>) -> u16 {
    let mut stream = TcpStream::connect(addr).await.expect("connect loopback");
    let mut req = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n",
        addr.port()
    );
    if let Some(c) = cookie {
        req.push_str(&format!("Cookie: {c}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write req");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("read resp");
    response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("parse http status")
}

#[tokio::test]
async fn lifecycle_workers_sweep_temp_rooms_purges_and_idempotency_without_blocking_requests_and_shut_down_cleanly()
 {
    let scratch = ScratchDir::new("lifecycle-workers");
    let config = synthetic_config(scratch.path());
    let (prepared, pool) = init_test_services(&config).await;
    seed_bot_principals(&pool).await;

    // Configure fast bounded ticks (`max_expired_rooms_per_tick = 2`,
    // `max_idempotency_prunes_per_tick = 2`) so 3 expired rooms and 3 stale
    // idempotency rows drain safely across multiple ticks without stalling API calls.
    let maintenance_config = LifecycleMaintenanceConfig {
        sweep_interval: Duration::from_millis(30),
        max_expired_rooms_per_tick: 2,
        max_purge_surfaces_per_tick: 14,
        max_purge_jobs_per_tick: 4,
        idempotency_ttl: Duration::from_secs(60),
        max_idempotency_prunes_per_tick: 2,
    };
    let services = prepared
        .with_maintenance_config(maintenance_config)
        .start_dispatcher();

    let secret = "4444444444444444444444444444444444444444444444444444444444444444";
    let auth = AuthState::from_bootstrap_secret(secret, Mode::Synthetic);

    // Mount real loopback TCP listener with graceful shutdown.
    let (listener, local_addr) = bind(0).await.expect("bind loopback");
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_services = services.clone();
    let app_for_setup = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        auth.clone(),
        services.clone(),
    );
    let cookie = obtain_cookie(&app_for_setup, secret).await;

    let server_task = tokio::spawn(serve_on_with_auth_and_services_graceful(
        listener,
        config.clone(),
        LiveDependencies::default(),
        auth,
        server_services,
        async move {
            let _ = shutdown_rx.await;
        },
    ));

    // 1. Create 3 temporary rooms and backdate their `expires_at` into the past.
    let mut temp_room_ids = Vec::new();
    for idx in 1..=3 {
        let (st, body) = send_json(
            &app_for_setup,
            Method::POST,
            "/api/v1/rooms",
            Some(&cookie),
            Some(
                json!({
                    "title": format!("Expired Temp Room {idx}"),
                    "profile": "general",
                    "room_kind": "temporary",
                    "ttl_hours": 1,
                    "acknowledge_temporary_exceptions": true,
                    "idempotency_key": format!("idem-temp-room-00{idx}")
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "create temp room {idx}: {body}");
        let rid = body["room"]["room_id"].as_str().unwrap().to_owned();
        sqlx::query(
            "UPDATE room_settings SET expires_at = '2025-01-01T00:00:00Z' WHERE room_id = ?",
        )
        .bind(&rid)
        .execute(&pool)
        .await
        .expect("backdate expires_at");
        temp_room_ids.push(rid);
    }

    // 2. Create a personal memory and DELETE it to enqueue a 7-surface PurgeWorker job.
    let (mem_st, mem_body) = send_json(
        &app_for_setup,
        Method::POST,
        "/api/v1/memories",
        Some(&cookie),
        Some(
            json!({
                "subject": "Temporary Note To Forget",
                "content": "Sensitive content scheduled for background PurgeWorker cleanup.",
                "scope": "user_private",
                "capture_method": "explicit_user_save"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(mem_st, StatusCode::CREATED, "create memory: {mem_body}");
    let memory_id = mem_body["memory_id"]
        .as_str()
        .expect("memory_id")
        .to_owned();

    let (del_st, del_body) = send_json(
        &app_for_setup,
        Method::DELETE,
        &format!("/api/v1/memories/{memory_id}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(del_st, StatusCode::OK, "delete memory: {del_body}");

    // 3. Seed 3 expired idempotency_records rows and 1 fresh row.
    let fresh_ts =
        DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Secs, true);
    let anchor_room_id = "room_night_wire";
    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, room_id, created_at) \
         VALUES ('res_idem_anchor', ?, '2025-01-01T00:00:00Z')",
    )
    .bind(anchor_room_id)
    .execute(&pool)
    .await
    .expect("seed anchor resource");
    let fp = [0xABu8; 32];
    for idx in 1..=3 {
        sqlx::query(
            "INSERT INTO idempotency_records ( \
                 principal_id, room_id, operation, idempotency_key, request_fingerprint, \
                 resource_id, room_revision, entity_revision, first_event_sequence, \
                 last_event_sequence, created_at \
             ) VALUES (?, ?, 'test_op', ?, ?, 'res_idem_anchor', 1, 1, 1, 1, '2025-01-01T00:00:00Z')",
        )
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .bind(anchor_room_id)
        .bind(format!("idem-stale-key-000{idx}"))
        .bind(fp.as_slice())
        .execute(&pool)
        .await
        .expect("insert stale idempotency record");
    }
    sqlx::query(
        "INSERT INTO idempotency_records ( \
             principal_id, room_id, operation, idempotency_key, request_fingerprint, \
             resource_id, room_revision, entity_revision, first_event_sequence, \
             last_event_sequence, created_at \
         ) VALUES (?, ?, 'test_op', 'idem-fresh-key-0001', ?, 'res_idem_anchor', 1, 1, 1, 1, ?)",
    )
    .bind(LOCAL_OWNER_PRINCIPAL_ID)
    .bind(anchor_room_id)
    .bind(fp.as_slice())
    .bind(&fresh_ts)
    .execute(&pool)
    .await
    .expect("insert fresh idempotency record");

    // 4. Fire concurrent API requests over real loopback TCP while maintenance sweeps execute.
    let api_check_task = tokio::spawn(async move {
        for _ in 0..8 {
            let health_code = http_get_status(local_addr, "/api/v1/health", None).await;
            assert_eq!(health_code, 200, "concurrent /api/v1/health must not block");
            let rooms_code = http_get_status(local_addr, "/api/v1/rooms", Some(&cookie)).await;
            assert_eq!(rooms_code, 200, "concurrent /api/v1/rooms must not block");
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    });

    // Wait for all 3 expired temp rooms, the 7-surface deletion job, and 3 stale idempotency rows to finish.
    let mut all_sweeps_converged = false;
    for _ in 0..100 {
        let purged_rooms: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_tombstones WHERE purged_at IS NOT NULL AND room_id IN (?, ?, ?)",
        )
        .bind(&temp_room_ids[0])
        .bind(&temp_room_ids[1])
        .bind(&temp_room_ids[2])
        .fetch_one(&pool)
        .await
        .expect("count purged temp rooms");

        let completed_deletions: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM deletion_jobs WHERE status = 'completed'")
                .fetch_one(&pool)
                .await
                .expect("count completed deletion jobs");

        let stale_idem_remaining: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM idempotency_records WHERE idempotency_key LIKE 'idem-stale-key-%'",
        )
        .fetch_one(&pool)
        .await
        .expect("count stale idempotency rows");

        if purged_rooms == 3 && completed_deletions >= 1 && stale_idem_remaining == 0 {
            all_sweeps_converged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        all_sweeps_converged,
        "background workers must purge expired temporary rooms, complete PurgeWorker jobs, and prune stale idempotency records"
    );

    // Verify fresh idempotency record was NOT pruned.
    let fresh_remaining: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM idempotency_records WHERE idempotency_key = 'idem-fresh-key-0001'",
    )
    .fetch_one(&pool)
    .await
    .expect("count fresh idempotency row");
    assert_eq!(
        fresh_remaining, 1,
        "fresh idempotency record must be preserved"
    );

    // Verify all 7 purge surfaces reached terminal status (`purged` or `not_applicable`).
    let non_terminal_surfaces: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM deletion_surface_progress WHERE status NOT IN ('purged', 'not_applicable')",
    )
    .fetch_one(&pool)
    .await
    .expect("count non-terminal purge surfaces");
    assert_eq!(
        non_terminal_surfaces, 0,
        "all 7 purge surfaces must complete cleanly"
    );

    api_check_task.await.expect("concurrent API checks passed");

    // 5. Trigger graceful shutdown on the live server and verify clean worker stop.
    let _ = shutdown_tx.send(());
    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("server shuts down within grace period")
        .expect("server task joined without panic")
        .expect("serve_on_with_auth_and_services_graceful returned Ok");
    assert!(
        services.background_workers_stopped(),
        "supervised background workers must be cleanly stopped after server shutdown"
    );
}

// ============================================================================
// Test 5: Live startup wires LiveDependencies loopback Anvil adapter (F1),
//         avoids fabricated tool receipts (F5), and cancels live TCP socket
//         synchronously on wall timeout (F4)
// ============================================================================

fn live_config(root: &Path) -> AppConfig {
    let config = AppConfig::new(root, Mode::Live);
    std::fs::create_dir_all(config.active_root()).expect("create live root");
    config
}

async fn init_live_test_services(config: &AppConfig) -> (PreparedServerServices, SqlitePool) {
    let pool = startup::open_local(&config.store_path(), false)
        .await
        .expect("open live store");
    let prefs = PreferenceStore::new(pool.clone());
    let prepared = initialize_services_with_preferences(config, prefs)
        .await
        .expect("initialize live services");
    (prepared, pool)
}

async fn read_loopback_http_body(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut tmp).await.expect("read http headers");
        if n == 0 {
            return String::new();
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let header_text = String::from_utf8_lossy(&buf[..header_end]);
    let mut content_length = 0usize;
    for line in header_text.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp).await.expect("read http body");
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);
    String::from_utf8_lossy(&body).into_owned()
}

async fn register_live_bot_with_grant(
    pool: &SqlitePool,
    room_id: &RoomId,
    bot_id: &str,
    bot_principal_id: &str,
    display_name: &str,
    allowed_caps: BTreeSet<BotCapability>,
) {
    let owner_pid = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).expect("owner pid");
    let bot_pid = PrincipalId::parse(bot_principal_id).expect("bot pid");
    let parsed_bot_id = BotId::parse(bot_id).expect("bot id");
    let proc_policy = ProcessingPolicyRecord::local_default();
    let bot_store = RuntimeBotStore::new(pool.clone());
    let declared_caps = BTreeSet::from([
        BotCapability::ReadRoomContext,
        BotCapability::PublishContribution,
    ]);
    let _ = bot_store
        .register_bot(RegisterBotCommand {
            bot_id: parsed_bot_id.clone(),
            principal_id: Some(bot_pid),
            operator_principal_id: owner_pid.clone(),
            display_name: display_name.to_owned(),
            role: "Live Desk Specialist".to_owned(),
            instructions: "Respond cleanly using authorized room context only.".to_owned(),
            instructions_summary: "Live desk specialist".to_owned(),
            harness_id: HarnessId::parse(DEFAULT_LOCAL_ANVIL_HARNESS_ID).unwrap(),
            model_selection: ModelSelection::new("local_anvil", "anvil-local-32b").unwrap(),
            declared_capabilities: declared_caps,
            required_tools: BTreeSet::new(),
            supported_output_types: BTreeSet::from([BotOutputType::Contribution]),
            processing_policy: proc_policy.clone(),
            occurred_at: "2026-01-10T08:00:00Z".to_owned(),
        })
        .await;
    bot_store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: room_id.clone(),
            bot_id: parsed_bot_id,
            granted_by_principal_id: owner_pid,
            policy_revision: Revision::new(1).unwrap(),
            expected_policy_revision: None,
            allowed_capabilities: allowed_caps,
            allowed_tool_ids: BTreeSet::new(),
            room_processing_policy: proc_policy,
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: "2026-01-10T08:00:00Z".to_owned(),
        })
        .await
        .expect("upsert live room grant");
}

#[tokio::test]
async fn live_startup_wires_loopback_anvil_adapter_honestly_and_cancels_on_wall_timeout() {
    // Part A (F1 + F5): Loopback Anvil stub completes a live turn via
    // `with_live_dependencies(&live)` with zero fabricated `document_retrieve`/`CacheHit`.
    let (stub_listener, stub_addr) = bind(0).await.expect("bind loopback anvil stub");
    let captured_live_body = Arc::new(Mutex::new(None::<String>));
    let captured_for_stub = Arc::clone(&captured_live_body);
    let stub_task = tokio::spawn(async move {
        if let Ok((mut stream, _)) = stub_listener.accept().await {
            let body = read_loopback_http_body(&mut stream).await;
            *captured_for_stub.lock().unwrap() = Some(body);
            let content_json = json!({
                "summary": "Live loopback Anvil response settled cleanly.",
                "observations": [],
                "interpretations": [
                    "Responded directly from room conversation without fabricated tool receipts."
                ],
                "citations": []
            });
            let chat_resp = json!({
                "id": "chatcmpl_live_01",
                "object": "chat.completion",
                "model": "anvil-local-32b",
                "choices": [{
                    "index": 0,
                    "finish_reason": "stop",
                    "message": {
                        "role": "assistant",
                        "content": content_json.to_string()
                    }
                }],
                "usage": {
                    "prompt_tokens": 32,
                    "completion_tokens": 24,
                    "total_tokens": 56
                }
            });
            let bytes = serde_json::to_vec(&chat_resp).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.write_all(&bytes).await;
        }
    });

    let scratch = ScratchDir::new("live-wiring");
    let config = live_config(scratch.path());
    let (prepared, pool) = init_live_test_services(&config).await;
    seed_bot_principals(&pool).await;

    let live = LiveDependencies {
        opt_in: true,
        endpoint: Some(format!("http://127.0.0.1:{}", stub_addr.port())),
    };
    let services = prepared.with_live_dependencies(&live).start_dispatcher();
    let secret = "5555555555555555555555555555555555555555555555555555555555555555";
    let auth = AuthState::from_bootstrap_secret(secret, Mode::Live);
    let app = router_with_auth_and_services(config, live, auth, services.clone());
    let cookie = obtain_cookie(&app, secret).await;

    let (room_st, room_body) = send_json(
        &app,
        Method::POST,
        "/api/v1/rooms",
        Some(&cookie),
        Some(
            json!({
                "title": "Live Anvil Desk",
                "profile": "general",
                "room_kind": "persistent",
                "initial_bot_principal_ids": [QUILL_ID],
                "idempotency_key": "idem-live-room-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(room_st, StatusCode::CREATED, "live room: {room_body}");
    let room_id_str = room_body["room"]["room_id"].as_str().unwrap().to_owned();
    let room_id = RoomId::parse(&room_id_str).unwrap();
    let roster_rev = room_body["policy"]["roster_revision"].as_u64().unwrap();
    let policy_rev = room_body["policy"]["policy_revision"].as_u64().unwrap();

    register_live_bot_with_grant(
        &pool,
        &room_id,
        "bot_live_quill",
        QUILL_ID,
        "QUILL",
        BTreeSet::from([
            BotCapability::ReadRoomContext,
            BotCapability::PublishContribution,
        ]),
    )
    .await;

    let (msg_st, msg_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id_str}/messages"),
        Some(&cookie),
        Some(
            json!({
                "body": "LIVE_PROMPT_CHECK_7744 summarize status.",
                "addressing": {
                    "mode": "explicit_selection",
                    "selected_principal_ids": [QUILL_ID]
                },
                "expected_roster_revision": roster_rev,
                "expected_policy_revision": policy_rev,
                "idempotency_key": "idem-live-msg-01"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(msg_st, StatusCode::CREATED, "live msg: {msg_body}");
    let turn_id = msg_body["turn"]["turn_id"].as_str().unwrap().to_owned();

    let mut settled = Value::Null;
    for _ in 0..80 {
        let (st, turn_json) = send_json(
            &app,
            Method::GET,
            &format!("/api/v1/rooms/{room_id_str}/turns/{turn_id}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let status = turn_json["status"].as_str().map(str::to_owned);
        settled = turn_json;
        if matches!(
            status.as_deref(),
            Some("complete" | "failed" | "incomplete")
        ) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        settled["status"].as_str(),
        Some("complete"),
        "live loopback Anvil turn must complete end-to-end: {settled}"
    );
    // A live workspace badge alone cannot establish that this reply ran.
    let reply = &settled["runs"][0];
    let run_id = reply["run_id"].as_str().expect("committed run");
    let contribution_id = reply["contribution_id"].as_str().expect("filed reply");
    let (status, detail) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id_str}/runs/{run_id}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let run = &detail["run"];
    assert_eq!(run["run_id"], run_id);
    assert_eq!(run["turn_id"], turn_id);
    assert_eq!(run["status"], "completed");
    assert_eq!(run["execution_mode"], "live");
    assert_eq!(run["actual_harness_id"], DEFAULT_LOCAL_ANVIL_HARNESS_ID);
    let linked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM room_messages
         WHERE room_id = ? AND contribution_id = ? AND bot_run_id = ? AND turn_id = ?",
    )
    .bind(&room_id_str)
    .bind(contribution_id)
    .bind(run_id)
    .bind(&turn_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(linked, 1, "the saved reply must point to the completed run");
    let _ = stub_task.await;
    let observed_req = captured_live_body
        .lock()
        .unwrap()
        .clone()
        .expect("loopback stub received POST /v1/chat/completions");
    assert!(observed_req.contains("LIVE_PROMPT_CHECK_7744"));
    assert!(
        !observed_req.contains("ev_room_context") && !observed_req.contains("synthetic://"),
        "Mode::Live must never fabricate synthetic room-context tool receipts: {observed_req}"
    );
    services.shutdown().await;

    // Part B (F4): Delayed loopback HTTP stub proves production `ServerRuntimeExecutor`
    // synchronously cancels the real `LocalAnvilAdapter` TCP request on wall timeout!
    let (slow_listener, slow_addr) = bind(0).await.expect("bind slow loopback stub");
    let req_received = Arc::new(Notify::new());
    let tcp_eof_observed = Arc::new(Notify::new());
    let req_rx_notify = Arc::clone(&req_received);
    let eof_notify = Arc::clone(&tcp_eof_observed);
    let slow_stub_task = tokio::spawn(async move {
        if let Ok((mut stream, _)) = slow_listener.accept().await {
            let _ = read_loopback_http_body(&mut stream).await;
            req_rx_notify.notify_waiters();
            // Stall until client cancels and closes TCP socket.
            let mut drain = [0u8; 64];
            let _ = stream.read(&mut drain).await;
            eof_notify.notify_waiters();
        }
    });

    let scratch_to = ScratchDir::new("live-timeout-sync-cancel");
    let config_to = live_config(scratch_to.path());
    let (prepared_to, pool_to) = init_live_test_services(&config_to).await;
    seed_bot_principals(&pool_to).await;
    let live_to = LiveDependencies {
        opt_in: true,
        endpoint: Some(format!("http://127.0.0.1:{}", slow_addr.port())),
    };
    let services_to = prepared_to
        .with_live_dependencies(&live_to)
        .with_scheduler_config(SchedulerConfig {
            wall_timeout_override: Some(Duration::from_millis(120)),
            coordinator_synthesis_policy: CoordinatorSynthesisPolicy::OnlyWhenCoordinatorPlanned,
        })
        .start_dispatcher();
    let secret_to = "6666666666666666666666666666666666666666666666666666666666666666";
    let auth_to = AuthState::from_bootstrap_secret(secret_to, Mode::Live);
    let app_to = router_with_auth_and_services(config_to, live_to, auth_to, services_to.clone());
    let cookie_to = obtain_cookie(&app_to, secret_to).await;

    let (_, room_to) = send_json(
        &app_to,
        Method::POST,
        "/api/v1/rooms",
        Some(&cookie_to),
        Some(
            json!({
                "title": "Live Timeout Cancel Desk",
                "profile": "general",
                "room_kind": "persistent",
                "initial_bot_principal_ids": [QUILL_ID],
                "idempotency_key": "idem-live-to-room-01"
            })
            .to_string(),
        ),
    )
    .await;
    let room_to_str = room_to["room"]["room_id"].as_str().unwrap().to_owned();
    let room_to_id = RoomId::parse(&room_to_str).unwrap();
    register_live_bot_with_grant(
        &pool_to,
        &room_to_id,
        "bot_live_timeout_quill",
        QUILL_ID,
        "QUILL",
        BTreeSet::from([
            BotCapability::ReadRoomContext,
            BotCapability::PublishContribution,
        ]),
    )
    .await;

    let (_, msg_to) = send_json(
        &app_to,
        Method::POST,
        &format!("/api/v1/rooms/{room_to_str}/messages"),
        Some(&cookie_to),
        Some(
            json!({
                "body": "Trigger delayed live adapter timeout.",
                "addressing": {
                    "mode": "explicit_selection",
                    "selected_principal_ids": [QUILL_ID]
                },
                "expected_roster_revision": room_to["policy"]["roster_revision"].as_u64().unwrap(),
                "expected_policy_revision": room_to["policy"]["policy_revision"].as_u64().unwrap(),
                "idempotency_key": "idem-live-to-msg-01"
            })
            .to_string(),
        ),
    )
    .await;
    let turn_to_id = msg_to["turn"]["turn_id"].as_str().unwrap().to_owned();

    tokio::time::timeout(Duration::from_secs(2), req_received.notified())
        .await
        .expect("delayed loopback stub received live request");
    tokio::time::timeout(Duration::from_secs(2), tcp_eof_observed.notified())
        .await
        .expect("wall timeout must synchronously cancel real LocalAnvilAdapter TCP socket");
    let _ = slow_stub_task.await;

    let mut settled_to = Value::Null;
    for _ in 0..80 {
        let (_, turn_json) = send_json(
            &app_to,
            Method::GET,
            &format!("/api/v1/rooms/{room_to_str}/turns/{turn_to_id}"),
            Some(&cookie_to),
            None,
        )
        .await;
        if turn_json["status"].as_str() == Some("failed") {
            settled_to = turn_json;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(settled_to["status"].as_str(), Some("failed"));
    assert_eq!(settled_to["runs"][0]["status"].as_str(), Some("timed_out"));
    services_to.shutdown().await;
}

// ============================================================================
// Test 6: Persisted restricted room grants (excluding ReadRoomContext) are
//         strictly enforced, and missing grants in Mode::Live fail closed (F2)
// ============================================================================

#[tokio::test]
async fn persisted_restricted_room_grant_blocks_room_context_and_live_missing_grant_fails_closed() {
    let (stub_listener, stub_addr) = bind(0).await.expect("bind restricted-grant stub");
    let captured_prompts = Arc::new(Mutex::new(Vec::<String>::new()));
    let prompts_for_stub = Arc::clone(&captured_prompts);
    let stub_task = tokio::spawn(async move {
        if let Ok((mut stream, _)) = stub_listener.accept().await {
            let body = read_loopback_http_body(&mut stream).await;
            prompts_for_stub.lock().unwrap().push(body);
            let content_json = json!({
                "summary": "Acknowledged without room history access.",
                "observations": [],
                "interpretations": [{
                    "text": "Operated under restricted room grant.",
                    "supporting_evidence_ids": [],
                    "based_on_observations": []
                }],
                "citations": []
            });
            let chat_resp = json!({
                "id": "chatcmpl_restricted_01",
                "object": "chat.completion",
                "model": "anvil-local-32b",
                "choices": [{
                    "index": 0,
                    "finish_reason": "stop",
                    "message": { "role": "assistant", "content": content_json.to_string() }
                }],
                "usage": { "prompt_tokens": 16, "completion_tokens": 16, "total_tokens": 32 }
            });
            let bytes = serde_json::to_vec(&chat_resp).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.write_all(&bytes).await;
        }
    });

    let scratch = ScratchDir::new("restricted-grant");
    let config = live_config(scratch.path());
    let (prepared, pool) = init_live_test_services(&config).await;
    seed_bot_principals(&pool).await;

    let live = LiveDependencies {
        opt_in: true,
        endpoint: Some(format!("http://127.0.0.1:{}", stub_addr.port())),
    };
    let services = prepared.with_live_dependencies(&live).start_dispatcher();
    let secret = "7777777777777777777777777777777777777777777777777777777777777777";
    let auth = AuthState::from_bootstrap_secret(secret, Mode::Live);
    let app = router_with_auth_and_services(config, live, auth, services.clone());
    let cookie = obtain_cookie(&app, secret).await;

    let (_, room_body) = send_json(
        &app,
        Method::POST,
        "/api/v1/rooms",
        Some(&cookie),
        Some(
            json!({
                "title": "Restricted Grant Room",
                "profile": "general",
                "room_kind": "persistent",
                "initial_bot_principal_ids": [QUILL_ID, VIGIL_ID],
                "idempotency_key": "idem-restricted-room-01"
            })
            .to_string(),
        ),
    )
    .await;
    let room_id_str = room_body["room"]["room_id"].as_str().unwrap().to_owned();
    let room_id = RoomId::parse(&room_id_str).unwrap();
    let roster_rev = room_body["policy"]["roster_revision"].as_u64().unwrap();
    let policy_rev = room_body["policy"]["policy_revision"].as_u64().unwrap();

    // Grant QUILL ONLY `PublishContribution` (explicitly EXCLUDING `ReadRoomContext`).
    register_live_bot_with_grant(
        &pool,
        &room_id,
        "bot_restricted_quill",
        QUILL_ID,
        "QUILL",
        BTreeSet::from([BotCapability::PublishContribution]),
    )
    .await;

    // Part A: Address QUILL with a secret canary; prompt must NOT include room messages!
    let (_, msg1) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id_str}/messages"),
        Some(&cookie),
        Some(
            json!({
                "body": "CANARY_RESTRICTED_ROOM_MESSAGE_9911",
                "addressing": {
                    "mode": "explicit_selection",
                    "selected_principal_ids": [QUILL_ID]
                },
                "expected_roster_revision": roster_rev,
                "expected_policy_revision": policy_rev,
                "idempotency_key": "idem-restricted-msg-01"
            })
            .to_string(),
        ),
    )
    .await;
    let turn1_id = msg1["turn"]["turn_id"].as_str().unwrap().to_owned();
    for _ in 0..80 {
        let (_, t) = send_json(
            &app,
            Method::GET,
            &format!("/api/v1/rooms/{room_id_str}/turns/{turn1_id}"),
            Some(&cookie),
            None,
        )
        .await;
        if t["status"].as_str() == Some("complete") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let _ = stub_task.await;

    let prompts = captured_prompts.lock().unwrap().clone();
    assert_eq!(prompts.len(), 1);
    assert!(
        !prompts[0].contains("CANARY_RESTRICTED_ROOM_MESSAGE_9911"),
        "persisted grant excluding ReadRoomContext must exclude room messages from assembled prompt: {}",
        prompts[0]
    );

    // Part B: VIGIL has NO persisted grant in Mode::Live -> must fail closed with
    // zero auto-created grant rows!
    let (_, msg2) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id_str}/messages"),
        Some(&cookie),
        Some(
            json!({
                "body": "Address ungranted live bot.",
                "addressing": {
                    "mode": "explicit_selection",
                    "selected_principal_ids": [VIGIL_ID]
                },
                "expected_roster_revision": roster_rev,
                "expected_policy_revision": policy_rev,
                "idempotency_key": "idem-ungranted-live-msg-01"
            })
            .to_string(),
        ),
    )
    .await;
    let turn2_id = msg2["turn"]["turn_id"].as_str().unwrap().to_owned();
    let mut turn2_final = Value::Null;
    for _ in 0..80 {
        let (_, t) = send_json(
            &app,
            Method::GET,
            &format!("/api/v1/rooms/{room_id_str}/turns/{turn2_id}"),
            Some(&cookie),
            None,
        )
        .await;
        if t["status"].as_str() == Some("failed") {
            turn2_final = t;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(turn2_final["status"].as_str(), Some("failed"));
    assert_eq!(
        turn2_final["missing_contributions"][0]["reason"].as_str(),
        Some("approval_denied")
    );
    let grant_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM bot_room_grants WHERE room_id = ?")
            .bind(&room_id_str)
            .fetch_one(&pool)
            .await
            .expect("count grants");
    assert_eq!(
        grant_count, 1,
        "Mode::Live must never auto-create missing room grants"
    );

    services.shutdown().await;
}

// ============================================================================
// Test 7: Startup room-run recovery reconciles running room_bot_runs AND
//         propagates reconciliation errors fail-closed (F3)
// ============================================================================

#[tokio::test]
async fn startup_recovery_reconciles_running_room_runs_and_propagates_errors() {
    let scratch = ScratchDir::new("room-run-recovery");
    let config = synthetic_config(scratch.path());
    let (prepared, pool) = init_test_services(&config).await;
    seed_bot_principals(&pool).await;

    let services = prepared
        .with_auto_scheduler_enabled(false)
        .start_dispatcher();
    let secret = "8888888888888888888888888888888888888888888888888888888888888888";
    let auth = AuthState::from_bootstrap_secret(secret, Mode::Synthetic);
    let app = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        auth,
        services.clone(),
    );
    let cookie = obtain_cookie(&app, secret).await;

    let (_, room_body) = send_json(
        &app,
        Method::POST,
        "/api/v1/rooms",
        Some(&cookie),
        Some(
            json!({
                "title": "Room Run Recovery Desk",
                "profile": "general",
                "room_kind": "persistent",
                "initial_bot_principal_ids": [QUILL_ID],
                "idempotency_key": "idem-room-rec-01"
            })
            .to_string(),
        ),
    )
    .await;
    let room_id_str = room_body["room"]["room_id"].as_str().unwrap().to_owned();
    let room_id = RoomId::parse(&room_id_str).unwrap();
    let (_, msg_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id_str}/messages"),
        Some(&cookie),
        Some(
            json!({
                "body": "Simulate crashed running room_bot_run.",
                "addressing": {
                    "mode": "explicit_selection",
                    "selected_principal_ids": [QUILL_ID]
                },
                "expected_roster_revision": room_body["policy"]["roster_revision"].as_u64().unwrap(),
                "expected_policy_revision": room_body["policy"]["policy_revision"].as_u64().unwrap(),
                "idempotency_key": "idem-room-rec-msg-01"
            })
            .to_string(),
        ),
    )
    .await;
    let turn_id = msg_body["turn"]["turn_id"].as_str().unwrap().to_owned();
    let run_id = msg_body["turn"]["runs"][0]["run_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Put the room_bot_run into `running` state (as if server crashed mid-run).
    let now_str =
        DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Secs, true);
    TurnStore::new(pool.clone())
        .start_run(terminalq_store::turns::StartRunCommand {
            room_id: room_id.clone(),
            run_id: run_id.clone(),
            expected_execution_generation: Some(1),
            disclosure: None,
            now: now_str.clone(),
        })
        .await
        .expect("start room run");

    // Part A: Failed reconciliation transaction must return Err, NOT Ok(()).
    sqlx::raw_sql(
        "CREATE TRIGGER fail_room_bot_run_recovery \
         BEFORE UPDATE ON room_bot_runs \
         BEGIN \
             SELECT RAISE(ABORT, 'simulated recovery write failure'); \
         END;",
    )
    .execute(&pool)
    .await
    .expect("create abort trigger");
    let failed_recovery = run_startup_recovery(&pool, &now_str).await;
    assert!(
        failed_recovery.is_err(),
        "startup room-run reconciliation failure must propagate Err fail-closed"
    );

    // Drop the fault trigger, then verify healthy startup recovery reconciles the running row.
    sqlx::raw_sql("DROP TRIGGER fail_room_bot_run_recovery;")
        .execute(&pool)
        .await
        .expect("drop abort trigger");
    run_startup_recovery(&pool, &now_str)
        .await
        .expect("startup recovery succeeds once storage is healthy");

    let run_status: String =
        sqlx::query_scalar("SELECT status FROM room_bot_runs WHERE run_id = ?")
            .bind(&run_id)
            .fetch_one(&pool)
            .await
            .expect("read reconciled run status");
    assert_eq!(run_status, "failed");
    let turn_status: String = sqlx::query_scalar("SELECT status FROM room_turns WHERE turn_id = ?")
        .bind(&turn_id)
        .fetch_one(&pool)
        .await
        .expect("read reconciled turn status");
    assert_eq!(turn_status, "failed");

    services.shutdown().await;
}

// ============================================================================
// Test 8: Storage failures never leak SQL diagnostics into room failure text (F7)
// ============================================================================

#[tokio::test]
async fn storage_failure_during_run_does_not_leak_sql_diagnostics_into_room_failure_reason() {
    let scratch = ScratchDir::new("sanitized-failure");
    let config = synthetic_config(scratch.path());
    let (prepared, pool) = init_test_services(&config).await;
    seed_bot_principals(&pool).await;

    let services = prepared.start_dispatcher();
    let secret = "9999999999999999999999999999999999999999999999999999999999999999";
    let auth = AuthState::from_bootstrap_secret(secret, Mode::Synthetic);
    let app =
        router_with_auth_and_services(config, LiveDependencies::default(), auth, services.clone());
    let cookie = obtain_cookie(&app, secret).await;

    let (_, room_body) = send_json(
        &app,
        Method::POST,
        "/api/v1/rooms",
        Some(&cookie),
        Some(
            json!({
                "title": "Sanitized Error Desk",
                "profile": "general",
                "room_kind": "persistent",
                "initial_bot_principal_ids": [QUILL_ID],
                "idempotency_key": "idem-sanitize-room-01"
            })
            .to_string(),
        ),
    )
    .await;
    let room_id_str = room_body["room"]["room_id"].as_str().unwrap().to_owned();

    // Inject a SQLite failure with a distinctive internal diagnostic marker on bot_runs insert.
    sqlx::raw_sql(
        "CREATE TRIGGER inject_bot_runs_storage_fault \
         BEFORE INSERT ON bot_runs \
         BEGIN \
             SELECT RAISE(ABORT, 'INTERNAL_SQL_SECRET_TABLE_DIAGNOSTIC_42'); \
         END;",
    )
    .execute(&pool)
    .await
    .expect("create fault trigger");

    let (_, msg_body) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id_str}/messages"),
        Some(&cookie),
        Some(
            json!({
                "body": "Trigger storage error during bot execution.",
                "addressing": {
                    "mode": "explicit_selection",
                    "selected_principal_ids": [QUILL_ID]
                },
                "expected_roster_revision": room_body["policy"]["roster_revision"].as_u64().unwrap(),
                "expected_policy_revision": room_body["policy"]["policy_revision"].as_u64().unwrap(),
                "idempotency_key": "idem-sanitize-msg-01"
            })
            .to_string(),
        ),
    )
    .await;
    let turn_id = msg_body["turn"]["turn_id"].as_str().unwrap().to_owned();

    let mut settled = Value::Null;
    for _ in 0..80 {
        let (_, t) = send_json(
            &app,
            Method::GET,
            &format!("/api/v1/rooms/{room_id_str}/turns/{turn_id}"),
            Some(&cookie),
            None,
        )
        .await;
        if t["status"].as_str() == Some("failed") {
            settled = t;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(settled["status"].as_str(), Some("failed"));
    let serialized = settled.to_string();
    assert!(
        !serialized.contains("INTERNAL_SQL_SECRET_TABLE_DIAGNOSTIC_42")
            && !serialized.contains("bot_runs")
            && !serialized.contains("SqliteError"),
        "room-visible failure_reason must never leak SQL/backend diagnostics: {serialized}"
    );

    services.shutdown().await;
}

// ============================================================================
// Test 9: Bounded PurgeWorker backlog per tick (F9) and sanitized maintenance
//         phase error telemetry (F8)
// ============================================================================

#[tokio::test]
async fn maintenance_tick_bounds_purge_backlog_and_reports_sanitized_phase_errors() {
    let scratch = ScratchDir::new("maintenance-bounds-errors");
    let config = synthetic_config(scratch.path());
    let (prepared, pool) = init_test_services(&config).await;
    let journal = prepared.privacy_journal().expect("privacy journal").clone();
    let cancel_reg = prepared.runtime_cancellation_registry().clone();

    // Disable background maintenance loop ticks (`sweep_interval = 1 hour`) so
    // we invoke `run_maintenance_tick` deterministically on exact backlog snapshots.
    let services = prepared
        .with_auto_scheduler_enabled(false)
        .with_maintenance_config(LifecycleMaintenanceConfig {
            sweep_interval: Duration::from_secs(3600),
            ..LifecycleMaintenanceConfig::default()
        })
        .start_dispatcher();
    let secret = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let auth = AuthState::from_bootstrap_secret(secret, Mode::Synthetic);
    let app =
        router_with_auth_and_services(config, LiveDependencies::default(), auth, services.clone());
    let cookie = obtain_cookie(&app, secret).await;

    // Enqueue 5 separate memory deletion jobs (35 surfaces total).
    for idx in 1..=5 {
        let (st, created) = send_json(
            &app,
            Method::POST,
            "/api/v1/memories",
            Some(&cookie),
            Some(
                json!({
                    "subject": format!("Backlog Memory {idx}"),
                    "content": format!("Backlog body {idx}"),
                    "scope": "user_private",
                    "capture_method": "explicit_user_save"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        let mem_id = created["memory_id"].as_str().unwrap();
        let (del_st, _) = send_json(
            &app,
            Method::DELETE,
            &format!("/api/v1/memories/{mem_id}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(del_st, StatusCode::OK);
    }

    // Reset the 5 pending deletion jobs to `queued` so we directly verify F9's
    // guarantee that untouched backlog jobs stay strictly `queued` (never
    // mutated to `in_progress`) when zero-budget or tight-budget caps apply.
    sqlx::query("UPDATE deletion_jobs SET status = 'queued' WHERE status != 'completed'")
        .execute(&pool)
        .await
        .expect("mark deletion backlog queued");

    let (_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let dispatcher = terminalq_store::dispatch::EventDispatcher::start(
        pool.clone(),
        Arc::new(services.sse().clone()),
        Duration::from_secs(60),
    );
    let now_dt = DateTime::<Utc>::from(SystemTime::now());

    // F9-a: Zero surface budget must skip cleanly and touch 0 jobs.
    let zero_report = run_maintenance_tick(
        &pool,
        Some(&journal),
        PolicyMode::Synthetic,
        &cancel_reg,
        &dispatcher.handle(),
        &LifecycleMaintenanceConfig {
            sweep_interval: Duration::from_secs(60),
            max_expired_rooms_per_tick: 0,
            max_purge_surfaces_per_tick: 0,
            max_purge_jobs_per_tick: 4,
            idempotency_ttl: Duration::from_secs(60),
            max_idempotency_prunes_per_tick: 0,
        },
        now_dt,
        &shutdown_rx,
    )
    .await;
    assert_eq!(zero_report.purge_surfaces_executed, 0);
    assert_eq!(zero_report.purge_jobs_completed, 0);
    let queued_after_zero: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM deletion_jobs WHERE status = 'queued'")
            .fetch_one(&pool)
            .await
            .expect("count queued");
    assert_eq!(queued_after_zero, 5, "zero-budget tick must touch 0 jobs");

    // F9-b: Tight surface budget (4 pending surfaces per deleted memory since
    // primary_store/fts5_index/embeddings are already terminal on forget;
    // max_jobs=4, max_surfaces=4) completes exactly 1 job and stops BEFORE
    // mutating job #2 out of `queued`.
    let bounded_report = run_maintenance_tick(
        &pool,
        Some(&journal),
        PolicyMode::Synthetic,
        &cancel_reg,
        &dispatcher.handle(),
        &LifecycleMaintenanceConfig {
            sweep_interval: Duration::from_secs(60),
            max_expired_rooms_per_tick: 2,
            max_purge_surfaces_per_tick: 4,
            max_purge_jobs_per_tick: 4,
            idempotency_ttl: Duration::from_secs(60),
            max_idempotency_prunes_per_tick: 2,
        },
        now_dt,
        &shutdown_rx,
    )
    .await;
    assert_eq!(bounded_report.purge_surfaces_executed, 4);
    assert_eq!(bounded_report.purge_jobs_completed, 1);
    assert!(bounded_report.purge_error.is_none());
    let still_queued: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM deletion_jobs WHERE status = 'queued'")
            .fetch_one(&pool)
            .await
            .expect("count still queued");
    let in_progress_after_surface_cap: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM deletion_jobs WHERE status = 'in_progress'")
            .fetch_one(&pool)
            .await
            .expect("count in_progress");
    assert_eq!(
        still_queued, 4,
        "untouched backlog jobs must stay queued when tick surface budget is reached"
    );
    assert_eq!(
        in_progress_after_surface_cap, 0,
        "surface cap must break before transitioning the next queued job to in_progress"
    );

    // F9-c: Tight job budget (max_jobs=2, max_surfaces=100) independently
    // bounds SQL selection so only 2 jobs execute and the remaining 2 stay queued.
    let job_capped_report = run_maintenance_tick(
        &pool,
        Some(&journal),
        PolicyMode::Synthetic,
        &cancel_reg,
        &dispatcher.handle(),
        &LifecycleMaintenanceConfig {
            sweep_interval: Duration::from_secs(60),
            max_expired_rooms_per_tick: 2,
            max_purge_surfaces_per_tick: 100,
            max_purge_jobs_per_tick: 2,
            idempotency_ttl: Duration::from_secs(60),
            max_idempotency_prunes_per_tick: 2,
        },
        now_dt,
        &shutdown_rx,
    )
    .await;
    assert_eq!(job_capped_report.purge_jobs_completed, 2);
    assert!(job_capped_report.purge_error.is_none());
    let queued_after_job_cap: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM deletion_jobs WHERE status = 'queued'")
            .fetch_one(&pool)
            .await
            .expect("count queued after job cap");
    assert_eq!(
        queued_after_job_cap, 2,
        "max_jobs_per_run must leave remaining backlog jobs strictly queued"
    );

    // F8: Unavailable maintenance dependency reports sanitized phase errors
    // instead of silent idle success, while keeping healthy phases independent.
    let missing_journal_report = run_maintenance_tick(
        &pool,
        None,
        PolicyMode::Synthetic,
        &cancel_reg,
        &dispatcher.handle(),
        &LifecycleMaintenanceConfig::default(),
        now_dt,
        &shutdown_rx,
    )
    .await;
    assert_eq!(
        missing_journal_report.purge_error.as_deref(),
        Some("privacy_journal_unavailable")
    );
    assert_eq!(missing_journal_report.expiry_errors, 0);
    assert!(missing_journal_report.idempotency_error.is_none());

    // Closed pool causes all 3 phases to report sanitized error telemetry.
    services.shutdown().await;
    drop(dispatcher);
    pool.close().await;
    let closed_pool_report = run_maintenance_tick(
        &pool,
        Some(&journal),
        PolicyMode::Synthetic,
        &cancel_reg,
        &terminalq_store::dispatch::EventDispatcher::start(
            pool.clone(),
            Arc::new(services.sse().clone()),
            Duration::from_secs(60),
        )
        .handle(),
        &LifecycleMaintenanceConfig::default(),
        now_dt,
        &shutdown_rx,
    )
    .await;
    assert!(closed_pool_report.expiry_errors >= 1);
    assert!(closed_pool_report.purge_error.is_some());
    assert!(closed_pool_report.idempotency_error.is_some());
}
