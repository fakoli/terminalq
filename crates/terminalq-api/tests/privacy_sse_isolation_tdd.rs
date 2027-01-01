//! Multi-principal HTTP/SSE privacy isolation (`TQ-101`) and per-principal
//! runtime/disclosure idempotency retention (`TQ-115`) TDD suite
//! (`terminalq-08-spine-security-contracts:T801`).

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::Body;
use axum::http::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use chrono::{DateTime, SecondsFormat, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};
use terminalq_api::auth::{
    AuthState, LOCAL_OWNER_DISPLAY_NAME, LOCAL_OWNER_PRINCIPAL_ID, SessionPrincipal,
};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::routes;
use terminalq_api::runtime_routes::{
    MAX_IDEMPOTENCY_ENTRIES_PER_PRINCIPAL, MAX_TRACKED_PRINCIPALS, RuntimeRoutesState,
    router as runtime_router,
};
use terminalq_api::server::{initialize_services_with_preferences, router_with_auth_and_services};
use terminalq_api::services_disclosure_routes::{
    ServicesDisclosureState, router as services_rest_router, router_with_authorized_sse,
};
use terminalq_api::sse::SseService;
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyMode,
    PolicyService, PrincipalRole, ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::RoomId;
use terminalq_runtime::revocation_bus::RevocationBus;
use terminalq_store::deletion_journal::PurgeWorker;
use terminalq_store::disclosures::{
    CreateDisclosureProposalRequest, DisclosureAudienceScope, DisclosureStore,
    PRIVACY_DURABLE_EVENT_TYPES,
};
use terminalq_store::events::{EventStore, ReplayReset};
use terminalq_store::preferences::PreferenceStore;
use terminalq_store::service_bindings::{
    ServiceBindingStore, ServiceConnectionStatus, ServiceProviderKind, VaultStatus,
};
use terminalq_store::startup::open_local;
use terminalq_store::tx::CommittedEventPublisher;
use tower::ServiceExt;

// HTTP decisions check the real clock even when the creation event uses a fixed fixture date.
fn pending_disclosure_expiry() -> String {
    DateTime::<Utc>::from(SystemTime::now() + Duration::from_secs(3600))
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}

const TEST_HOST: &str = "127.0.0.1:7313";
const TEST_ORIGIN: &str = "http://127.0.0.1:7313";
const SECRET_A: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const SECRET_B: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

const PRINCIPAL_A_ID: &str = LOCAL_OWNER_PRINCIPAL_ID;
const PRINCIPAL_B_ID: &str = "prn_other_human";
const PRINCIPAL_B_OWNER_ID: &str = "prn_other_owner";

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn unique_temp_dir(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut path = std::env::temp_dir();
    path.push(format!("tq-t801-{label}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("create temp dir");
    path
}

fn principal_a() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: PRINCIPAL_A_ID,
        kind: "human",
        display_name: LOCAL_OWNER_DISPLAY_NAME,
        role: "owner",
        owner_principal_id: None,
    }
}

fn principal_b_member() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: PRINCIPAL_B_ID,
        kind: "human",
        display_name: "Colleague Member",
        role: "member",
        owner_principal_id: None,
    }
}

fn principal_b_owner() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: PRINCIPAL_B_OWNER_ID,
        kind: "human",
        display_name: "Second Operator",
        role: "owner",
        owner_principal_id: None,
    }
}

fn bot_caller_for_owner(
    owner_id: &str,
    bot_id: &str,
    room_id: &str,
    run_id: &str,
) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let owner = Principal::new(
        PrincipalId::parse(owner_id).expect("owner pid"),
        PrincipalKind::Human,
        "Room Owner",
    )
    .expect("owner principal");
    let bot_principal = Principal::new(
        PrincipalId::parse(bot_id).expect("bot pid"),
        PrincipalKind::Bot,
        "Desk Bot",
    )
    .expect("bot principal");
    let attr = BotActionAttribution::new(
        bot_principal,
        BotId::parse(bot_id).expect("bot id"),
        owner,
        "ses_bot_t801",
        PrincipalRole::Member,
        RoomId::parse(room_id).expect("room id"),
        BotRunId::parse(run_id).expect("run id"),
    )
    .expect("bot attribution");
    policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(CallerIdentity::Bot(attr)),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Write,
            policy_revision: Revision::new(1).expect("rev 1"),
            timestamp_epoch_ms: 1_768_487_400_000,
        })
        .expect("resolved bot caller")
        .0
}

async fn setup_store(label: &str) -> (PathBuf, AppConfig, SqlitePool, PreferenceStore) {
    let home = unique_temp_dir(label);
    let config = AppConfig::new(&home, Mode::Synthetic);
    std::fs::create_dir_all(config.active_root().join("data")).expect("active data dir");
    std::fs::create_dir_all(config.live_root.join("data")).expect("live data dir");
    let pool = open_local(&config.store_path(), true)
        .await
        .expect("open_local synthetic store");
    let prefs = PreferenceStore::new(pool.clone());
    prefs.initialize().await.expect("preferences init");
    let owner = PrincipalId::parse(PRINCIPAL_A_ID).expect("owner id");
    prefs
        .provision_owner_principal(&owner, LOCAL_OWNER_DISPLAY_NAME, "2026-06-01T10:00:00Z")
        .await
        .expect("provision owner");

    for (id, kind, name) in [
        (PRINCIPAL_B_ID, "human", "Colleague Member"),
        (PRINCIPAL_B_OWNER_ID, "human", "Second Operator"),
        ("bot_vigil", "bot", "VIGIL"),
    ] {
        sqlx::query(
            "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
             VALUES (?, ?, ?, '2026-06-01T10:00:00Z')",
        )
        .bind(id)
        .bind(kind)
        .bind(name)
        .execute(&pool)
        .await
        .expect("seed principal");
    }

    (home, config, pool, prefs)
}

async fn seed_shared_room(pool: &SqlitePool, room_id: &str, owner_id: &str, other_member_id: &str) {
    sqlx::query(
        "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at)
         VALUES (?, ?, 'Shared Privacy Desk', '2026-06-01T10:00:00Z')",
    )
    .bind(room_id)
    .bind(owner_id)
    .execute(pool)
    .await
    .expect("seed room");
    sqlx::query(
        "INSERT OR IGNORE INTO room_settings
            (room_id, room_kind, room_status, policy_revision, roster_revision, updated_at)
         VALUES (?, 'persistent', 'active', 1, 1, '2026-06-01T10:00:00Z')",
    )
    .bind(room_id)
    .execute(pool)
    .await
    .expect("seed room_settings");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES (?, ?, 'owner')",
    )
    .bind(room_id)
    .bind(owner_id)
    .execute(pool)
    .await
    .expect("seed owner membership");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES (?, ?, 'member')",
    )
    .bind(room_id)
    .bind(other_member_id)
    .execute(pool)
    .await
    .expect("seed member membership");
}

async fn bootstrap_cookie(app: &Router, secret: &str) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, TEST_HOST)
                .header(ORIGIN, TEST_ORIGIN)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "secret": secret }).to_string()))
                .expect("bootstrap request"),
        )
        .await
        .expect("bootstrap response");
    assert_eq!(response.status(), StatusCode::OK, "bootstrap must succeed");
    let cookie = response
        .headers()
        .get(SET_COOKIE)
        .expect("Set-Cookie header")
        .to_str()
        .expect("utf8 Set-Cookie");
    cookie.split(';').next().expect("cookie kv").to_owned()
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: &str,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(HOST, TEST_HOST)
        .header(COOKIE, cookie);
    if method != Method::GET && method != Method::HEAD {
        builder = builder.header(ORIGIN, TEST_ORIGIN);
    }
    let req_body = match body {
        Some(value) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(req_body).expect("json request"))
        .await
        .expect("json response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("response body")
        .to_bytes();
    let json_val = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("valid JSON response")
    };
    (status, headers, json_val)
}

#[derive(Debug, Clone)]
struct ParsedSseFrame {
    id: Option<i64>,
    event: String,
    data: Value,
}

struct HttpSseReader {
    body: Body,
    buffer: String,
}

impl HttpSseReader {
    async fn open(app: &Router, room_id: &str, cookie: &str, last_event_id: Option<&str>) -> Self {
        let mut builder = Request::builder()
            .method(Method::GET)
            .uri(format!("/api/v1/rooms/{room_id}/events"))
            .header(HOST, TEST_HOST)
            .header(COOKIE, cookie);
        if let Some(cursor) = last_event_id {
            builder = builder.header("Last-Event-ID", cursor);
        }
        let response = app
            .clone()
            .oneshot(builder.body(Body::empty()).expect("sse request"))
            .await
            .expect("sse response");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "SSE subscribe for {room_id} must succeed"
        );
        assert_eq!(
            response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/event-stream")
        );
        Self {
            body: response.into_body(),
            buffer: String::new(),
        }
    }

    async fn next_non_heartbeat(&mut self, timeout: Duration) -> Option<ParsedSseFrame> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return None;
            }
            let frame = self.next_frame(deadline - now).await?;
            if frame.event == "heartbeat" {
                continue;
            }
            return Some(frame);
        }
    }

    async fn next_frame(&mut self, timeout: Duration) -> Option<ParsedSseFrame> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(pos) = self.buffer.find("\n\n") {
                let raw = self.buffer[..pos].to_owned();
                self.buffer.drain(..pos + 2);
                if raw.trim().is_empty() {
                    continue;
                }
                return Some(parse_sse_frame(&raw));
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return None;
            }
            let chunk = tokio::time::timeout(deadline - now, self.body.frame())
                .await
                .ok()?;
            match chunk {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        self.buffer.push_str(&String::from_utf8_lossy(&data));
                    }
                }
                Some(Err(_)) | None => return None,
            }
        }
    }
}

fn parse_sse_frame(raw: &str) -> ParsedSseFrame {
    let mut id = None;
    let mut event = String::new();
    let mut data_lines = Vec::new();
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("id:") {
            id = rest.trim().parse::<i64>().ok();
        } else if let Some(rest) = line.strip_prefix("event:") {
            event = rest.trim().to_owned();
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim());
        }
    }
    let data_str = data_lines.join("\n");
    let data = serde_json::from_str::<Value>(&data_str)
        .unwrap_or_else(|err| panic!("invalid SSE JSON frame ({err}): {raw}"));
    ParsedSseFrame { id, event, data }
}

fn valid_bot_create_payload(
    bot_id: Option<&str>,
    display_name: &str,
    idempotency_key: &str,
) -> Value {
    let mut obj = json!({
        "display_name": display_name,
        "role": "Macro and filing synthesis specialist",
        "instructions": "Analyze filings deterministically.",
        "instructions_summary": "Synthesizes filings and local tool evidence.",
        "harness_id": "synthetic",
        "model_selection": {
            "provider_alias": "local_synthetic",
            "model_id": "synthetic-desk-v1"
        },
        "declared_capabilities": [
            "read_room_context",
            "read_documents",
            "deterministic_calculation",
            "publish_contribution"
        ],
        "required_tools": ["document_retrieve", "deterministic_calculate"],
        "supported_output_types": ["contribution", "evidence_summary"],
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
        "idempotency_key": idempotency_key
    });
    if let Some(id) = bot_id {
        obj["bot_id"] = json!(id);
    }
    obj
}

#[tokio::test]
async fn full_server_privacy_sse_isolates_owner_events_and_signals_revocation_reset() {
    let (home, config, pool, prefs) = setup_store("full-server-sse").await;
    let room_id = "room_shared_priv";
    let parsed_room = RoomId::parse(room_id).expect("room id");
    seed_shared_room(&pool, room_id, PRINCIPAL_A_ID, PRINCIPAL_B_ID).await;

    let prepared = initialize_services_with_preferences(&config, prefs)
        .await
        .expect("initialize server services");
    let services = prepared.start_dispatcher();

    let auth_a =
        AuthState::from_bootstrap_secret_for_principal(SECRET_A, Mode::Synthetic, principal_a());
    let auth_b = AuthState::from_bootstrap_secret_for_principal(
        SECRET_B,
        Mode::Synthetic,
        principal_b_member(),
    );

    let app_a = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        auth_a,
        services.clone(),
    );
    let app_b = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        auth_b,
        services.clone(),
    );
    let cookie_a = bootstrap_cookie(&app_a, SECRET_A).await;
    let cookie_b = bootstrap_cookie(&app_b, SECRET_B).await;

    // Both Principal A (owner) and Principal B (non-owner room member) open live
    // SSE streams against the production `server.rs` router simultaneously.
    let mut stream_a = HttpSseReader::open(&app_a, room_id, &cookie_a, None).await;
    let mut stream_b = HttpSseReader::open(&app_b, room_id, &cookie_b, None).await;

    // 1. Trigger `memory.updated` via HTTP POST /api/v1/memories (room_shared).
    let (status, _, created_mem) = send_json(
        &app_a,
        Method::POST,
        "/api/v1/memories",
        &cookie_a,
        Some(json!({
            "subject": "Private Desk Note",
            "content": "OWNER_ONLY_MEMORY_CONTENT",
            "scope": "room_shared",
            "room_id": room_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let memory_id = created_mem["memory_id"]
        .as_str()
        .expect("memory_id")
        .to_owned();

    // 2. Trigger `memory.updated` (forgotten) via HTTP DELETE /api/v1/memories/{memory_id},
    //    then run `PurgeWorker::run_once` to commit and fan out `deletion.progressed`.
    let (status, _, _) = send_json(
        &app_a,
        Method::DELETE,
        &format!("/api/v1/memories/{memory_id}"),
        &cookie_a,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let journal = services
        .privacy_journal()
        .expect("server privacy journal configured")
        .clone();
    let purge_worker = PurgeWorker::new(pool.clone(), journal, PolicyMode::Synthetic);
    let purge_report = purge_worker
        .run_once("2026-06-01T12:00:05Z")
        .await
        .expect("run deletion purge pass");
    assert_eq!(purge_report.completed_jobs, 1);
    let deletion_event = purge_report
        .jobs
        .iter()
        .find_map(|job| job.progressed_event.as_ref())
        .expect("deletion.progressed event committed");
    services.sse().publish_privacy_event(deletion_event);

    // 3. Trigger `disclosure.requested`, then decide it (`approve_once`, `room_members`)
    //    which emits room-visible `contribution.created` AND owner-only `disclosure.resolved`.
    let disclosure_store = DisclosureStore::new(pool.clone(), PolicyMode::Synthetic);
    let vigil = bot_caller_for_owner(PRINCIPAL_A_ID, "bot_vigil", room_id, "run_t801_01");
    let proposal = disclosure_store
        .create_proposal(
            &vigil,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_t801_01".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_t801_01".to_owned(),
                destination_room_id: parsed_room.clone(),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                proposed_summary: "Approved shared synthesis after private events".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: pending_disclosure_expiry(),
                now: "2026-06-01T12:00:00Z".to_owned(),
                timestamp_epoch_ms: 1_780_315_200_000,
            },
        )
        .await
        .expect("create disclosure proposal");
    services.sse().publish_privacy_event(&proposal.event);

    let (status, _, _) = send_json(
        &app_a,
        Method::POST,
        "/api/v1/me/disclosures/dsc_t801_01/decide",
        &cookie_a,
        Some(json!({
            "decision": "approve_once",
            "expected_revision": 1,
            "expected_content_sha256": proposal.proposal.content_sha256,
            "expected_destination_room_id": room_id,
            "expected_audience_scope": "room_members",
            "expected_policy_version": proposal.proposal.policy_version,
            "acknowledge_non_recallable": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Principal A must receive memory.updated (created), memory.updated (forgotten),
    // deletion.progressed, disclosure.requested, contribution.created, and disclosure.resolved
    // in strictly increasing sequence order with zero reset frames.
    let mut owner_live_events = Vec::new();
    let mut prev_seq = 0_i64;
    for _ in 0..6 {
        let frame = stream_a
            .next_non_heartbeat(Duration::from_secs(3))
            .await
            .expect("owner live frame");
        assert_ne!(
            frame.event, "reset",
            "owner must not receive spurious reset: {:?}",
            frame
        );
        let seq = frame.id.expect("event id");
        assert!(seq > prev_seq, "sequences must advance strictly");
        prev_seq = seq;
        owner_live_events.push(frame.event);
    }
    assert!(owner_live_events.contains(&"memory.updated".to_owned()));
    assert!(owner_live_events.contains(&"deletion.progressed".to_owned()));
    assert!(owner_live_events.contains(&"disclosure.requested".to_owned()));
    assert!(owner_live_events.contains(&"contribution.created".to_owned()));
    assert!(owner_live_events.contains(&"disclosure.resolved".to_owned()));

    // Principal B (non-owner) MUST receive ONLY the room-visible `contribution.created`
    // and ZERO owner-only privacy events!
    let member_live = stream_b
        .next_non_heartbeat(Duration::from_secs(3))
        .await
        .expect("member receives room-visible contribution.created");
    assert_eq!(member_live.event, "contribution.created");
    assert!(
        stream_b
            .next_non_heartbeat(Duration::from_millis(200))
            .await
            .is_none(),
        "non-owner must not receive any owner-only privacy events live"
    );

    // Verify Last-Event-ID: 0 HTTP replay BEFORE revocation leaks ZERO privacy events to Principal B.
    let mut replay_b_pre = HttpSseReader::open(&app_b, room_id, &cookie_b, Some("0")).await;
    let replayed_b_frame = replay_b_pre
        .next_non_heartbeat(Duration::from_secs(3))
        .await
        .expect("non-owner replay delivers room-visible contribution.created");
    assert_eq!(replayed_b_frame.event, "contribution.created");
    assert!(
        replay_b_pre
            .next_non_heartbeat(Duration::from_millis(200))
            .await
            .is_none(),
        "Last-Event-ID: 0 replay must deliver zero owner-only privacy events to non-owner"
    );
    drop(replay_b_pre);

    // 4. Connect and revoke a personal service for Principal A -> triggers `service.revoked`.
    let (status, _, connected) = send_json(
        &app_a,
        Method::POST,
        "/api/v1/me/services",
        &cookie_a,
        Some(json!({
            "provider": "watchlist",
            "account_ref": "acct_t801_rev",
            "account_label": "Watchlist T801",
            "granted_scopes": ["watchlist:read"],
            "vault_ref": "vlt_t801_rev"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let binding_id = connected["binding_id"].as_str().expect("binding_id");

    // Grant the service binding explicitly to our shared room before revoking it.
    let (status, _, _) = send_json(
        &app_a,
        Method::PATCH,
        &format!("/api/v1/me/services/{binding_id}"),
        &cookie_a,
        Some(json!({
            "expected_revision": 1,
            "permitted_room_ids": [room_id]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = send_json(
        &app_a,
        Method::POST,
        &format!("/api/v1/me/services/{binding_id}/revoke"),
        &cookie_a,
        Some(json!({
            "expected_revision": 2,
            "reason": "Revoke for T801 isolation test"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Principal A receives `service.revoked` live.
    let owner_revoked = stream_a
        .next_non_heartbeat(Duration::from_secs(3))
        .await
        .expect("owner receives service.revoked");
    assert_eq!(owner_revoked.event, "service.revoked");
    assert_eq!(
        owner_revoked.data["payload"]["owner_principal_id"],
        json!(PRINCIPAL_A_ID)
    );

    // Principal B's active live stream MUST receive `reset` (`reason: "authorization_changed"`)
    // and NEVER receive `service.revoked`!
    let member_reset = stream_b
        .next_non_heartbeat(Duration::from_secs(3))
        .await
        .expect("non-owner receives authorization_changed reset");
    assert_eq!(member_reset.event, "reset");
    assert_eq!(member_reset.data["reason"], json!("authorization_changed"));
    assert!(
        stream_b
            .next_non_heartbeat(Duration::from_millis(200))
            .await
            .is_none(),
        "reset must terminate non-owner stream without leaking service.revoked"
    );

    // 5. After revocation:
    //    - Non-owner replaying from Last-Event-ID: 0 receives reset(authorization_changed) and zero privacy events.
    let mut replay_b_post = HttpSseReader::open(&app_b, room_id, &cookie_b, Some("0")).await;
    let post_reset = replay_b_post
        .next_non_heartbeat(Duration::from_secs(3))
        .await
        .expect("stale Last-Event-ID: 0 after revocation resets");
    assert_eq!(post_reset.event, "reset");
    assert_eq!(post_reset.data["reason"], json!("authorization_changed"));
    assert!(
        replay_b_post
            .next_non_heartbeat(Duration::from_millis(200))
            .await
            .is_none()
    );

    //    - Owner fresh subscribe (no Last-Event-ID) replays all 7 events (all 5 privacy types + contribution.created) in order.
    let mut replay_a_fresh = HttpSseReader::open(&app_a, room_id, &cookie_a, None).await;
    let mut owner_replayed_types = Vec::new();
    for _ in 0..7 {
        let frame = replay_a_fresh
            .next_non_heartbeat(Duration::from_secs(3))
            .await
            .expect("owner fresh replay frame");
        assert_ne!(frame.event, "reset");
        owner_replayed_types.push(frame.event);
    }
    for required in PRIVACY_DURABLE_EVENT_TYPES {
        assert!(
            owner_replayed_types.iter().any(|t| t == required),
            "owner replay must contain {required}, got {owner_replayed_types:?}"
        );
    }

    //    - Non-owner fresh subscribe (no Last-Event-ID) receives ONLY `contribution.created` and ZERO privacy events.
    let mut replay_b_fresh = HttpSseReader::open(&app_b, room_id, &cookie_b, None).await;
    let b_fresh = replay_b_fresh
        .next_non_heartbeat(Duration::from_secs(3))
        .await
        .expect("non-owner fresh replay frame");
    assert_eq!(b_fresh.event, "contribution.created");
    assert!(
        replay_b_fresh
            .next_non_heartbeat(Duration::from_millis(200))
            .await
            .is_none(),
        "non-owner fresh replay must receive zero privacy events"
    );

    //    - Freshly constructed SseService (simulating server restart) enforces durable service.revoked watermark.
    let restarted_sse = SseService::new(EventStore::new(pool.clone()))
        .with_disclosure_store(DisclosureStore::new(pool.clone(), PolicyMode::Synthetic));
    let mut restarted_stream = restarted_sse
        .subscribe(
            &PrincipalId::parse(PRINCIPAL_B_ID).expect("pid b"),
            &parsed_room,
            Some("0"),
        )
        .await
        .expect("restarted subscribe");
    let restarted_frame = restarted_stream
        .next_frame()
        .await
        .expect("restarted reset frame");
    assert_eq!(restarted_frame.event(), "reset");
    assert_eq!(
        restarted_frame.data()["reason"],
        json!("authorization_changed")
    );

    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test]
async fn simultaneous_bidirectional_authorized_privacy_sse_isolates_principal_a_and_b() {
    let (home, _config, pool, _prefs) = setup_store("bidir-authorized-sse").await;
    let room_id = "room_bidir_priv";
    let parsed_room = RoomId::parse(room_id).expect("room id");
    seed_shared_room(&pool, room_id, PRINCIPAL_A_ID, PRINCIPAL_B_ID).await;

    let auth_a =
        AuthState::from_bootstrap_secret_for_principal(SECRET_A, Mode::Synthetic, principal_a());
    let auth_b = AuthState::from_bootstrap_secret_for_principal(
        SECRET_B,
        Mode::Synthetic,
        principal_b_member(),
    );
    let disclosure_store = DisclosureStore::new(pool.clone(), PolicyMode::Synthetic);
    let state_a = ServicesDisclosureState::new(
        auth_a.clone(),
        ServiceBindingStore::new(pool.clone(), PolicyMode::Synthetic),
        disclosure_store.clone(),
        RevocationBus::new(),
    );
    let state_b = state_a.with_auth(auth_b.clone());

    let app_a = routes::router(auth_a).merge(router_with_authorized_sse(state_a.clone()));
    let app_b = routes::router(auth_b).merge(router_with_authorized_sse(state_b));

    let cookie_a = bootstrap_cookie(&app_a, SECRET_A).await;
    let cookie_b = bootstrap_cookie(&app_b, SECRET_B).await;

    let mut stream_a = HttpSseReader::open(&app_a, room_id, &cookie_a, None).await;
    let mut stream_b = HttpSseReader::open(&app_b, room_id, &cookie_b, None).await;

    // Emit an owner-only disclosure.requested for Principal A and one for Principal B.
    let bot_for_a = bot_caller_for_owner(PRINCIPAL_A_ID, "bot_vigil", room_id, "run_bidir_a");
    let prop_a = disclosure_store
        .create_proposal(
            &bot_for_a,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_bidir_a".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_bidir_a".to_owned(),
                destination_room_id: parsed_room.clone(),
                audience_scope: DisclosureAudienceScope::OwnerOnly,
                proposed_summary: "PRIVATE_FOR_PRINCIPAL_A_ONLY".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: pending_disclosure_expiry(),
                now: "2026-06-01T12:00:00Z".to_owned(),
                timestamp_epoch_ms: 1_780_315_200_000,
            },
        )
        .await
        .expect("proposal A");
    state_a.sse().publish_authorized(&prop_a.event);

    let bot_for_b = bot_caller_for_owner(PRINCIPAL_B_ID, "bot_vigil", room_id, "run_bidir_b");
    let prop_b = disclosure_store
        .create_proposal(
            &bot_for_b,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_bidir_b".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_bidir_b".to_owned(),
                destination_room_id: parsed_room.clone(),
                audience_scope: DisclosureAudienceScope::OwnerOnly,
                proposed_summary: "PRIVATE_FOR_PRINCIPAL_B_ONLY".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: pending_disclosure_expiry(),
                now: "2026-06-01T12:00:01Z".to_owned(),
                timestamp_epoch_ms: 1_780_315_201_000,
            },
        )
        .await
        .expect("proposal B");
    state_a.sse().publish_authorized(&prop_b.event);

    // Emit a room-visible event afterwards to prove neither stream hits a sequence gap.
    let prop_shared = disclosure_store
        .create_proposal(
            &bot_for_a,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_bidir_shared".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_bidir_shared".to_owned(),
                destination_room_id: parsed_room.clone(),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                proposed_summary: "Shared room bulletin".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: pending_disclosure_expiry(),
                now: "2026-06-01T12:00:02Z".to_owned(),
                timestamp_epoch_ms: 1_780_315_202_000,
            },
        )
        .await
        .expect("shared proposal");
    state_a.sse().publish_authorized(&prop_shared.event);

    let (status, _, _) = send_json(
        &app_a,
        Method::POST,
        "/api/v1/me/disclosures/dsc_bidir_shared/decide",
        &cookie_a,
        Some(json!({
            "decision": "approve_once",
            "expected_revision": 1,
            "expected_content_sha256": prop_shared.proposal.content_sha256,
            "expected_destination_room_id": room_id,
            "expected_audience_scope": "room_members",
            "expected_policy_version": prop_shared.proposal.policy_version,
            "acknowledge_non_recallable": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Principal A receives ONLY A's disclosures + shared contribution, NEVER B's disclosure!
    let mut a_frames = Vec::new();
    for _ in 0..4 {
        let f = stream_a
            .next_non_heartbeat(Duration::from_secs(3))
            .await
            .expect("A live frame");
        assert_ne!(f.event, "reset");
        assert_ne!(
            f.data["payload"]["owner_principal_id"],
            json!(PRINCIPAL_B_ID),
            "Principal A must NEVER receive Principal B's privacy event: {:?}",
            f
        );
        assert_ne!(f.data["payload"]["disclosure_id"], json!("dsc_bidir_b"));
        a_frames.push(f);
    }
    assert!(
        a_frames
            .iter()
            .any(|f| f.data["payload"]["disclosure_id"] == json!("dsc_bidir_a"))
    );
    assert!(a_frames.iter().any(|f| f.event == "contribution.created"));

    // Principal B receives ONLY B's disclosure + shared contribution, NEVER A's disclosures!
    let b1 = stream_b
        .next_non_heartbeat(Duration::from_secs(3))
        .await
        .expect("B live frame 1");
    let b2 = stream_b
        .next_non_heartbeat(Duration::from_secs(3))
        .await
        .expect("B live frame 2");
    assert_eq!(b1.event, "disclosure.requested");
    assert_eq!(b1.data["payload"]["disclosure_id"], json!("dsc_bidir_b"));
    assert_eq!(
        b1.data["payload"]["owner_principal_id"],
        json!(PRINCIPAL_B_ID)
    );
    assert_eq!(b2.event, "contribution.created");
    assert!(
        stream_b
            .next_non_heartbeat(Duration::from_millis(200))
            .await
            .is_none(),
        "Principal B must NEVER receive Principal A's privacy events"
    );

    // Replaying from Last-Event-ID: 0 preserves bidirectional isolation for both principals.
    let mut replay_b = HttpSseReader::open(&app_b, room_id, &cookie_b, Some("0")).await;
    let rb1 = replay_b
        .next_non_heartbeat(Duration::from_secs(3))
        .await
        .expect("B replay 1");
    let rb2 = replay_b
        .next_non_heartbeat(Duration::from_secs(3))
        .await
        .expect("B replay 2");
    assert_eq!(rb1.data["payload"]["disclosure_id"], json!("dsc_bidir_b"));
    assert_eq!(rb2.event, "contribution.created");
    assert!(
        replay_b
            .next_non_heartbeat(Duration::from_millis(200))
            .await
            .is_none()
    );

    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test]
async fn runtime_idempotency_per_principal_eviction_preserves_other_principal_keys_and_409() {
    let (home, _config, pool, _prefs) = setup_store("runtime-idem-isolation").await;

    let auth_a =
        AuthState::from_bootstrap_secret_for_principal(SECRET_A, Mode::Synthetic, principal_a());
    let auth_b = AuthState::from_bootstrap_secret_for_principal(
        SECRET_B,
        Mode::Synthetic,
        principal_b_owner(),
    );

    // Part 1: Bounded per-principal cap (cap = 8) proves Principal A evicts ONLY its own
    // oldest keys while Principal B's keys stay intact and return 409 on conflicting reuse.
    let shared_small_state = RuntimeRoutesState::new(auth_a.clone(), Some(pool.clone()))
        .with_idempotency_cap_per_principal(8);
    let app_a = routes::router(auth_a.clone()).merge(runtime_router(shared_small_state.clone()));
    let app_b =
        routes::router(auth_b.clone()).merge(runtime_router(shared_small_state.with_auth(auth_b)));

    let cookie_a = bootstrap_cookie(&app_a, SECRET_A).await;
    let cookie_b = bootstrap_cookie(&app_b, SECRET_B).await;

    // Principal B records its idempotency key.
    let (status, _, created_b) = send_json(
        &app_b,
        Method::POST,
        "/api/v1/bots",
        &cookie_b,
        Some(valid_bot_create_payload(
            Some("bot_b_preserved"),
            "Principal B Analyst",
            "idem-b-preserved-0001",
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created_b["bot"]["bot_id"], json!("bot_b_preserved"));

    // Principal A floods 20 unique idempotency keys (2.5x its cap of 8).
    for i in 0..20 {
        let key = format!("idem-a-flood-{i:04}");
        let bot_id = format!("bot_a_flood_{i:04}");
        let (st, _, _) = send_json(
            &app_a,
            Method::POST,
            "/api/v1/bots",
            &cookie_a,
            Some(valid_bot_create_payload(
                Some(&bot_id),
                &format!("Principal A Bot {i}"),
                &key,
            )),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "A insert {i} must succeed");
    }

    // Principal A's oldest key (0) was evicted from A's bounded bucket, so reusing it with a
    // distinct bot_id and payload does NOT hit 409 conflicting_idempotency_key.
    let (st_evicted, _, _) = send_json(
        &app_a,
        Method::POST,
        "/api/v1/bots",
        &cookie_a,
        Some(valid_bot_create_payload(
            Some("bot_a_reused_oldest"),
            "Principal A Reused After Eviction",
            "idem-a-flood-0000",
        )),
    )
    .await;
    assert_eq!(
        st_evicted,
        StatusCode::CREATED,
        "Principal A's oldest key must have been evicted once A exceeded its own cap"
    );

    // Principal A's newest key (19) is still cached and returns 409 on conflicting reuse.
    let (st_a_conflict, _, body_a_conflict) = send_json(
        &app_a,
        Method::POST,
        "/api/v1/bots",
        &cookie_a,
        Some(valid_bot_create_payload(
            Some("bot_a_flood_0019"),
            "Conflicting Display Name",
            "idem-a-flood-0019",
        )),
    )
    .await;
    assert_eq!(st_a_conflict, StatusCode::CONFLICT);
    assert_eq!(
        body_a_conflict["code"],
        json!("conflicting_idempotency_key")
    );

    // Principal B's original key MUST still be preserved: exact replay returns 201...
    let (st_b_replay, _, replayed_b) = send_json(
        &app_b,
        Method::POST,
        "/api/v1/bots",
        &cookie_b,
        Some(valid_bot_create_payload(
            Some("bot_b_preserved"),
            "Principal B Analyst",
            "idem-b-preserved-0001",
        )),
    )
    .await;
    assert_eq!(st_b_replay, StatusCode::CREATED);
    assert_eq!(replayed_b["bot"]["bot_id"], json!("bot_b_preserved"));

    // ...and conflicting reuse for Principal B MUST return HTTP 409 conflicting_idempotency_key!
    let (st_b_conflict, _, body_b_conflict) = send_json(
        &app_b,
        Method::POST,
        "/api/v1/bots",
        &cookie_b,
        Some(valid_bot_create_payload(
            Some("bot_b_preserved"),
            "Tampered Principal B Name",
            "idem-b-preserved-0001",
        )),
    )
    .await;
    assert_eq!(st_b_conflict, StatusCode::CONFLICT);
    assert_eq!(
        body_b_conflict["code"],
        json!("conflicting_idempotency_key")
    );

    // Part 2: Default production cap (`MAX_IDEMPOTENCY_ENTRIES_PER_PRINCIPAL = 1_024`) over HTTP.
    let auth_a2 =
        AuthState::from_bootstrap_secret_for_principal(SECRET_A, Mode::Synthetic, principal_a());
    let auth_b2 = AuthState::from_bootstrap_secret_for_principal(
        SECRET_B,
        Mode::Synthetic,
        principal_b_owner(),
    );
    let default_state = RuntimeRoutesState::new(auth_a2.clone(), Some(pool.clone()));
    let app_a2 = routes::router(auth_a2).merge(runtime_router(default_state.clone()));
    let app_b2 =
        routes::router(auth_b2.clone()).merge(runtime_router(default_state.with_auth(auth_b2)));
    let cookie_a2 = bootstrap_cookie(&app_a2, SECRET_A).await;
    let cookie_b2 = bootstrap_cookie(&app_b2, SECRET_B).await;

    let (st_b2, _, _) = send_json(
        &app_b2,
        Method::POST,
        "/api/v1/bots",
        &cookie_b2,
        Some(valid_bot_create_payload(
            Some("bot_b_default_cap"),
            "Default Cap B Bot",
            "idem-b-default-cap-0001",
        )),
    )
    .await;
    assert_eq!(st_b2, StatusCode::CREATED);

    // Fill Principal A past the full default 1,024-entry bound.
    for i in 0..=MAX_IDEMPOTENCY_ENTRIES_PER_PRINCIPAL {
        let (st, _, _) = send_json(
            &app_a2,
            Method::POST,
            "/api/v1/bots",
            &cookie_a2,
            Some(valid_bot_create_payload(
                Some(&format!("bot_a_cap_{i:04}")),
                &format!("Default Cap A Bot {i}"),
                &format!("idem-a-cap-{i:04}"),
            )),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // Principal B's original key must STILL return HTTP 409 conflicting_idempotency_key!
    let (st_b2_conflict, _, body_b2_conflict) = send_json(
        &app_b2,
        Method::POST,
        "/api/v1/bots",
        &cookie_b2,
        Some(valid_bot_create_payload(
            Some("bot_b_default_cap"),
            "Modified Default Cap B Bot",
            "idem-b-default-cap-0001",
        )),
    )
    .await;
    assert_eq!(st_b2_conflict, StatusCode::CONFLICT);
    assert_eq!(
        body_b2_conflict["code"],
        json!("conflicting_idempotency_key")
    );

    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test]
async fn disclosure_service_idempotency_per_principal_eviction_preserves_other_principal_409() {
    let (home, _config, pool, _prefs) = setup_store("disclosure-idem-isolation").await;

    let auth_a =
        AuthState::from_bootstrap_secret_for_principal(SECRET_A, Mode::Synthetic, principal_a());
    let auth_b = AuthState::from_bootstrap_secret_for_principal(
        SECRET_B,
        Mode::Synthetic,
        principal_b_owner(),
    );

    let shared_state = ServicesDisclosureState::new(
        auth_a.clone(),
        ServiceBindingStore::new(pool.clone(), PolicyMode::Synthetic),
        DisclosureStore::new(pool.clone(), PolicyMode::Synthetic),
        RevocationBus::new(),
    )
    .with_idempotency_cap_per_principal(4);

    let app_a = routes::router(auth_a).merge(services_rest_router(shared_state.clone()));
    let app_b =
        routes::router(auth_b.clone()).merge(services_rest_router(shared_state.with_auth(auth_b)));

    let cookie_a = bootstrap_cookie(&app_a, SECRET_A).await;
    let cookie_b = bootstrap_cookie(&app_b, SECRET_B).await;

    // Principal B connects a service with its idempotency key.
    let (st_b, _, _) = send_json(
        &app_b,
        Method::POST,
        "/api/v1/me/services",
        &cookie_b,
        Some(json!({
            "provider": "watchlist",
            "account_ref": "acct_b_keep",
            "account_label": "Principal B Watchlist",
            "granted_scopes": ["watchlist:read"],
            "vault_ref": "vlt_b_keep",
            "idempotency_key": "idem-svc-b-keep-0001"
        })),
    )
    .await;
    assert_eq!(st_b, StatusCode::CREATED);

    // Principal A floods 10 distinct service connections (2.5x its cap of 4).
    for i in 0..10 {
        let (st, _, _) = send_json(
            &app_a,
            Method::POST,
            "/api/v1/me/services",
            &cookie_a,
            Some(json!({
                "provider": "watchlist",
                "account_ref": format!("acct_a_fill_{i:02}"),
                "account_label": format!("Principal A Watchlist {i}"),
                "granted_scopes": ["watchlist:read"],
                "vault_ref": format!("vlt_a_fill_{i:02}"),
                "idempotency_key": format!("idem-svc-a-fill-{i:04}")
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // Principal B's idempotency key must STILL return HTTP 409 conflicting_idempotency_key on conflict.
    let (st_b_conflict, _, body_b_conflict) = send_json(
        &app_b,
        Method::POST,
        "/api/v1/me/services",
        &cookie_b,
        Some(json!({
            "provider": "watchlist",
            "account_ref": "acct_b_keep",
            "account_label": "Conflicting Label",
            "granted_scopes": ["watchlist:read"],
            "vault_ref": "vlt_b_keep",
            "idempotency_key": "idem-svc-b-keep-0001"
        })),
    )
    .await;
    assert_eq!(st_b_conflict, StatusCode::CONFLICT);
    assert_eq!(
        body_b_conflict["code"],
        json!("conflicting_idempotency_key")
    );

    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test]
async fn sequence_gap_reset_is_never_swallowed_after_privacy_events() {
    let (home, _config, pool, _prefs) = setup_store("seq-gap-not-swallowed").await;
    let room_id = "room_seq_gap_reg";
    let parsed_room = RoomId::parse(room_id).expect("room id");
    seed_shared_room(&pool, room_id, PRINCIPAL_A_ID, PRINCIPAL_B_ID).await;

    let disclosure_store = DisclosureStore::new(pool.clone(), PolicyMode::Synthetic);
    let sse = SseService::new(EventStore::new(pool.clone()))
        .with_disclosure_store(disclosure_store.clone());

    let mut owner_stream = sse
        .subscribe(
            &PrincipalId::parse(PRINCIPAL_A_ID).expect("pid a"),
            &parsed_room,
            None,
        )
        .await
        .expect("owner subscribe");

    let bot_caller = bot_caller_for_owner(PRINCIPAL_A_ID, "bot_vigil", room_id, "run_seq_gap_01");
    let proposal = disclosure_store
        .create_proposal(
            &bot_caller,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_seq_gap_01".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_seq_gap_01".to_owned(),
                destination_room_id: parsed_room.clone(),
                audience_scope: DisclosureAudienceScope::OwnerOnly,
                proposed_summary: "Owner privacy event before sequence gap".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: pending_disclosure_expiry(),
                now: "2026-06-01T12:00:00Z".to_owned(),
                timestamp_epoch_ms: 1_780_315_200_000,
            },
        )
        .await
        .expect("create disclosure proposal");
    assert_eq!(sse.publish_privacy_event(&proposal.event), 1);

    let first = tokio::time::timeout(Duration::from_secs(2), owner_stream.next_frame())
        .await
        .expect("privacy frame timeout")
        .expect("privacy frame");
    assert_eq!(first.event(), "disclosure.requested");

    // A subsequent SequenceGap reset MUST NOT be swallowed even right after privacy publication.
    let _ = CommittedEventPublisher::reset_room(&sse, &parsed_room, ReplayReset::SequenceGap);
    let reset = tokio::time::timeout(Duration::from_secs(2), owner_stream.next_frame())
        .await
        .expect("sequence_gap reset timeout")
        .expect("sequence_gap reset frame");
    assert_eq!(reset.event(), "reset");
    assert_eq!(reset.data()["reason"], json!("sequence_gap"));
    assert!(
        owner_stream.next_frame().await.is_none(),
        "sequence_gap reset must terminate stream"
    );

    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test]
async fn concurrent_revocation_racing_with_subscribe_triggers_authorization_changed_reset() {
    let (home, _config, pool, _prefs) = setup_store("concurrent-revoke-subscribe").await;
    let room_id = "room_race_revoke";
    let parsed_room = RoomId::parse(room_id).expect("room id");
    seed_shared_room(&pool, room_id, PRINCIPAL_A_ID, PRINCIPAL_B_ID).await;

    let owner_pid = PrincipalId::parse(PRINCIPAL_A_ID).expect("pid a");
    let other_pid = PrincipalId::parse(PRINCIPAL_B_ID).expect("pid b");

    let disclosure_store = DisclosureStore::new(pool.clone(), PolicyMode::Synthetic);
    let bot_caller = bot_caller_for_owner(PRINCIPAL_A_ID, "bot_vigil", room_id, "run_race_01");
    let _seed_prop = disclosure_store
        .create_proposal(
            &bot_caller,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_race_seed_01".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_race_01".to_owned(),
                destination_room_id: parsed_room.clone(),
                audience_scope: DisclosureAudienceScope::OwnerOnly,
                proposed_summary: "Seed event at sequence 1".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: pending_disclosure_expiry(),
                now: "2026-06-01T12:00:00Z".to_owned(),
                timestamp_epoch_ms: 1_780_315_200_000,
            },
        )
        .await
        .expect("seed proposal");

    // Repeatedly race `subscribe(..., Some("0"))` against `signal_room_revocation(..., 1)`.
    // Regardless of interleaving (before register, during handoff, or after handoff),
    // the non-owner MUST receive a terminal `reset(authorization_changed)`.
    for iter in 0..16 {
        let sse = SseService::new(EventStore::new(pool.clone()))
            .with_disclosure_store(disclosure_store.clone());
        let sse_rev = sse.clone();
        let room_rev = parsed_room.clone();
        let owner_rev = owner_pid.clone();

        let (sub_res, _) = tokio::join!(
            sse.subscribe(&other_pid, &parsed_room, Some("0")),
            async move {
                if iter % 2 == 1 {
                    tokio::task::yield_now().await;
                }
                sse_rev.signal_room_revocation(&room_rev, &owner_rev, 1);
            }
        );
        let mut stream = sub_res.expect("subscribe succeeds with stream or reset");
        let frame = tokio::time::timeout(Duration::from_secs(2), stream.next_frame())
            .await
            .expect("reset frame arrives in time")
            .expect("reset frame present");
        assert_eq!(
            frame.event(),
            "reset",
            "iteration {iter}: concurrent revocation must emit reset"
        );
        assert_eq!(frame.data()["reason"], json!("authorization_changed"));
        assert!(
            stream.next_frame().await.is_none(),
            "iteration {iter}: authorization_changed reset must close stream"
        );
    }

    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test]
async fn publish_privacy_event_resets_non_owner_even_when_seq_le_delivery_watermark() {
    let (home, _config, pool, _prefs) = setup_store("revoke-le-watermark").await;
    let room_id = "room_wm_revoke";
    let parsed_room = RoomId::parse(room_id).expect("room id");
    seed_shared_room(&pool, room_id, PRINCIPAL_A_ID, PRINCIPAL_B_ID).await;

    // Seed a third member whose `history_visible_from_seq` is ahead of the revocation sequence.
    let late_joiner_id = "prn_late_joiner";
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
         VALUES (?, 'human', 'Late Joiner', '2026-06-01T10:00:00Z')",
    )
    .bind(late_joiner_id)
    .execute(&pool)
    .await
    .expect("seed late joiner");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES (?, ?, 'member')",
    )
    .bind(room_id)
    .bind(late_joiner_id)
    .execute(&pool)
    .await
    .expect("seed late joiner membership");
    sqlx::query(
        "INSERT OR IGNORE INTO room_member_details
            (room_id, principal_id, status, history_visible_from_seq, joined_at)
         VALUES (?, ?, 'active', 10, '2026-06-01T10:00:00Z')",
    )
    .bind(room_id)
    .bind(late_joiner_id)
    .execute(&pool)
    .await
    .expect("seed late joiner detail");

    let owner_pid = PrincipalId::parse(PRINCIPAL_A_ID).expect("pid a");
    let other_pid = PrincipalId::parse(PRINCIPAL_B_ID).expect("pid b");
    let late_pid = PrincipalId::parse(late_joiner_id).expect("late pid");

    let disclosure_store = DisclosureStore::new(pool.clone(), PolicyMode::Synthetic);
    let revoked_event = disclosure_store
        .append_service_revoked_event(
            &parsed_room,
            &owner_pid,
            "bnd_wm_test_01",
            ServiceProviderKind::Watchlist,
            VaultStatus::Revoked,
            ServiceConnectionStatus::Revoked,
            1,
            1,
            1,
            0,
            "2026-06-01T12:00:00Z",
        )
        .await
        .expect("append service.revoked at seq 1");
    assert_eq!(revoked_event.room_sequence(), 1);

    let sse = SseService::new(EventStore::new(pool.clone()))
        .with_disclosure_store(disclosure_store.clone());

    // Subscribe both non-owners with `None` cursor:
    // - `other_stream` has `delivery_watermark == 1` (`seq <= delivery_watermark`)
    // - `late_stream` has `history_visible_from_seq == 10` (`seq < history_visible_from_seq`)
    let mut other_stream = sse
        .subscribe(&other_pid, &parsed_room, None)
        .await
        .expect("other subscribe");
    let mut late_stream = sse
        .subscribe(&late_pid, &parsed_room, None)
        .await
        .expect("late subscribe");

    // Even though seq == 1 <= delivery_watermark AND seq == 1 < history_visible_from_seq,
    // `notify_service_revoked` MUST still reset both non-owner streams!
    sse.notify_service_revoked(&owner_pid, &revoked_event);

    let other_frame = tokio::time::timeout(Duration::from_secs(2), other_stream.next_frame())
        .await
        .expect("other reset timeout")
        .expect("other reset frame");
    assert_eq!(other_frame.event(), "reset");
    assert_eq!(other_frame.data()["reason"], json!("authorization_changed"));
    assert!(other_stream.next_frame().await.is_none());

    let late_frame = tokio::time::timeout(Duration::from_secs(2), late_stream.next_frame())
        .await
        .expect("late reset timeout")
        .expect("late reset frame");
    assert_eq!(late_frame.event(), "reset");
    assert_eq!(late_frame.data()["reason"], json!("authorization_changed"));
    assert!(late_stream.next_frame().await.is_none());

    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test]
async fn idempotency_maps_prune_empty_in_flight_locks_and_bound_principals_above_256() {
    let (home, _config, pool, _prefs) = setup_store("bounded-principals-256").await;
    let total_principals = MAX_TRACKED_PRINCIPALS + 12;

    // Seed 268 distinct owner principals in SQLite.
    let mut principal_ids: Vec<&'static str> = Vec::with_capacity(total_principals);
    for i in 0..total_principals {
        let id: &'static str = Box::leak(format!("prn_scale_{i:04}").into_boxed_str());
        sqlx::query(
            "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
             VALUES (?, 'human', 'Scale Principal', '2026-06-01T10:00:00Z')",
        )
        .bind(id)
        .execute(&pool)
        .await
        .expect("seed scale principal");
        principal_ids.push(id);
    }

    // 1. RuntimeRoutesState bounded principal eviction & lock pruning across > 256 principals.
    let base_runtime_auth =
        AuthState::from_bootstrap_secret_for_principal(SECRET_A, Mode::Synthetic, principal_a());
    let shared_runtime = RuntimeRoutesState::new(base_runtime_auth, Some(pool.clone()));

    let mut last_runtime_app = None;
    let mut last_runtime_cookie = None;
    for (i, &pid) in principal_ids.iter().enumerate() {
        let auth = AuthState::from_bootstrap_secret_for_principal(
            SECRET_A,
            Mode::Synthetic,
            SessionPrincipal {
                principal_id: pid,
                kind: "human",
                display_name: "Scale Operator",
                role: "owner",
                owner_principal_id: None,
            },
        );
        let app =
            routes::router(auth.clone()).merge(runtime_router(shared_runtime.with_auth(auth)));
        let cookie = bootstrap_cookie(&app, SECRET_A).await;
        let (st, _, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/bots",
            &cookie,
            Some(valid_bot_create_payload(
                Some(&format!("bot_scale_{i:04}")),
                &format!("Scale Bot {i}"),
                &format!("idem-scale-rt-{i:04}"),
            )),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        if i + 1 == total_principals {
            last_runtime_app = Some(app);
            last_runtime_cookie = Some(cookie);
        }
    }

    assert!(
        shared_runtime.idempotency_tracked_principals_len() <= MAX_TRACKED_PRINCIPALS,
        "runtime idempotency must cap tracked principals at {MAX_TRACKED_PRINCIPALS}, got {}",
        shared_runtime.idempotency_tracked_principals_len()
    );
    assert_eq!(
        shared_runtime.idempotency_in_flight_lock_buckets_len(),
        0,
        "idle runtime in_flight_locks must be pruned completely after requests finish"
    );

    // Most recent principal's key must still return 409 conflicting_idempotency_key.
    let last_idx = total_principals - 1;
    let (st_conflict, _, body_conflict) = send_json(
        last_runtime_app.as_ref().expect("last runtime app"),
        Method::POST,
        "/api/v1/bots",
        last_runtime_cookie.as_deref().expect("last runtime cookie"),
        Some(valid_bot_create_payload(
            Some(&format!("bot_scale_{last_idx:04}")),
            "Conflicting Scale Bot",
            &format!("idem-scale-rt-{last_idx:04}"),
        )),
    )
    .await;
    assert_eq!(st_conflict, StatusCode::CONFLICT);
    assert_eq!(body_conflict["code"], json!("conflicting_idempotency_key"));
    assert_eq!(shared_runtime.idempotency_in_flight_lock_buckets_len(), 0);

    // 2. ServicesDisclosureState bounded principal eviction & lock pruning across > 256 principals.
    let base_svc_auth =
        AuthState::from_bootstrap_secret_for_principal(SECRET_A, Mode::Synthetic, principal_a());
    let shared_svc = ServicesDisclosureState::new(
        base_svc_auth,
        ServiceBindingStore::new(pool.clone(), PolicyMode::Synthetic),
        DisclosureStore::new(pool.clone(), PolicyMode::Synthetic),
        RevocationBus::new(),
    );

    let mut last_svc_app = None;
    let mut last_svc_cookie = None;
    for (i, &pid) in principal_ids.iter().enumerate() {
        let auth = AuthState::from_bootstrap_secret_for_principal(
            SECRET_A,
            Mode::Synthetic,
            SessionPrincipal {
                principal_id: pid,
                kind: "human",
                display_name: "Scale Operator",
                role: "owner",
                owner_principal_id: None,
            },
        );
        let app =
            routes::router(auth.clone()).merge(services_rest_router(shared_svc.with_auth(auth)));
        let cookie = bootstrap_cookie(&app, SECRET_A).await;
        let (st, _, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/me/services",
            &cookie,
            Some(json!({
                "provider": "watchlist",
                "account_ref": format!("acct_scale_{i:04}"),
                "account_label": format!("Scale Watchlist {i}"),
                "granted_scopes": ["watchlist:read"],
                "vault_ref": format!("vlt_scale_{i:04}"),
                "idempotency_key": format!("idem-scale-svc-{i:04}")
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        if i + 1 == total_principals {
            last_svc_app = Some(app);
            last_svc_cookie = Some(cookie);
        }
    }

    assert!(
        shared_svc.idempotency_tracked_principals_len() <= MAX_TRACKED_PRINCIPALS,
        "service idempotency must cap tracked principals at {MAX_TRACKED_PRINCIPALS}, got {}",
        shared_svc.idempotency_tracked_principals_len()
    );
    assert_eq!(
        shared_svc.idempotency_in_flight_lock_buckets_len(),
        0,
        "idle service in_flight_locks must be pruned completely after requests finish"
    );

    let (st_svc_conflict, _, body_svc_conflict) = send_json(
        last_svc_app.as_ref().expect("last svc app"),
        Method::POST,
        "/api/v1/me/services",
        last_svc_cookie.as_deref().expect("last svc cookie"),
        Some(json!({
            "provider": "watchlist",
            "account_ref": format!("acct_scale_{last_idx:04}"),
            "account_label": "Conflicting Scale Watchlist",
            "granted_scopes": ["watchlist:read"],
            "vault_ref": format!("vlt_scale_{last_idx:04}"),
            "idempotency_key": format!("idem-scale-svc-{last_idx:04}")
        })),
    )
    .await;
    assert_eq!(st_svc_conflict, StatusCode::CONFLICT);
    assert_eq!(
        body_svc_conflict["code"],
        json!("conflicting_idempotency_key")
    );
    assert_eq!(shared_svc.idempotency_in_flight_lock_buckets_len(), 0);

    let _ = std::fs::remove_dir_all(home);
}
