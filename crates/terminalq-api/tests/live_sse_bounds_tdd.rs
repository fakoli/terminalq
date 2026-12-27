//! Live-mode durable SSE routing (`TQ-114`), bounded `LiveNightWireService` /
//! `SseService` overflow maps (`TQ-116`), and conservative `EventDispatcher`
//! exponential backoff + dead-letter telemetry (`TQ-128`, `D002`) TDD suite.

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::Body;
use axum::http::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::routing::{get, post};
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use terminalq_api::auth::{
    AuthState, LOCAL_OWNER_DISPLAY_NAME, LOCAL_OWNER_PRINCIPAL_ID, SessionPrincipal,
};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::live_night_wire::{
    LiveNightWireBounds, LiveNightWireOptions, LiveNightWireService, StaticLiveObservationSource,
};
use terminalq_api::live_portfolio::{LivePortfolioService, PORTFOLIO_IMPORTS_PATH};
use terminalq_api::server::{
    initialize_services, router_with_auth_and_live, router_with_auth_and_services,
    router_with_auth_and_sse,
};
use terminalq_api::sse::{
    LIVE_OWNER_ONLY_EVENT_ID_PREFIX, PublishDisposition, SUBSCRIBER_QUEUE_BOUND, SseMapBounds,
    SseService,
};
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyMode,
    PolicyService, PrincipalRole, ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_finance::EvidenceSourceKind;
use terminalq_live::adapters::{
    EvidenceCacheStatus, EvidenceEnvelope, EvidenceFreshnessStatus, LiveProviderKind, MarketQuote,
};
use terminalq_live::conflict_ledger::LiveObservationBatch;
use terminalq_live::disclosure::{DenyAllDisclosureVerifier, DisclosureBarrier};
use terminalq_live::orchestrator::{LiveNightWireOrchestrator, LiveOrchestratorConfig};
use terminalq_live::portfolio_store::LIVE_PORTFOLIO_ROOM_ID;
use terminalq_store::disclosures::{
    CreateDisclosureProposalRequest, DisclosureAudienceScope, DisclosureStore,
};
use terminalq_store::dispatch::{
    DEFAULT_DEGRADED_FAILURE_THRESHOLD, DEFAULT_INITIAL_BACKOFF, DEFAULT_MAX_BACKOFF,
    DispatchFaultInjector, EventDispatcher, EventDispatcherBackoffConfig,
};
use terminalq_store::events::EventStore;
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::startup::open_local;
use terminalq_store::tx::{AtomicMutationStore, CreateResourceMutation, NewEvent};
use tokio::net::TcpListener;
use tower::ServiceExt;

const TEST_HOST: &str = "127.0.0.1:7321";
const TEST_ORIGIN: &str = "http://127.0.0.1:7321";
const SECRET_OWNER: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const SECRET_MEMBER: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const SECRET_OUTSIDER: &str = "3333333333333333333333333333333333333333333333333333333333333333";

const MEMBER_ID: &str = "prn_colleague_human";
const OUTSIDER_ID: &str = "prn_outsider_human";

static DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

struct ScratchHome {
    root: PathBuf,
}

impl ScratchHome {
    fn new(label: &str) -> Self {
        let n = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("tq-t902-{label}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp home");
        Self { root }
    }

    fn live_config(&self) -> AppConfig {
        let config = AppConfig::new(&self.root, Mode::Live);
        std::fs::create_dir_all(config.active_root().join("data")).expect("create live data dir");
        std::fs::create_dir_all(config.synthetic_root.join("data"))
            .expect("create synthetic data dir");
        config
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn utc(iso: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(iso)
        .expect("valid rfc3339")
        .with_timezone(&Utc)
}

fn fixed_clock(iso: &'static str) -> Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> {
    let ts = utc(iso);
    Arc::new(move || ts)
}

fn owner_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: LOCAL_OWNER_PRINCIPAL_ID,
        kind: "human",
        display_name: LOCAL_OWNER_DISPLAY_NAME,
        role: "owner",
        owner_principal_id: None,
    }
}

fn member_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: MEMBER_ID,
        kind: "human",
        display_name: "Colleague Member",
        role: "member",
        owner_principal_id: None,
    }
}

fn outsider_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: OUTSIDER_ID,
        kind: "human",
        display_name: "Outsider",
        role: "member",
        owner_principal_id: None,
    }
}

fn bot_caller_for_owner(
    owner_id: &str,
    bot_id: &str,
    room_id: &str,
    run_id: &str,
) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Live);
    let owner = Principal::new(
        PrincipalId::parse(owner_id).expect("owner pid"),
        PrincipalKind::Human,
        LOCAL_OWNER_DISPLAY_NAME,
    )
    .expect("owner principal");
    let bot_principal = Principal::new(
        PrincipalId::parse(bot_id).expect("bot pid"),
        PrincipalKind::Bot,
        "VIGIL",
    )
    .expect("bot principal");
    let attr = BotActionAttribution::new(
        bot_principal,
        BotId::parse(bot_id).expect("bot id"),
        owner,
        "ses_bot_t902",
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
            timestamp_epoch_ms: 1_780_315_200_000,
        })
        .expect("resolved bot caller")
        .0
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
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(HOST, TEST_HOST);
    if let Some(c) = cookie {
        builder = builder.header(COOKIE, c);
    }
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
    async fn open_raw(
        app: &Router,
        room_id: &str,
        cookie: Option<&str>,
        last_event_id: Option<&str>,
    ) -> axum::response::Response {
        let mut builder = Request::builder()
            .method(Method::GET)
            .uri(format!("/api/v1/rooms/{room_id}/events"))
            .header(HOST, TEST_HOST);
        if let Some(c) = cookie {
            builder = builder.header(COOKIE, c);
        }
        if let Some(cursor) = last_event_id {
            builder = builder.header("Last-Event-ID", cursor);
        }
        app.clone()
            .oneshot(builder.body(Body::empty()).expect("sse request"))
            .await
            .expect("sse response")
    }

    async fn open(app: &Router, room_id: &str, cookie: &str, last_event_id: Option<&str>) -> Self {
        let response = Self::open_raw(app, room_id, Some(cookie), last_event_id).await;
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

    async fn next_frame(&mut self, timeout: Duration) -> Option<ParsedSseFrame> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(idx) = self.buffer.find("\n\n") {
                let raw_block = self.buffer[..idx].to_owned();
                self.buffer.drain(..idx + 2);
                let mut id = None;
                let mut event = String::new();
                let mut data_lines = Vec::new();
                for line in raw_block.lines() {
                    if let Some(val) = line.strip_prefix("id:") {
                        id = val.trim().parse::<i64>().ok();
                    } else if let Some(val) = line.strip_prefix("event:") {
                        event = val.trim().to_owned();
                    } else if let Some(val) = line.strip_prefix("data:") {
                        data_lines.push(val.trim().to_owned());
                    }
                }
                if !event.is_empty() && !data_lines.is_empty() {
                    let data = serde_json::from_str::<Value>(&data_lines.join("\n"))
                        .expect("valid SSE frame JSON");
                    return Some(ParsedSseFrame { id, event, data });
                }
                continue;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            match tokio::time::timeout(remaining, self.body.frame()).await {
                Ok(Some(Ok(frame))) => {
                    if let Some(chunk) = frame.data_ref() {
                        self.buffer.push_str(&String::from_utf8_lossy(chunk));
                    }
                }
                Ok(Some(Err(_))) | Ok(None) | Err(_) => return None,
            }
        }
    }

    async fn next_non_heartbeat(&mut self, timeout: Duration) -> Option<ParsedSseFrame> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let frame = self.next_frame(remaining).await?;
            if frame.event == "heartbeat" {
                continue;
            }
            return Some(frame);
        }
    }
}

async fn seed_live_principals_and_shared_room(pool: &SqlitePool, room_id: &str) {
    for (id, kind, name) in [
        (MEMBER_ID, "human", "Colleague Member"),
        (OUTSIDER_ID, "human", "Outsider"),
        ("bot_vigil", "bot", "VIGIL"),
    ] {
        sqlx::query(
            "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
             VALUES (?, ?, ?, '2026-12-20T10:00:00Z')",
        )
        .bind(id)
        .bind(kind)
        .bind(name)
        .execute(pool)
        .await
        .expect("seed principal");
    }
    sqlx::query(
        "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at)
         VALUES (?, ?, 'Live Shared Desk', '2026-12-20T10:00:00Z')",
    )
    .bind(room_id)
    .bind(LOCAL_OWNER_PRINCIPAL_ID)
    .execute(pool)
    .await
    .expect("seed live room");
    sqlx::query(
        "INSERT OR IGNORE INTO room_settings
            (room_id, room_kind, room_status, policy_revision, roster_revision, updated_at)
         VALUES (?, 'persistent', 'active', 1, 1, '2026-12-20T10:00:00Z')",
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
    .bind(LOCAL_OWNER_PRINCIPAL_ID)
    .execute(pool)
    .await
    .expect("seed owner membership");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES (?, ?, 'member')",
    )
    .bind(room_id)
    .bind(MEMBER_ID)
    .execute(pool)
    .await
    .expect("seed colleague membership");
}

fn sample_csv_import_request(idempotency_key: &str) -> Value {
    json!({
        "idempotency_key": idempotency_key,
        "source_format": "csv",
        "account_label": "Live Taxable Account",
        "as_of": "2026-12-22",
        "currency": "USD",
        "target_mix": {
            "equity_pct": 84.0,
            "fixed_income_pct": 15.0,
            "cash_pct": 1.0,
            "single_name_cap_pct": 15.0
        },
        "holdings_csv": "symbol,name,asset_class,quantity,market_value,currency,cost_basis,sector\nAAPL,Apple Inc.,single_name_equity,110,22000.00,USD,16500.00,Technology\nMSFT,Microsoft Corp.,single_name_equity,45,18000.00,USD,14200.00,Technology\nBND,Total Bond ETF,fixed_income_etf,500,40000.00,USD,39200.00,Fixed Income\nSGOV,0-3 Month Treasury ETF,cash,200,20000.00,USD,19980.00,Cash\n"
    })
}

fn sample_live_observations(now: DateTime<Utc>) -> LiveObservationBatch {
    let mut batch = LiveObservationBatch::new();
    batch.quotes.push(EvidenceEnvelope {
        evidence_id: "ev_quote_aapl_001".to_owned(),
        provider_id: "market_quotes".to_owned(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: "Read-Only Quotes".to_owned(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://quotes.example.test/v1/quote?symbol=AAPL".to_owned(),
        query: "symbol=AAPL".to_owned(),
        observation_time: Some(now),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(60),
        diagnostic_code: None,
        diagnostic_summary: Some("AAPL $200.00 (+1.25%)".to_owned()),
        payload: Some(MarketQuote {
            symbol: "AAPL".to_owned(),
            currency: "USD".to_owned(),
            price: 200.0,
            previous_close: Some(197.5),
            day_open: Some(198.0),
            day_high: Some(201.0),
            day_low: Some(197.0),
            volume: Some(42_000_000),
            exchange: Some("NASDAQ".to_owned()),
            market_state: Some("REGULAR".to_owned()),
            observation_time: now,
        }),
    });
    batch
}

struct MockLocalAnvil {
    endpoint: String,
    calls: Arc<AtomicUsize>,
    portfolio_evidence_id: Arc<std::sync::RwLock<String>>,
    handle: tokio::task::JoinHandle<()>,
}

impl MockLocalAnvil {
    async fn start() -> Self {
        Self::start_with_quote_citation(true).await
    }

    async fn start_portfolio_only() -> Self {
        Self::start_with_quote_citation(false).await
    }

    async fn start_with_quote_citation(use_quote_citation: bool) -> Self {
        let calls = Arc::new(AtomicUsize::new(0));
        let portfolio_evidence_id = Arc::new(std::sync::RwLock::new(
            "ev_portfolio_placeholder".to_owned(),
        ));
        let state_calls = Arc::clone(&calls);
        let state_ev = Arc::clone(&portfolio_evidence_id);

        let app = Router::new()
            .route(
                "/v1/quote",
                get(|axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                    let symbol = params
                        .get("symbol")
                        .cloned()
                        .unwrap_or_else(|| "AAPL".to_owned());
                    let now_iso = DateTime::<Utc>::from(std::time::SystemTime::now())
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                    axum::Json(json!({
                        "symbol": symbol,
                        "currency": "USD",
                        "price": 200.0,
                        "previous_close": 197.5,
                        "day_open": 198.0,
                        "day_high": 201.0,
                        "day_low": 197.0,
                        "volume": 42_000_000,
                        "exchange": "NASDAQ",
                        "market_state": "REGULAR",
                        "observation_time": now_iso
                    }))
                }),
            )
            .route(
            "/v1/chat/completions",
            post(move |axum::Json(req): axum::Json<Value>| {
                let calls = Arc::clone(&state_calls);
                let ev_lock = Arc::clone(&state_ev);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let user_msg = req["messages"][1]["content"].as_str().unwrap_or("");
                    let agent = user_msg
                        .lines()
                        .find_map(|line| {
                            line.strip_prefix("AGENT:")
                                .and_then(|rest| rest.split_whitespace().next())
                        })
                        .unwrap_or("ATLAS");
                    let portfolio_ev = ev_lock
                        .read()
                        .map(|g| g.clone())
                        .unwrap_or_else(|_| "ev_portfolio_placeholder".to_owned());

                    let extracted_public_ev = user_msg
                        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                        .find(|tok| {
                            tok.starts_with("ev_")
                                && !tok.starts_with("ev_portfolio_")
                                && tok.len() > 6
                        })
                        .map(ToOwned::to_owned);

                    let public_citations = if use_quote_citation {
                        vec!["ev_quote_aapl_001".to_owned()]
                    } else {
                        extracted_public_ev.clone().into_iter().collect()
                    };
                    let private_citations = if use_quote_citation {
                        vec![portfolio_ev.clone(), "ev_quote_aapl_001".to_owned()]
                    } else {
                        let mut cits = vec![portfolio_ev.clone()];
                        if let Some(ref pub_ev) = extracted_public_ev {
                            cits.push(pub_ev.clone());
                        }
                        cits
                    };

                    let content_json = if agent == "MARA" {
                        json!({
                            "summary": "Live macro backdrop stays supportive while equities trade at $200.00.",
                            "observations": ["Live market quote is $200.00 versus previous close $197.50."],
                            "interpretations": [
                                "TITLE: Macro Rate Backdrop",
                                "STANCE: supports",
                                "DISSENT: false"
                            ],
                            "citations": public_citations
                        })
                    } else if agent == "VIGIL" {
                        json!({
                            "summary": "AAPL at 22.0% breaches the 15% single-name equity cap.",
                            "observations": ["Live book holds AAPL at $22,000.00 (22.0%) out of $100,000.00."],
                            "interpretations": [
                                "TITLE: Single-Name Cap Check",
                                "STANCE: challenges",
                                "DISSENT: true"
                            ],
                            "citations": private_citations
                        })
                    } else if agent == "QUILL" {
                        json!({
                            "summary": "No filing anomalies flagged alongside live $200.00 quote.",
                            "observations": ["Quote observation aligned at $200.00."],
                            "interpretations": [
                                "TITLE: Filing Check",
                                "STANCE: neutral",
                                "DISSENT: false"
                            ],
                            "citations": public_citations
                        })
                    } else if agent == "LEDGER" {
                        json!({
                            "summary": "Zero cross-provider conflicts detected on live $200.00 quote.",
                            "observations": ["Verified read-only quote at $200.00."],
                            "interpretations": [
                                "TITLE: Conflict Ledger Review",
                                "STANCE: neutral",
                                "DISSENT: false"
                            ],
                            "citations": public_citations
                        })
                    } else {
                        json!({
                            "summary": "AAPL at 22.0% breaches the 15% cap on the $100,000.00 live book.",
                            "observations": ["VIGIL flags AAPL concentration at 22.0% of $100,000.00."],
                            "interpretations": [
                                "HEADLINE: Live Desk Concentration Summary",
                                "VERDICT: Review AAPL Cap",
                                "VERDICT_CODE: trim_concentration",
                                "CONFIDENCE: Grounded · live",
                                "DISSENT: VIGIL flags single-name concentration."
                            ],
                            "citations": private_citations
                        })
                    };
                    let content = serde_json::to_string(&content_json).expect("draft json");

                    axum::Json(json!({
                        "id": "chatcmpl_mock_t902",
                        "object": "chat.completion",
                        "model": "anvil/llm.primary",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": content },
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": 120,
                            "completion_tokens": 80,
                            "total_tokens": 200
                        }
                    }))
                }
            }),
        );

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock anvil");
        let addr = listener.local_addr().expect("mock anvil addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            endpoint: format!("http://{addr}"),
            calls,
            portfolio_evidence_id,
            handle,
        }
    }

    fn set_portfolio_evidence_id(&self, id: String) {
        if let Ok(mut guard) = self.portfolio_evidence_id.write() {
            *guard = id;
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Drop for MockLocalAnvil {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

// ============================================================================
// Test 1: Mode::Live mounts durable room & privacy SSE + portfolio.imported SSE
// ============================================================================

#[tokio::test]
async fn live_mode_mounts_durable_room_and_privacy_sse_with_replay_and_isolation() {
    let home = ScratchHome::new("live-durable-sse");
    let config = home.live_config();
    let prepared = initialize_services(&config)
        .await
        .expect("initialize live services");
    let pool = prepared.mutations().pool().clone();
    let room_id = "room_live_shared";
    let parsed_room = RoomId::parse(room_id).expect("room id");
    seed_live_principals_and_shared_room(&pool, room_id).await;

    let services = prepared.start_dispatcher();
    let auth_owner =
        AuthState::from_bootstrap_secret_for_principal(SECRET_OWNER, Mode::Live, owner_principal());
    let auth_member = AuthState::from_bootstrap_secret_for_principal(
        SECRET_MEMBER,
        Mode::Live,
        member_principal(),
    );
    let auth_outsider = AuthState::from_bootstrap_secret_for_principal(
        SECRET_OUTSIDER,
        Mode::Live,
        outsider_principal(),
    );

    let app_owner = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        auth_owner,
        services.clone(),
    );
    let app_member = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        auth_member,
        services.clone(),
    );
    let app_outsider = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        auth_outsider,
        services.clone(),
    );

    let owner_cookie = bootstrap_cookie(&app_owner, SECRET_OWNER).await;
    let member_cookie = bootstrap_cookie(&app_member, SECRET_MEMBER).await;
    let outsider_cookie = bootstrap_cookie(&app_outsider, SECRET_OUTSIDER).await;

    // 1. Auth & isolation gates in Mode::Live (including F002 malformed cursor precedence):
    //    - Unauthenticated -> 401
    //    - Non-member outsider (even with malformed Last-Event-ID) -> 403 (NOT 400!)
    //    - Nonexistent room / synthetic room_night_wire (even with malformed Last-Event-ID) -> 404 (NOT 400!)
    //    - Authorized room with malformed Last-Event-ID -> 400
    let unauth = HttpSseReader::open_raw(&app_owner, room_id, None, None).await;
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let forbidden =
        HttpSseReader::open_raw(&app_outsider, room_id, Some(&outsider_cookie), None).await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    let forbidden_bad_cursor = HttpSseReader::open_raw(
        &app_outsider,
        room_id,
        Some(&outsider_cookie),
        Some("not-a-number"),
    )
    .await;
    assert_eq!(
        forbidden_bad_cursor.status(),
        StatusCode::FORBIDDEN,
        "malformed Last-Event-ID must not bypass 403 authorization on durable room"
    );
    let no_synth = HttpSseReader::open_raw(
        &app_owner,
        "room_night_wire",
        Some(&owner_cookie),
        Some("not-a-number"),
    )
    .await;
    assert_eq!(
        no_synth.status(),
        StatusCode::NOT_FOUND,
        "malformed Last-Event-ID must not bypass 404 existence check on nonexistent room"
    );
    let bad_cursor_auth = HttpSseReader::open_raw(
        &app_owner,
        room_id,
        Some(&owner_cookie),
        Some("not-a-number"),
    )
    .await;
    assert_eq!(bad_cursor_auth.status(), StatusCode::BAD_REQUEST);

    // 2. Open simultaneous owner + colleague durable SSE streams on `room_live_shared`.
    let mut owner_stream = HttpSseReader::open(&app_owner, room_id, &owner_cookie, None).await;
    let mut member_stream = HttpSseReader::open(&app_member, room_id, &member_cookie, None).await;

    // 3. Owner creates a room-scoped memory -> commits `memory.updated` (owner-only privacy event).
    let (status, _, _) = send_json(
        &app_owner,
        Method::POST,
        "/api/v1/memories",
        Some(&owner_cookie),
        Some(json!({
            "subject": "Live Owner Strategy Note",
            "content": "CONFIDENTIAL_LIVE_OWNER_NOTE",
            "scope": "room_shared",
            "room_id": room_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // 4. Create and approve a disclosure proposal -> commits `disclosure.requested` (owner-only),
    //    `disclosure.resolved` (owner-only), and room-visible `contribution.created`.
    let disclosure_store = DisclosureStore::new(pool.clone(), PolicyMode::Live);
    let vigil = bot_caller_for_owner(
        LOCAL_OWNER_PRINCIPAL_ID,
        "bot_vigil",
        room_id,
        "run_t902_01",
    );
    let proposal = disclosure_store
        .create_proposal(
            &vigil,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_t902_live_01".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_t902_01".to_owned(),
                destination_room_id: parsed_room.clone(),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                proposed_summary: "Approved live synthesis shared with room members".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2027-06-01T00:00:00Z".to_owned(),
                now: "2026-12-20T12:00:00Z".to_owned(),
                timestamp_epoch_ms: 1_797_768_000_000,
            },
        )
        .await
        .expect("create live disclosure proposal");
    services.sse().publish_privacy_event(&proposal.event);

    let (status, _, _) = send_json(
        &app_owner,
        Method::POST,
        "/api/v1/me/disclosures/dsc_t902_live_01/decide",
        Some(&owner_cookie),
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

    // Owner must see `memory.updated`, `disclosure.requested`, `disclosure.resolved`, and `contribution.created`
    // in strictly ascending sequence order.
    let mut owner_events = Vec::new();
    for _ in 0..4 {
        let frame = owner_stream
            .next_non_heartbeat(Duration::from_secs(3))
            .await
            .expect("owner receives durable live event");
        owner_events.push(frame);
    }
    let owner_types: Vec<&str> = owner_events.iter().map(|f| f.event.as_str()).collect();
    assert!(
        owner_types.contains(&"memory.updated"),
        "owner must receive memory.updated, got {owner_types:?}"
    );
    assert!(
        owner_types.contains(&"disclosure.resolved"),
        "owner must receive disclosure.resolved, got {owner_types:?}"
    );
    assert!(
        owner_types.contains(&"contribution.created"),
        "owner must receive contribution.created, got {owner_types:?}"
    );
    for pair in owner_events.windows(2) {
        assert!(
            pair[0].id.unwrap_or(0) < pair[1].id.unwrap_or(0),
            "live durable SSE frame IDs must strictly increase: {owner_events:?}"
        );
    }
    let last_owner_seq = owner_events.last().and_then(|f| f.id).expect("last seq");

    // Non-owner colleague MUST receive ONLY the room-visible `contribution.created` — ZERO owner-only events!
    let member_frame = member_stream
        .next_non_heartbeat(Duration::from_secs(3))
        .await
        .expect("colleague receives room-visible contribution.created");
    assert_eq!(member_frame.event, "contribution.created");
    let member_seq_before_revoke = member_frame.id.expect("member contribution seq");

    // 4b. Verify `Last-Event-ID: 0` replay in Mode::Live BEFORE revocation:
    //     owner replays ordered frames starting at id 1, while non-owner replays ONLY room-visible contribution.created!
    let mut replay_owner = HttpSseReader::open(&app_owner, room_id, &owner_cookie, Some("0")).await;
    let first_replayed = replay_owner
        .next_non_heartbeat(Duration::from_secs(2))
        .await
        .expect("owner replay frame 1");
    assert_eq!(first_replayed.id, Some(1));
    assert!(last_owner_seq >= 4);
    drop(replay_owner);

    let mut replay_member =
        HttpSseReader::open(&app_member, room_id, &member_cookie, Some("0")).await;
    let replayed_member_frame = replay_member
        .next_non_heartbeat(Duration::from_secs(2))
        .await
        .expect("colleague replays room-visible contribution.created");
    assert_eq!(replayed_member_frame.event, "contribution.created");
    assert!(
        replay_member
            .next_non_heartbeat(Duration::from_millis(150))
            .await
            .is_none(),
        "colleague Last-Event-ID replay must leak zero owner-only privacy events"
    );
    drop(replay_member);

    // 5. Connect & revoke a service binding in Mode::Live -> emits `service.revoked` to owner ONLY
    //    and resets non-owner stream with `authorization_changed`.
    let (status, _, connected) = send_json(
        &app_owner,
        Method::POST,
        "/api/v1/me/services",
        Some(&owner_cookie),
        Some(json!({
            "provider": "watchlist",
            "account_ref": "acct_live_t902",
            "account_label": "Live Read-Only Watchlist",
            "granted_scopes": ["watchlist:read"],
            "vault_ref": "vlt_live_t902_01"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "connect service failed: {connected}"
    );
    let binding_id = connected["binding_id"].as_str().expect("binding_id");
    let (status, _, _) = send_json(
        &app_owner,
        Method::POST,
        &format!("/api/v1/me/services/{binding_id}/revoke"),
        Some(&owner_cookie),
        Some(json!({
            "expected_revision": 1,
            "reason": "t902_live_revocation_check"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let owner_revoked = owner_stream
        .next_non_heartbeat(Duration::from_secs(3))
        .await
        .expect("owner receives live service.revoked");
    assert_eq!(owner_revoked.event, "service.revoked");

    let member_reset = member_stream
        .next_non_heartbeat(Duration::from_secs(3))
        .await
        .expect("colleague stream receives authorization_changed reset");
    assert_eq!(member_reset.event, "reset");
    assert_eq!(member_reset.data["reason"], "authorization_changed");

    // 6. Reconnecting colleague with stale pre-revocation `Last-Event-ID` receives `reset(authorization_changed)`.
    let mut stale_member = HttpSseReader::open(
        &app_member,
        room_id,
        &member_cookie,
        Some(&member_seq_before_revoke.to_string()),
    )
    .await;
    let stale_reset = stale_member
        .next_non_heartbeat(Duration::from_secs(2))
        .await
        .expect("stale colleague receives reset");
    assert_eq!(stale_reset.event, "reset");
    assert_eq!(stale_reset.data["reason"], "authorization_changed");

    // 7. Live `portfolio.imported` SSE on `room_live_portfolio` ALSO works on the SAME
    //    full `Mode::Live` `router_with_auth_and_services` router with owner-only isolation!
    let (status, _, imported) = send_json(
        &app_owner,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&owner_cookie),
        Some(sample_csv_import_request("live-full-server-import:0001")),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "portfolio import failed: {imported}"
    );

    let mut portfolio_sse =
        HttpSseReader::open(&app_owner, LIVE_PORTFOLIO_ROOM_ID, &owner_cookie, Some("0")).await;
    let pimp_frame = portfolio_sse
        .next_non_heartbeat(Duration::from_secs(2))
        .await
        .expect("owner receives portfolio.imported over Mode::Live SSE");
    assert_eq!(pimp_frame.id, Some(1));
    assert_eq!(pimp_frame.event, "portfolio.imported");
    assert_eq!(pimp_frame.data["entity_id"], imported["import_id"]);

    let member_portfolio_sse = HttpSseReader::open_raw(
        &app_member,
        LIVE_PORTFOLIO_ROOM_ID,
        Some(&member_cookie),
        Some("not-a-number"),
    )
    .await;
    assert_eq!(
        member_portfolio_sse.status(),
        StatusCode::FORBIDDEN,
        "non-owner must receive 403 (not 400) on room_live_portfolio SSE even with malformed Last-Event-ID"
    );
    let owner_portfolio_bad_cursor = HttpSseReader::open_raw(
        &app_owner,
        LIVE_PORTFOLIO_ROOM_ID,
        Some(&owner_cookie),
        Some("not-a-number"),
    )
    .await;
    assert_eq!(
        owner_portfolio_bad_cursor.status(),
        StatusCode::BAD_REQUEST,
        "authorized owner with malformed Last-Event-ID on room_live_portfolio must receive 400"
    );

    services.shutdown().await;
}

// ============================================================================
// Test 1b (F001): Store-backed live room unifies Night Wire SSE & snapshot watermark
// ============================================================================

#[tokio::test]
async fn live_mode_store_backed_room_unifies_night_wire_sse_and_snapshot_watermark() {
    let home = ScratchHome::new("live-unified-seq");
    let config = home.live_config();
    let anvil = MockLocalAnvil::start_portfolio_only().await;
    // Configure a read-only loopback market-quotes source in live/config.toml so
    // the full production `OptInLiveObservationSourceAdapter` fetches grounded
    // public quote observations alongside private local portfolio evidence.
    std::fs::write(
        config.live_root.join("config.toml"),
        format!(
            "[live.providers.market_quotes]\nenabled = true\nbase_url = \"{}\"\n",
            anvil.endpoint
        ),
    )
    .expect("write live config.toml");
    let live_deps = LiveDependencies {
        opt_in: true,
        endpoint: Some(anvil.endpoint.clone()),
    };

    let prepared = initialize_services(&config)
        .await
        .expect("initialize live services");
    let pool = prepared.mutations().pool().clone();
    let room_id = "room_live_unified";
    seed_live_principals_and_shared_room(&pool, room_id).await;

    let services = prepared
        .with_live_dependencies(&live_deps)
        .start_dispatcher();
    let auth_owner =
        AuthState::from_bootstrap_secret_for_principal(SECRET_OWNER, Mode::Live, owner_principal());
    let auth_member = AuthState::from_bootstrap_secret_for_principal(
        SECRET_MEMBER,
        Mode::Live,
        member_principal(),
    );
    let app_owner = router_with_auth_and_services(
        config.clone(),
        live_deps.clone(),
        auth_owner,
        services.clone(),
    );
    let app_member = router_with_auth_and_services(
        config.clone(),
        live_deps.clone(),
        auth_member,
        services.clone(),
    );
    let owner_cookie = bootstrap_cookie(&app_owner, SECRET_OWNER).await;
    let member_cookie = bootstrap_cookie(&app_member, SECRET_MEMBER).await;

    // 1. Import live portfolio via full server router.
    let (status, _, imported) = send_json(
        &app_owner,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&owner_cookie),
        Some(sample_csv_import_request("unified-f001-pimp:0001")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "import failed: {imported}");
    let sha = imported["content_sha256"].as_str().expect("sha");
    anvil.set_portfolio_evidence_id(format!("ev_portfolio_{}", &sha[..12]));

    // 2. Open live SSE streams on the store-backed room BEFORE submitting.
    let mut owner_stream = HttpSseReader::open(&app_owner, room_id, &owner_cookie, None).await;
    let mut member_stream = HttpSseReader::open(&app_member, room_id, &member_cookie, None).await;

    // 3. Submit a live Night Wire prompt on the store-backed room through `router_with_auth_and_services`.
    let (status, _, sub_res) = send_json(
        &app_owner,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/submissions"),
        Some(&owner_cookie),
        Some(json!({
            "prompt": "Review AAPL concentration on our unified store-backed live room.",
            "idempotency_key": "unified-f001-sub:0001"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "live submission failed: {sub_res}");
    assert_eq!(sub_res["revision"], 1);

    // 4. Owner MUST receive live Night Wire SSE frames (`submission.filing`, `contribution.created`,
    //    `artifact.published`) from the unified `durable_events` stream in strictly ascending order!
    let mut owner_frames = Vec::new();
    for _ in 0..7 {
        let frame = owner_stream
            .next_non_heartbeat(Duration::from_secs(3))
            .await
            .expect("owner receives unified live Night Wire SSE frame");
        assert_ne!(frame.event, "reset");
        owner_frames.push(frame);
    }
    let owner_event_types: Vec<&str> = owner_frames.iter().map(|f| f.event.as_str()).collect();
    assert!(
        owner_event_types.contains(&"submission.filing"),
        "missing submission.filing: {owner_event_types:?}"
    );
    assert!(
        owner_event_types.contains(&"contribution.created"),
        "missing contribution.created: {owner_event_types:?}"
    );
    assert!(
        owner_event_types.contains(&"artifact.published"),
        "missing artifact.published: {owner_event_types:?}"
    );
    for pair in owner_frames.windows(2) {
        assert!(pair[0].id.unwrap_or(0) < pair[1].id.unwrap_or(0));
    }
    let last_nw_seq = owner_frames.last().and_then(|f| f.id).expect("last seq");

    // Non-owner colleague receives ONLY room-visible events (`submission.filing` + public
    // MARA/QUILL/LEDGER dispatches) and ZERO OwnerOnly private portfolio events (VIGIL,
    // ATLAS synthesis, or private briefing `artifact.published`)!
    let mut member_frames = Vec::new();
    for _ in 0..4 {
        let frame = member_stream
            .next_non_heartbeat(Duration::from_secs(3))
            .await
            .expect("colleague receives room-visible live Night Wire frame");
        assert_ne!(frame.event, "reset");
        assert_ne!(
            frame.event, "artifact.published",
            "OwnerOnly briefing artifact must never leak to non-owner colleague"
        );
        let serialized = frame.data.to_string();
        assert!(
            !serialized.contains("22.0%") && !serialized.contains("100,000"),
            "OwnerOnly private portfolio figures must never leak to colleague: {serialized}"
        );
        member_frames.push(frame);
    }
    assert_eq!(member_frames[0].event, "submission.filing");
    assert!(
        member_stream
            .next_non_heartbeat(Duration::from_millis(200))
            .await
            .is_none(),
        "non-owner colleague must not receive OwnerOnly VIGIL/ATLAS/briefing frames"
    );

    // 5. `GET /snapshot` MUST report `watermark.event_seq == last_nw_seq` from the EXACT SAME
    //    authoritative `durable_events` sequence space!
    let (status, _, snap) = send_json(
        &app_owner,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/snapshot"),
        Some(&owner_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        snap["watermark"]["event_seq"].as_i64(),
        Some(last_nw_seq),
        "snapshot watermark.event_seq must match durable SSE sequence space"
    );

    // 6. Resuming `GET /events` with `Last-Event-ID = snapshot.watermark.event_seq` MUST NOT emit
    //    `reset(sequence_gap)` and MUST deliver subsequent durable events cleanly!
    let mut resumed_owner = HttpSseReader::open(
        &app_owner,
        room_id,
        &owner_cookie,
        Some(&last_nw_seq.to_string()),
    )
    .await;
    assert!(
        resumed_owner
            .next_non_heartbeat(Duration::from_millis(150))
            .await
            .is_none(),
        "resuming at snapshot.watermark.event_seq must emit zero spurious reset(sequence_gap) frames"
    );

    let (status, _, _) = send_json(
        &app_owner,
        Method::POST,
        "/api/v1/memories",
        Some(&owner_cookie),
        Some(json!({
            "subject": "Post-submission live note",
            "content": "CONFIDENTIAL_FOLLOWUP",
            "scope": "room_shared",
            "room_id": room_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let next_frame = resumed_owner
        .next_non_heartbeat(Duration::from_secs(3))
        .await
        .expect("resumed stream receives next durable event seamlessly");
    assert_eq!(next_frame.event, "memory.updated");
    assert_eq!(next_frame.id, Some(last_nw_seq + 1));

    services.shutdown().await;
}

// ============================================================================
// Test 1c (F009): Sidecar DB error fails closed (503) & evicted OwnerOnly
// scopes never fail open on live dispatch or Last-Event-ID replay
// ============================================================================

#[tokio::test]
async fn live_sse_sidecar_error_fails_closed_and_evicted_owner_scopes_never_leak() {
    // Part A: Obstructing the live sidecar DB causes `GET /api/v1/rooms/{id}/events`
    // to fail closed with HTTP 503 rather than subscribing without owner scopes.
    let home = ScratchHome::new("f009-sidecar-fail-closed");
    let config = home.live_config();
    let prepared = initialize_services(&config)
        .await
        .expect("initialize live services");
    let pool = prepared.mutations().pool().clone();
    let room_id = "room_live_f009_sidecar";
    seed_live_principals_and_shared_room(&pool, room_id).await;

    let sidecar_path = config
        .live_root
        .join("data")
        .join("live_intelligence.sqlite3");
    std::fs::create_dir(&sidecar_path).expect("obstruct sidecar db path with directory");

    let services = prepared.start_dispatcher();
    let auth_member = AuthState::from_bootstrap_secret_for_principal(
        SECRET_MEMBER,
        Mode::Live,
        member_principal(),
    );
    let auth_outsider = AuthState::from_bootstrap_secret_for_principal(
        SECRET_OUTSIDER,
        Mode::Live,
        outsider_principal(),
    );
    let app_member = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        auth_member,
        services.clone(),
    );
    let app_outsider = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        auth_outsider,
        services.clone(),
    );
    let member_cookie = bootstrap_cookie(&app_member, SECRET_MEMBER).await;
    let outsider_cookie = bootstrap_cookie(&app_outsider, SECRET_OUTSIDER).await;

    // F012: Even while the sidecar DB is obstructed, authorization & existence
    // checks run BEFORE scope hydration, so a non-member gets 403 and a
    // nonexistent room gets 404 with ZERO owner-scope cache churn!
    let scopes_before = services.sse().owner_scope_cache_len();
    let outsider_resp =
        HttpSseReader::open_raw(&app_outsider, room_id, Some(&outsider_cookie), Some("0")).await;
    assert_eq!(
        outsider_resp.status(),
        StatusCode::FORBIDDEN,
        "non-member must receive 403 (not 503) when sidecar DB is obstructed"
    );
    let missing_resp = HttpSseReader::open_raw(
        &app_member,
        "room_does_not_exist_f012",
        Some(&member_cookie),
        Some("0"),
    )
    .await;
    assert_eq!(
        missing_resp.status(),
        StatusCode::NOT_FOUND,
        "nonexistent room must receive 404 (not 503) when sidecar DB is obstructed"
    );
    assert_eq!(
        services.sse().owner_scope_cache_len(),
        scopes_before,
        "unauthorized / nonexistent requests must not mutate owner_only_event_scopes"
    );

    // Authorized member hits obstructed sidecar DB -> fails closed with 503!
    let resp = HttpSseReader::open_raw(&app_member, room_id, Some(&member_cookie), Some("0")).await;
    assert_eq!(
        resp.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "authorized member hitting unreadable sidecar DB must fail closed with 503"
    );
    services.shutdown().await;

    // Part B: Even when `owner_only_event_scopes` has a tiny LRU cap (`2`) and the
    // target `evt_live_own_*` event ID is evicted before live dispatch AND replay,
    // a non-owner member STILL never receives it while the owner does!
    let home_b = ScratchHome::new("f009-evicted-owner-scope");
    let config_b = home_b.live_config();
    let pool_b = open_local(&config_b.store_path(), false)
        .await
        .expect("open live store");
    let owner_pid = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).expect("owner pid");
    let member_pid = PrincipalId::parse(MEMBER_ID).expect("member pid");
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
         VALUES (?, 'human', ?, '2026-12-20T10:00:00Z')",
    )
    .bind(owner_pid.as_str())
    .bind(LOCAL_OWNER_DISPLAY_NAME)
    .execute(&pool_b)
    .await
    .expect("seed owner");
    let evict_room_str = "room_f009_evict_scope";
    let evict_room = RoomId::parse(evict_room_str).expect("room id");
    seed_live_principals_and_shared_room(&pool_b, evict_room_str).await;

    let sse = SseService::new(EventStore::new(pool_b.clone())).with_owner_scope_cap(2);
    let mutations = AtomicMutationStore::new(pool_b.clone());
    mutations.initialize().await.expect("init mutations");

    let mut owner_live = sse
        .subscribe(&owner_pid, &evict_room, Some("0"))
        .await
        .expect("owner subscribe");
    let mut member_live = sse
        .subscribe(&member_pid, &evict_room, Some("0"))
        .await
        .expect("member subscribe");

    // Commit one OwnerOnly `evt_live_own_*` event followed by one public `submission.filing` event.
    let private_evt_id = format!("{LIVE_OWNER_ONLY_EVENT_ID_PREFIX}test_brief_0001");
    mutations
        .create_resource(CreateResourceMutation {
            actor_principal_id: owner_pid.clone(),
            operation: "room_submission_create".to_owned(),
            idempotency_key: IdempotencyKey::parse("f009-evict-priv:0001").expect("key"),
            request_fingerprint: RequestFingerprint::from_bytes(b"f009-evict-priv-1"),
            room_id: evict_room.clone(),
            resource_id: ResourceId::parse("brief_f009_0001").expect("resource"),
            expected_room_revision: None,
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: r#"{"status":"current"}"#.to_owned(),
            occurred_at: "2026-12-20T12:00:00Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse(&private_evt_id).expect("event id"),
                    "artifact.published",
                    r#"{"artifact_id":"brief_f009_0001","artifact_kind":"briefing","revision":1,"version":1,"status":"current"}"#,
                    "2026-12-20T12:00:01Z",
                )
                .expect("private event"),
            ],
        })
        .await
        .expect("commit private event");
    let public_evt = commit_single_event(&mutations, &pool_b, &evict_room, &owner_pid, 2).await;

    // Record the private scope, then flood 5 unrelated entries to evict it completely (cap = 2)!
    sse.record_owner_only_event_scope(&private_evt_id, owner_pid.as_str());
    for i in 1..=5 {
        sse.record_owner_only_event_scope(&format!("evt_other_evict_{i:04}"), owner_pid.as_str());
    }

    // Publish both events live: owner sees both, non-owner MUST skip the evicted `evt_live_own_*`
    // event and receive ONLY seq 2 (`submission.filing`) without breaking sequence continuity!
    let all_committed = EventStore::new(pool_b.clone())
        .committed_after(&evict_room, 0)
        .await
        .expect("read committed events");
    assert_eq!(all_committed.len(), 2);
    let _ = sse.publish_committed(all_committed[0].clone());
    let _ = sse.publish_committed(public_evt);

    let owner_f1 = tokio::time::timeout(Duration::from_secs(1), owner_live.next_frame())
        .await
        .expect("owner frame 1")
        .expect("frame");
    let owner_f2 = tokio::time::timeout(Duration::from_secs(1), owner_live.next_frame())
        .await
        .expect("owner frame 2")
        .expect("frame");
    assert_eq!(
        (owner_f1.id(), owner_f1.event()),
        (Some(1), "artifact.published")
    );
    assert_eq!(
        (owner_f2.id(), owner_f2.event()),
        (Some(2), "submission.filing")
    );

    let member_f1 = tokio::time::timeout(Duration::from_secs(1), member_live.next_frame())
        .await
        .expect("member receives only public frame 2")
        .expect("frame");
    assert_eq!(
        (member_f1.id(), member_f1.event()),
        (Some(2), "submission.filing"),
        "evicted evt_live_own_* event must never leak to non-owner during live dispatch"
    );

    // Replay from `Last-Event-ID: 0` with evicted scope cache MUST ALSO hide seq 1 from non-owner!
    let mut member_replay = sse
        .subscribe(&member_pid, &evict_room, Some("0"))
        .await
        .expect("member replay subscribe");
    let replayed = tokio::time::timeout(Duration::from_secs(1), member_replay.next_frame())
        .await
        .expect("member replay frame")
        .expect("frame");
    assert_eq!(
        (replayed.id(), replayed.event()),
        (Some(2), "submission.filing"),
        "evicted evt_live_own_* event must never leak to non-owner during Last-Event-ID replay"
    );
}

// ============================================================================
// Test 1d (F010): Failed durable_events commit does NOT advance sidecar
// `live_night_wire_rooms` revision or commit the idempotency key
// ============================================================================

#[tokio::test]
async fn live_store_backed_commit_failure_does_not_advance_sidecar_room_or_idempotency() {
    let home = ScratchHome::new("f010-atomic-order");
    let config = home.live_config();
    let anvil = MockLocalAnvil::start().await;
    let live_deps = LiveDependencies {
        opt_in: true,
        endpoint: Some(anvil.endpoint.clone()),
    };
    let now = utc("2026-12-22T20:30:00Z");

    // Seed a store-backed room in `live/store.sqlite3` and install a transient
    // trigger that aborts `INSERT INTO durable_events` once so `append_live_events_to_durable_store`
    // fails deterministically!
    let store_pool = open_local(&config.store_path(), false)
        .await
        .expect("open live store");
    let owner_pid = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).expect("owner pid");
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
         VALUES (?, 'human', ?, '2026-12-20T10:00:00Z')",
    )
    .bind(owner_pid.as_str())
    .bind(LOCAL_OWNER_DISPLAY_NAME)
    .execute(&store_pool)
    .await
    .expect("seed owner");
    let room_id = "room_f010_rollback";
    seed_live_principals_and_shared_room(&store_pool, room_id).await;

    let portfolio = LivePortfolioService::from_config(&config, live_deps.clone())
        .with_clock(fixed_clock("2026-12-22T20:30:00Z"));
    let orch_cfg = LiveOrchestratorConfig::loopback(&anvil.endpoint, "anvil/llm.primary");
    let barrier = Arc::new(DisclosureBarrier::new(
        Arc::clone(portfolio.revocation_bus()),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let orchestrator =
        Arc::new(LiveNightWireOrchestrator::new(orch_cfg, barrier).expect("live orchestrator"));
    let live_nw = LiveNightWireService::with_components(
        portfolio.clone(),
        Some(orchestrator),
        Arc::new(StaticLiveObservationSource::new(sample_live_observations(
            now,
        ))),
        LiveNightWireOptions::default(),
    )
    .with_durable_store(store_pool.clone(), None, None);

    let auth =
        AuthState::from_bootstrap_secret_for_principal(SECRET_OWNER, Mode::Live, owner_principal());
    let app = router_with_auth_and_live(
        config.clone(),
        live_deps,
        auth,
        portfolio.clone(),
        Some(live_nw.clone()),
    );
    let cookie = bootstrap_cookie(&app, SECRET_OWNER).await;

    let (status, _, imported) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(sample_csv_import_request("f010-pimp:0001")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let sha = imported["content_sha256"].as_str().expect("sha");
    anvil.set_portfolio_evidence_id(format!("ev_portfolio_{}", &sha[..12]));

    // Install fault trigger on `live/store.sqlite3` `durable_events` so the first
    // store-backed submission fails inside `append_live_events_to_durable_store`.
    sqlx::raw_sql(
        "CREATE TRIGGER fail_f010_durable_insert
         BEFORE INSERT ON durable_events
         WHEN NEW.room_id = 'room_f010_rollback'
         BEGIN
             SELECT RAISE(ABORT, 'simulated durable_events write outage');
         END;",
    )
    .execute(&store_pool)
    .await
    .expect("install fault trigger");

    let sub_body = json!({
        "prompt": "Review AAPL concentration under simulated durable outage.",
        "idempotency_key": "f010-sub-retry:0001"
    });
    let (status, _, err_resp) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/submissions"),
        Some(&cookie),
        Some(sub_body.clone()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "failed durable_events write must return 503: {err_resp}"
    );

    // Sidecar `live_night_wire_rooms` MUST NOT have advanced revision or committed the idempotency key!
    let (status, _, snap_after_fail) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/snapshot"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        snap_after_fail["revision"], 0,
        "failed durable_events write must not advance sidecar room revision"
    );
    assert_eq!(snap_after_fail["watermark"]["event_seq"], 0);

    // Sidecar DB obstruction CANNOT wedge or half-commit a store-backed live room
    // (`F011`): store-backed rooms persist LiveRoomState (`resource_states`) and
    // `durable_events` in ONE single `live/store.sqlite3` transaction!
    let sidecar_path = config
        .live_root
        .join("data")
        .join("live_intelligence.sqlite3");
    let sidecar_bak = config
        .live_root
        .join("data")
        .join("live_intelligence.sqlite3.f011bak");
    if sidecar_path.exists() {
        std::fs::rename(&sidecar_path, &sidecar_bak).expect("move sidecar db aside");
    }
    std::fs::create_dir(&sidecar_path).expect("obstruct sidecar db path");

    // Drop the fault trigger and retry with the EXACT SAME `idempotency_key`
    // while sidecar SQLite is completely obstructed: it MUST execute fresh and
    // commit BOTH `resource_states` and `durable_events` atomically in `live/store.sqlite3`!
    sqlx::query("DROP TRIGGER fail_f010_durable_insert")
        .execute(&store_pool)
        .await
        .expect("drop fault trigger");
    let calls_before_retry = anvil.calls();
    let (status, _, ok_resp) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{room_id}/submissions"),
        Some(&cookie),
        Some(sub_body),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "store-backed retry must succeed atomically in live/store.sqlite3 even if sidecar DB is obstructed: {ok_resp}"
    );
    assert_eq!(ok_resp["revision"], 1);
    assert!(
        anvil.calls() > calls_before_retry,
        "retry must execute fresh instead of replaying an uncommitted idempotency record"
    );
    let durable_cnt: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM durable_events WHERE room_id = ?")
            .bind(room_id)
            .fetch_one(&store_pool)
            .await
            .expect("count durable_events");
    assert!(durable_cnt > 0);
    // Snapshot also hydrates cleanly from `live/store.sqlite3` without needing sidecar SQLite!
    let (status, _, snap_after_ok) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/rooms/{room_id}/snapshot"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(snap_after_ok["revision"], 1);
    assert_eq!(snap_after_ok["watermark"]["event_seq"], durable_cnt);

    // Clean up obstructed directory.
    let _ = std::fs::remove_dir(&sidecar_path);
    if sidecar_bak.exists() {
        let _ = std::fs::rename(&sidecar_bak, &sidecar_path);
    }
}

// ============================================================================
// Test 2: `router_with_auth_and_sse` in Mode::Live does not shadow SseService
// ============================================================================

#[tokio::test]
async fn live_mode_router_with_auth_and_sse_mounts_durable_sse_without_shadowing() {
    let home = ScratchHome::new("live-auth-and-sse");
    let config = home.live_config();
    let pool = open_local(&config.store_path(), false)
        .await
        .expect("open live store");
    let owner_pid = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).expect("owner pid");
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
         VALUES (?, 'human', ?, '2026-12-20T10:00:00Z')",
    )
    .bind(owner_pid.as_str())
    .bind(LOCAL_OWNER_DISPLAY_NAME)
    .execute(&pool)
    .await
    .expect("seed owner");
    let room_id = "room_live_sse_direct";
    seed_live_principals_and_shared_room(&pool, room_id).await;

    let mutations = AtomicMutationStore::new(pool.clone());
    mutations.initialize().await.expect("init mutations");
    mutations
        .create_resource(CreateResourceMutation {
            actor_principal_id: owner_pid.clone(),
            operation: "room_submission_create".to_owned(),
            idempotency_key: IdempotencyKey::parse("live-sse:0001").expect("key"),
            request_fingerprint: RequestFingerprint::from_bytes(b"live-sse-0001"),
            room_id: RoomId::parse(room_id).expect("room"),
            resource_id: ResourceId::parse("submission_live_sse_1").expect("resource"),
            expected_room_revision: None,
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: r#"{"status":"filed"}"#.to_owned(),
            occurred_at: "2026-12-20T12:00:00Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_live_direct_0001").expect("evt"),
                    "submission.filing",
                    r#"{"submission_id":"submission_live_sse_1","step_id":"step_0001","label":"Live direct","status":"complete"}"#,
                    "2026-12-20T12:00:01Z",
                )
                .expect("event"),
            ],
        })
        .await
        .expect("commit durable event");

    let sse = SseService::new(EventStore::new(pool.clone()))
        .with_disclosure_store(DisclosureStore::new(pool.clone(), PolicyMode::Live));
    let auth =
        AuthState::from_bootstrap_secret_for_principal(SECRET_OWNER, Mode::Live, owner_principal());
    let app = router_with_auth_and_sse(config, LiveDependencies::default(), auth, sse);
    let cookie = bootstrap_cookie(&app, SECRET_OWNER).await;

    let mut stream = HttpSseReader::open(&app, room_id, &cookie, Some("0")).await;
    let frame = stream
        .next_non_heartbeat(Duration::from_secs(2))
        .await
        .expect("replayed durable event in Mode::Live");
    assert_eq!(frame.id, Some(1));
    assert_eq!(frame.event, "submission.filing");
    assert_eq!(frame.data["entity_id"], "submission_live_sse_1");
}

// ============================================================================
// Test 3: LiveNightWireService bounds rooms, locks, idempotency + SQLite rehydration
// ============================================================================

#[tokio::test]
async fn live_night_wire_bounds_rooms_locks_idempotency_and_rehydrates_from_sqlite() {
    let home = ScratchHome::new("live-nw-bounds");
    let config = home.live_config();
    let anvil = MockLocalAnvil::start().await;
    let live_deps = LiveDependencies {
        opt_in: true,
        endpoint: Some(anvil.endpoint.clone()),
    };
    let now = utc("2026-12-22T20:30:00Z");
    let portfolio = LivePortfolioService::from_config(&config, live_deps.clone())
        .with_clock(fixed_clock("2026-12-22T20:30:00Z"));

    let orch_cfg = LiveOrchestratorConfig::loopback(&anvil.endpoint, "anvil/llm.primary");
    let barrier = Arc::new(DisclosureBarrier::new(
        Arc::clone(portfolio.revocation_bus()),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let orchestrator =
        Arc::new(LiveNightWireOrchestrator::new(orch_cfg, barrier).expect("live orchestrator"));

    let bounds = LiveNightWireBounds {
        max_cached_rooms: 2,
        max_room_mutation_locks: 2,
        max_idempotency_entries_per_room: 2,
        max_disclosure_ids_per_room: 2,
    };
    let live_nw = LiveNightWireService::with_components(
        portfolio.clone(),
        Some(orchestrator),
        Arc::new(StaticLiveObservationSource::new(sample_live_observations(
            now,
        ))),
        LiveNightWireOptions::default(),
    )
    .with_bounds(bounds);

    let room_ids = ["room_cap_1", "room_cap_2", "room_cap_3", "room_cap_4"];
    for rid in room_ids {
        live_nw
            .register_room(
                rid,
                &format!("Bounded Room {rid}"),
                LOCAL_OWNER_PRINCIPAL_ID,
            )
            .await;
    }
    let stats_after_register = live_nw.cache_stats().await;
    assert!(
        stats_after_register.cached_rooms <= bounds.max_cached_rooms,
        "cached_rooms exceeded cap after register_room: {stats_after_register:?}"
    );

    let auth =
        AuthState::from_bootstrap_secret_for_principal(SECRET_OWNER, Mode::Live, owner_principal());
    let app = router_with_auth_and_live(
        config.clone(),
        live_deps,
        auth,
        portfolio.clone(),
        Some(live_nw.clone()),
    );
    let cookie = bootstrap_cookie(&app, SECRET_OWNER).await;

    // Import live portfolio so live submissions succeed.
    let (status, _, imported) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(sample_csv_import_request("nw-bounds-pimp:0001")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let sha = imported["content_sha256"].as_str().expect("sha");
    anvil.set_portfolio_evidence_id(format!("ev_portfolio_{}", &sha[..12]));

    // Submit once to each of the 4 rooms, asserting hard bounds on BOTH room cache and lock table.
    for (idx, rid) in room_ids.iter().enumerate() {
        let (status, _, sub) = send_json(
            &app,
            Method::POST,
            &format!("/api/v1/rooms/{rid}/submissions"),
            Some(&cookie),
            Some(json!({
                "prompt": format!("Review AAPL concentration for room {idx}."),
                "idempotency_key": format!("cap-sub-{idx}:0001")
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "submission failed for {rid}: {sub}");
        assert_eq!(sub["revision"], 1);

        let stats = live_nw.cache_stats().await;
        assert!(
            stats.cached_rooms <= bounds.max_cached_rooms,
            "cached_rooms exceeded cap after submitting {rid}: {stats:?}"
        );
        assert!(
            stats.room_mutation_locks <= bounds.max_room_mutation_locks,
            "room_mutation_locks exceeded cap after submitting {rid}: {stats:?}"
        );
    }

    // `room_cap_1` was evicted from memory, yet GET /snapshot MUST rehydrate revision 1
    // cleanly from SQLite `live_night_wire_rooms` without data loss!
    assert!(
        !live_nw.is_room_cached("room_cap_1").await,
        "room_cap_1 must have been LRU-evicted after 4 rooms with cap 2"
    );
    let (status, _, rehydrated_snap) = send_json(
        &app,
        Method::GET,
        "/api/v1/rooms/room_cap_1/snapshot",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        rehydrated_snap["revision"], 1,
        "evicted room must rehydrate committed revision from SQLite"
    );
    assert!(
        !rehydrated_snap["artifacts"]
            .as_array()
            .expect("artifacts array")
            .is_empty(),
        "evicted room must rehydrate artifacts from SQLite"
    );
    assert!(live_nw.is_room_cached("room_cap_1").await);
    assert!(live_nw.cache_stats().await.cached_rooms <= bounds.max_cached_rooms);

    // Exercise per-room `submission_idempotency`, `mandate_idempotency`, and `disclosure_ids` caps on `room_cap_1`.
    for i in 2..=4 {
        let (status, _, sub) = send_json(
            &app,
            Method::POST,
            "/api/v1/rooms/room_cap_1/submissions",
            Some(&cookie),
            Some(json!({
                "prompt": format!("Follow-up submission #{i} on room_cap_1."),
                "idempotency_key": format!("cap-sub-r1:{i:04}")
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "follow-up sub {i} failed: {sub}");
    }
    let mandate_bands = ["conservative", "active", "balanced"];
    for (idx, band) in mandate_bands.iter().enumerate() {
        let (status, _, upd) = send_json(
            &app,
            Method::PATCH,
            "/api/v1/rooms/room_cap_1/mandate",
            Some(&cookie),
            Some(json!({
                "risk_band": band,
                "idempotency_key": format!("cap-mandate-r1:{idx:04}")
            })),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "mandate update {band} failed: {upd}"
        );
    }
    for i in 1..=4 {
        live_nw
            .set_disclosure_id(
                "room_cap_1",
                &format!("prn_disc_{i}"),
                Some(format!("dsc_cap_{i:04}")),
            )
            .await;
    }

    let (sub_idem_len, mandate_idem_len, disc_len) = live_nw
        .cached_room_map_counts("room_cap_1")
        .await
        .expect("room_cap_1 cached");
    assert_eq!(
        sub_idem_len, bounds.max_idempotency_entries_per_room,
        "submission_idempotency must be capped at {}",
        bounds.max_idempotency_entries_per_room
    );
    assert_eq!(
        mandate_idem_len, bounds.max_idempotency_entries_per_room,
        "mandate_idempotency must be capped at {}",
        bounds.max_idempotency_entries_per_room
    );
    assert_eq!(
        disc_len, bounds.max_disclosure_ids_per_room,
        "disclosure_ids must be capped at {}",
        bounds.max_disclosure_ids_per_room
    );

    // Verify `set_disclosure_id` persists to SQLite and survives LRU eviction (`F003`).
    live_nw
        .set_disclosure_id(
            "room_cap_1",
            LOCAL_OWNER_PRINCIPAL_ID,
            Some("dsc_survive_evict_01".to_owned()),
        )
        .await;
    // Evict `room_cap_1` by hydrating `room_cap_2` and `room_cap_3` (cap == 2).
    let (status, _, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/rooms/room_cap_2/snapshot",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/rooms/room_cap_3/snapshot",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !live_nw.is_room_cached("room_cap_1").await,
        "room_cap_1 must be LRU-evicted before testing disclosure persistence"
    );
    assert_eq!(
        live_nw
            .disclosure_id("room_cap_1", LOCAL_OWNER_PRINCIPAL_ID)
            .await,
        Some("dsc_survive_evict_01".to_owned()),
        "disclosure_id must survive LRU room eviction via SQLite persistence"
    );

    // Also verify `set_disclosure_id` works cleanly when targeting an already-evicted room (`room_cap_2`).
    let (status, _, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/rooms/room_cap_4/snapshot",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!live_nw.is_room_cached("room_cap_2").await);
    live_nw
        .set_disclosure_id(
            "room_cap_2",
            LOCAL_OWNER_PRINCIPAL_ID,
            Some("dsc_evicted_write_02".to_owned()),
        )
        .await;
    assert_eq!(
        live_nw
            .disclosure_id("room_cap_2", LOCAL_OWNER_PRINCIPAL_ID)
            .await,
        Some("dsc_evicted_write_02".to_owned()),
        "set_disclosure_id on an evicted room must hydrate, update, and persist"
    );
    // Re-hydrate `room_cap_1` so the subsequent idempotency-replay assertion exercises it cleanly.
    let (status, _, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/rooms/room_cap_1/snapshot",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Most recent submission idempotency key (`cap-sub-r1:0004`) MUST still replay
    // cleanly with zero extra Anvil calls, proving FIFO/LRU kept recent entries!
    let calls_before_replay = anvil.calls();
    let (status, _, replayed) = send_json(
        &app,
        Method::POST,
        "/api/v1/rooms/room_cap_1/submissions",
        Some(&cookie),
        Some(json!({
            "prompt": "Follow-up submission #4 on room_cap_1.",
            "idempotency_key": "cap-sub-r1:0004"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replayed["status"], "filed");
    assert_eq!(
        anvil.calls(),
        calls_before_replay,
        "recent idempotency key must still replay without calling Anvil"
    );
}

// ============================================================================
// Test 4: SseService overflow & watermark maps enforce hard upper bounds
// ============================================================================

async fn commit_single_event(
    mutations: &AtomicMutationStore,
    pool: &SqlitePool,
    room_id: &RoomId,
    principal_id: &PrincipalId,
    seq_tag: usize,
) -> terminalq_store::events::DurableEvent {
    let resource_id_str = format!("submission_b_{}_{seq_tag}", room_id.as_str());
    let _outcome = mutations
        .create_resource(CreateResourceMutation {
            actor_principal_id: principal_id.clone(),
            operation: "room_submission_create".to_owned(),
            idempotency_key: IdempotencyKey::parse(format!(
                "sse-bound:{}:{seq_tag}",
                room_id.as_str()
            ))
            .expect("idem key"),
            request_fingerprint: RequestFingerprint::from_bytes(
                format!("sse-bound:{}:{seq_tag}", room_id.as_str()).as_bytes(),
            ),
            room_id: room_id.clone(),
            resource_id: ResourceId::parse(&resource_id_str).expect("resource id"),
            expected_room_revision: None,
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: r#"{"status":"filed"}"#.to_owned(),
            occurred_at: "2026-12-20T12:00:00Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse(format!("evt_b_{}_{seq_tag:04}", room_id.as_str()))
                        .expect("event id"),
                    "submission.filing",
                    format!(
                        r#"{{"submission_id":"{resource_id_str}","step_id":"step_{seq_tag:04}","label":"Burst {seq_tag}","status":"complete"}}"#
                    ),
                    "2026-12-20T12:00:01Z",
                )
                .expect("new event"),
            ],
        })
        .await
        .expect("commit event");
    let mut events = EventStore::new(pool.clone())
        .committed_after(room_id, 0)
        .await
        .expect("load committed event");
    events.pop().expect("committed event present")
}

#[tokio::test]
async fn sse_service_overflow_and_watermark_maps_enforce_hard_bounds() {
    let home = ScratchHome::new("sse-map-bounds");
    let config = home.live_config();
    let pool = open_local(&config.store_path(), false)
        .await
        .expect("open live store");
    let owner_pid = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).expect("owner pid");
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
         VALUES (?, 'human', ?, '2026-12-20T10:00:00Z')",
    )
    .bind(owner_pid.as_str())
    .bind(LOCAL_OWNER_DISPLAY_NAME)
    .execute(&pool)
    .await
    .expect("seed owner");

    let mutations = AtomicMutationStore::new(pool.clone());
    mutations.initialize().await.expect("init mutations");

    let bounds = SseMapBounds {
        pending_overflow_key_cap: 3,
        pending_overflow_per_key_cap: 2,
        auth_change_watermark_cap: 3,
        room_revocation_watermark_cap: 3,
    };
    let sse = SseService::new(EventStore::new(pool.clone())).with_map_bounds(bounds);

    // 1. Trigger queue overflow on 6 distinct rooms -> verify `pending_overflow_keys <= 3`
    //    AND lagging subscribers receive `reset(queue_overflow)`.
    for room_idx in 1..=6_usize {
        let rid_str = format!("room_ovf_{room_idx}");
        let rid = RoomId::parse(&rid_str).expect("room id");
        seed_live_principals_and_shared_room(&pool, &rid_str).await;

        let mut lagging = sse
            .subscribe(&owner_pid, &rid, Some("0"))
            .await
            .expect("subscribe lagging stream");

        // Publish SUBSCRIBER_QUEUE_BOUND + 1 events without draining `lagging`.
        let mut saw_overflow = false;
        for seq in 1..=(SUBSCRIBER_QUEUE_BOUND + 1) {
            let evt = commit_single_event(&mutations, &pool, &rid, &owner_pid, seq).await;
            let disp = sse.publish_committed(evt);
            if disp == PublishDisposition::QueueOverflow {
                saw_overflow = true;
            }
        }
        assert!(
            saw_overflow,
            "burst must trigger QueueOverflow on {rid_str}"
        );

        let reset_frame = tokio::time::timeout(Duration::from_secs(1), lagging.next_frame())
            .await
            .expect("lagging stream receives reset")
            .expect("reset frame");
        assert_eq!(reset_frame.event(), "reset");
        assert_eq!(reset_frame.data()["reason"], "queue_overflow");

        let stats = sse.map_stats();
        assert!(
            stats.pending_overflow_keys <= bounds.pending_overflow_key_cap,
            "pending_overflow_keys exceeded cap: {stats:?}"
        );
    }

    // 2. Verify per-key `pending_overflow_per_key_cap` when 7 concurrent lagging subscribers
    //    on the same `(room, principal)` key overflow simultaneously (`F005`):
    //    With key_cap = 3 (2 retained prior rooms @ 1 entry each + room_ovf_perkey capped at 2),
    //    total entries MUST be exactly 4 (disabling per_key_cap would yield 9 and fail!).
    let same_key_room_str = "room_ovf_perkey";
    let same_key_room = RoomId::parse(same_key_room_str).expect("room id");
    seed_live_principals_and_shared_room(&pool, same_key_room_str).await;
    let mut concurrent_streams = Vec::new();
    for _ in 0..7 {
        concurrent_streams.push(
            sse.subscribe(&owner_pid, &same_key_room, Some("0"))
                .await
                .expect("concurrent subscribe"),
        );
    }
    for seq in 1..=(SUBSCRIBER_QUEUE_BOUND + 1) {
        let evt = commit_single_event(&mutations, &pool, &same_key_room, &owner_pid, seq).await;
        let _ = sse.publish_committed(evt);
    }
    let stats = sse.map_stats();
    assert_eq!(
        stats.pending_overflow_keys, bounds.pending_overflow_key_cap,
        "pending_overflow_keys must stay capped at {}",
        bounds.pending_overflow_key_cap
    );
    assert_eq!(
        stats.pending_overflow_entries, 4,
        "room_ovf_perkey must trim 7 overflows down to per_key_cap=2 (plus 2 prior keys = 4 total), got {stats:?}"
    );
    assert!(
        stats.pending_overflow_entries
            <= bounds.pending_overflow_key_cap * bounds.pending_overflow_per_key_cap,
        "pending_overflow_entries exceeded cap: {stats:?}"
    );
    drop(concurrent_streams);

    // 3. Bound `auth_change_watermarks` and `room_revocation_watermarks` across 6 rooms.
    let member_pid = PrincipalId::parse(MEMBER_ID).expect("member pid");
    for idx in 1..=6_usize {
        let rid = RoomId::parse(format!("room_wm_{idx}")).expect("room id");
        let _ = sse.signal_authorization_changed_at(&rid, &member_pid, idx as i64);
        let _ = sse.signal_room_revocation(&rid, &owner_pid, idx as i64);
        let stats = sse.map_stats();
        assert!(
            stats.auth_change_watermarks <= bounds.auth_change_watermark_cap,
            "auth_change_watermarks exceeded cap: {stats:?}"
        );
        assert!(
            stats.room_revocation_watermarks <= bounds.room_revocation_watermark_cap,
            "room_revocation_watermarks exceeded cap: {stats:?}"
        );
    }
}

// ============================================================================
// Test 5: EventDispatcher D002 exponential backoff, degraded/dead-letter & recovery
// ============================================================================

#[tokio::test]
async fn event_dispatcher_backoff_curve_degraded_dead_letter_and_recovery_d002() {
    // Part A: Exact D002 default constants and doubling schedule up to 15s ceiling.
    assert_eq!(DEFAULT_INITIAL_BACKOFF, Duration::from_millis(250));
    assert_eq!(DEFAULT_MAX_BACKOFF, Duration::from_secs(15));
    assert_eq!(DEFAULT_DEGRADED_FAILURE_THRESHOLD, 10);

    let default_cfg = EventDispatcherBackoffConfig::default();
    let expected_ms = [
        250_u64, 500, 1_000, 2_000, 4_000, 8_000, 15_000, 15_000, 15_000, 15_000,
    ];
    for (idx, expected) in expected_ms.iter().enumerate() {
        let failure_num = (idx + 1) as u32;
        assert_eq!(
            default_cfg.backoff_for_failure(failure_num),
            Duration::from_millis(*expected),
            "failure #{failure_num} must match D002 curve"
        );
    }
    assert_eq!(default_cfg.backoff_for_failure(50), Duration::from_secs(15));

    // Part B: Fast deterministic config proving:
    //   - 9 consecutive failures stay non-degraded and recover cleanly
    //   - 10+ consecutive failures transition to degraded, record sanitized dead-letter
    //     telemetry, hit backoff ceiling, notify active SSE subscribers with `reset`,
    //     and cleanly reset on the first subsequent successful poll!
    let home = ScratchHome::new("dispatcher-d002");
    let config = home.live_config();
    let pool = open_local(&config.store_path(), false)
        .await
        .expect("open live store");
    let owner_pid = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).expect("owner pid");
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
         VALUES (?, 'human', ?, '2026-12-20T10:00:00Z')",
    )
    .bind(owner_pid.as_str())
    .bind(LOCAL_OWNER_DISPLAY_NAME)
    .execute(&pool)
    .await
    .expect("seed owner");

    let room_id_str = "room_d002_backoff";
    let room_id = RoomId::parse(room_id_str).expect("room id");
    seed_live_principals_and_shared_room(&pool, room_id_str).await;

    let sse = SseService::new(EventStore::new(pool.clone()));
    let faults = DispatchFaultInjector::default();
    let fast_cfg = EventDispatcherBackoffConfig::new(
        Duration::from_millis(2),
        Duration::from_millis(8),
        DEFAULT_DEGRADED_FAILURE_THRESHOLD,
    );
    let dispatcher = EventDispatcher::start_with_config(
        pool.clone(),
        Arc::new(sse.clone()),
        Duration::from_millis(5),
        fast_cfg,
        faults.clone(),
    );
    let mutations = AtomicMutationStore::with_dispatcher(pool.clone(), dispatcher.handle());
    mutations.initialize().await.expect("init mutations");

    // B1: 9 consecutive failures (strictly below D002 threshold 10) -> never degraded!
    let mut stream = sse
        .subscribe(&owner_pid, &room_id, Some("0"))
        .await
        .expect("subscribe stream");
    faults.fail_next_reads(9);
    let _ = commit_single_event(&mutations, &pool, &room_id, &owner_pid, 1).await;

    let delivered_first = tokio::time::timeout(Duration::from_secs(2), stream.next_frame())
        .await
        .expect("event 1 delivered after 9 transient failures")
        .expect("frame 1");
    assert_eq!(delivered_first.id(), Some(1));
    assert_eq!(delivered_first.event(), "submission.filing");
    let reset_deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    let t_after_9 = loop {
        let snap = dispatcher.telemetry();
        if snap.consecutive_failures == 0 {
            break snap;
        }
        assert!(
            tokio::time::Instant::now() < reset_deadline,
            "consecutive_failures must reset to 0 after successful poll: {snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    };
    assert!(!dispatcher.is_degraded());
    assert_eq!(t_after_9.consecutive_failures, 0);
    assert_eq!(t_after_9.dead_letter_batches, 0);
    assert_eq!(t_after_9.degraded_transitions, 0);
    assert_eq!(t_after_9.total_failures, 9);

    // B2: 12 consecutive failures (crosses D002 threshold 10) -> degraded + dead-letter
    //     telemetry + active subscriber reset + clean post-recovery reset!
    faults.fail_next_reads(12);
    let _ = commit_single_event(&mutations, &pool, &room_id, &owner_pid, 2).await;

    // Wait for degraded transition while failures are still active.
    let degraded_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let degraded_telemetry = loop {
        let snap = dispatcher.telemetry();
        if snap.degraded {
            break snap;
        }
        assert!(
            tokio::time::Instant::now() < degraded_deadline,
            "dispatcher must enter degraded state at 10 consecutive failures: {snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    };
    assert!(degraded_telemetry.degraded);
    assert!(degraded_telemetry.consecutive_failures >= 10);
    assert!(degraded_telemetry.dead_letter_batches >= 1);
    assert_eq!(degraded_telemetry.degraded_transitions, 1);
    assert_eq!(degraded_telemetry.current_backoff_ms, 8);
    assert_eq!(
        degraded_telemetry.last_failure_reason,
        Some("durable_read_fault")
    );
    assert!(degraded_telemetry.last_degraded_at.is_some());
    assert!(
        degraded_telemetry
            .degraded_rooms
            .iter()
            .any(|r| r == room_id_str),
        "degraded_rooms must include affected room: {:?}",
        degraded_telemetry.degraded_rooms
    );

    // Active SSE subscriber must receive a `reset` frame notifying it of stream degradation.
    let reset_frame = tokio::time::timeout(Duration::from_secs(1), stream.next_frame())
        .await
        .expect("subscriber notified of stream degradation")
        .expect("reset frame");
    assert_eq!(reset_frame.event(), "reset");
    assert_eq!(reset_frame.data()["reason"], "sequence_gap");

    // Once injected failures exhaust, the next bounded recovery probe clears degraded state
    // and advances the durable dispatch cursor cleanly!
    let recovery_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let recovered = loop {
        let snap = dispatcher.telemetry();
        let cursor: i64 = sqlx::query_scalar(
            "SELECT COALESCE(last_dispatched_sequence, 0) FROM event_dispatch_cursors WHERE room_id = ?",
        )
        .bind(room_id_str)
        .fetch_optional(&pool)
        .await
        .expect("query dispatch cursor")
        .unwrap_or(0);
        if !snap.degraded && snap.recovery_count >= 1 && cursor == 2 {
            break snap;
        }
        assert!(
            tokio::time::Instant::now() < recovery_deadline,
            "dispatcher must recover cleanly after faults clear: {snap:?}, cursor={cursor}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert!(!dispatcher.is_degraded());
    assert_eq!(recovered.consecutive_failures, 0);
    assert_eq!(recovered.current_backoff_ms, 0);
    assert_eq!(recovered.recovery_count, 1);
    assert!(recovered.last_recovered_at.is_some());
    assert!(recovered.degraded_rooms.is_empty());
    assert!(recovered.dead_letter_batches >= 1);

    // Part C: Outbox poll failures (`fail_next_polls(10)`) also trigger degraded + recovery cleanly.
    faults.fail_next_polls(10);
    let poll_degraded_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let snap = dispatcher.telemetry();
        if snap.degraded_transitions >= 2 {
            assert_eq!(snap.last_failure_reason, Some("outbox_poll_fault"));
            break;
        }
        assert!(
            tokio::time::Instant::now() < poll_degraded_deadline,
            "poll faults must trigger degraded transition: {snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let poll_recovery_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let snap = dispatcher.telemetry();
        if !snap.degraded && snap.recovery_count >= 2 {
            assert_eq!(snap.consecutive_failures, 0);
            break;
        }
        assert!(
            tokio::time::Instant::now() < poll_recovery_deadline,
            "poll faults must recover cleanly: {snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Part D (`F004`): Persistent `sequence_mismatch` triggers D002 exponential backoff,
    // degraded + dead-letter telemetry at threshold 10, and clean post-recovery reset!
    faults.fail_next_sequence_mismatches(10);
    let _ = commit_single_event(&mutations, &pool, &room_id, &owner_pid, 3).await;
    let mismatch_degraded_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let snap = dispatcher.telemetry();
        if snap.degraded_transitions >= 3 {
            assert!(snap.degraded);
            assert_eq!(snap.last_failure_reason, Some("sequence_mismatch"));
            assert_eq!(snap.current_backoff_ms, 8);
            assert!(snap.dead_letter_batches >= 3);
            break;
        }
        assert!(
            tokio::time::Instant::now() < mismatch_degraded_deadline,
            "persistent sequence_mismatch must trigger D002 degraded transition: {snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let mismatch_recovery_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let snap = dispatcher.telemetry();
        let cursor: i64 = sqlx::query_scalar(
            "SELECT COALESCE(last_dispatched_sequence, 0) FROM event_dispatch_cursors WHERE room_id = ?",
        )
        .bind(room_id_str)
        .fetch_optional(&pool)
        .await
        .expect("query dispatch cursor")
        .unwrap_or(0);
        if !snap.degraded && snap.recovery_count >= 3 && cursor == 3 {
            assert_eq!(snap.consecutive_failures, 0);
            assert_eq!(snap.current_backoff_ms, 0);
            break;
        }
        assert!(
            tokio::time::Instant::now() < mismatch_recovery_deadline,
            "dispatcher must recover cleanly after sequence_mismatch clears: {snap:?}, cursor={cursor}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
