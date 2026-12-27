use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use terminalq_api::auth::{AuthState, SessionPrincipal};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::night_wire_mandate::{MandateUpdateResult, RebriefStatus};
use terminalq_api::server::{initialize_services, router_with_auth, router_with_auth_and_services};
use terminalq_domain::room::RoomId;
use terminalq_store::startup::SEED_ROOM_ID;
use terminalq_store::tx::AtomicMutationStore;
use tower::ServiceExt;

const SECRET: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SYNTHETIC_HOST: &str = "127.0.0.1:7313";
const SYNTHETIC_ORIGIN: &str = "http://127.0.0.1:7313";
const MANDATE_EXAMPLE: &str = include_str!("../../../contracts/examples/mandate-update.json");
static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

struct MandateTestApp {
    app: Router,
    store: AtomicMutationStore,
    cookie: String,
    root: PathBuf,
}

impl Drop for MandateTestApp {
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

fn outsider_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_outsider_human",
        kind: "human",
        display_name: "Outsider",
        role: "member",
        owner_principal_id: None,
    }
}

async fn boot_production_app(label: &str) -> MandateTestApp {
    let nonce = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-mandate-{label}-{}-{nonce}",
        std::process::id()
    ));
    let config = AppConfig::new(&root, Mode::Synthetic);
    std::fs::create_dir_all(&config.synthetic_root).expect("create synthetic root");
    std::fs::create_dir_all(&config.live_root).expect("create live root");
    let services = initialize_services(&config)
        .await
        .expect("initialize services")
        .start_dispatcher();
    let store = services.mutations().clone();
    let auth = AuthState::from_bootstrap_secret(SECRET, Mode::Synthetic);
    let app = router_with_auth_and_services(config, LiveDependencies::default(), auth, services);
    let cookie = bootstrap_cookie(&app).await;
    MandateTestApp {
        app,
        store,
        cookie,
        root,
    }
}

async fn boot_app_for_principal(
    label: &str,
    principal: SessionPrincipal,
    mode: Mode,
) -> MandateTestApp {
    let nonce = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-mandate-p-{label}-{}-{nonce}",
        std::process::id()
    ));
    let config = AppConfig::new(&root, mode);
    std::fs::create_dir_all(&config.synthetic_root).expect("create synthetic root");
    std::fs::create_dir_all(&config.live_root).expect("create live root");
    let pool =
        terminalq_store::startup::open_local(&config.store_path(), matches!(mode, Mode::Synthetic))
            .await
            .expect("open store");
    let store = AtomicMutationStore::new(pool.clone());
    store.initialize().await.expect("initialize mutation store");
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_outsider_human', 'human', 'Outsider', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed outsider");
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_owner_human', 'human', 'Demo Owner', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed owner");
    sqlx::query(
        "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at) \
         VALUES ('room_other', 'prn_owner_human', 'Other Room', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed other room");
    if matches!(mode, Mode::Live) {
        sqlx::query(
            "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at) \
             VALUES ('room_night_wire', 'prn_owner_human', 'Night Wire', '2026-01-10T09:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("seed live room");
    }
    let auth = AuthState::from_bootstrap_secret_for_principal(SECRET, mode, principal);
    let app = router_with_auth(config, LiveDependencies::default(), auth);
    let cookie = bootstrap_cookie(&app).await;
    MandateTestApp {
        app,
        store,
        cookie,
        root,
    }
}

async fn bootstrap_cookie(app: &Router) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, SYNTHETIC_HOST)
                .header(ORIGIN, SYNTHETIC_ORIGIN)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"secret":"{SECRET}"}}"#)))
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

async fn send_patch_mandate_raw(
    app: &Router,
    uri: &str,
    host: &str,
    origin: Option<&str>,
    cookie: Option<&str>,
    content_type: Option<&str>,
    body: impl Into<Body>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(Method::PATCH)
        .uri(uri)
        .header(HOST, host);
    if let Some(origin) = origin {
        builder = builder.header(ORIGIN, origin);
    }
    if let Some(cookie) = cookie {
        builder = builder.header(COOKIE, cookie);
    }
    if let Some(content_type) = content_type {
        builder = builder.header(CONTENT_TYPE, content_type);
    }
    let response = app
        .clone()
        .oneshot(builder.body(body.into()).unwrap())
        .await
        .expect("mandate response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 256 * 1024)
        .await
        .expect("response bytes");
    let json = serde_json::from_slice(&bytes).expect("JSON body");
    (status, headers, json)
}

async fn patch_mandate(
    app: &Router,
    cookie: &str,
    room: &str,
    body: Value,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    send_patch_mandate_raw(
        app,
        &format!("/api/v1/rooms/{room}/mandate"),
        SYNTHETIC_HOST,
        Some(SYNTHETIC_ORIGIN),
        Some(cookie),
        Some("application/json"),
        body.to_string(),
    )
    .await
}

async fn submit_starter(
    app: &Router,
    cookie: &str,
    room: &str,
    starter_id: &str,
    prompt: &str,
    key: &str,
) -> Value {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/v1/rooms/{room}/submissions"))
                .header(HOST, SYNTHETIC_HOST)
                .header(ORIGIN, SYNTHETIC_ORIGIN)
                .header(COOKIE, cookie)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "prompt": prompt,
                        "idempotency_key": key,
                        "starter_id": starter_id,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .expect("starter submission");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 256 * 1024)
        .await
        .expect("submission body");
    serde_json::from_slice(&bytes).expect("submission JSON")
}

async fn get_snapshot(app: &Router, cookie: &str, room: &str) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/rooms/{room}/snapshot"))
                .header(HOST, SYNTHETIC_HOST)
                .header(COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("snapshot response");
    let status = response.status();
    assert_eq!(response.headers().get(CACHE_CONTROL).unwrap(), "no-store");
    let bytes = to_bytes(response.into_body(), 512 * 1024)
        .await
        .expect("snapshot body");
    (
        status,
        serde_json::from_slice(&bytes).expect("snapshot JSON"),
    )
}

#[derive(Debug, Clone)]
struct ParsedSseFrame {
    id: Option<i64>,
    event: String,
    data: Value,
}

async fn read_sse_frames_until_seq(body: Body, target_seq: i64) -> Vec<ParsedSseFrame> {
    let mut stream = body.into_data_stream();
    let mut buffer = String::new();
    let mut frames = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

    while frames
        .last()
        .and_then(|f: &ParsedSseFrame| f.id)
        .unwrap_or(0)
        < target_seq
    {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for SSE seq {target_seq}; got {frames:?}"
        );
        let chunk = tokio::time::timeout(remaining, stream.next())
            .await
            .expect("SSE frame timeout")
            .expect("SSE stream ended early")
            .expect("SSE body chunk");
        buffer.push_str(std::str::from_utf8(&chunk).expect("UTF-8 SSE chunk"));

        while let Some(idx) = buffer.find("\n\n") {
            let block = buffer[..idx].to_string();
            buffer.drain(..idx + 2);
            let mut id = None;
            let mut event = None;
            let mut data_lines = Vec::new();
            for line in block.lines() {
                if let Some(rest) = line.strip_prefix("id: ") {
                    id = Some(rest.parse::<i64>().expect("integer SSE id"));
                } else if let Some(rest) = line.strip_prefix("event: ") {
                    event = Some(rest.to_string());
                } else if let Some(rest) = line.strip_prefix("data: ") {
                    data_lines.push(rest);
                }
            }
            let Some(event) = event else { continue };
            if event == "heartbeat" {
                continue;
            }
            let data: Value =
                serde_json::from_str(&data_lines.join("\n")).expect("valid SSE JSON payload");
            frames.push(ParsedSseFrame { id, event, data });
        }
    }
    frames
}

fn assert_problem_headers(headers: &axum::http::HeaderMap) {
    assert_eq!(
        headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("application/problem+json"))
    );
}

#[tokio::test]
async fn effective_mandate_patch_returns_result_streams_ordered_sse_and_preserves_history() {
    let test = boot_production_app("effective-sse").await;

    // Seed initial AAPL earnings balanced briefing (v1).
    let seeded = submit_starter(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        "str_aapl_earnings",
        "How exposed am I to AAPL into the earnings print?",
        "seed-aapl:0001",
    )
    .await;
    let rev_before = seeded["revision"].as_u64().expect("seeded revision");
    let (_, snap_before) = get_snapshot(&test.app, &test.cookie, SEED_ROOM_ID).await;
    let seq_before = snap_before["watermark"]["event_seq"]
        .as_i64()
        .expect("watermark before");

    // Open authenticated SSE stream from `seq_before` BEFORE calling PATCH /mandate.
    let sse_response = test
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/rooms/room_night_wire/events")
                .header(HOST, SYNTHETIC_HOST)
                .header(COOKIE, &test.cookie)
                .header("Last-Event-ID", seq_before.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("SSE response");
    assert_eq!(sse_response.status(), StatusCode::OK);
    assert_eq!(
        sse_response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    assert_eq!(
        sse_response
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // Call PATCH /api/v1/rooms/room_night_wire/mandate -> conservative (10% cap).
    let (status, headers, body) = patch_mandate(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "risk_band": "conservative",
            "expected_revision": rev_before,
            "idempotency_key": "mandate-patch:0001"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "PATCH failed: {body}");
    assert_eq!(
        headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("application/json"))
    );

    let parsed: MandateUpdateResult =
        serde_json::from_value(body.clone()).expect("response matches MandateUpdateResult");
    assert!(parsed.changed);
    assert_eq!(parsed.rebrief_status, RebriefStatus::Completed);
    assert_eq!(parsed.mandate.risk_band, "conservative");
    assert_eq!(parsed.mandate.cap.max_weight_pct, 10.0);
    assert_eq!(
        parsed.mandate.summary.as_deref(),
        Some("Conservative · 10% cap · 10Y · US+DM")
    );
    assert!(parsed.superseded_artifact_id.is_some());
    assert!(parsed.briefing_artifact_id.is_some());
    assert!(parsed.room_revision > rev_before);

    // Top-level keys match golden contracts/examples/mandate-update.json plus additive `comparison`.
    let golden: Value = serde_json::from_str(MANDATE_EXAMPLE).expect("golden mandate JSON");
    let response_keys: BTreeSet<&str> = body
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    let mut expected_keys: BTreeSet<&str> = golden
        .as_object()
        .expect("golden object")
        .keys()
        .map(String::as_str)
        .collect();
    expected_keys.insert("comparison");
    assert_eq!(response_keys, expected_keys);
    assert_eq!(body["comparison"]["previous_version"], 1);
    assert_eq!(body["comparison"]["current_version"], 2);

    // Fetch updated snapshot and verify non-destructive history + updated cap status & verdict.
    let (snap_status, snap_after) = get_snapshot(&test.app, &test.cookie, SEED_ROOM_ID).await;
    assert_eq!(snap_status, StatusCode::OK);
    assert_eq!(snap_after["revision"].as_u64(), Some(parsed.room_revision));
    let seq_after = snap_after["watermark"]["event_seq"]
        .as_i64()
        .expect("watermark after");
    assert!(seq_after > seq_before);

    let artifacts = snap_after["artifacts"].as_array().expect("artifacts");
    let briefings: Vec<&Value> = artifacts
        .iter()
        .filter(|a| a["kind"] == "briefing")
        .collect();
    assert_eq!(briefings.len(), 2, "prior briefing must be preserved");
    let v1_brief = briefings
        .iter()
        .find(|b| b["version"] == 1)
        .expect("v1 briefing");
    let v2_brief = briefings
        .iter()
        .find(|b| b["version"] == 2)
        .expect("v2 briefing");
    assert_eq!(v1_brief["status"], "superseded");
    assert!(v1_brief["supersedes"].is_null());
    assert_eq!(v2_brief["status"], "current");
    assert_eq!(v2_brief["supersedes"], v1_brief["artifact_id"]);
    assert_eq!(
        v2_brief["artifact_id"].as_str(),
        parsed.briefing_artifact_id.as_deref()
    );

    let mandates: Vec<&Value> = artifacts
        .iter()
        .filter(|a| a["kind"] == "mandate")
        .collect();
    assert_eq!(mandates.len(), 2, "prior mandate must be preserved");
    let superseded_mandate = mandates
        .iter()
        .find(|m| m["status"] == "superseded" && m["risk_band"] == "balanced")
        .expect("superseded balanced mandate");
    assert_eq!(
        superseded_mandate["artifact_id"].as_str(),
        parsed.superseded_artifact_id.as_deref()
    );
    let current_mandate = mandates
        .iter()
        .find(|m| m["status"] == "current" && m["risk_band"] == "conservative")
        .expect("current conservative mandate");
    assert_eq!(
        current_mandate["artifact_id"].as_str(),
        Some(parsed.mandate.artifact_id.as_str())
    );

    let current_book = artifacts
        .iter()
        .find(|a| a["kind"] == "book" && a["status"] == "current")
        .expect("current book");
    assert_eq!(current_book["cap_status"]["status"], "over");
    assert_eq!(current_book["cap_status"]["symbol"], "AAPL");
    assert_eq!(current_book["cap_status"]["cap_pct"], 10.0);
    let positions = current_book["positions"].as_array().expect("positions");
    let aapl = positions.iter().find(|p| p["symbol"] == "AAPL").unwrap();
    let msft = positions.iter().find(|p| p["symbol"] == "MSFT").unwrap();
    let vti = positions.iter().find(|p| p["symbol"] == "VTI").unwrap();
    assert_eq!(aapl["cap_eligible"], true);
    assert_eq!(aapl["flags"], json!(["cap"]));
    assert_eq!(msft["cap_eligible"], true);
    assert_eq!(msft["flags"], json!(["cap"]));
    assert_eq!(vti["cap_eligible"], false);
    assert_eq!(vti["flags"], json!([]));

    let current_verdict = artifacts
        .iter()
        .find(|a| a["kind"] == "verdict" && a["status"] == "current")
        .expect("current verdict");
    assert_eq!(current_verdict["stance_label"], "CAP NOW");
    assert_eq!(
        current_verdict["move_summary"],
        "−12.1 pts to 10% · ≈\u{00A0}$14,750"
    );

    // Verify ordered SSE frames streamed after commit: mandate.updated FIRST, then artifact.published & contribution.created.
    let frames = read_sse_frames_until_seq(sse_response.into_body(), seq_after).await;
    assert!(!frames.is_empty());
    for (idx, frame) in frames.iter().enumerate() {
        assert_eq!(
            frame.id,
            Some(seq_before + 1 + i64::try_from(idx).unwrap()),
            "SSE frame ids must be contiguous"
        );
    }
    let first = &frames[0];
    assert_eq!(first.event, "mandate.updated");
    assert_eq!(first.data["event_type"], "mandate.updated");
    assert_eq!(
        first.data["entity_id"],
        first.data["payload"]["artifact_id"]
    );
    assert_eq!(
        first.data["entity_revision"],
        first.data["payload"]["revision"]
    );
    assert_eq!(
        first.data["payload"]["artifact_id"],
        parsed.mandate.artifact_id
    );
    assert_eq!(first.data["payload"]["risk_band"], "conservative");
    assert_eq!(first.data["payload"]["horizon"], "10y");
    assert_eq!(first.data["payload"]["coverage"], "usdm");
    assert_eq!(first.data["payload"]["rebrief_status"], "completed");
    assert_eq!(
        first.data["payload"]["superseded_artifact_id"],
        json!(parsed.superseded_artifact_id)
    );
    assert_eq!(
        first.data["payload"]["briefing_artifact_id"],
        json!(parsed.briefing_artifact_id)
    );
    assert!(
        frames.iter().any(|f| f.event == "artifact.published"
            && f.data["payload"]["artifact_kind"] == "briefing"
            && f.data["payload"]["status"] == "current"),
        "SSE stream must include current briefing artifact.published"
    );
    assert!(
        frames.iter().any(|f| f.event == "artifact.published"
            && f.data["payload"]["artifact_kind"] == "briefing"
            && f.data["payload"]["status"] == "superseded"),
        "SSE stream must include superseded briefing artifact.published"
    );
    assert!(
        frames.iter().any(|f| f.event == "contribution.created"),
        "SSE stream must include re-filed contribution.created frames"
    );
}

#[tokio::test]
async fn noop_mandate_save_idempotent_replay_and_409_mandate_conflicts() {
    let test = boot_production_app("noop-conflict").await;
    let room = RoomId::parse(SEED_ROOM_ID).unwrap();

    // Seed v1 balanced mandate via starter submission.
    let seeded = submit_starter(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        "str_aapl_earnings",
        "How exposed am I to AAPL into the earnings print?",
        "seed-noop:0001",
    )
    .await;
    let rev1 = seeded["revision"].as_u64().unwrap();
    let events_before_noop = test.store.committed_events(&room, 0).await.unwrap().len();

    // No-op PATCH (balanced / 10y / usdm unchanged) creates zero versions and zero events.
    let (noop_status, noop_headers, noop_body) = patch_mandate(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "risk_band": "balanced",
            "horizon": "10y",
            "coverage": "usdm",
            "expected_revision": rev1,
            "idempotency_key": "mandate-noop:0001"
        }),
    )
    .await;
    assert_eq!(noop_status, StatusCode::OK, "noop failed: {noop_body}");
    assert_eq!(
        noop_headers
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(noop_body["changed"], false);
    assert_eq!(noop_body["rebrief_status"], "unchanged");
    assert!(noop_body["superseded_artifact_id"].is_null());
    assert!(noop_body["briefing_artifact_id"].is_null());
    assert_eq!(noop_body["room_revision"], rev1);
    assert_eq!(
        test.store.committed_events(&room, 0).await.unwrap().len(),
        events_before_noop
    );

    // Effective update with explicit idempotency_key.
    let (eff_status, _, eff_body) = patch_mandate(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "risk_band": "active",
            "expected_revision": rev1,
            "idempotency_key": "mandate-active:0001"
        }),
    )
    .await;
    assert_eq!(
        eff_status,
        StatusCode::OK,
        "active update failed: {eff_body}"
    );
    assert_eq!(eff_body["changed"], true);
    let rev2 = eff_body["room_revision"].as_u64().unwrap();
    let events_after_eff = test.store.committed_events(&room, 0).await.unwrap().len();

    // Verify Active-band D008 tolerance rule in snapshot.
    let (_, snap_active) = get_snapshot(&test.app, &test.cookie, SEED_ROOM_ID).await;
    let active_book = snap_active["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "book" && a["status"] == "current")
        .unwrap();
    assert_eq!(active_book["cap_status"]["status"], "over");
    let active_verdict = snap_active["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "verdict" && a["status"] == "current")
        .unwrap();
    assert_eq!(active_verdict["stance_label"], "HOLD THROUGH");
    assert_eq!(active_verdict["window_label"], "re-check 07 Jan");

    // Exact idempotent replay returns identical MandateUpdateResult without new writes.
    let (replay_status, replay_headers, replay_body) = patch_mandate(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "risk_band": "active",
            "expected_revision": rev1,
            "idempotency_key": "mandate-active:0001"
        }),
    )
    .await;
    assert_eq!(replay_status, StatusCode::OK);
    assert_eq!(
        replay_headers
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(replay_body, eff_body);
    assert_eq!(test.store.room_revision(&room).await.unwrap().get(), rev2);
    assert_eq!(
        test.store.committed_events(&room, 0).await.unwrap().len(),
        events_after_eff
    );

    // Conflicting idempotency key reuse fails closed with 409 MandateConflictProblem.
    let (conflict_status, conflict_headers, conflict_body) = patch_mandate(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "risk_band": "conservative",
            "expected_revision": rev2,
            "idempotency_key": "mandate-active:0001"
        }),
    )
    .await;
    assert_eq!(conflict_status, StatusCode::CONFLICT);
    assert_problem_headers(&conflict_headers);
    assert_eq!(
        conflict_body["type"],
        "https://terminalq.local/problems/mandate-conflict"
    );
    assert_eq!(conflict_body["title"], "Conflict");
    assert_eq!(conflict_body["status"], 409);
    assert_eq!(
        conflict_body["detail"],
        "The mandate update could not be accepted because of a conflict."
    );
    assert_eq!(conflict_body["code"], "conflicting_idempotency_key");
    assert_eq!(
        conflict_body["instance"],
        "/api/v1/rooms/room_night_wire/mandate"
    );
    assert!(conflict_body.get("errors").is_none());

    // Stale expected_revision (normal and > u64::MAX literal) fails closed with 409 stale_revision.
    for raw_body in [
        json!({
            "risk_band": "conservative",
            "expected_revision": rev1,
            "idempotency_key": "mandate-stale:0001"
        })
        .to_string(),
        r#"{"risk_band":"conservative","expected_revision":18446744073709551616,"idempotency_key":"mandate-stale:0002"}"#
            .to_string(),
        r#"{"risk_band":"conservative","expected_revision":1e100,"idempotency_key":"mandate-stale:0003"}"#
            .to_string(),
    ] {
        let (status, headers, body) = send_patch_mandate_raw(
            &test.app,
            "/api/v1/rooms/room_night_wire/mandate",
            SYNTHETIC_HOST,
            Some(SYNTHETIC_ORIGIN),
            Some(&test.cookie),
            Some("application/json"),
            raw_body,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "expected 409, got {body}");
        assert_problem_headers(&headers);
        assert_eq!(
            body["type"],
            "https://terminalq.local/problems/mandate-conflict"
        );
        assert_eq!(body["code"], "stale_revision");
        assert!(body.get("errors").is_none());
    }

    // Zero writes occurred from conflict rejections.
    assert_eq!(test.store.room_revision(&room).await.unwrap().get(), rev2);
    assert_eq!(
        test.store.committed_events(&room, 0).await.unwrap().len(),
        events_after_eff
    );
}

#[tokio::test]
async fn mandate_patch_fails_closed_on_auth_origin_host_authorization_validation_and_live_mode() {
    let test = boot_production_app("security-validation").await;
    let room = RoomId::parse(SEED_ROOM_ID).unwrap();

    // 1. Unauthenticated caller -> 401 (including on malformed %FF path: auth before path validation).
    for uri in [
        "/api/v1/rooms/room_night_wire/mandate",
        "/api/v1/rooms/%FF/mandate",
    ] {
        let (status, headers, body) = send_patch_mandate_raw(
            &test.app,
            uri,
            SYNTHETIC_HOST,
            Some(SYNTHETIC_ORIGIN),
            None,
            Some("application/json"),
            r#"{"risk_band":"conservative"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_problem_headers(&headers);
        assert_eq!(body["code"], "unauthorized");
    }

    // 2. Disallowed Host and missing/cross-origin Origin -> 403.
    let (host_status, host_headers, host_body) = send_patch_mandate_raw(
        &test.app,
        "/api/v1/rooms/room_night_wire/mandate",
        "evil.example.test:7313",
        Some("http://evil.example.test:7313"),
        Some(&test.cookie),
        Some("application/json"),
        r#"{"risk_band":"conservative"}"#,
    )
    .await;
    assert_eq!(host_status, StatusCode::FORBIDDEN);
    assert_problem_headers(&host_headers);
    assert_eq!(host_body["code"], "forbidden_host");

    for origin in [None, Some("http://evil.example.test:7313")] {
        let (origin_status, origin_headers, origin_body) = send_patch_mandate_raw(
            &test.app,
            "/api/v1/rooms/room_night_wire/mandate",
            SYNTHETIC_HOST,
            origin,
            Some(&test.cookie),
            Some("application/json"),
            r#"{"risk_band":"conservative"}"#,
        )
        .await;
        assert_eq!(origin_status, StatusCode::FORBIDDEN);
        assert_problem_headers(&origin_headers);
        assert_eq!(origin_body["code"], "forbidden_origin");
    }

    // 3. Invalid room_id, query params, non-JSON Content-Type -> 400 ValidationProblem (never 422).
    for bad_uri in [
        "/api/v1/rooms/%FF/mandate".to_string(),
        "/api/v1/rooms/roomother/mandate".to_string(),
        "/api/v1/rooms/room%25secret/mandate".to_string(),
        format!("/api/v1/rooms/room_{}/mandate", "a".repeat(250)),
    ] {
        let (status, headers, body) = send_patch_mandate_raw(
            &test.app,
            &bad_uri,
            SYNTHETIC_HOST,
            Some(SYNTHETIC_ORIGIN),
            Some(&test.cookie),
            Some("application/json"),
            r#"{"risk_band":"conservative"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "uri={bad_uri}: {body}");
        assert_problem_headers(&headers);
        assert_eq!(body["code"], "validation_error");
        assert_eq!(body["instance"], "/api/v1/rooms/_/mandate");
        assert_eq!(body["errors"][0]["field"], "room_id");
    }

    let (query_status, query_headers, query_body) = send_patch_mandate_raw(
        &test.app,
        "/api/v1/rooms/room_night_wire/mandate?debug=1",
        SYNTHETIC_HOST,
        Some(SYNTHETIC_ORIGIN),
        Some(&test.cookie),
        Some("application/json"),
        r#"{"risk_band":"conservative"}"#,
    )
    .await;
    assert_eq!(query_status, StatusCode::BAD_REQUEST);
    assert_problem_headers(&query_headers);
    assert_eq!(query_body["errors"][0]["field"], "$query");

    let (ct_status, ct_headers, ct_body) = send_patch_mandate_raw(
        &test.app,
        "/api/v1/rooms/room_night_wire/mandate",
        SYNTHETIC_HOST,
        Some(SYNTHETIC_ORIGIN),
        Some(&test.cookie),
        Some("text/plain"),
        r#"{"risk_band":"conservative"}"#,
    )
    .await;
    assert_eq!(ct_status, StatusCode::BAD_REQUEST);
    assert_problem_headers(&ct_headers);
    assert_eq!(ct_body["errors"][0]["field"], "$body");

    // 4. Invalid payloads, unknown properties, explicit nulls, bad enums -> 400 (NEVER 422), zero echoing!
    let secret_sentinel = "TOP_SECRET_VALUE_9999";
    let invalid_bodies: [(&str, &str); 13] = [
        ("{not-json", "$body"),
        ("{}", "mandate"),
        (
            r#"{"risk_band":"conservative","unknown_secret_prop":"TOP_SECRET_VALUE_9999"}"#,
            "$body",
        ),
        (r#"{"risk_band":null}"#, "risk_band"),
        (r#"{"horizon":null}"#, "horizon"),
        (r#"{"coverage":null}"#, "coverage"),
        (
            r#"{"risk_band":"conservative","expected_revision":null}"#,
            "expected_revision",
        ),
        (
            r#"{"risk_band":"conservative","expected_revision":-1}"#,
            "expected_revision",
        ),
        (
            r#"{"risk_band":"conservative","expected_revision":1.5}"#,
            "expected_revision",
        ),
        (
            r#"{"risk_band":"conservative","idempotency_key":null}"#,
            "idempotency_key",
        ),
        (r#"{"risk_band":"TOP_SECRET_VALUE_9999"}"#, "risk_band"),
        (r#"{"horizon":"TOP_SECRET_VALUE_9999"}"#, "horizon"),
        (
            r#"{"coverage":"usdm","idempotency_key":"bad"}"#,
            "idempotency_key",
        ),
    ];
    for (raw, expected_field) in invalid_bodies {
        let (status, headers, body) = send_patch_mandate_raw(
            &test.app,
            "/api/v1/rooms/room_night_wire/mandate",
            SYNTHETIC_HOST,
            Some(SYNTHETIC_ORIGIN),
            Some(&test.cookie),
            Some("application/json"),
            raw,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "payload {raw} must return 400 (never 422), got {status}: {body}"
        );
        assert_problem_headers(&headers);
        assert_eq!(body["code"], "validation_error");
        assert_eq!(
            body["errors"][0]["field"].as_str(),
            Some(expected_field),
            "payload={raw}: {body}"
        );
        let serialized = body.to_string();
        assert!(
            !serialized.contains(secret_sentinel),
            "problem body must never echo sensitive input: {serialized}"
        );
    }

    // 5. Missing room -> 404 NotFoundProblem.
    let (missing_status, missing_headers, missing_body) = patch_mandate(
        &test.app,
        &test.cookie,
        "room_missing_999",
        json!({ "risk_band": "conservative" }),
    )
    .await;
    assert_eq!(missing_status, StatusCode::NOT_FOUND);
    assert_problem_headers(&missing_headers);
    assert_eq!(missing_body["code"], "room_not_found");

    // Verify room remained completely untouched.
    assert_eq!(test.store.room_revision(&room).await.unwrap().get(), 0);
    assert!(
        test.store
            .committed_events(&room, 0)
            .await
            .unwrap()
            .is_empty()
    );

    // 6. Unauthorized principal (outsider) -> 403 ForbiddenProblem, zero writes.
    let outsider = boot_app_for_principal("outsider", outsider_principal(), Mode::Synthetic).await;
    let (forbid_status, forbid_headers, forbid_body) = patch_mandate(
        &outsider.app,
        &outsider.cookie,
        SEED_ROOM_ID,
        json!({ "risk_band": "conservative" }),
    )
    .await;
    assert_eq!(forbid_status, StatusCode::FORBIDDEN);
    assert_problem_headers(&forbid_headers);
    assert_eq!(forbid_body["code"], "forbidden");
    assert_eq!(outsider.store.room_revision(&room).await.unwrap().get(), 0);

    // 7. Live mode -> 503 UnavailableProblem, zero writes.
    let live = boot_app_for_principal("live", owner_principal(), Mode::Live).await;
    let (live_status, live_headers, live_body) = patch_mandate(
        &live.app,
        &live.cookie,
        SEED_ROOM_ID,
        json!({ "risk_band": "conservative" }),
    )
    .await;
    assert_eq!(live_status, StatusCode::SERVICE_UNAVAILABLE);
    assert_problem_headers(&live_headers);
    assert_eq!(live_body["code"], "store_unavailable");
    assert_eq!(live.store.room_revision(&room).await.unwrap().get(), 0);
}

#[tokio::test]
async fn portfolio_drift_conservative_rebrief_honors_d001_stance_over_http() {
    let test = boot_production_app("drift-conservative").await;

    let seeded = submit_starter(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        "str_portfolio_drift",
        "Where has the book drifted from my target mix?",
        "seed-drift:0001",
    )
    .await;
    let rev1 = seeded["revision"].as_u64().unwrap();

    let (status, _, body) = patch_mandate(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "risk_band": "conservative",
            "expected_revision": rev1,
            "idempotency_key": "drift-conservative:0001"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "drift PATCH failed: {body}");
    assert_eq!(body["changed"], true);

    let (_, snap) = get_snapshot(&test.app, &test.cookie, SEED_ROOM_ID).await;
    let current_verdict = snap["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "verdict" && a["status"] == "current")
        .expect("current verdict");
    assert_eq!(current_verdict["stance_label"], "CAP, THEN REBALANCE");
}

#[tokio::test]
async fn mandate_patch_scopes_to_night_wire_room_with_authorization_precedence() {
    // Authorized owner of an existing non-Night-Wire room (`room_other`) gets 404 without writes.
    let owner = boot_app_for_principal("other-owner", owner_principal(), Mode::Synthetic).await;
    let room_other = RoomId::parse("room_other").unwrap();
    let room_night_wire = RoomId::parse(SEED_ROOM_ID).unwrap();
    let (owner_status, owner_headers, owner_body) = patch_mandate(
        &owner.app,
        &owner.cookie,
        "room_other",
        json!({ "risk_band": "conservative" }),
    )
    .await;
    assert_eq!(owner_status, StatusCode::NOT_FOUND);
    assert_problem_headers(&owner_headers);
    assert_eq!(owner_body["code"], "room_not_found");
    assert_eq!(
        owner.store.room_revision(&room_other).await.unwrap().get(),
        0
    );
    assert!(
        owner
            .store
            .committed_events(&room_other, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        owner
            .store
            .room_revision(&room_night_wire)
            .await
            .unwrap()
            .get(),
        0
    );

    // Unauthorized outsider on existing `room_other` fails closed with 403 forbidden (not 404).
    let outsider =
        boot_app_for_principal("other-outsider", outsider_principal(), Mode::Synthetic).await;
    let (outsider_status, outsider_headers, outsider_body) = patch_mandate(
        &outsider.app,
        &outsider.cookie,
        "room_other",
        json!({ "risk_band": "conservative" }),
    )
    .await;
    assert_eq!(outsider_status, StatusCode::FORBIDDEN);
    assert_problem_headers(&outsider_headers);
    assert_eq!(outsider_body["code"], "forbidden");
    assert_eq!(
        outsider
            .store
            .room_revision(&room_other)
            .await
            .unwrap()
            .get(),
        0
    );
}
