//! End-to-end TDD suite for `terminalq-07-live-intelligence:T708`:
//! - `POST /api/v1/portfolio/imports` (CSV & JSON, RFC 9457 400/409, idempotency,
//!   durable `portfolio.imported` SSE framing, read-only `ServiceBinding`)
//! - `GET /api/v1/portfolio/imports/latest` (owner-scoped, 404 when empty, zero synthetic fallback)
//! - `GET /api/v1/live/providers/status` & `Health.live_providers`
//! - Live-mode Night Wire `POST /submissions`, `PATCH /mandate` (versioned re-briefing),
//!   `GET /snapshot` (owner-only private disclosure isolation), `GET /events`, and
//!   `RevocationBus` mid-run blocking
//! - `--mode synthetic` 100% isolation and offline determinism
//! - `cookieAuth`, loopback `Host`/`Origin`, spoof-header rejection, strict duplicate-key
//!   JSON rejection, and `Cache-Control: no-store` enforcement.

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use chrono::{DateTime, NaiveDate, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use terminalq_api::auth::{
    AuthState, LOCAL_OWNER_DISPLAY_NAME, LOCAL_OWNER_PRINCIPAL_ID, SessionPrincipal,
};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::live_night_wire::{
    LiveNightWireOptions, LiveNightWireService, StaticLiveObservationSource,
};
use terminalq_api::live_portfolio::{
    LIVE_PROVIDERS_STATUS_PATH, LivePortfolioService, PORTFOLIO_IMPORTS_LATEST_PATH,
    PORTFOLIO_IMPORTS_PATH, PROBLEM_SAFE_DETAIL_PORTFOLIO_IMPORT_CONFLICT,
    PROBLEM_SAFE_TYPE_PORTFOLIO_IMPORT_CONFLICT,
};
use terminalq_api::server::{router_with_auth, router_with_auth_and_live};
use terminalq_finance::EvidenceSourceKind;
use terminalq_live::adapters::{
    ConsensusEstimate, EvidenceCacheStatus, EvidenceEnvelope, EvidenceFreshnessStatus,
    FredObservation, FredSeriesPayload, LiveProviderKind, MarketQuote, OhlcvBar, OhlcvSeries,
    SecFilingMetadata, SecFilingsPayload, SecFormType,
};
use terminalq_live::conflict_ledger::LiveObservationBatch;
use terminalq_live::disclosure::{DenyAllDisclosureVerifier, DisclosureBarrier};
use terminalq_live::orchestrator::{LiveNightWireOrchestrator, LiveOrchestratorConfig};
use terminalq_live::portfolio_store::LIVE_PORTFOLIO_ROOM_ID;
use terminalq_runtime::revocation_bus::RevocationBus as RuntimeRevocationBus;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

const TEST_MODEL_ID: &str = "anvil/llm.primary";
const TEST_HOST: &str = "127.0.0.1:7313";
const TEST_ORIGIN: &str = "http://127.0.0.1:7313";
const LIVE_ROOM_ID: &str = "room_live_desk";
const SECOND_OWNER_ID: &str = "prn_second_human";

static NEXT_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

fn utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .expect("valid RFC3339 timestamp")
        .with_timezone(&Utc)
}

fn fixed_clock(ts: &str) -> Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> {
    let fixed = utc(ts);
    Arc::new(move || fixed)
}

struct ScratchHome {
    root: PathBuf,
}

impl ScratchHome {
    fn new(label: &str) -> Self {
        let seq = NEXT_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut root = std::env::temp_dir();
        root.push(format!("tq-live-api-{label}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create scratch home");
        Self { root }
    }

    fn config(&self, mode: Mode) -> AppConfig {
        let cfg = AppConfig::new(&self.root, mode);
        seed_managed_layout(&cfg);
        cfg
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn seed_managed_layout(config: &AppConfig) {
    #[cfg(unix)]
    let private_dir = |path: &std::path::Path| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).expect("dir 0700");
    };
    #[cfg(not(unix))]
    let private_dir = |_: &std::path::Path| {};
    #[cfg(unix)]
    let private_file = |path: &std::path::Path| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("file 0600");
    };
    #[cfg(not(unix))]
    let private_file = |_: &std::path::Path| {};

    private_dir(&config.home);
    for root in [&config.synthetic_root, &config.live_root] {
        std::fs::create_dir_all(root).expect("mode root");
        private_dir(root);
        for leaf in ["data", "cache", "runtime"] {
            std::fs::create_dir_all(root.join(leaf)).expect("managed leaf");
            private_dir(&root.join(leaf));
        }
    }
    let synthetic_cfg = config.synthetic_root.join("config.toml");
    std::fs::write(&synthetic_cfg, "mode = \"synthetic\"\n").expect("synthetic config");
    private_file(&synthetic_cfg);
    let live_cfg = config.live_root.join("config.toml");
    std::fs::write(&live_cfg, "mode = \"live\"\n").expect("live config");
    private_file(&live_cfg);
    let marker = config.home.join("environment.json");
    std::fs::write(&marker, "{}\n").expect("env marker");
    private_file(&marker);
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

fn second_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: SECOND_OWNER_ID,
        kind: "human",
        display_name: "Second Member",
        role: "member",
        owner_principal_id: None,
    }
}

fn second_owner_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: SECOND_OWNER_ID,
        kind: "human",
        display_name: "Second Owner",
        role: "owner",
        owner_principal_id: None,
    }
}

fn test_auth(mode: Mode, principal: SessionPrincipal) -> (AuthState, String) {
    let secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_owned();
    let auth = AuthState::from_bootstrap_secret_for_principal(&secret, mode, principal);
    (auth, secret)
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
    assert_eq!(response.status(), StatusCode::OK);
    let set_cookie = response
        .headers()
        .get(SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie header");
    set_cookie
        .split(';')
        .next()
        .expect("tq_session cookie")
        .to_owned()
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    body: Option<String>,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(HOST, TEST_HOST);
    if method != Method::GET {
        builder = builder
            .header(ORIGIN, TEST_ORIGIN)
            .header(CONTENT_TYPE, "application/json");
    }
    if let Some(c) = cookie {
        builder = builder.header(COOKIE, c);
    }
    let req = builder
        .body(body.map(Body::from).unwrap_or_else(Body::empty))
        .expect("request");
    let resp = app.clone().oneshot(req).await.expect("response");
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("response body")
        .to_bytes();
    let json_val: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|e| panic!("expected JSON body for {uri} ({status}): {e}"));
    (status, headers, json_val)
}

fn assert_no_store_headers(headers: &HeaderMap) {
    assert_eq!(
        headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
}

fn assert_problem_headers(headers: &HeaderMap) {
    assert_no_store_headers(headers);
    assert_eq!(
        headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );
}

fn sample_csv_import_request(idempotency_key: &str) -> Value {
    json!({
        "source_format": "csv",
        "account_label": "Local Test Portfolio Book (Read-Only)",
        "as_of": "2026-12-22",
        "currency": "USD",
        "holdings_csv": "symbol,name,asset_class,quantity,market_value,currency,cost_basis,sector\nAAPL,Apple Inc.,single_name_equity,110,22000.00,USD,16500.00,Technology\nMSFT,Microsoft Corp.,single_name_equity,45,18000.00,USD,14200.00,Technology\nBND,Total Bond ETF,fixed_income_etf,500,40000.00,USD,39200.00,Fixed Income\nSGOV,0-3 Month Treasury ETF,cash,200,20000.00,USD,19980.00,Cash\n",
        "target_mix": {
            "equity_pct": 84.0,
            "fixed_income_pct": 15.0,
            "cash_pct": 1.0,
            "single_name_cap_pct": 15.0
        },
        "watchlist": [
            { "symbol": "NVDA", "label": "NVIDIA Corp.", "note": "Watchlist earnings catalyst" },
            { "symbol": "TLT", "label": "20Y Treasury ETF", "note": null }
        ],
        "idempotency_key": idempotency_key
    })
}

fn sample_json_import_request(idempotency_key: &str, expected_revision: Option<u64>) -> Value {
    let mut payload = json!({
        "source_format": "json",
        "account_label": "Updated Local JSON Book",
        "as_of": "2026-12-22",
        "currency": "USD",
        "holdings": [
            {
                "symbol": "MSFT",
                "name": "Microsoft Corp.",
                "asset_class": "single_name_equity",
                "quantity": 40.0,
                "market_value": 18000.0,
                "currency": "USD",
                "cost_basis": 14200.0,
                "sector": "Information Technology"
            },
            {
                "symbol": "VTI",
                "name": "Vanguard Total Stock Market ETF",
                "asset_class": "equity_etf",
                "quantity": 250.0,
                "market_value": 67000.0,
                "currency": "USD",
                "cost_basis": 58500.0,
                "sector": "Broad Market"
            },
            {
                "symbol": "SGOV",
                "name": "iShares 0-3 Month Treasury Bond ETF",
                "asset_class": "fixed_income_etf",
                "quantity": 150.0,
                "market_value": 15000.0,
                "currency": "USD",
                "cost_basis": 14985.0,
                "sector": "Short Treasury"
            }
        ],
        "target_mix": {
            "equity_pct": 84.0,
            "fixed_income_pct": 15.0,
            "cash_pct": 1.0,
            "single_name_cap_pct": 15.0
        },
        "idempotency_key": idempotency_key
    });
    if let Some(rev) = expected_revision {
        payload["expected_revision"] = json!(rev);
    }
    payload
}

fn sample_live_observations(now: DateTime<Utc>) -> LiveObservationBatch {
    let obs_time = utc("2026-12-22T21:00:00Z");
    let mut batch = LiveObservationBatch::new();
    batch.quotes.push(EvidenceEnvelope {
        evidence_id: "ev_quote_aapl_primary".to_owned(),
        provider_id: "quotes_primary".to_owned(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: "Quotes Primary".to_owned(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://quotes.example.test/v1/quote".to_owned(),
        query: "symbol=AAPL".to_owned(),
        observation_time: Some(obs_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(300),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(MarketQuote {
            symbol: "AAPL".to_owned(),
            currency: "USD".to_owned(),
            price: 200.00,
            previous_close: Some(196.00),
            day_open: Some(197.50),
            day_high: Some(201.00),
            day_low: Some(196.50),
            volume: Some(42_000_000),
            exchange: Some("NASDAQ".to_owned()),
            market_state: Some("REGULAR".to_owned()),
            observation_time: obs_time,
        }),
    });
    batch.ohlcv.push(EvidenceEnvelope {
        evidence_id: "ev_ohlcv_aapl_1y".to_owned(),
        provider_id: "quotes_primary".to_owned(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: "Quotes Primary OHLCV".to_owned(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://quotes.example.test/v1/ohlcv".to_owned(),
        query: "range=1y&symbol=AAPL".to_owned(),
        observation_time: Some(obs_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(300),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(OhlcvSeries {
            symbol: "AAPL".to_owned(),
            currency: "USD".to_owned(),
            interval: "1d".to_owned(),
            range: "1y".to_owned(),
            split_adjusted: true,
            observation_time: obs_time,
            bars: vec![
                OhlcvBar {
                    date: NaiveDate::from_ymd_opt(2026, 1, 2).unwrap(),
                    open: 180.0,
                    high: 182.0,
                    low: 179.0,
                    close: 180.0,
                    adjusted_close: 180.0,
                    volume: 30_000_000,
                },
                OhlcvBar {
                    date: NaiveDate::from_ymd_opt(2026, 12, 22).unwrap(),
                    open: 197.5,
                    high: 201.0,
                    low: 196.5,
                    close: 200.0,
                    adjusted_close: 200.0,
                    volume: 42_000_000,
                },
            ],
        }),
    });
    batch.macro_series.push(EvidenceEnvelope {
        evidence_id: "ev_fred_dgs10".to_owned(),
        provider_id: "fred_macro".to_owned(),
        provider_kind: LiveProviderKind::MacroFred,
        source_name: "FRED DGS10".to_owned(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://fred.example.test/series/observations".to_owned(),
        query: "series_id=DGS10".to_owned(),
        observation_time: Some(obs_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(300),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(FredSeriesPayload {
            series_id: "DGS10".to_owned(),
            units: Some("Percent".to_owned()),
            frequency: Some("Daily".to_owned()),
            observation_time: obs_time,
            latest_value: 4.32,
            observations: vec![FredObservation {
                date: NaiveDate::from_ymd_opt(2026, 12, 22).unwrap(),
                value: 4.32,
                realtime_start: None,
                realtime_end: None,
            }],
            omitted_missing_observations: 0,
        }),
    });
    batch.sec_filings.push(EvidenceEnvelope {
        evidence_id: "ev_sec_aapl_10k".to_owned(),
        provider_id: "sec_edgar".to_owned(),
        provider_kind: LiveProviderKind::SecEdgar,
        source_name: "SEC EDGAR".to_owned(),
        source_kind: EvidenceSourceKind::Filing,
        locator: "https://sec.example.test/submissions/CIK0000320193.json".to_owned(),
        query: "cik=0000320193".to_owned(),
        observation_time: Some(obs_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(300),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(SecFilingsPayload {
            symbol: "AAPL".to_owned(),
            cik: "0000320193".to_owned(),
            observation_time: obs_time,
            filings: vec![SecFilingMetadata {
                accession_number: "0000320193-26-000106".to_owned(),
                form_type: SecFormType::Form10K,
                filing_date: NaiveDate::from_ymd_opt(2026, 11, 1).unwrap(),
                report_date: Some(NaiveDate::from_ymd_opt(2026, 9, 26).unwrap()),
                document_locator: Some("https://sec.example.test/aapl-10k.htm".to_owned()),
                sections: Vec::new(),
            }],
        }),
    });
    batch.consensus_estimates.push(EvidenceEnvelope {
        evidence_id: "ev_consensus_aapl_a".to_owned(),
        provider_id: "sec_consensus_a".to_owned(),
        provider_kind: LiveProviderKind::SecEdgar,
        source_name: "Consensus A".to_owned(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://consensus-a.example.test/v1/eps".to_owned(),
        query: "symbol=AAPL".to_owned(),
        observation_time: Some(obs_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(300),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(ConsensusEstimate {
            symbol: "AAPL".to_owned(),
            fiscal_period: "Q4 FY2026".to_owned(),
            currency: "USD".to_owned(),
            eps_estimate: 2.15,
            revenue_estimate: Some(95_400_000_000.0),
            analyst_count: Some(38),
            estimate_as_of: obs_time,
        }),
    });
    batch.consensus_estimates.push(EvidenceEnvelope {
        evidence_id: "ev_consensus_aapl_b".to_owned(),
        provider_id: "sec_consensus_b".to_owned(),
        provider_kind: LiveProviderKind::SecEdgar,
        source_name: "Consensus B".to_owned(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://consensus-b.example.test/v1/eps".to_owned(),
        query: "symbol=AAPL".to_owned(),
        observation_time: Some(obs_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(300),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(ConsensusEstimate {
            symbol: "AAPL".to_owned(),
            fiscal_period: "Q4 FY2026".to_owned(),
            currency: "USD".to_owned(),
            eps_estimate: 2.18,
            revenue_estimate: Some(95_400_000_000.0),
            analyst_count: Some(36),
            estimate_as_of: obs_time,
        }),
    });
    batch
}

// ============================================================================
// Offline Loopback Local Anvil Replay Server (127.0.0.1 only)
// ============================================================================

struct LoopbackAnvilServer {
    endpoint_url: String,
    call_count: Arc<AtomicU64>,
    active_mode: Arc<AtomicBool>,
    portfolio_ev_id: Arc<Mutex<String>>,
    _task: tokio::task::JoinHandle<()>,
}

impl LoopbackAnvilServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback 127.0.0.1");
        let port = listener.local_addr().expect("addr").port();
        let endpoint_url = format!("http://127.0.0.1:{port}");
        let call_count = Arc::new(AtomicU64::new(0));
        let active_mode = Arc::new(AtomicBool::new(false));
        let portfolio_ev_id = Arc::new(Mutex::new("ev_portfolio_placeholder".to_owned()));

        let calls_ref = Arc::clone(&call_count);
        let active_ref = Arc::clone(&active_mode);
        let ev_ref = Arc::clone(&portfolio_ev_id);

        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let calls = Arc::clone(&calls_ref);
                let active = Arc::clone(&active_ref);
                let ev_holder = Arc::clone(&ev_ref);
                tokio::spawn(async move {
                    let Some(raw_body) = read_http_body(&mut stream).await else {
                        return;
                    };
                    let req_json: Value =
                        serde_json::from_slice(&raw_body).unwrap_or_else(|_| json!({}));
                    let user_content = req_json["messages"]
                        .as_array()
                        .and_then(|arr| arr.get(1))
                        .and_then(|m| m.get("content"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if user_content.is_empty() {
                        // Simple health probe connection.
                        let _ = stream
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                            .await;
                        return;
                    }
                    calls.fetch_add(1, Ordering::SeqCst);
                    let agent = detect_agent(user_content);
                    let pev = ev_holder.lock().unwrap().clone();
                    let is_active = active.load(Ordering::SeqCst);
                    let draft = grounded_draft(&agent, &pev, is_active);
                    let resp = json!({
                        "id": "chatcmpl_live_api_tdd",
                        "object": "chat.completion",
                        "model": TEST_MODEL_ID,
                        "choices": [{
                            "index": 0,
                            "finish_reason": "stop",
                            "message": {
                                "role": "assistant",
                                "content": serde_json::to_string(&draft).unwrap()
                            }
                        }],
                        "usage": {
                            "prompt_tokens": 110,
                            "completion_tokens": 60,
                            "total_tokens": 170
                        }
                    });
                    let bytes = serde_json::to_vec(&resp).unwrap();
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(&bytes).await;
                });
            }
        });

        Self {
            endpoint_url,
            call_count,
            active_mode,
            portfolio_ev_id,
            _task: task,
        }
    }

    fn set_portfolio_evidence_id(&self, id: String) {
        *self.portfolio_ev_id.lock().unwrap() = id;
    }

    fn set_active_mandate(&self, active: bool) {
        self.active_mode.store(active, Ordering::SeqCst);
    }

    fn calls(&self) -> u64 {
        self.call_count.load(Ordering::SeqCst)
    }
}

async fn read_http_body(stream: &mut tokio::net::TcpStream) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]);
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, val) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                val.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    Some(buf[header_end..header_end + content_length].to_vec())
}

fn detect_agent(user_content: &str) -> String {
    for line in user_content.lines() {
        if let Some(rest) = line.strip_prefix("AGENT:") {
            if let Some(word) = rest.split_whitespace().next() {
                return word.to_owned();
            }
        }
    }
    "UNKNOWN".to_owned()
}

fn grounded_draft(agent: &str, portfolio_ev_id: &str, active_cap_22: bool) -> Value {
    match agent {
        "MARA" => json!({
            "summary": "10Y Treasury yield DGS10 sits at 4.32% while AAPL trades at $200.00.",
            "observations": [
                "FRED DGS10 latest yield is 4.32%.",
                "AAPL market quote is $200.00 versus previous close $196.00."
            ],
            "interpretations": [
                "TITLE: Rates & Dollar Backdrop",
                "STANCE: neutral",
                "Higher long-end rates keep duration sensitivity elevated."
            ],
            "citations": ["ev_fred_dgs10", "ev_quote_aapl_primary"]
        }),
        "VIGIL" if !active_cap_22 => json!({
            "summary": "AAPL at 22.0% breaches the 15% balanced cap by 7.0 pts, requiring a $7,000 trim.",
            "observations": [
                "Live book total value is $100,000.00 with AAPL at $22,000.00 (22.0%).",
                "Under Balanced 15% cap, AAPL exceeds limit by 7.0 pts (trim $7,000) and MSFT at 18.0% exceeds by 3.0 pts (trim $3,000)."
            ],
            "interpretations": [
                "TITLE: Single-Name Cap Breach Dissent",
                "STANCE: challenges",
                "DISSENT: true",
                "Concentration risk dominates heading into earnings."
            ],
            "citations": [portfolio_ev_id, "ev_quote_aapl_primary"]
        }),
        "VIGIL" => json!({
            "summary": "Under Active 22% cap, AAPL at 22.0% and MSFT at 18.0% are within single-name limits.",
            "observations": [
                "Live book total value is $100,000.00 with AAPL at 22.0% and MSFT at 18.0%.",
                "Active mandate raises single-name cap to 22%, clearing prior breaches."
            ],
            "interpretations": [
                "TITLE: Active Mandate Cap Clearance",
                "STANCE: supports",
                "DISSENT: false",
                "No forced trim is required under Active 22% cap."
            ],
            "citations": [portfolio_ev_id, "ev_quote_aapl_primary"]
        }),
        "QUILL" => json!({
            "summary": "AAPL 10-K is filed and consensus EPS spans $2.15 to $2.18 across two feeds.",
            "observations": [
                "SEC EDGAR 10-K filing recorded for CIK 0000320193.",
                "Consensus Q4 FY2026 EPS sits at $2.15 (38 analysts) vs $2.18 (36 analysts)."
            ],
            "interpretations": [
                "TITLE: Filings & EPS Consensus",
                "STANCE: supports",
                "Providers diverge by $0.03 on Q4 EPS."
            ],
            "citations": ["ev_sec_aapl_10k", "ev_consensus_aapl_a", "ev_consensus_aapl_b"]
        }),
        "LEDGER" => json!({
            "summary": "Conflict ledger flags a $0.03 EPS spread across consensus feeds.",
            "observations": [
                "Two consensus providers disagree on AAPL EPS ($2.15 vs $2.18, spread $0.03).",
                "All live quotes and macro observations are fresh."
            ],
            "interpretations": [
                "TITLE: Provenance & Conflict Audit",
                "STANCE: neutral",
                "EPS conflict is pinned to top ledger rows."
            ],
            "citations": ["ev_consensus_aapl_a", "ev_consensus_aapl_b", "ev_quote_aapl_primary"]
        }),
        "ATLAS" if !active_cap_22 => json!({
            "summary": "AAPL at $200.00 sits at 22.0% against the 15% cap ($7,000 trim) with a $0.03 EPS feed conflict.",
            "observations": [
                "VIGIL dissents on single-name concentration: AAPL 22.0% breaches the 15% cap by 7.0 pts ($7,000 trim).",
                "QUILL and LEDGER flag a $0.03 consensus EPS spread ($2.15 vs $2.18); MARA notes DGS10 at 4.32%."
            ],
            "interpretations": [
                "HEADLINE: Trim AAPL toward 15% cap into earnings",
                "VERDICT: Trim AAPL by $7,000",
                "VERDICT_CODE: trim_to_cap",
                "CONFIDENCE: Grounded · live",
                "DISSENT: VIGIL challenges holding 22.0% AAPL above the 15% cap."
            ],
            "citations": [
                portfolio_ev_id,
                "ev_quote_aapl_primary",
                "ev_fred_dgs10",
                "ev_sec_aapl_10k",
                "ev_consensus_aapl_a",
                "ev_consensus_aapl_b"
            ]
        }),
        _ => json!({
            "summary": "Under Active 22% cap, AAPL at 22.0% ($200.00) sits within limit while $0.03 EPS conflict remains flagged.",
            "observations": [
                "VIGIL confirms AAPL 22.0% and MSFT 18.0% are within the Active 22% single-name cap.",
                "LEDGER keeps the $0.03 EPS consensus spread ($2.15 vs $2.18) pinned while DGS10 holds at 4.32%."
            ],
            "interpretations": [
                "HEADLINE: Hold AAPL within Active 22% cap and watch EPS spread",
                "VERDICT: Hold within Active cap",
                "VERDICT_CODE: hold_in_cap",
                "CONFIDENCE: Grounded · live",
                "DISSENT: None under Active 22% cap."
            ],
            "citations": [
                portfolio_ev_id,
                "ev_quote_aapl_primary",
                "ev_fred_dgs10",
                "ev_sec_aapl_10k",
                "ev_consensus_aapl_a",
                "ev_consensus_aapl_b"
            ]
        }),
    }
}

// ============================================================================
// Tests
// ============================================================================

#[tokio::test]
async fn live_portfolio_import_emits_durable_sse_enforces_idempotency_and_conflicts() {
    let home = ScratchHome::new("portfolio-import");
    let config = home.config(Mode::Live);
    let live_deps = LiveDependencies::default();
    let portfolio = LivePortfolioService::from_config(&config, live_deps.clone())
        .with_clock(fixed_clock("2026-12-22T22:00:00Z"));
    let live_nw = LiveNightWireService::from_portfolio(portfolio.clone());

    let (auth, owner_secret) = test_auth(Mode::Live, owner_principal());
    let app = router_with_auth_and_live(
        config.clone(),
        live_deps,
        auth,
        portfolio.clone(),
        Some(live_nw),
    );
    let cookie = bootstrap_cookie(&app, &owner_secret).await;

    // 1. Before import: /latest returns 404 (never falls back to synthetic demo holdings).
    let (status, headers, problem) = send_json(
        &app,
        Method::GET,
        PORTFOLIO_IMPORTS_LATEST_PATH,
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_problem_headers(&headers);
    assert_eq!(problem["code"], "not_found");

    // 2. Import valid CSV book -> 201 Created with terminalq-finance valuation & zero bot grants.
    let csv_req = sample_csv_import_request("pimp-key:0001");
    let (status, headers, record) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(csv_req.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "import failed: {record}");
    assert_no_store_headers(&headers);
    assert_eq!(record["mode"], "live");
    assert_eq!(record["source_format"], "csv");
    assert_eq!(record["owner_principal_id"], LOCAL_OWNER_PRINCIPAL_ID);
    assert_eq!(record["revision"], 1);
    assert_eq!(record["holding_count"], 4);
    assert_eq!(record["cap_eligible_count"], 2);
    assert_eq!(record["watchlist_count"], 2);
    assert_eq!(record["total_market_value"], 100_000.0);
    assert_eq!(record["total_market_value_display"], "$100,000.00");
    assert_eq!(record["read_only"], true);
    assert_eq!(record["auto_granted_bot_count"], 0);
    assert_eq!(record["idempotency_replayed"], false);
    assert!(
        record["vault_ref"]
            .as_str()
            .unwrap()
            .starts_with("vlt_live_portfolio_")
    );
    assert_eq!(record["cap_status"]["status"], "over");
    assert_eq!(record["cap_status"]["symbol"], "AAPL");
    let first_import_id = record["import_id"].as_str().unwrap().to_owned();
    let binding_id = record["provider_binding_id"].as_str().unwrap().to_owned();

    // 3. Durable `portfolio.imported` SSE frame emitted on room_live_portfolio
    //    contains ONLY metadata (ID, digest, counts) — ZERO holdings or dollar values!
    let sse_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/rooms/{LIVE_PORTFOLIO_ROOM_ID}/events"))
                .header(HOST, TEST_HOST)
                .header(COOKIE, &cookie)
                .header("Last-Event-ID", "0")
                .body(Body::empty())
                .expect("sse request"),
        )
        .await
        .expect("sse response");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert_eq!(
        sse_resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    assert_no_store_headers(sse_resp.headers());
    let mut sse_body = sse_resp.into_body();
    let frame_bytes = sse_body
        .frame()
        .await
        .expect("first SSE frame")
        .expect("frame ok")
        .into_data()
        .expect("data chunk");
    let frame_text = String::from_utf8(frame_bytes.to_vec()).expect("utf8 frame");
    assert!(frame_text.starts_with("id: 1\nevent: portfolio.imported\ndata: "));
    assert!(frame_text.ends_with("\n\n"));
    let data_line = frame_text
        .lines()
        .find_map(|l| l.strip_prefix("data: "))
        .expect("data line");
    let envelope: Value = serde_json::from_str(data_line).expect("envelope JSON");
    assert_eq!(envelope["event_type"], "portfolio.imported");
    assert_eq!(envelope["entity_id"], first_import_id);
    assert_eq!(envelope["entity_revision"], 1);
    assert_eq!(envelope["payload"]["import_id"], first_import_id);
    assert_eq!(envelope["payload"]["revision"], 1);
    assert_eq!(envelope["payload"]["holding_count"], 4);
    assert_eq!(envelope["payload"]["cap_eligible_count"], 2);
    assert_eq!(envelope["payload"]["watchlist_count"], 2);
    assert_eq!(envelope["payload"]["read_only"], true);
    assert_eq!(envelope["payload"]["auto_granted_bot_count"], 0);
    // Privacy invariant: NEVER leak holdings, symbols, or dollar totals in SSE payload!
    assert!(envelope["payload"].get("holdings").is_none());
    assert!(envelope["payload"].get("total_market_value").is_none());
    assert!(!data_line.contains("AAPL"));
    assert!(!data_line.contains("100000"));

    // 4. Idempotent replay with identical key & payload -> 201 with idempotency_replayed: true.
    let (status, _, replayed) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(csv_req.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(replayed["import_id"], first_import_id);
    assert_eq!(replayed["revision"], 1);
    assert_eq!(replayed["idempotency_replayed"], true);

    // 5. Same key with DIFFERENT payload -> 409 PortfolioImportConflictProblem (conflicting_idempotency_key).
    let conflicting = sample_json_import_request("pimp-key:0001", None);
    let (status, headers, conflict) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(conflicting.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_problem_headers(&headers);
    assert_eq!(
        conflict["type"],
        PROBLEM_SAFE_TYPE_PORTFOLIO_IMPORT_CONFLICT
    );
    assert_eq!(
        conflict["detail"],
        PROBLEM_SAFE_DETAIL_PORTFOLIO_IMPORT_CONFLICT
    );
    assert_eq!(conflict["code"], "conflicting_idempotency_key");
    assert!(conflict.get("errors").is_none());

    // 5b. Same key with identical holdings but DIFFERENT expected_revision -> 409 conflicting_idempotency_key (F-07).
    let mut rev_conflict_req = csv_req.clone();
    rev_conflict_req["expected_revision"] = json!(0);
    let (status, headers, rev_conflict) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(rev_conflict_req.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_problem_headers(&headers);
    assert_eq!(rev_conflict["code"], "conflicting_idempotency_key");

    // 6. Stale expected_revision -> 409 PortfolioImportConflictProblem (stale_revision).
    let stale_req = sample_json_import_request("pimp-key:0002", Some(0));
    let (status, headers, stale_conflict) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(stale_req.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_problem_headers(&headers);
    assert_eq!(stale_conflict["code"], "stale_revision");

    // 7. Matching expected_revision: 1 with JSON holdings -> 201, revision: 2!
    let json_req = sample_json_import_request("pimp-key:0003", Some(1));
    let (status, _, record2) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(json_req.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "json import failed: {record2}");
    assert_eq!(record2["revision"], 2);
    assert_eq!(record2["source_format"], "json");
    assert_eq!(record2["cap_eligible_count"], 1);
    assert_eq!(record2["cap_status"]["symbol"], "MSFT");

    // 8. GET /api/v1/portfolio/imports/latest returns revision 2, and binding filter works.
    let (status, headers, latest) = send_json(
        &app,
        Method::GET,
        PORTFOLIO_IMPORTS_LATEST_PATH,
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(latest["revision"], 2);
    assert_eq!(latest["import_id"], record2["import_id"]);

    let (status, _, filtered_latest) = send_json(
        &app,
        Method::GET,
        &format!("{PORTFOLIO_IMPORTS_LATEST_PATH}?provider_binding_id={binding_id}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(filtered_latest["import_id"], first_import_id);

    // 9. Revoked provider_binding_id -> 409 PortfolioImportConflictProblem (binding_revoked).
    portfolio
        .mark_binding_revoked_in_live_store(LOCAL_OWNER_PRINCIPAL_ID, &binding_id)
        .await
        .expect("mark revoked");
    let mut revoked_req = sample_json_import_request("pimp-key:0004", Some(2));
    revoked_req["provider_binding_id"] = json!(binding_id);
    let (status, headers, revoked_conflict) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(revoked_req.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_problem_headers(&headers);
    assert_eq!(revoked_conflict["code"], "binding_revoked");

    // 10a. Non-owner (member role) attempting to connect a new portfolio ServiceBinding
    //      must fail closed with 403 Forbidden (never fabricating a phantom binding_id, F-12).
    let (auth_member, secret_member) = test_auth(Mode::Live, second_principal());
    let app_member = router_with_auth_and_live(
        config.clone(),
        LiveDependencies::default(),
        auth_member,
        portfolio.clone(),
        None,
    );
    let cookie_member = bootstrap_cookie(&app_member, &secret_member).await;
    let member_req = sample_json_import_request("pimp-key:0001", None);
    let (status, headers, member_err) = send_json(
        &app_member,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie_member),
        Some(member_req.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_problem_headers(&headers);
    assert_eq!(member_err["code"], "forbidden");

    // 10b. Principal-scoped idempotency: second owner principal can use the SAME key
    //      "pimp-key:0001" without conflicting with owner's import, and owner's /latest
    //      remains untouched.
    let (auth2, secret2) = test_auth(Mode::Live, second_owner_principal());
    let app2 =
        router_with_auth_and_live(config, LiveDependencies::default(), auth2, portfolio, None);
    let cookie2 = bootstrap_cookie(&app2, &secret2).await;
    let second_req = sample_json_import_request("pimp-key:0001", None);
    let (status, _, second_rec) = send_json(
        &app2,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie2),
        Some(second_req.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(second_rec["owner_principal_id"], SECOND_OWNER_ID);
    assert_eq!(second_rec["revision"], 1);
}

#[tokio::test]
async fn live_routes_enforce_auth_host_origin_spoof_headers_and_strict_400_validation() {
    let home = ScratchHome::new("security-validation");
    let config = home.config(Mode::Live);
    let live_deps = LiveDependencies::default();
    let portfolio = LivePortfolioService::from_config(&config, live_deps.clone())
        .with_clock(fixed_clock("2026-12-22T22:00:00Z"));
    let live_nw = LiveNightWireService::from_portfolio(portfolio.clone());
    let (auth, secret) = test_auth(Mode::Live, owner_principal());
    let app = router_with_auth_and_live(config, live_deps, auth, portfolio, Some(live_nw));
    let cookie = bootstrap_cookie(&app, &secret).await;

    // 1. Missing cookie -> 401 UnauthorizedProblem.
    let (status, headers, body) =
        send_json(&app, Method::GET, LIVE_PROVIDERS_STATUS_PATH, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_problem_headers(&headers);
    assert_eq!(body["code"], "unauthorized");

    // 2. Spoofed identity header (X-User-Id / X-Principal-Id / X-Acting-As) -> 403 Forbidden.
    for spoof_header in [
        "x-user-id",
        "x-principal-id",
        "x-acting-as",
        "x-forwarded-user",
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(LIVE_PROVIDERS_STATUS_PATH)
                    .header(HOST, TEST_HOST)
                    .header(COOKIE, &cookie)
                    .header(spoof_header, "prn_attacker_human")
                    .body(Body::empty())
                    .expect("spoof request"),
            )
            .await
            .expect("spoof response");
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "spoof header {spoof_header} must fail closed with 403"
        );
        assert_problem_headers(resp.headers());
    }

    // 3. Non-loopback Host -> 403 forbidden_host.
    let host_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(LIVE_PROVIDERS_STATUS_PATH)
                .header(HOST, "evil.example.test:7313")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .expect("bad host"),
        )
        .await
        .expect("resp");
    assert_eq!(host_resp.status(), StatusCode::FORBIDDEN);
    assert_problem_headers(host_resp.headers());

    // 4. Cross-origin Origin on POST -> 403 forbidden_origin.
    let origin_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(PORTFOLIO_IMPORTS_PATH)
                .header(HOST, TEST_HOST)
                .header(ORIGIN, "http://evil.example.test:7313")
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, &cookie)
                .body(Body::from("{}"))
                .expect("bad origin"),
        )
        .await
        .expect("resp");
    assert_eq!(origin_resp.status(), StatusCode::FORBIDDEN);
    assert_problem_headers(origin_resp.headers());

    // 5. Duplicate JSON keys -> HTTP 400 (NEVER 422!) with code = duplicate_key.
    let dup_json = r#"{"source_format":"json","source_format":"csv","account_label":"Dup","as_of":"2026-12-22","currency":"USD","holdings":[]}"#;
    let (status, headers, body) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(dup_json.to_owned()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_problem_headers(&headers);
    assert_eq!(body["errors"][0]["code"], "duplicate_key");

    // 6. Future as_of date, mixed currencies, bad target mix sum, malformed CSV -> ALL 400 (never 422).
    let invalid_cases = vec![
        // Future as_of
        json!({
            "source_format": "json",
            "account_label": "Future Book",
            "as_of": "2027-01-15",
            "currency": "USD",
            "holdings": [{
                "symbol": "AAPL", "name": "Apple", "asset_class": "single_name_equity",
                "quantity": 10.0, "market_value": 2000.0, "currency": "USD"
            }]
        }),
        // Unsupported ISO 4217 currency in mixed-currency import -> 400 (PRD-09 D004)
        json!({
            "source_format": "json",
            "account_label": "Unsupported Currency",
            "as_of": "2026-12-22",
            "currency": "USD",
            "holdings": [
                {"symbol": "AAPL", "name": "Apple", "asset_class": "single_name_equity", "quantity": 10.0, "market_value": 2000.0, "currency": "USD"},
                {"symbol": "VALE", "name": "Vale SA", "asset_class": "single_name_equity", "quantity": 5.0, "market_value": 1000.0, "currency": "BRL"}
            ]
        }),
        // Target mix sum != 100.0 +/- 0.1
        json!({
            "source_format": "json",
            "account_label": "Bad Targets",
            "as_of": "2026-12-22",
            "currency": "USD",
            "holdings": [{"symbol": "AAPL", "name": "Apple", "asset_class": "single_name_equity", "quantity": 10.0, "market_value": 2000.0, "currency": "USD"}],
            "target_mix": {"equity_pct": 80.0, "fixed_income_pct": 10.0, "cash_pct": 5.0}
        }),
        // Malformed CSV (unclosed quote)
        json!({
            "source_format": "csv",
            "account_label": "Broken CSV",
            "as_of": "2026-12-22",
            "currency": "USD",
            "holdings_csv": "symbol,asset_class,market_value\n\"AAPL,single_name_equity,1000\n"
        }),
        // Both holdings and holdings_csv
        json!({
            "source_format": "json",
            "account_label": "Both Formats",
            "as_of": "2026-12-22",
            "currency": "USD",
            "holdings": [{"symbol": "AAPL", "name": "Apple", "asset_class": "single_name_equity", "quantity": 10.0, "market_value": 2000.0, "currency": "USD"}],
            "holdings_csv": "symbol,asset_class,market_value\nAAPL,single_name_equity,2000\n"
        }),
    ];

    for (idx, payload) in invalid_cases.into_iter().enumerate() {
        let (status, headers, problem) = send_json(
            &app,
            Method::POST,
            PORTFOLIO_IMPORTS_PATH,
            Some(&cookie),
            Some(payload.to_string()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "invalid case #{idx} must return 400 (never 422): {problem}"
        );
        assert_problem_headers(&headers);
        assert_eq!(problem["code"], "validation_error");
        assert!(problem["errors"].as_array().is_some_and(|e| !e.is_empty()));
    }

    // 6b. Supported mixed currency (EUR) without live FX opt-in fails closed with HTTP 503
    //     (never substituting a 1.0 multiplier, PRD-09 D004).
    let mixed_eur_payload = json!({
        "source_format": "json",
        "account_label": "Mixed EUR Without Live FX",
        "as_of": "2026-12-22",
        "currency": "USD",
        "holdings": [
            {"symbol": "AAPL", "name": "Apple", "asset_class": "single_name_equity", "quantity": 10.0, "market_value": 2000.0, "currency": "USD"},
            {"symbol": "SAP", "name": "SAP", "asset_class": "single_name_equity", "quantity": 5.0, "market_value": 1000.0, "currency": "EUR"}
        ]
    });
    let (status, headers, problem) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(mixed_eur_payload.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_problem_headers(&headers);
    assert_eq!(problem["code"], "store_unavailable");

    // 7. Invalid query params on provider status -> 400 ValidationProblem.
    let (status, headers, problem) = send_json(
        &app,
        Method::GET,
        &format!("{LIVE_PROVIDERS_STATUS_PATH}?provider_kind=invalid_kind"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_problem_headers(&headers);
    assert_eq!(problem["errors"][0]["field"], "provider_kind");
}

#[tokio::test]
async fn live_unconfigured_states_report_explicit_health_and_503_without_synthetic_fallback() {
    let home = ScratchHome::new("live-unconfigured");
    let config = home.config(Mode::Live);
    let live_deps = LiveDependencies::default();
    let (auth, secret) = test_auth(Mode::Live, owner_principal());
    let app = router_with_auth(config, live_deps, auth);
    let cookie = bootstrap_cookie(&app, &secret).await;

    // 1. Health in live mode exposes `live_providers` with explicit `unconfigured` entries.
    let (status, headers, health) =
        send_json(&app, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(health["mode"], "live");
    assert_eq!(health["status"], "unconfigured");
    let providers = health["live_providers"]
        .as_array()
        .expect("Health.live_providers present in live mode");
    assert_eq!(providers.len(), 5);
    assert!(providers.iter().all(|p| p["status"] == "unconfigured"));
    assert!(providers.iter().all(|p| p["read_only"] == true));

    // 2. GET /api/v1/live/providers/status reports overall_status: unconfigured, zero synthetic fallback.
    let (status, headers, prov_status) = send_json(
        &app,
        Method::GET,
        LIVE_PROVIDERS_STATUS_PATH,
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(prov_status["mode"], "live");
    assert_eq!(prov_status["synthetic_fallback_allowed"], false);
    assert_eq!(prov_status["paid_api_disabled"], true);
    assert_eq!(prov_status["portfolio_configured"], false);
    assert_eq!(prov_status["overall_status"], "unconfigured");
    assert_eq!(prov_status["providers"].as_array().unwrap().len(), 5);

    // Query filters narrow results cleanly.
    let (status, _, filtered) = send_json(
        &app,
        Method::GET,
        &format!("{LIVE_PROVIDERS_STATUS_PATH}?provider_kind=local_portfolio&status=unconfigured"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(filtered["providers"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["providers"][0]["provider_id"], "local_portfolio");

    // 3. Live Night Wire submission and mandate PATCH fail closed with 503 when unconfigured.
    let (sub_status, sub_headers, sub_problem) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/submissions"),
        Some(&cookie),
        Some(
            json!({
                "prompt": "Analyze my live book concentration risk.",
                "idempotency_key": "live-unconf:0001"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(sub_status, StatusCode::SERVICE_UNAVAILABLE);
    assert_problem_headers(&sub_headers);
    assert_eq!(sub_problem["code"], "store_unavailable");

    let (mandate_status, mandate_headers, mandate_problem) = send_json(
        &app,
        Method::PATCH,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/mandate"),
        Some(&cookie),
        Some(json!({ "risk_band": "conservative" }).to_string()),
    )
    .await;
    assert_eq!(mandate_status, StatusCode::SERVICE_UNAVAILABLE);
    assert_problem_headers(&mandate_headers);
    assert_eq!(mandate_problem["code"], "store_unavailable");
}

#[tokio::test]
async fn live_night_wire_end_to_end_submission_mandate_rebrief_privacy_and_revocation() {
    let home = ScratchHome::new("live-night-wire-e2e");
    let config = home.config(Mode::Live);
    let now_str = "2026-12-22T22:00:00Z";
    let now = utc(now_str);

    // Start offline loopback local Anvil replay server (127.0.0.1:0).
    let anvil = LoopbackAnvilServer::start().await;
    let live_deps = LiveDependencies {
        opt_in: true,
        endpoint: Some(anvil.endpoint_url.clone()),
    };

    let runtime_bus = RuntimeRevocationBus::new();
    let portfolio = LivePortfolioService::from_config(&config, live_deps.clone())
        .with_revocation_bus(Arc::clone(&runtime_bus))
        .with_clock(fixed_clock(now_str));

    let barrier = Arc::new(DisclosureBarrier::new(
        Arc::clone(&runtime_bus),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let orch_cfg = LiveOrchestratorConfig::loopback(&anvil.endpoint_url, TEST_MODEL_ID);
    let orchestrator =
        Arc::new(LiveNightWireOrchestrator::new(orch_cfg, barrier).expect("live orchestrator"));

    let obs_source = Arc::new(StaticLiveObservationSource::new(sample_live_observations(
        now,
    )));
    let live_nw = LiveNightWireService::with_components(
        portfolio.clone(),
        Some(orchestrator),
        obs_source,
        LiveNightWireOptions::default(),
    );
    live_nw
        .register_room(
            LIVE_ROOM_ID,
            "Live Night Wire Desk",
            LOCAL_OWNER_PRINCIPAL_ID,
        )
        .await;
    // Also authorize a second non-owner human member in LIVE_ROOM_ID to test OwnerOnly isolation.
    portfolio.authorize_room_member(LIVE_ROOM_ID, SECOND_OWNER_ID);

    let (auth, owner_secret) = test_auth(Mode::Live, owner_principal());
    let app = router_with_auth_and_live(
        config.clone(),
        live_deps.clone(),
        auth,
        portfolio.clone(),
        Some(live_nw.clone()),
    );
    let cookie = bootstrap_cookie(&app, &owner_secret).await;

    // 0. Non-owner hitting GET /snapshot FIRST on a fresh live room MUST NOT hijack ownership (F-02).
    let (auth_member, member_secret) = test_auth(Mode::Live, second_principal());
    let app_member = router_with_auth_and_live(
        config.clone(),
        live_deps.clone(),
        auth_member,
        portfolio.clone(),
        Some(live_nw.clone()),
    );
    let member_cookie = bootstrap_cookie(&app_member, &member_secret).await;
    let (status, _, pre_snap) = send_json(
        &app_member,
        Method::GET,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/snapshot"),
        Some(&member_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        pre_snap["room"]["owner_principal_id"], LOCAL_OWNER_PRINCIPAL_ID,
        "non-owner first caller must never hijack live room ownership"
    );

    // 1. Before importing portfolio: submission fails closed with 503 even though local Anvil is up.
    let (status, _, problem) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/submissions"),
        Some(&cookie),
        Some(
            json!({
                "prompt": "Review AAPL concentration before earnings.",
                "idempotency_key": "live-sub:no-book"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(problem["code"], "store_unavailable");
    assert_eq!(
        anvil.calls(),
        0,
        "must never call Anvil without a live book"
    );

    // 2. Import live CSV portfolio ($100,000 book, distinct from synthetic $121,890.05).
    let (status, _, imported) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(sample_csv_import_request("live-e2e-import:0001").to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let content_sha256 = imported["content_sha256"].as_str().unwrap();
    let binding_id = imported["provider_binding_id"].as_str().unwrap().to_owned();
    let expected_portfolio_ev_id = format!("ev_portfolio_{}", &content_sha256[..12]);
    anvil.set_portfolio_evidence_id(expected_portfolio_ev_id);

    // 3. Health + provider status now report local_portfolio and local_anvil as healthy!
    let (status, _, health) = send_json(&app, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["status"], "ok");
    let lp = health["live_providers"].as_array().unwrap();
    assert_eq!(
        lp.iter()
            .find(|p| p["provider_id"] == "local_portfolio")
            .unwrap()["status"],
        "healthy"
    );
    assert_eq!(
        lp.iter()
            .find(|p| p["provider_id"] == "local_anvil")
            .unwrap()["status"],
        "healthy"
    );

    // 4. Run live Night Wire submission over identical `/api/v1/rooms/{room_id}/submissions`.
    let sub_body = json!({
        "prompt": "Review AAPL concentration risk heading into Q4 earnings.",
        "idempotency_key": "live-sub:0001",
        "expected_revision": 0
    });
    let (status, headers, sub_res) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/submissions"),
        Some(&cookie),
        Some(sub_body.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "live submission failed: {sub_res}");
    assert_no_store_headers(&headers);
    assert_eq!(sub_res["status"], "filed");
    assert_eq!(sub_res["room_id"], LIVE_ROOM_ID);
    assert_eq!(sub_res["revision"], 1);
    assert_eq!(sub_res["dispatches"].as_array().unwrap().len(), 4);
    assert!(sub_res["lede"].as_str().unwrap().contains("$7,000"));
    assert_eq!(anvil.calls(), 5, "4 specialists + 1 ATLAS Chief");

    // 5. Idempotent replay returns exact SubmissionResult with ZERO additional LLM calls.
    let (status, _, replayed_sub) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/submissions"),
        Some(&cookie),
        Some(sub_body.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replayed_sub, sub_res);
    assert_eq!(anvil.calls(), 5, "idempotent replay must not invoke Anvil");

    // 6. Conflicting idempotency key -> 409 SubmissionConflictProblem.
    let (status, headers, conflict_sub) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/submissions"),
        Some(&cookie),
        Some(
            json!({
                "prompt": "Different prompt under same key",
                "idempotency_key": "live-sub:0001"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_problem_headers(&headers);
    assert_eq!(conflict_sub["code"], "conflicting_idempotency_key");

    // 6b. Same key + same prompt but DIFFERENT expected_revision -> 409 conflicting_idempotency_key (F-07).
    let (status, headers, rev_conflict_sub) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/submissions"),
        Some(&cookie),
        Some(
            json!({
                "prompt": "Review AAPL concentration risk heading into Q4 earnings.",
                "idempotency_key": "live-sub:0001",
                "expected_revision": 1
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_problem_headers(&headers);
    assert_eq!(rev_conflict_sub["code"], "conflicting_idempotency_key");

    // 7. Owner snapshot reflects live book ($100,000, NEVER synthetic $121,890.05) + conflict-first ledger.
    let (status, _, owner_snap) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/snapshot"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(owner_snap["mode"], "live");
    assert_eq!(owner_snap["synthetic"], false);
    // Dynamic participant roster & counts include both human members + 5 bots (F-11).
    assert_eq!(owner_snap["counts"]["human_participants"], 2);
    assert_eq!(owner_snap["counts"]["bot_participants"], 5);
    assert_eq!(owner_snap["counts"]["participants"], 7);
    assert!(
        owner_snap["participants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["principal_id"] == SECOND_OWNER_ID)
    );
    let artifacts = owner_snap["artifacts"].as_array().unwrap();
    let mandate = artifacts
        .iter()
        .find(|a| a["kind"] == "mandate" && a["status"] == "current")
        .expect("owner sees live mandate artifact");
    // Cash is 20.0% actual vs 1.0% target -> must report "Overweight", not hardcoded "On target" (F-10).
    let cash_target = mandate["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["label"] == "Cash")
        .expect("cash target");
    assert_eq!(cash_target["status_label"], "Overweight");

    let book = artifacts
        .iter()
        .find(|a| a["kind"] == "book" && a["status"] == "current")
        .expect("owner sees live book artifact");
    assert_eq!(book["totals"]["market_value"], 100_000.0);
    assert_ne!(book["totals"]["market_value"], 121_890.05);
    let ledger = artifacts
        .iter()
        .find(|a| a["kind"] == "ledger" && a["status"] == "current")
        .expect("live conflict-first ledger");
    assert_eq!(ledger["conflict_count"], 1);
    assert_eq!(ledger["entries"].as_array().unwrap().len(), 0);
    assert!(
        ledger["provenance_entries"]
            .as_array()
            .unwrap()
            .iter()
            .take(3)
            .any(|row| row["status"] == "flag"),
        "EPS conflict must be pinned in top 3 provenance rows"
    );

    // 8. OwnerOnly disclosure barrier: non-owner room member MUST NOT see private book,
    //    private briefing, private verdict, private mandate, private VIGIL/ATLAS outputs,
    //    or private local_portfolio evidence (F-01).
    let (status, _, member_snap) = send_json(
        &app_member,
        Method::GET,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/snapshot"),
        Some(&member_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let member_artifacts = member_snap["artifacts"].as_array().unwrap();
    for forbidden_kind in ["book", "briefing", "verdict", "mandate"] {
        assert!(
            !member_artifacts.iter().any(|a| a["kind"] == forbidden_kind),
            "non-owner must not see OwnerOnly private `{forbidden_kind}` artifact"
        );
    }
    assert!(
        !member_snap["contributions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| matches!(
                c["author"]["principal_id"].as_str(),
                Some("prn_vigil_bot" | "prn_atlas_bot")
            )),
        "unapproved private VIGIL/ATLAS portfolio outputs must remain OwnerOnly"
    );
    assert!(
        !member_snap["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["source_kind"] == "portfolio"),
        "non-owner must not see owner's local_portfolio evidence item"
    );
    assert_eq!(member_snap["counts"]["dissent_items"], 0);
    let member_snap_text = member_snap.to_string();
    assert!(!member_snap_text.contains("$7,000"));
    assert!(!member_snap_text.contains("$100,000"));

    // 9. No-op PATCH /mandate (already balanced/10y/usdm) -> changed: false, zero LLM calls.
    let (status, _, noop_res) = send_json(
        &app,
        Method::PATCH,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/mandate"),
        Some(&cookie),
        Some(
            json!({
                "risk_band": "balanced",
                "expected_revision": 1,
                "idempotency_key": "live-mandate:noop"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(noop_res["changed"], false);
    assert_eq!(noop_res["rebrief_status"], "unchanged");
    assert_eq!(anvil.calls(), 5, "no-op mandate must not invoke Anvil");

    // 10. Effective PATCH /mandate (risk_band -> active) -> versioned re-briefing preserving v1!
    anvil.set_active_mandate(true);
    let (status, headers, mandate_res) = send_json(
        &app,
        Method::PATCH,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/mandate"),
        Some(&cookie),
        Some(
            json!({
                "risk_band": "active",
                "expected_revision": 1,
                "idempotency_key": "live-mandate:active"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "live mandate PATCH failed: {mandate_res}"
    );
    assert_no_store_headers(&headers);
    assert_eq!(mandate_res["changed"], true);
    assert_eq!(mandate_res["rebrief_status"], "completed");
    assert_eq!(mandate_res["mandate"]["risk_band"], "active");
    assert_eq!(mandate_res["superseded_artifact_id"], "mandate_live_0001");
    assert_eq!(mandate_res["briefing_artifact_id"], "brief_live_0002");
    assert_eq!(anvil.calls(), 10, "rebrief convened 5 grounded agents");
    assert_eq!(live_nw.briefing_history_len(LIVE_ROOM_ID).await, 1);

    // Verify both briefing versions exist in snapshot (v1 superseded, v2 current superseding v1).
    let (status, _, post_rebrief_snap) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/snapshot"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let briefings: Vec<&Value> = post_rebrief_snap["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["kind"] == "briefing")
        .collect();
    assert_eq!(briefings.len(), 2);
    assert_eq!(briefings[0]["artifact_id"], "brief_live_0001");
    assert_eq!(briefings[0]["status"], "superseded");
    assert_eq!(briefings[1]["artifact_id"], "brief_live_0002");
    assert_eq!(briefings[1]["status"], "current");
    assert_eq!(briefings[1]["version"], 2);
    assert_eq!(briefings[1]["supersedes"], "brief_live_0001");

    // 10b. Restart persistence (F-05): recreating LivePortfolioService + LiveNightWireService
    //      against the same live_root preserves snapshot revision, briefings, idempotency,
    //      and monotonic event IDs without UNIQUE collisions!
    let restarted_bus = RuntimeRevocationBus::new();
    let restarted_portfolio = LivePortfolioService::from_config(&config, live_deps.clone())
        .with_revocation_bus(Arc::clone(&restarted_bus))
        .with_clock(fixed_clock(now_str));
    let restarted_barrier = Arc::new(DisclosureBarrier::new(
        Arc::clone(&restarted_bus),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let restarted_orch = Arc::new(
        LiveNightWireOrchestrator::new(
            LiveOrchestratorConfig::loopback(&anvil.endpoint_url, TEST_MODEL_ID),
            restarted_barrier,
        )
        .expect("restarted orchestrator"),
    );
    let restarted_nw = LiveNightWireService::with_components(
        restarted_portfolio.clone(),
        Some(restarted_orch),
        Arc::new(StaticLiveObservationSource::new(sample_live_observations(
            now,
        ))),
        LiveNightWireOptions::default(),
    );
    let (auth_restarted, secret_restarted) = test_auth(Mode::Live, owner_principal());
    let app_restarted = router_with_auth_and_live(
        config,
        live_deps,
        auth_restarted,
        restarted_portfolio,
        Some(restarted_nw.clone()),
    );
    let cookie_restarted = bootstrap_cookie(&app_restarted, &secret_restarted).await;

    let (status, _, restarted_snap) = send_json(
        &app_restarted,
        Method::GET,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/snapshot"),
        Some(&cookie_restarted),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(restarted_snap["revision"], 2);
    assert!(
        restarted_snap["watermark"]["event_seq"].as_i64().unwrap() > 0,
        "watermark must reflect committed durable events after restart"
    );

    // Pre-restart idempotency key replays cleanly after restart with ZERO Anvil calls.
    let (status, _, replayed_after_restart) = send_json(
        &app_restarted,
        Method::POST,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/submissions"),
        Some(&cookie_restarted),
        Some(sub_body.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        replayed_after_restart["submission_id"],
        sub_res["submission_id"]
    );
    assert_eq!(anvil.calls(), 10);

    // New post-restart submission advances cleanly to revision 3 with zero event_id collisions.
    let (status, _, post_restart_sub) = send_json(
        &app_restarted,
        Method::POST,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/submissions"),
        Some(&cookie_restarted),
        Some(
            json!({
                "prompt": "Post-restart follow-up under Active 22% cap.",
                "idempotency_key": "live-sub:post-restart",
                "expected_revision": 2
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "post-restart submission failed: {post_restart_sub}"
    );
    assert_eq!(post_restart_sub["revision"], 3);
    assert_eq!(anvil.calls(), 15);

    // 10b. Multi-room durable SSE isolation (F-16): a second registered live room sharing the
    //      same sidecar SQLite database submits and updates its mandate cleanly without colliding
    //      on live_durable_events.event_id UNIQUE constraints.
    const SECOND_LIVE_ROOM_ID: &str = "room_live_desk_two";
    restarted_nw
        .register_room(
            SECOND_LIVE_ROOM_ID,
            "Live Desk Two",
            LOCAL_OWNER_PRINCIPAL_ID,
        )
        .await;
    // Newly registered room starts on the default Balanced (15% cap) mandate before switching to Active.
    anvil.set_active_mandate(false);
    let (status, _, room2_sub) = send_json(
        &app_restarted,
        Method::POST,
        &format!("/api/v1/rooms/{SECOND_LIVE_ROOM_ID}/submissions"),
        Some(&cookie_restarted),
        Some(
            json!({
                "prompt": "Second live room initial Night Wire convening.",
                "idempotency_key": "live-sub:room2-0001"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "second live room submission failed: {room2_sub}"
    );
    assert_eq!(room2_sub["room_id"], SECOND_LIVE_ROOM_ID);
    assert_eq!(room2_sub["revision"], 1);

    anvil.set_active_mandate(true);
    let (status, _, room2_mandate) = send_json(
        &app_restarted,
        Method::PATCH,
        &format!("/api/v1/rooms/{SECOND_LIVE_ROOM_ID}/mandate"),
        Some(&cookie_restarted),
        Some(
            json!({
                "risk_band": "active",
                "horizon": "10y",
                "coverage": "usdm",
                "expected_revision": 1,
                "idempotency_key": "live-mandate:room2-0001"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "second live room mandate update failed: {room2_mandate}"
    );
    assert_eq!(room2_mandate["room_revision"], 2);
    assert_eq!(room2_mandate["changed"], true);

    let (status, _, room2_snap) = send_json(
        &app_restarted,
        Method::GET,
        &format!("/api/v1/rooms/{SECOND_LIVE_ROOM_ID}/snapshot"),
        Some(&cookie_restarted),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(room2_snap["revision"], 2);
    assert!(room2_snap["watermark"]["event_seq"].as_i64().unwrap() >= 2);
    assert_eq!(anvil.calls(), 25);

    // 11. Mid-run RevocationBus barrier blocks subsequent live convening immediately with 403!
    let _ = runtime_bus.revoke_service_binding(&binding_id, now);
    let (status, headers, revoked_res) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/submissions"),
        Some(&cookie),
        Some(
            json!({
                "prompt": "Re-evaluate after binding revocation.",
                "idempotency_key": "live-sub:after-revoke"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_problem_headers(&headers);
    assert_eq!(revoked_res["code"], "forbidden");
    assert_eq!(
        anvil.calls(),
        25,
        "revoked binding must stop execution before calling Anvil"
    );
}

#[tokio::test]
async fn live_room_hydration_fails_closed_on_transient_sidecar_error_without_poisoning_cache() {
    let now_str = "2026-12-22T22:00:00Z";
    let now = utc(now_str);
    let home = ScratchHome::new("sidecar-transient-hydration");
    let config = home.config(Mode::Live);
    let anvil = LoopbackAnvilServer::start().await;
    let live_deps = LiveDependencies {
        opt_in: true,
        endpoint: Some(anvil.endpoint_url.clone()),
    };

    // Phase 1: Import book and commit revision 1 in LIVE_ROOM_ID, then drop the app/pools
    // so the SQLite sidecar files are closed cleanly.
    {
        let runtime_bus = RuntimeRevocationBus::new();
        let portfolio = LivePortfolioService::from_config(&config, live_deps.clone())
            .with_revocation_bus(Arc::clone(&runtime_bus))
            .with_clock(fixed_clock(now_str));
        let barrier = Arc::new(DisclosureBarrier::new(
            Arc::clone(&runtime_bus),
            Arc::new(DenyAllDisclosureVerifier),
        ));
        let orch_cfg = LiveOrchestratorConfig::loopback(&anvil.endpoint_url, TEST_MODEL_ID);
        let orchestrator =
            Arc::new(LiveNightWireOrchestrator::new(orch_cfg, barrier).expect("live orchestrator"));
        let live_nw = LiveNightWireService::with_components(
            portfolio.clone(),
            Some(orchestrator),
            Arc::new(StaticLiveObservationSource::new(sample_live_observations(
                now,
            ))),
            LiveNightWireOptions::default(),
        );
        let (auth, secret) = test_auth(Mode::Live, owner_principal());
        let app = router_with_auth_and_live(
            config.clone(),
            live_deps.clone(),
            auth,
            portfolio,
            Some(live_nw),
        );
        let cookie = bootstrap_cookie(&app, &secret).await;

        let (status, _, imported) = send_json(
            &app,
            Method::POST,
            PORTFOLIO_IMPORTS_PATH,
            Some(&cookie),
            Some(sample_csv_import_request("transient-pimp:0001").to_string()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let content_sha256 = imported["content_sha256"].as_str().unwrap();
        anvil.set_portfolio_evidence_id(format!("ev_portfolio_{}", &content_sha256[..12]));

        let (status, _, sub_res) = send_json(
            &app,
            Method::POST,
            &format!("/api/v1/rooms/{LIVE_ROOM_ID}/submissions"),
            Some(&cookie),
            Some(
                json!({
                    "prompt": "Commit revision 1 before transient sidecar outage.",
                    "idempotency_key": "transient-sub:0001"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "phase 1 submission failed: {sub_res}"
        );
        assert_eq!(sub_res["revision"], 1);
    }

    // Phase 2: Construct a fresh restarted app and temporarily obstruct the sidecar DB path
    // with a directory so sidecar_pool() fails on first room hydration (F-17).
    let sidecar_path = config
        .live_root
        .join("data")
        .join("live_intelligence.sqlite3");
    let backup_path = config
        .live_root
        .join("data")
        .join("live_intelligence.sqlite3.bak");
    std::fs::rename(&sidecar_path, &backup_path).expect("move sidecar db aside");
    std::fs::create_dir(&sidecar_path).expect("obstruct sidecar db path with directory");

    let portfolio2 = LivePortfolioService::from_config(&config, live_deps.clone())
        .with_clock(fixed_clock("2026-12-22T22:00:00Z"));
    let live_nw2 = LiveNightWireService::from_portfolio(portfolio2.clone());
    let (auth2, secret2) = test_auth(Mode::Live, owner_principal());
    let app2 = router_with_auth_and_live(config, live_deps, auth2, portfolio2, Some(live_nw2));
    let cookie2 = bootstrap_cookie(&app2, &secret2).await;

    let (status, headers, err_body) = send_json(
        &app2,
        Method::GET,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/snapshot"),
        Some(&cookie2),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_problem_headers(&headers);
    assert_eq!(err_body["code"], "store_unavailable");

    // Restore the sidecar DB and hit the SAME app2 instance: it MUST hydrate revision 1
    // from SQLite rather than serving a poisoned revision-0 in-memory room!
    std::fs::remove_dir(&sidecar_path).expect("remove obstructing dir");
    std::fs::rename(&backup_path, &sidecar_path).expect("restore sidecar db");

    let (status, _, recovered_snap) = send_json(
        &app2,
        Method::GET,
        &format!("/api/v1/rooms/{LIVE_ROOM_ID}/snapshot"),
        Some(&cookie2),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        recovered_snap["revision"], 1,
        "transient sidecar open failure must not poison in-memory room cache with revision 0"
    );
    assert!(recovered_snap["watermark"]["event_seq"].as_i64().unwrap() > 0);
}

#[tokio::test]
async fn synthetic_mode_keeps_live_routes_inactive_and_omits_health_live_providers() {
    let home = ScratchHome::new("synthetic-isolation");
    let config = home.config(Mode::Synthetic);
    let (auth, secret) = test_auth(Mode::Synthetic, owner_principal());
    let app = router_with_auth(config, LiveDependencies::default(), auth);
    let cookie = bootstrap_cookie(&app, &secret).await;

    // 1. Health omits `live_providers` in synthetic mode.
    let (status, headers, health) =
        send_json(&app, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(health["mode"], "synthetic");
    assert_eq!(health["status"], "ok");
    assert!(
        health.get("live_providers").is_none(),
        "Health.live_providers must be omitted in synthetic mode"
    );

    // 2. POST /api/v1/portfolio/imports fails closed with 409 mode_conflict.
    let (status, headers, conflict) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(sample_csv_import_request("syn-mode-key:0001").to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_problem_headers(&headers);
    assert_eq!(
        conflict["type"],
        PROBLEM_SAFE_TYPE_PORTFOLIO_IMPORT_CONFLICT
    );
    assert_eq!(conflict["code"], "mode_conflict");

    // 3. GET /api/v1/portfolio/imports/latest returns 404 (never leaks synthetic book).
    let (status, headers, problem) = send_json(
        &app,
        Method::GET,
        PORTFOLIO_IMPORTS_LATEST_PATH,
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_problem_headers(&headers);
    assert_eq!(problem["code"], "not_found");

    // 4. GET /api/v1/live/providers/status reports synthetic mode + all unconfigured offline.
    let (status, headers, prov_status) = send_json(
        &app,
        Method::GET,
        LIVE_PROVIDERS_STATUS_PATH,
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(prov_status["mode"], "synthetic");
    assert_eq!(prov_status["synthetic_fallback_allowed"], false);
    assert_eq!(prov_status["portfolio_configured"], false);
    assert_eq!(prov_status["overall_status"], "unconfigured");
    assert!(
        prov_status["providers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["status"] == "unconfigured" && p["configured"] == false)
    );
}

#[tokio::test]
async fn cli_store_import_is_visible_to_live_api_health_and_fx_normalization_after_restart() {
    use terminalq_api::health::{HealthReport, HealthStatus};
    use terminalq_live::adapters::LiveProviderStatus;
    use terminalq_live::fx::StaticSyntheticFxProvider;
    use terminalq_live::portfolio_ingest::{
        PortfolioIngestFormat, PortfolioIngestOptions, parse_portfolio_json_with_fx,
    };
    use terminalq_live::portfolio_store::{ImportPortfolioRequest, LivePortfolioStore};

    let home = ScratchHome::new("cli-api-unity");
    let config = home.config(Mode::Live);
    let now = utc("2026-12-22T21:05:00Z");

    // 1. Write mixed-currency fractional-share book directly via CLI's `LivePortfolioStore::open`.
    let fx = StaticSyntheticFxProvider::with_as_of(NaiveDate::from_ymd_opt(2026, 12, 20).unwrap());
    let ingest_opts = PortfolioIngestOptions {
        reference_now: now,
        ..PortfolioIngestOptions::default()
    };
    let cli_book_json = json!({
        "as_of": "2026-12-20",
        "currency": "USD",
        "holdings": [
            {
                "symbol": "AAPL",
                "name": "Apple Inc.",
                "asset_class": "single_name_equity",
                "quantity": 12.3456,
                "market_value": 2469.12,
                "currency": "USD",
                "cost_basis": 2000.0,
                "sector": "Technology"
            },
            {
                "symbol": "SAP",
                "name": "SAP SE",
                "asset_class": "single_name_equity",
                "quantity": 5.5,
                "market_value": 1000.0,
                "currency": "EUR",
                "cost_basis": 900.0,
                "sector": "Software"
            }
        ]
    })
    .to_string();
    let cli_book =
        parse_portfolio_json_with_fx(&cli_book_json, &ingest_opts, &fx).expect("parse cli book");
    let live_store_path = config.live_root.join("store.sqlite3");
    let cli_store = LivePortfolioStore::open(&live_store_path)
        .await
        .expect("open cli live store");
    let owner_pid = cli_store.owner_principal_id().clone();
    let cli_receipt = cli_store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner_pid,
            idempotency_key: terminalq_domain::ids::IdempotencyKey::parse("cli-api-unity-0001")
                .unwrap(),
            source_format: PortfolioIngestFormat::Json,
            book: cli_book.clone(),
            imported_at: now,
            vault_ref: Some("vlt_cli_api_unity_01".to_owned()),
        })
        .await
        .expect("commit cli book");
    cli_store.close().await;

    // 2. Cold-start fresh LivePortfolioService (simulating server restart) and verify
    //    GET /api/v1/portfolio/imports/latest + Health.live_providers see identical rows!
    let live_deps = LiveDependencies::default();
    let portfolio = LivePortfolioService::from_config(&config, live_deps.clone())
        .with_clock(fixed_clock("2026-12-22T21:05:00Z"))
        .with_fx_provider(Arc::new(fx));
    let (auth, secret) = test_auth(Mode::Live, owner_principal());
    let app = router_with_auth_and_live(config.clone(), live_deps, auth, portfolio.clone(), None);
    let cookie = bootstrap_cookie(&app, &secret).await;

    let (status, headers, latest) = send_json(
        &app,
        Method::GET,
        PORTFOLIO_IMPORTS_LATEST_PATH,
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(latest["import_id"], cli_receipt.import_id);
    assert_eq!(latest["content_sha256"], cli_book.content_sha256);
    assert_eq!(latest["revision"], 1);
    let holdings = latest["holdings"].as_array().unwrap();
    assert_eq!(holdings.len(), 2);
    let aapl = holdings.iter().find(|h| h["symbol"] == "AAPL").unwrap();
    assert!((aapl["quantity"].as_f64().unwrap() - 12.3456).abs() < 1e-12);
    assert!(aapl.get("source_currency").is_none());
    let sap = holdings.iter().find(|h| h["symbol"] == "SAP").unwrap();
    assert!((sap["quantity"].as_f64().unwrap() - 5.5).abs() < 1e-12);
    assert_eq!(sap["source_currency"], "EUR");
    assert_eq!(sap["source_market_value"], 1000.0);
    assert_eq!(sap["fx_rate_applied"], 1.08);
    assert_eq!(sap["fx_as_of"], "2026-12-20");

    // Health.live_providers marks local_portfolio healthy (configured) immediately after CLI import.
    let providers = portfolio
        .evaluate_health_live_providers()
        .await
        .expect("live providers");
    let local_p = providers
        .iter()
        .find(|p| p.provider_id == "local_portfolio")
        .unwrap();
    assert!(local_p.configured);
    assert_eq!(local_p.status, LiveProviderStatus::Healthy);

    // 3. POST /api/v1/portfolio/imports with mixed USD + EUR normalizes via FX provider
    //    and advances revision atomically from 1 -> 2 on the unified store!
    let api_mixed_req = json!({
        "source_format": "json",
        "account_label": "API Mixed Book",
        "as_of": "2026-12-22",
        "currency": "USD",
        "holdings": [
            {
                "symbol": "MSFT",
                "name": "Microsoft Corp.",
                "asset_class": "single_name_equity",
                "quantity": 3.75,
                "market_value": 1500.0,
                "currency": "USD"
            },
            {
                "symbol": "SAP",
                "name": "SAP SE",
                "asset_class": "single_name_equity",
                "quantity": 10.25,
                "market_value": 2000.0,
                "currency": "EUR"
            }
        ],
        "expected_revision": 1,
        "idempotency_key": "api-mixed-fx-0001"
    });
    let (status, _, created) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(api_mixed_req.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["revision"], 2);
    let sap2 = created["holdings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["symbol"] == "SAP")
        .unwrap();
    assert!((sap2["quantity"].as_f64().unwrap() - 10.25).abs() < 1e-12);
    assert!((sap2["market_value"].as_f64().unwrap() - 2160.0).abs() < 1e-6);
    assert_eq!(sap2["source_currency"], "EUR");
    assert_eq!(sap2["fx_rate_applied"], 1.08);

    // 4. HealthReport::for_config and LivePortfolioService::evaluate_health_live_providers
    //    agree 100% on loopback endpoints (rejecting localhost, [::1], 127.0.0.2, userinfo).
    let live_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = live_listener.local_addr().unwrap().port();
    for (endpoint, expected_ok) in [
        (format!("http://127.0.0.1:{port}"), true),
        (format!("http://localhost:{port}"), false),
        (format!("http://[::1]:{port}"), false),
        (format!("http://127.0.0.2:{port}"), false),
        (format!("http://user@127.0.0.1:{port}"), false),
    ] {
        let deps = LiveDependencies {
            opt_in: true,
            endpoint: Some(endpoint.clone()),
        };
        let health = HealthReport::for_config(&config, &deps);
        let svc = LivePortfolioService::from_config(&config, deps);
        let provs = svc.evaluate_health_live_providers().await.unwrap();
        let anvil = provs
            .iter()
            .find(|p| p.provider_id == "local_anvil")
            .unwrap();
        assert_eq!(
            health.status == HealthStatus::Ok,
            expected_ok,
            "HealthReport mismatch for {endpoint}"
        );
        assert_eq!(
            anvil.status == LiveProviderStatus::Healthy,
            expected_ok,
            "live_providers local_anvil mismatch for {endpoint}"
        );
    }
    drop(live_listener);
}

#[tokio::test]
async fn revoking_binding_or_principal_on_live_portfolio_service_invalidates_adapter_cache() {
    use std::sync::atomic::AtomicUsize;
    use terminalq_api::live_night_wire::{
        LiveObservationSource, OptInLiveObservationSourceAdapter,
    };
    use terminalq_domain::identity::PrincipalId;
    use terminalq_live::adapters::LiveProviderStatus;
    use terminalq_live::live_adapters::LiveObservationAdaptersConfig;

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback adapter stub");
    let port = listener.local_addr().unwrap().port();
    let stub_url = format!("http://127.0.0.1:{port}");
    let stub_task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let hits_inner = Arc::clone(&hits_clone);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                hits_inner.fetch_add(1, Ordering::SeqCst);
                let req = String::from_utf8_lossy(&buf[..n]);
                let target = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, body) = if target.starts_with("/v1/quote") {
                    (
                        "200 OK",
                        json!({
                            "symbol": "AAPL",
                            "currency": "USD",
                            "price": 212.50,
                            "previous_close": 210.00,
                            "observation_time": "2026-12-22T20:55:00Z"
                        })
                        .to_string(),
                    )
                } else if target.starts_with("/fred/series/observations") {
                    (
                        "200 OK",
                        json!({
                            "series_id": "DGS10",
                            "units": "Percent",
                            "frequency": "Daily",
                            "observation_time": "2026-12-22T20:00:00Z",
                            "observations": [
                                { "date": "2026-12-21", "value": "4.20" },
                                { "date": "2026-12-22", "value": "4.25" }
                            ]
                        })
                        .to_string(),
                    )
                } else {
                    ("404 Not Found", r#"{"error":"not_found"}"#.to_owned())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let home = ScratchHome::new("f02-cache-revocation");
    let config = home.config(Mode::Live);
    let now = utc("2026-12-22T21:00:00Z");
    let owner_pid = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).unwrap();

    let adapters_cfg = LiveObservationAdaptersConfig {
        opt_in: true,
        market_quotes_base_url: Some(stub_url.clone()),
        fred_base_url: Some(stub_url.clone()),
        fred_series: vec!["DGS10".to_owned()],
        sec_edgar_base_url: None,
        allow_loopback_http: true,
        model_id: None,
        ..Default::default()
    };
    let portfolio = LivePortfolioService::from_config(&config, LiveDependencies::default())
        .with_clock(fixed_clock("2026-12-22T21:00:00Z"))
        .with_adapters_config(adapters_cfg);

    // Before any fetch succeeds, configured adapters report Unavailable (`provider_not_yet_observed`).
    let initial_providers = portfolio
        .evaluate_health_live_providers()
        .await
        .expect("initial live providers");
    for pid in ["market_quotes", "fred_macro"] {
        let entry = initial_providers
            .iter()
            .find(|p| p.provider_id == pid)
            .expect("configured provider");
        assert!(entry.configured);
        assert_eq!(entry.status, LiveProviderStatus::Unavailable);
        assert_eq!(
            entry.diagnostic_code.as_deref(),
            Some("provider_not_yet_observed")
        );
    }

    let adapter = OptInLiveObservationSourceAdapter::from_portfolio(portfolio.clone());
    let symbols = vec!["AAPL".to_owned()];

    // 1. Live fetch populates cache scoped to `bnd_live_rev_01` and marks providers Healthy.
    let first = adapter
        .load_observations_for_book(
            LIVE_ROOM_ID,
            &owner_pid,
            Some("bnd_live_rev_01"),
            1,
            &symbols,
            now,
        )
        .await;
    assert_eq!(first.quotes.len(), 1);
    assert_eq!(first.quotes[0].cache_status, EvidenceCacheStatus::LiveFetch);
    assert_eq!(
        first.quotes[0].payload.as_ref().map(|q| q.price),
        Some(212.50)
    );
    assert_eq!(first.macro_series.len(), 1);
    assert_eq!(
        first.macro_series[0].cache_status,
        EvidenceCacheStatus::LiveFetch
    );
    let hits_after_first = hits.load(Ordering::SeqCst);
    assert_eq!(hits_after_first, 2);

    let healthy_providers = portfolio
        .evaluate_health_live_providers()
        .await
        .expect("healthy live providers");
    for pid in ["market_quotes", "fred_macro"] {
        let entry = healthy_providers
            .iter()
            .find(|p| p.provider_id == pid)
            .expect("provider");
        assert_eq!(entry.status, LiveProviderStatus::Healthy);
    }

    // 2. Second fetch hits cache with zero upstream calls.
    let cached = adapter
        .load_observations_for_book(
            LIVE_ROOM_ID,
            &owner_pid,
            Some("bnd_live_rev_01"),
            1,
            &symbols,
            now + chrono::Duration::seconds(5),
        )
        .await;
    assert_eq!(cached.quotes[0].cache_status, EvidenceCacheStatus::CacheHit);
    assert_eq!(
        cached.macro_series[0].cache_status,
        EvidenceCacheStatus::CacheHit
    );
    assert_eq!(hits.load(Ordering::SeqCst), hits_after_first);

    // 3. Revoking `bnd_live_rev_01` on `LivePortfolioService` immediately invalidates
    //    cached observations on the shared bus and downgrades provider health!
    portfolio
        .mark_binding_revoked_in_live_store(LOCAL_OWNER_PRINCIPAL_ID, "bnd_live_rev_01")
        .await
        .expect("mark binding revoked");

    let after_binding_revoke = adapter
        .load_observations_for_book(
            LIVE_ROOM_ID,
            &owner_pid,
            Some("bnd_live_rev_01"),
            1,
            &symbols,
            now + chrono::Duration::seconds(6),
        )
        .await;
    assert_eq!(after_binding_revoke.quotes.len(), 1);
    assert!(after_binding_revoke.quotes[0].payload.is_none());
    assert_eq!(
        after_binding_revoke.quotes[0].freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert_eq!(
        after_binding_revoke.quotes[0].diagnostic_code.as_deref(),
        Some("adapter_revoked")
    );
    assert_eq!(after_binding_revoke.macro_series.len(), 1);
    assert!(after_binding_revoke.macro_series[0].payload.is_none());
    assert_eq!(
        after_binding_revoke.macro_series[0]
            .diagnostic_code
            .as_deref(),
        Some("adapter_revoked")
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        hits_after_first,
        "revoked binding must not issue upstream calls or leak cached values"
    );

    let degraded_providers = portfolio
        .evaluate_health_live_providers()
        .await
        .expect("degraded live providers");
    for pid in ["market_quotes", "fred_macro"] {
        let entry = degraded_providers
            .iter()
            .find(|p| p.provider_id == pid)
            .expect("provider");
        assert_eq!(entry.status, LiveProviderStatus::Unavailable);
        assert_eq!(entry.diagnostic_code.as_deref(), Some("adapter_revoked"));
    }

    // 4. Another active binding (`bnd_live_rev_02`) still works until principal revocation.
    let second_binding = adapter
        .load_observations_for_book(
            LIVE_ROOM_ID,
            &owner_pid,
            Some("bnd_live_rev_02"),
            1,
            &symbols,
            now + chrono::Duration::seconds(7),
        )
        .await;
    assert_eq!(
        second_binding.quotes[0].cache_status,
        EvidenceCacheStatus::LiveFetch
    );
    let hits_before_principal_revoke = hits.load(Ordering::SeqCst);

    portfolio.revoke_principal(&owner_pid);

    let after_principal_revoke = adapter
        .load_observations_for_book(
            LIVE_ROOM_ID,
            &owner_pid,
            Some("bnd_live_rev_02"),
            1,
            &symbols,
            now + chrono::Duration::seconds(8),
        )
        .await;
    assert!(after_principal_revoke.quotes[0].payload.is_none());
    assert_eq!(
        after_principal_revoke.quotes[0].diagnostic_code.as_deref(),
        Some("adapter_revoked")
    );
    assert_eq!(hits.load(Ordering::SeqCst), hits_before_principal_revoke);

    stub_task.abort();
}

#[tokio::test]
async fn portfolio_import_idempotent_retry_recovers_sse_event_and_binding_after_sidecar_failure() {
    let home = ScratchHome::new("f03-sidecar-retry");
    let config = home.config(Mode::Live);
    let live_deps = LiveDependencies::default();
    let portfolio = LivePortfolioService::from_config(&config, live_deps.clone())
        .with_clock(fixed_clock("2026-12-22T21:05:00Z"));

    // Initialize the sidecar SQLite schema first so we can inject a transient
    // write fault on `live_durable_events` for Attempt 1.
    let event_log = portfolio.event_log().await.expect("init sidecar event log");
    let sidecar_path = config
        .live_root
        .join("data")
        .join("live_intelligence.sqlite3");
    let fault_pool = sqlx::SqlitePool::connect(&format!("sqlite://{}", sidecar_path.display()))
        .await
        .expect("open sidecar db for fault injection");
    sqlx::query(
        "CREATE TRIGGER fail_portfolio_event_once
         BEFORE INSERT ON live_durable_events
         WHEN NEW.event_type = 'portfolio.imported'
         BEGIN
             SELECT RAISE(ABORT, 'simulated transient sidecar failure');
         END;",
    )
    .execute(&fault_pool)
    .await
    .expect("install transient fault trigger");

    let (auth, secret) = test_auth(Mode::Live, owner_principal());
    let app = router_with_auth_and_live(config.clone(), live_deps, auth, portfolio.clone(), None);
    let cookie = bootstrap_cookie(&app, &secret).await;

    let import_body = sample_csv_import_request("f03-sidecar-retry-key:0001").to_string();

    // 1. Attempt 1 commits to `live/store.sqlite3` then fails transiently on
    //    sidecar `live_durable_events` insert -> returns 503 `store_unavailable`.
    let (status, headers, err_body) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(import_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_problem_headers(&headers);
    assert_eq!(err_body["code"], "store_unavailable");

    // Authoritative `live/store.sqlite3` holds the committed import, while sidecar
    // still has 0 `portfolio.imported` events.
    let (status, _, latest_after_fault) = send_json(
        &app,
        Method::GET,
        PORTFOLIO_IMPORTS_LATEST_PATH,
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let binding_id = latest_after_fault["provider_binding_id"]
        .as_str()
        .expect("binding id")
        .to_owned();
    let count_before_retry: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM live_durable_events WHERE event_type = 'portfolio.imported'",
    )
    .fetch_one(&fault_pool)
    .await
    .expect("count before retry");
    assert_eq!(count_before_retry, 0);

    // 2. Clear the transient sidecar fault, subscribe to SSE broadcast, and retry
    //    the exact same idempotent request.
    sqlx::query("DROP TRIGGER fail_portfolio_event_once")
        .execute(&fault_pool)
        .await
        .expect("drop transient fault trigger");
    let owner_pid =
        terminalq_domain::identity::PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).unwrap();
    let portfolio_room = terminalq_domain::room::RoomId::parse(LIVE_PORTFOLIO_ROOM_ID).unwrap();
    let mut sse_stream = event_log
        .subscribe(&owner_pid, &portfolio_room, None)
        .await
        .expect("subscribe to live portfolio room events");

    let (status, _, retry_body) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(import_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(retry_body["idempotency_replayed"], true);
    assert_eq!(retry_body["import_id"], latest_after_fault["import_id"]);

    // Sidecar event is now durably stored once AND broadcast to SSE subscribers!
    let count_after_retry: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM live_durable_events WHERE event_type = 'portfolio.imported'",
    )
    .fetch_one(&fault_pool)
    .await
    .expect("count after retry");
    assert_eq!(count_after_retry, 1);
    let broadcast_frame =
        tokio::time::timeout(std::time::Duration::from_secs(2), sse_stream.next_frame())
            .await
            .expect("idempotent retry must broadcast recovered portfolio.imported frame in time")
            .expect("recovered portfolio.imported frame");
    assert_eq!(broadcast_frame.event, "portfolio.imported");
    assert_eq!(broadcast_frame.data["entity_id"], retry_body["import_id"]);

    // 3. A third replay MUST NOT duplicate the durable event or re-broadcast it!
    let (status, _, third_body) = send_json(
        &app,
        Method::POST,
        PORTFOLIO_IMPORTS_PATH,
        Some(&cookie),
        Some(import_body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(third_body["idempotency_replayed"], true);

    let count_after_third: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM live_durable_events WHERE event_type = 'portfolio.imported'",
    )
    .fetch_one(&fault_pool)
    .await
    .expect("count after third replay");
    assert_eq!(
        count_after_third, 1,
        "replaying after recovery must never duplicate portfolio.imported event"
    );
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            sse_stream.next_frame(),
        )
        .await
        .is_err(),
        "replaying after recovery must not emit a duplicate SSE broadcast"
    );

    // 4. Confirm the service binding was recovered on `RevocationBus` (revoking it succeeds).
    portfolio
        .revocation_bus()
        .revoke_service_binding(&binding_id, utc("2026-12-22T21:06:00Z"))
        .expect("idempotent retry must have registered service binding on RevocationBus");

    fault_pool.close().await;
}
