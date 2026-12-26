//! Offline recorded-HTTP fault-injection TDD suite (PRD R013 / T709).
//!
//! Exercises every live read-only provider adapter (`MarketQuotesAdapter`,
//! `FredMacroAdapter`, `SecEdgarAdapter`) and live portfolio persistence
//! boundary against controlled loopback (`127.0.0.1`) replay servers with zero
//! outbound networking:
//! - HTTP 503 provider outages (fail-closed `unavailable` and explicit
//!   `stale_cache` degradation when a prior valid observation is cached),
//! - Slow-drip responses exceeding end-to-end deadlines,
//! - HTTP 429 rate limits exhausting bounded retries,
//! - Quote, OHLCV, FRED, and SEC EDGAR schema drift (renamed fields, missing
//!   required fields, non-finite strings, duplicate JSON keys),
//! - Credential-free redacted diagnostics and proof of zero synthetic holdings
//!   substitution in live mode.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::Value;
use terminalq_domain::identity::PrincipalId;
use terminalq_finance::ProvenanceStatus;
use terminalq_live::RevocationBus;
use terminalq_live::adapters::fred::{FredMacroAdapter, FredProviderConfig};
use terminalq_live::adapters::sec_edgar::{SecEdgarAdapter, SecEdgarProviderConfig, SecFormType};
use terminalq_live::adapters::{
    AdapterRequestContext, DEFAULT_MARKET_QUOTES_PROVIDER_ID, EvidenceCacheStatus,
    EvidenceEnvelope, EvidenceFreshnessStatus, LiveProviderEndpointKind, LiveProviderKind,
    LiveProviderStatus, MarketQuotesAdapter, MarketQuotesProviderConfig, ProviderAuth,
};
use terminalq_live::conflict_ledger::{
    ConflictLedgerConfig, LedgerArtifactStatus, LiveObservationBatch, aggregate_conflict_ledger,
};
use terminalq_live::http_client::{
    BoundedHttpClient, HttpClientConfig, HttpTransportError, ReadOnlyRequest,
};
use terminalq_live::portfolio_store::{LiveBookQueryState, LivePortfolioStore};
use terminalq_live::provider_health::{
    LiveOperatingMode, LiveOverallStatus, ProviderHealthInput, ProviderObservationSignal,
    build_live_providers_status,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

const OUTAGE_FIXTURE_RAW: &str = include_str!("fixtures/provider_outage_503.json");
const SCHEMA_DRIFT_FIXTURE_RAW: &str = include_str!("fixtures/schema_drift_quote.json");

fn outage_fixture() -> Value {
    serde_json::from_str(OUTAGE_FIXTURE_RAW).expect("valid provider_outage_503.json fixture")
}

fn drift_fixture() -> Value {
    serde_json::from_str(SCHEMA_DRIFT_FIXTURE_RAW).expect("valid schema_drift_quote.json fixture")
}

fn utc(ts: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(ts)
        .expect("valid RFC3339 timestamp")
        .with_timezone(&Utc)
}

fn principal(id: &str) -> PrincipalId {
    PrincipalId::parse(id).expect("valid test principal")
}

#[derive(Clone)]
enum ReplayAction {
    Response {
        status_line: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    SlowDrip {
        status_line: String,
        delay: Duration,
        body: Vec<u8>,
    },
}

struct LoopbackReplayServer {
    base_url: String,
    hits: Arc<AtomicUsize>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for LoopbackReplayServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_replay_server(actions: Vec<ReplayAction>) -> LoopbackReplayServer {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback replay server");
    let addr = listener.local_addr().expect("loopback server addr");
    let queue = Arc::new(Mutex::new(VecDeque::from(actions)));
    let hits = Arc::new(AtomicUsize::new(0));

    let q_clone = Arc::clone(&queue);
    let hits_clone = Arc::clone(&hits);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let q = Arc::clone(&q_clone);
            let h = Arc::clone(&hits_clone);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = stream.read(&mut buf).await;
                h.fetch_add(1, Ordering::SeqCst);

                let action = {
                    let mut guard = q.lock().await;
                    if guard.len() > 1 {
                        guard.pop_front()
                    } else {
                        guard.front().cloned()
                    }
                };
                let Some(action) = action else {
                    return;
                };

                match action {
                    ReplayAction::Response {
                        status_line,
                        headers,
                        body,
                    } => {
                        let mut head = format!(
                            "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n",
                            body.len()
                        );
                        for (k, v) in headers {
                            head.push_str(&format!("{k}: {v}\r\n"));
                        }
                        head.push_str("\r\n");
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(&body).await;
                        let _ = stream.shutdown().await;
                    }
                    ReplayAction::SlowDrip {
                        status_line,
                        delay,
                        body,
                    } => {
                        let head = format!(
                            "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.flush().await;
                        tokio::time::sleep(delay).await;
                        let _ = stream.write_all(&body).await;
                        let _ = stream.shutdown().await;
                    }
                }
            });
        }
    });

    LoopbackReplayServer {
        base_url: format!("http://127.0.0.1:{}", addr.port()),
        hits,
        handle,
    }
}

fn action_from_fixture(entry: &Value) -> ReplayAction {
    let status_line = entry["status_line"]
        .as_str()
        .expect("fixture status_line")
        .to_string();
    let headers = entry["headers"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|pair| {
                    (
                        pair[0].as_str().expect("header name").to_string(),
                        pair[1].as_str().expect("header value").to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let body = entry["body"]
        .as_str()
        .expect("fixture body")
        .as_bytes()
        .to_vec();
    ReplayAction::Response {
        status_line,
        headers,
        body,
    }
}

fn json_ok_action(body: String) -> ReplayAction {
    ReplayAction::Response {
        status_line: "200 OK".to_string(),
        headers: vec![("Content-Type".to_string(), "application/json".to_string())],
        body: body.into_bytes(),
    }
}

fn bounded_http_client(
    max_retries: u32,
    total_deadline: Duration,
    retry_rate_limit_429: bool,
) -> BoundedHttpClient {
    BoundedHttpClient::new(HttpClientConfig {
        connect_timeout: total_deadline.min(Duration::from_millis(500)),
        total_deadline,
        max_response_bytes: 128 * 1024,
        max_retries,
        initial_backoff: Duration::from_millis(5),
        max_backoff: Duration::from_millis(15),
        allow_loopback_http: true,
        retry_rate_limit_429,
        user_agent: "terminalq-live-fault-suite/0.1".to_string(),
    })
    .expect("build bounded loopback http client")
}

fn assert_envelope_redacted<T: serde::Serialize>(envelope: &EvidenceEnvelope<T>, secrets: &[&str]) {
    let serialized = serde_json::to_string(envelope).expect("serialize evidence envelope");
    for secret in secrets {
        assert!(
            !serialized.contains(secret),
            "envelope leaked secret marker {secret:?}: {serialized}"
        );
    }
    assert!(
        !envelope.locator.contains('?'),
        "locator must not include query string: {}",
        envelope.locator
    );
    assert!(
        !envelope.query.contains("api_key"),
        "sanitized query must strip api_key: {}",
        envelope.query
    );
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------------------
// 1. HTTP 503 Provider Outages (Fail-Closed Unavailable + Stale-Cache Fallback)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn http_503_provider_outages_degrade_all_adapters_with_redacted_diagnostics() {
    let fixture = outage_fixture();
    let now = utc(fixture["reference_now"].as_str().unwrap());
    let secret_header = "fake_provider_secret_503_marker";
    let secret_query = "fake_fred_api_key_slow_drip";
    let all_secrets = [secret_header, secret_query, "fake_bearer_token_429_marker"];

    let quotes_server =
        spawn_replay_server(vec![action_from_fixture(&fixture["market_quotes_503"])]).await;
    let fred_server = spawn_replay_server(vec![action_from_fixture(&fixture["fred_503"])]).await;
    let sec_server =
        spawn_replay_server(vec![action_from_fixture(&fixture["sec_edgar_503"])]).await;

    let max_retries = 2;
    let quotes_client = bounded_http_client(max_retries, Duration::from_secs(2), false);
    let fred_client = bounded_http_client(max_retries, Duration::from_secs(2), false);
    let sec_client = bounded_http_client(max_retries, Duration::from_secs(2), false);

    let mut quotes_cfg = MarketQuotesProviderConfig::new(
        DEFAULT_MARKET_QUOTES_PROVIDER_ID,
        "Quotes Primary",
        &quotes_server.base_url,
    );
    quotes_cfg.auth = ProviderAuth::Header {
        name: "Authorization".to_string(),
        value: format!("Bearer {secret_header}"),
    };
    let quotes_adapter =
        MarketQuotesAdapter::new(quotes_client, quotes_cfg, RevocationBus::new()).unwrap();

    let mut fred_cfg = FredProviderConfig::new("FRED Macro", &fred_server.base_url);
    fred_cfg.auth = ProviderAuth::QueryParam {
        name: "api_key".to_string(),
        value: secret_query.to_string(),
    };
    let fred_adapter = FredMacroAdapter::new(fred_client, fred_cfg, RevocationBus::new()).unwrap();

    let mut sec_cfg = SecEdgarProviderConfig::new("SEC EDGAR", &sec_server.base_url);
    sec_cfg.auth = ProviderAuth::Header {
        name: "X-Api-Key".to_string(),
        value: secret_header.to_string(),
    };
    let sec_adapter = SecEdgarAdapter::new(sec_client, sec_cfg, RevocationBus::new()).unwrap();

    let ctx = AdapterRequestContext::for_binding(principal("owner_fault"), "bnd_fault_1", 1, now);

    let quote_env = quotes_adapter.fetch_quote(&ctx, "AAPL").await.unwrap();
    assert_eq!(
        quote_env.freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert_eq!(quote_env.cache_status, EvidenceCacheStatus::LiveFetch);
    assert!(quote_env.payload.is_none());
    assert!(quote_env.observation_time.is_none());
    assert_eq!(
        quote_env.diagnostic_code.as_deref(),
        Some("http_server_error")
    );
    assert_eq!(
        quotes_server.hits.load(Ordering::SeqCst),
        (max_retries + 1) as usize
    );
    assert_envelope_redacted(&quote_env, &all_secrets);

    let fred_env = fred_adapter.fetch_series(&ctx, "DGS10").await.unwrap();
    assert_eq!(
        fred_env.freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert!(fred_env.payload.is_none());
    assert!(fred_env.observation_time.is_none());
    assert_eq!(
        fred_env.diagnostic_code.as_deref(),
        Some("http_server_error")
    );
    assert_eq!(
        fred_server.hits.load(Ordering::SeqCst),
        (max_retries + 1) as usize
    );
    assert_envelope_redacted(&fred_env, &all_secrets);

    let sec_env = sec_adapter
        .fetch_filings(&ctx, "AAPL", &SecFormType::ALL)
        .await
        .unwrap();
    assert_eq!(
        sec_env.freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert!(sec_env.payload.is_none());
    assert!(sec_env.observation_time.is_none());
    assert_eq!(
        sec_env.diagnostic_code.as_deref(),
        Some("http_server_error")
    );
    assert_eq!(
        sec_server.hits.load(Ordering::SeqCst),
        (max_retries + 1) as usize
    );
    assert_envelope_redacted(&sec_env, &all_secrets);

    // Provider health evaluation must classify all three outages as Unavailable.
    let make_health_input = |provider_id: String,
                             provider_kind: LiveProviderKind,
                             display_name: &str,
                             signal: ProviderObservationSignal| {
        let mut input = ProviderHealthInput::unconfigured(
            provider_id,
            provider_kind,
            display_name,
            LiveProviderEndpointKind::ExternalReadonly,
        );
        input.configured = true;
        input.provider_binding_id = Some("bnd_fault_1".to_string());
        input.observations = vec![signal];
        input
    };
    let inputs = vec![
        make_health_input(
            quote_env.provider_id.clone(),
            LiveProviderKind::MarketQuotes,
            "Quotes Primary",
            ProviderObservationSignal::from_envelope(&quote_env),
        ),
        make_health_input(
            fred_env.provider_id.clone(),
            LiveProviderKind::MacroFred,
            "FRED Macro",
            ProviderObservationSignal::from_envelope(&fred_env),
        ),
        make_health_input(
            sec_env.provider_id.clone(),
            LiveProviderKind::SecEdgar,
            "SEC EDGAR",
            ProviderObservationSignal::from_envelope(&sec_env),
        ),
    ];
    let status = build_live_providers_status(
        LiveOperatingMode::Live,
        false,
        0,
        &inputs,
        &BTreeMap::new(),
        now,
    )
    .expect("build provider status");

    assert!(status.invariants_hold());
    assert_eq!(status.overall_status, LiveOverallStatus::Degraded);
    assert_eq!(status.providers.len(), 3);
    assert!(
        status
            .providers
            .iter()
            .all(|p| p.status == LiveProviderStatus::Unavailable)
    );
}

#[tokio::test]
async fn http_503_outage_degrades_explicitly_to_stale_cache_when_grace_window_active() {
    let fixture = outage_fixture();
    let t0 = utc(fixture["reference_now"].as_str().unwrap());
    let t1 = utc(fixture["stale_fallback_now"].as_str().unwrap());

    let baseline_quote = fixture["baseline_fresh_quote"].to_string();
    let server = spawn_replay_server(vec![
        json_ok_action(baseline_quote),
        action_from_fixture(&fixture["market_quotes_503"]),
    ])
    .await;

    let mut cfg = MarketQuotesProviderConfig::new(
        DEFAULT_MARKET_QUOTES_PROVIDER_ID,
        "Quotes Primary",
        &server.base_url,
    );
    cfg.quote_cache_ttl = Duration::from_secs(60);
    cfg.stale_cache_ttl = Some(Duration::from_secs(600));
    cfg.auth = ProviderAuth::Header {
        name: "Authorization".to_string(),
        value: "Bearer fake_provider_secret_503_marker".to_string(),
    };

    let adapter = MarketQuotesAdapter::new(
        bounded_http_client(1, Duration::from_secs(2), false),
        cfg,
        RevocationBus::new(),
    )
    .unwrap();

    // First call populates fresh cache.
    let ctx_fresh =
        AdapterRequestContext::for_binding(principal("owner_fault"), "bnd_fault_2", 1, t0);
    let fresh_env = adapter.fetch_quote(&ctx_fresh, "AAPL").await.unwrap();
    assert_eq!(fresh_env.freshness_status, EvidenceFreshnessStatus::Fresh);
    assert_eq!(fresh_env.cache_status, EvidenceCacheStatus::LiveFetch);
    assert_eq!(fresh_env.payload.as_ref().unwrap().price, 200.0);

    // Second call after fresh TTL expires hits 503 and degrades explicitly to stale_cache.
    let ctx_stale =
        AdapterRequestContext::for_binding(principal("owner_fault"), "bnd_fault_2", 1, t1);
    let stale_env = adapter.fetch_quote(&ctx_stale, "AAPL").await.unwrap();
    assert_eq!(stale_env.freshness_status, EvidenceFreshnessStatus::Stale);
    assert_eq!(stale_env.cache_status, EvidenceCacheStatus::StaleCache);
    assert_eq!(stale_env.payload.as_ref().unwrap().price, 200.0);
    assert_eq!(
        stale_env.diagnostic_code.as_deref(),
        Some("stale_cache_fallback.http_server_error")
    );
    assert_envelope_redacted(&stale_env, &["fake_provider_secret_503_marker"]);
}

// ---------------------------------------------------------------------------
// 2. Slow-Drip Responses Exceeding End-to-End Deadlines
// ---------------------------------------------------------------------------

#[tokio::test]
async fn slow_drip_exceeding_end_to_end_deadline_fails_closed_across_all_adapters() {
    let fixture = outage_fixture();
    let now = utc(fixture["reference_now"].as_str().unwrap());
    let slow = &fixture["slow_drip_timeout"];
    let delay = Duration::from_millis(slow["delay_ms"].as_u64().unwrap());
    let deadline = Duration::from_millis(slow["client_deadline_ms"].as_u64().unwrap());

    let quote_server = spawn_replay_server(vec![ReplayAction::SlowDrip {
        status_line: slow["status_line"].as_str().unwrap().to_string(),
        delay,
        body: slow["quote_body"].as_str().unwrap().as_bytes().to_vec(),
    }])
    .await;
    let fred_server = spawn_replay_server(vec![ReplayAction::SlowDrip {
        status_line: slow["status_line"].as_str().unwrap().to_string(),
        delay,
        body: slow["fred_body"].as_str().unwrap().as_bytes().to_vec(),
    }])
    .await;
    let sec_server = spawn_replay_server(vec![ReplayAction::SlowDrip {
        status_line: slow["status_line"].as_str().unwrap().to_string(),
        delay,
        body: slow["sec_body"].as_str().unwrap().as_bytes().to_vec(),
    }])
    .await;

    let mut q_cfg = MarketQuotesProviderConfig::new(
        DEFAULT_MARKET_QUOTES_PROVIDER_ID,
        "Quotes Slow",
        &quote_server.base_url,
    );
    q_cfg.auth = ProviderAuth::QueryParam {
        name: "api_key".to_string(),
        value: "fake_fred_api_key_slow_drip".to_string(),
    };
    let q_adapter = MarketQuotesAdapter::new(
        bounded_http_client(2, deadline, false),
        q_cfg,
        RevocationBus::new(),
    )
    .unwrap();

    let mut f_cfg = FredProviderConfig::new("FRED Slow", &fred_server.base_url);
    f_cfg.auth = ProviderAuth::QueryParam {
        name: "api_key".to_string(),
        value: "fake_fred_api_key_slow_drip".to_string(),
    };
    let f_adapter = FredMacroAdapter::new(
        bounded_http_client(2, deadline, false),
        f_cfg,
        RevocationBus::new(),
    )
    .unwrap();

    let s_cfg = SecEdgarProviderConfig::new("SEC Slow", &sec_server.base_url);
    let s_adapter = SecEdgarAdapter::new(
        bounded_http_client(2, deadline, false),
        s_cfg,
        RevocationBus::new(),
    )
    .unwrap();

    let ctx = AdapterRequestContext::for_binding(principal("owner_fault"), "bnd_slow_1", 1, now);

    let t_start = Instant::now();
    let (q_env, f_env, s_env) = tokio::join!(
        q_adapter.fetch_quote(&ctx, "AAPL"),
        f_adapter.fetch_series(&ctx, "DGS10"),
        s_adapter.fetch_filings(&ctx, "AAPL", &SecFormType::ALL),
    );
    let elapsed = t_start.elapsed();
    let q_env = q_env.unwrap();
    let f_env = f_env.unwrap();
    let s_env = s_env.unwrap();

    assert!(
        elapsed < delay + Duration::from_millis(180),
        "end-to-end deadline must abort slow-drip before server delay completes (elapsed={elapsed:?})"
    );

    for (name, env_freshness, has_payload, diag_code) in [
        (
            "market_quotes",
            q_env.freshness_status,
            q_env.payload.is_some(),
            q_env.diagnostic_code.as_deref(),
        ),
        (
            "fred_macro",
            f_env.freshness_status,
            f_env.payload.is_some(),
            f_env.diagnostic_code.as_deref(),
        ),
        (
            "sec_edgar",
            s_env.freshness_status,
            s_env.payload.is_some(),
            s_env.diagnostic_code.as_deref(),
        ),
    ] {
        assert_eq!(
            env_freshness,
            EvidenceFreshnessStatus::Unavailable,
            "{name} must degrade to Unavailable on slow-drip deadline timeout"
        );
        assert!(!has_payload, "{name} must not emit a payload on timeout");
        assert_eq!(
            diag_code,
            Some("http_total_deadline_exceeded"),
            "{name} must emit http_total_deadline_exceeded"
        );
    }

    assert_envelope_redacted(&q_env, &["fake_fred_api_key_slow_drip"]);
    assert_envelope_redacted(&f_env, &["fake_fred_api_key_slow_drip"]);
    assert_envelope_redacted(&s_env, &["fake_fred_api_key_slow_drip"]);
}

// ---------------------------------------------------------------------------
// 3. HTTP 429 Rate Limits Exhausting Bounded Retries
// ---------------------------------------------------------------------------

#[tokio::test]
async fn http_429_rate_limits_exhaust_bounded_retries_and_degrade_unavailable() {
    let fixture = outage_fixture();
    let now = utc(fixture["reference_now"].as_str().unwrap());
    let secret = "fake_bearer_token_429_marker";

    let quotes_server =
        spawn_replay_server(vec![action_from_fixture(&fixture["rate_limit_429"])]).await;
    let fred_server =
        spawn_replay_server(vec![action_from_fixture(&fixture["rate_limit_429"])]).await;
    let sec_server =
        spawn_replay_server(vec![action_from_fixture(&fixture["rate_limit_429"])]).await;

    let max_retries = 2;
    let mut q_cfg = MarketQuotesProviderConfig::new(
        DEFAULT_MARKET_QUOTES_PROVIDER_ID,
        "Quotes 429",
        &quotes_server.base_url,
    );
    q_cfg.auth = ProviderAuth::Header {
        name: "Authorization".to_string(),
        value: format!("Bearer {secret}"),
    };
    let q_adapter = MarketQuotesAdapter::new(
        bounded_http_client(max_retries, Duration::from_secs(2), true),
        q_cfg,
        RevocationBus::new(),
    )
    .unwrap();

    let mut f_cfg = FredProviderConfig::new("FRED 429", &fred_server.base_url);
    f_cfg.auth = ProviderAuth::QueryParam {
        name: "api_key".to_string(),
        value: secret.to_string(),
    };
    let f_adapter = FredMacroAdapter::new(
        bounded_http_client(max_retries, Duration::from_secs(2), true),
        f_cfg,
        RevocationBus::new(),
    )
    .unwrap();

    let s_cfg = SecEdgarProviderConfig::new("SEC 429", &sec_server.base_url);
    let s_adapter = SecEdgarAdapter::new(
        bounded_http_client(max_retries, Duration::from_secs(2), true),
        s_cfg,
        RevocationBus::new(),
    )
    .unwrap();

    let ctx = AdapterRequestContext::for_binding(principal("owner_fault"), "bnd_429_1", 1, now);

    let q_env = q_adapter.fetch_quote(&ctx, "AAPL").await.unwrap();
    let f_env = f_adapter.fetch_series(&ctx, "DGS10").await.unwrap();
    let s_env = s_adapter
        .fetch_consensus_estimate(&ctx, "AAPL", Some("2026Q4"))
        .await
        .unwrap();

    assert_eq!(
        quotes_server.hits.load(Ordering::SeqCst),
        (max_retries + 1) as usize
    );
    assert_eq!(
        fred_server.hits.load(Ordering::SeqCst),
        (max_retries + 1) as usize
    );
    assert_eq!(
        sec_server.hits.load(Ordering::SeqCst),
        (max_retries + 1) as usize
    );

    assert_eq!(q_env.freshness_status, EvidenceFreshnessStatus::Unavailable);
    assert_eq!(q_env.diagnostic_code.as_deref(), Some("http_rate_limited"));
    assert!(q_env.payload.is_none());
    assert_envelope_redacted(&q_env, &[secret]);

    assert_eq!(f_env.freshness_status, EvidenceFreshnessStatus::Unavailable);
    assert_eq!(f_env.diagnostic_code.as_deref(), Some("http_rate_limited"));
    assert!(f_env.payload.is_none());
    assert_envelope_redacted(&f_env, &[secret]);

    assert_eq!(s_env.freshness_status, EvidenceFreshnessStatus::Unavailable);
    assert_eq!(s_env.diagnostic_code.as_deref(), Some("http_rate_limited"));
    assert!(s_env.payload.is_none());
    assert_envelope_redacted(&s_env, &[secret]);
}

// ---------------------------------------------------------------------------
// 4. Quote / OHLCV / FRED / SEC Schema Drift (Fail Closed, Zero Stale Fallback)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn schema_drift_across_quote_fred_and_sec_fails_closed_without_stale_fallback() {
    let drift = drift_fixture();
    let outage = outage_fixture();
    let t0 = utc(drift["reference_now"].as_str().unwrap());
    let t1 = utc(outage["stale_fallback_now"].as_str().unwrap());

    // A. Market Quotes drift cases: renamed field, missing required field, NaN, Infinity, duplicate key.
    let quote_cases = [
        (
            "renamed_field",
            drift["quote_renamed_field"].as_str().unwrap(),
        ),
        (
            "missing_required_field",
            drift["quote_missing_required_field"].as_str().unwrap(),
        ),
        (
            "non_finite_nan",
            drift["quote_non_finite_string"].as_str().unwrap(),
        ),
        (
            "non_finite_infinity",
            drift["quote_infinity_string"].as_str().unwrap(),
        ),
        (
            "duplicate_key",
            drift["quote_duplicate_key"].as_str().unwrap(),
        ),
    ];

    for (label, raw_json) in quote_cases {
        let server = spawn_replay_server(vec![json_ok_action(raw_json.to_string())]).await;
        let cfg = MarketQuotesProviderConfig::new(
            DEFAULT_MARKET_QUOTES_PROVIDER_ID,
            "Quotes Drift",
            &server.base_url,
        );
        let adapter = MarketQuotesAdapter::new(
            bounded_http_client(1, Duration::from_secs(2), false),
            cfg,
            RevocationBus::new(),
        )
        .unwrap();
        let ctx = AdapterRequestContext::for_binding(principal("owner_fault"), "bnd_drift", 1, t0);
        let env = adapter.fetch_quote(&ctx, "AAPL").await.unwrap();
        assert_eq!(
            env.freshness_status,
            EvidenceFreshnessStatus::Unavailable,
            "quote drift case {label} must fail closed to Unavailable"
        );
        assert!(
            env.payload.is_none(),
            "quote drift case {label} must not emit payload"
        );
        assert!(
            env.diagnostic_code
                .as_deref()
                .is_some_and(|c| c.starts_with("schema_drift_")),
            "quote drift case {label} expected schema_drift_* code, got {:?}",
            env.diagnostic_code
        );
    }

    // B. OHLCV unadjusted drift must fail closed.
    let ohlcv_server = spawn_replay_server(vec![json_ok_action(
        drift["ohlcv_unadjusted_drift"]
            .as_str()
            .unwrap()
            .to_string(),
    )])
    .await;
    let ohlcv_adapter = MarketQuotesAdapter::new(
        bounded_http_client(1, Duration::from_secs(2), false),
        MarketQuotesProviderConfig::new(
            DEFAULT_MARKET_QUOTES_PROVIDER_ID,
            "Quotes OHLCV Drift",
            &ohlcv_server.base_url,
        ),
        RevocationBus::new(),
    )
    .unwrap();
    let ctx = AdapterRequestContext::for_binding(principal("owner_fault"), "bnd_drift", 1, t0);
    let ohlcv_env = ohlcv_adapter.fetch_ohlcv_1y(&ctx, "AAPL").await.unwrap();
    assert_eq!(
        ohlcv_env.freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert!(ohlcv_env.payload.is_none());
    assert!(
        ohlcv_env
            .diagnostic_code
            .as_deref()
            .is_some_and(|c| c.starts_with("schema_drift_"))
    );

    // C. Schema drift must NEVER fall back to stale cache even when stale_cache_ttl is enabled.
    let no_stale_server = spawn_replay_server(vec![
        json_ok_action(outage["baseline_fresh_quote"].to_string()),
        json_ok_action(drift["quote_renamed_field"].as_str().unwrap().to_string()),
    ])
    .await;
    let mut no_stale_cfg = MarketQuotesProviderConfig::new(
        DEFAULT_MARKET_QUOTES_PROVIDER_ID,
        "Quotes No Stale On Drift",
        &no_stale_server.base_url,
    );
    no_stale_cfg.quote_cache_ttl = Duration::from_secs(60);
    no_stale_cfg.stale_cache_ttl = Some(Duration::from_secs(600));
    let no_stale_adapter = MarketQuotesAdapter::new(
        bounded_http_client(0, Duration::from_secs(2), false),
        no_stale_cfg,
        RevocationBus::new(),
    )
    .unwrap();
    let seeded = no_stale_adapter.fetch_quote(&ctx, "AAPL").await.unwrap();
    assert_eq!(seeded.freshness_status, EvidenceFreshnessStatus::Fresh);
    let ctx_later =
        AdapterRequestContext::for_binding(principal("owner_fault"), "bnd_drift", 1, t1);
    let drifted = no_stale_adapter
        .fetch_quote(&ctx_later, "AAPL")
        .await
        .unwrap();
    assert_eq!(
        drifted.freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert_eq!(drifted.cache_status, EvidenceCacheStatus::LiveFetch);
    assert!(drifted.payload.is_none());

    // D. FRED drift cases: renamed field, missing field, NaN, Infinity.
    let fred_cases = [
        (
            "fred_renamed_field",
            drift["fred_renamed_field"].as_str().unwrap(),
        ),
        (
            "fred_missing_required_field",
            drift["fred_missing_required_field"].as_str().unwrap(),
        ),
        (
            "fred_non_finite_string",
            drift["fred_non_finite_string"].as_str().unwrap(),
        ),
        (
            "fred_infinity_string",
            drift["fred_infinity_string"].as_str().unwrap(),
        ),
    ];
    for (label, raw_json) in fred_cases {
        let server = spawn_replay_server(vec![json_ok_action(raw_json.to_string())]).await;
        let adapter = FredMacroAdapter::new(
            bounded_http_client(1, Duration::from_secs(2), false),
            FredProviderConfig::new("FRED Drift", &server.base_url),
            RevocationBus::new(),
        )
        .unwrap();
        let env = adapter.fetch_series(&ctx, "DGS10").await.unwrap();
        assert_eq!(
            env.freshness_status,
            EvidenceFreshnessStatus::Unavailable,
            "FRED drift case {label} must fail closed"
        );
        assert!(env.payload.is_none());
        assert!(
            env.diagnostic_code
                .as_deref()
                .is_some_and(|c| c.starts_with("schema_drift_")),
            "FRED drift case {label} expected schema_drift_* code, got {:?}",
            env.diagnostic_code
        );
    }

    // E. SEC EDGAR filings & consensus drift cases.
    let sec_filings_cases = [
        (
            "sec_filings_renamed_field",
            drift["sec_filings_renamed_field"].as_str().unwrap(),
        ),
        (
            "sec_filings_missing_required_field",
            drift["sec_filings_missing_required_field"]
                .as_str()
                .unwrap(),
        ),
    ];
    for (label, raw_json) in sec_filings_cases {
        let server = spawn_replay_server(vec![json_ok_action(raw_json.to_string())]).await;
        let adapter = SecEdgarAdapter::new(
            bounded_http_client(1, Duration::from_secs(2), false),
            SecEdgarProviderConfig::new("SEC Filings Drift", &server.base_url),
            RevocationBus::new(),
        )
        .unwrap();
        let env = adapter
            .fetch_filings(&ctx, "AAPL", &SecFormType::ALL)
            .await
            .unwrap();
        assert_eq!(
            env.freshness_status,
            EvidenceFreshnessStatus::Unavailable,
            "SEC filings drift case {label} must fail closed"
        );
        assert!(env.payload.is_none());
        assert!(
            env.diagnostic_code
                .as_deref()
                .is_some_and(|c| c.starts_with("schema_drift_")),
            "SEC filings drift case {label} expected schema_drift_* code, got {:?}",
            env.diagnostic_code
        );
    }

    let sec_consensus_cases = [
        (
            "sec_consensus_non_finite_string",
            drift["sec_consensus_non_finite_string"].as_str().unwrap(),
        ),
        (
            "sec_consensus_renamed_field",
            drift["sec_consensus_renamed_field"].as_str().unwrap(),
        ),
    ];
    for (label, raw_json) in sec_consensus_cases {
        let server = spawn_replay_server(vec![json_ok_action(raw_json.to_string())]).await;
        let adapter = SecEdgarAdapter::new(
            bounded_http_client(1, Duration::from_secs(2), false),
            SecEdgarProviderConfig::new("SEC Consensus Drift", &server.base_url),
            RevocationBus::new(),
        )
        .unwrap();
        let env = adapter
            .fetch_consensus_estimate(&ctx, "AAPL", Some("2026Q4"))
            .await
            .unwrap();
        assert_eq!(
            env.freshness_status,
            EvidenceFreshnessStatus::Unavailable,
            "SEC consensus drift case {label} must fail closed"
        );
        assert!(env.payload.is_none());
        assert!(
            env.diagnostic_code
                .as_deref()
                .is_some_and(|c| c.starts_with("schema_drift_")),
            "SEC consensus drift case {label} expected schema_drift_* code, got {:?}",
            env.diagnostic_code
        );
    }
}

// ---------------------------------------------------------------------------
// 5. Outbound Network Blocking & Zero Synthetic Holdings Substitution
// ---------------------------------------------------------------------------

#[tokio::test]
async fn live_mode_blocks_non_loopback_http_and_never_substitutes_synthetic_holdings() {
    let fixture = outage_fixture();
    let now = utc(fixture["reference_now"].as_str().unwrap());

    // 1. Outbound non-loopback http:// and non-http schemes fail closed before any socket opens.
    let client = bounded_http_client(1, Duration::from_secs(1), false);
    for blocked_url in [
        "http://quotes.example.test/v1/quote?symbol=AAPL",
        "http://localhost:8080/v1/quote?symbol=AAPL",
        "file:///etc/hosts",
        "ftp://macro.example.test/fred",
    ] {
        let err = client
            .execute(&ReadOnlyRequest::get(blocked_url))
            .await
            .expect_err("non-loopback http or disallowed scheme must fail closed");
        assert!(
            matches!(err, HttpTransportError::DisallowedScheme { .. }),
            "expected DisallowedScheme for {blocked_url}, got {err:?}"
        );
        assert_eq!(err.attempts(), 0);
    }

    // 2. Fresh isolated LivePortfolioStore returns Unconfigured — never synthetic demo holdings.
    let temp_dir = std::env::temp_dir().join(format!(
        "terminalq-live-fault-store-{}-{}",
        std::process::id(),
        now.timestamp_nanos_opt().unwrap_or(0)
    ));
    std::fs::create_dir_all(&temp_dir).expect("create temp dir");
    let _cleanup = TempDirGuard(temp_dir.clone());
    let db_path = temp_dir.join("live_portfolio.sqlite3");

    let owner_id = principal("owner_fault");
    let store = LivePortfolioStore::open_for_owner(&db_path, owner_id.clone(), "Fault Test Owner")
        .await
        .expect("open isolated live portfolio store");
    let state = store
        .latest_import(&owner_id)
        .await
        .expect("query unconfigured live store");
    assert!(
        matches!(state, LiveBookQueryState::Unconfigured { .. }),
        "live store with no imported book must return Unconfigured, got {state:?}"
    );
    let state_json = serde_json::to_string(&state).unwrap();
    for synthetic_marker in ["121,890.05", "121890.05", "22.1%", "VOO", "NVDA"] {
        assert!(
            !state_json.contains(synthetic_marker),
            "unconfigured live portfolio state must not contain synthetic marker {synthetic_marker}"
        );
    }
    store.close().await;

    // 3. All-unavailable provider envelopes aggregated into a live Ledger emit explicit
    //    `warn` rows with empty baseline `entries` and zero synthetic demo figures.
    let server =
        spawn_replay_server(vec![action_from_fixture(&fixture["market_quotes_503"])]).await;
    let adapter = MarketQuotesAdapter::new(
        bounded_http_client(0, Duration::from_secs(2), false),
        MarketQuotesProviderConfig::new(
            DEFAULT_MARKET_QUOTES_PROVIDER_ID,
            "Quotes Outage",
            &server.base_url,
        ),
        RevocationBus::new(),
    )
    .unwrap();
    let ctx = AdapterRequestContext::for_binding(principal("owner_fault"), "bnd_fault_3", 1, now);
    let unavailable_env = adapter.fetch_quote(&ctx, "AAPL").await.unwrap();
    assert_eq!(
        unavailable_env.freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );

    let unavailable_id = unavailable_env.evidence_id.clone();
    let mut batch = LiveObservationBatch::new();
    batch.quotes.push(unavailable_env);
    let report = aggregate_conflict_ledger(&batch, &ConflictLedgerConfig::default(), now)
        .expect("aggregate unavailable live ledger");
    let artifact = report
        .to_ledger_artifact(
            "art_live_fault_01",
            "rm_live_fault_01",
            1,
            now,
            LedgerArtifactStatus::Current,
        )
        .expect("build live ledger artifact");
    assert!(artifact.invariants_hold());
    assert!(artifact.entries.is_empty());
    assert_eq!(artifact.conflict_count, 0);
    assert!(
        !artifact.provenance_entries.is_empty(),
        "unavailable observations must emit at least one provenance row"
    );
    assert!(
        artifact
            .provenance_entries
            .iter()
            .any(|row| row.evidence_ids.contains(&unavailable_id)),
        "unavailable quote evidence_id must be preserved in provenance_entries"
    );
    assert!(
        artifact
            .provenance_entries
            .iter()
            .all(|row| row.status == ProvenanceStatus::Warn),
        "unavailable observations must degrade to explicit warn rows"
    );
    let artifact_json = serde_json::to_string(&artifact).unwrap();
    for synthetic_marker in ["121,890.05", "121890.05", "22.1%", "VOO", "NVDA"] {
        assert!(
            !artifact_json.contains(synthetic_marker),
            "faulted live ledger artifact must not contain synthetic marker {synthetic_marker}"
        );
    }
}
