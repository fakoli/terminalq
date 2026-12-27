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
use terminalq_api::runtime_wiring::LifecycleMaintenanceConfig;
use terminalq_api::server::{
    PreparedServerServices, bind, initialize_services_with_preferences,
    router_with_auth_and_services, serve_on_with_auth_and_services_graceful,
};
use terminalq_domain::bot::{BotCapability, BotId, BotOutputType, HarnessId, ToolId};
use terminalq_domain::bot_run::{BotRunId, TurnBudget, TurnId};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::Revision;
use terminalq_domain::room::RoomId;
use terminalq_runtime::harness::{DEFAULT_SYNTHETIC_HARNESS_ID, default_synthetic_model};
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
    started_notify: Arc<Notify>,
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
        let started_notify = Arc::clone(&self.started_notify);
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
                started_notify.notify_waiters();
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

    let started_notify = Arc::new(Notify::new());
    let harness_cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = Arc::new(AtomicBool::new(false));
    let detached_stopped = Arc::new(Notify::new());
    let captured_run = Arc::new(Mutex::new(None));

    let executor = Arc::new(InstrumentedCancelExecutor {
        registry: prepared.runtime_cancellation_registry().clone(),
        started_notify: Arc::clone(&started_notify),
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
    tokio::time::timeout(Duration::from_secs(2), async {
        while !harness_cancelled.load(Ordering::SeqCst) || !worker_cancelled.load(Ordering::SeqCst)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timeout must actively cancel in-flight harness and worker tokens");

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

    let started_b = Arc::new(Notify::new());
    let harness_cancelled_b = Arc::new(AtomicBool::new(false));
    let worker_cancelled_b = Arc::new(AtomicBool::new(false));
    let detached_stopped_b = Arc::new(Notify::new());
    let captured_b = Arc::new(Mutex::new(None));

    let executor_b = Arc::new(InstrumentedCancelExecutor {
        registry: prepared_b.runtime_cancellation_registry().clone(),
        started_notify: Arc::clone(&started_b),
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

    tokio::time::timeout(Duration::from_secs(2), async {
        while !harness_cancelled_b.load(Ordering::SeqCst)
            || !worker_cancelled_b.load(Ordering::SeqCst)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("API cancel must actively signal registered harness & worker handles");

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
