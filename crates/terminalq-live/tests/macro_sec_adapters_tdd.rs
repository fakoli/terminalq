#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use terminalq_domain::identity::PrincipalId;
use terminalq_finance::EvidenceSourceKind;
use terminalq_live::adapters::{
    AdapterRequestContext, DEFAULT_CONSENSUS_STALENESS_THRESHOLD, DEFAULT_FRED_PROVIDER_ID,
    DEFAULT_FRED_SERIES, DEFAULT_SEC_EDGAR_PROVIDER_ID, EvidenceCacheStatus,
    EvidenceFreshnessStatus, FredAdapterError, FredMacroAdapter, FredParseError,
    FredProviderConfig, LiveProviderKind, ProviderAuth, SecEdgarAdapter, SecEdgarAdapterError,
    SecEdgarParseError, SecEdgarProviderConfig, SecFormType, parse_fred_series_json,
    parse_sec_consensus_json, parse_sec_filings_json, validate_accession_number, validate_cik,
    validate_fred_series_id,
};
use terminalq_live::{BoundedHttpClient, HttpClientConfig, RevocationBus, RevocationReason};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

#[derive(Clone)]
enum MockAction {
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

struct MockServer {
    base_url: String,
    hits: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_mock_server(actions: Vec<MockAction>) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback mock server");
    let addr = listener.local_addr().expect("mock server addr");
    let queue = Arc::new(Mutex::new(VecDeque::from(actions)));
    let hits = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(Mutex::new(Vec::new()));

    let q_clone = Arc::clone(&queue);
    let hits_clone = Arc::clone(&hits);
    let reqs_clone = Arc::clone(&requests);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let q = Arc::clone(&q_clone);
            let h = Arc::clone(&hits_clone);
            let reqs = Arc::clone(&reqs_clone);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n > 0 {
                    let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                    reqs.lock().await.push(raw);
                }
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
                    MockAction::Response {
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
                    MockAction::SlowDrip {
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

    MockServer {
        base_url: format!("http://{addr}"),
        hits,
        requests,
        handle,
    }
}

fn json_ok(body: impl Into<String>) -> MockAction {
    MockAction::Response {
        status_line: "200 OK".to_string(),
        headers: vec![("Content-Type".to_string(), "application/json".to_string())],
        body: body.into().into_bytes(),
    }
}

fn status_response(status_line: &str, body: &str) -> MockAction {
    MockAction::Response {
        status_line: status_line.to_string(),
        headers: vec![("Content-Type".to_string(), "text/plain".to_string())],
        body: body.as_bytes().to_vec(),
    }
}

fn ts(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339)
        .expect("valid test timestamp")
        .with_timezone(&Utc)
}

fn principal(id: &str) -> PrincipalId {
    PrincipalId::parse(id).expect("valid test principal")
}

fn fast_http_client(max_retries: u32) -> BoundedHttpClient {
    let config = HttpClientConfig {
        connect_timeout: Duration::from_secs(2),
        total_deadline: Duration::from_secs(5),
        max_response_bytes: 256 * 1024,
        max_retries,
        initial_backoff: Duration::from_millis(10),
        max_backoff: Duration::from_millis(25),
        allow_loopback_http: true,
        retry_rate_limit_429: false,
        user_agent: "terminalq-live-test/0.1".to_string(),
    };
    BoundedHttpClient::new(config).expect("bounded http client")
}

fn sample_fred_json(series_id: &str, obs_time: &str, latest_val: &str) -> String {
    format!(
        r#"{{
            "series_id": "{series_id}",
            "units": "Percent",
            "frequency": "Daily",
            "observation_time": "{obs_time}",
            "observations": [
                {{"date": "2026-12-18", "value": "4.10"}},
                {{"date": "2026-12-19", "value": "{latest_val}"}}
            ]
        }}"#
    )
}

fn sample_sec_filings_json(symbol: &str, obs_time: &str) -> String {
    format!(
        r#"{{
            "symbol": "{symbol}",
            "cik": "320193",
            "observation_time": "{obs_time}",
            "filings": [
                {{
                    "accession_number": "0000320193-25-000121",
                    "form_type": "10-K",
                    "filing_date": "2026-11-01",
                    "report_date": "2026-09-26",
                    "document_locator": "https://www.sec.gov/Archives/edgar/data/320193/000032019325000121/aapl-20260926.htm",
                    "sections": [
                        {{
                            "section_id": "revenue",
                            "title": "Item 7 - Revenue & Margin Analysis",
                            "page": 32,
                            "locator": "https://www.sec.gov/Archives/edgar/data/320193/000032019325000121/aapl-20260926.htm#item7-rev"
                        }},
                        {{
                            "section_id": "risk-factors",
                            "title": "Item 1A - Risk Factors",
                            "page": 8,
                            "locator": "/Archives/edgar/data/320193/000032019325000121/aapl-20260926.htm#item1a"
                        }}
                    ]
                }},
                {{
                    "accession_number": "0000320193-26-000014",
                    "form_type": "10-Q",
                    "filing_date": "2026-12-05",
                    "report_date": "2026-11-30",
                    "sections": []
                }},
                {{
                    "accession_number": "0000320193-26-000022",
                    "form_type": "8-K",
                    "filing_date": "2026-12-15",
                    "sections": [
                        {{
                            "section_id": "item-2.02",
                            "title": "Results of Operations",
                            "page": 1,
                            "locator": "/Archives/edgar/data/320193/000032019326000022/form8k.htm#item202"
                        }}
                    ]
                }}
            ]
        }}"#
    )
}

fn sample_consensus_json(symbol: &str, fiscal_period: &str, estimate_as_of: &str) -> String {
    format!(
        r#"{{
            "symbol": "{symbol}",
            "fiscal_period": "{fiscal_period}",
            "currency": "USD",
            "eps_estimate": 2.48,
            "revenue_estimate": 124500000000.0,
            "analyst_count": 28,
            "estimate_as_of": "{estimate_as_of}"
        }}"#
    )
}

// ---------------------------------------------------------------------------
// FRED Macro Adapter Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fred_retrieves_all_configured_series_and_strips_credentials() {
    let now = ts("2026-12-20T22:00:00Z");
    let server = spawn_mock_server(vec![
        json_ok(sample_fred_json("DGS10", "2026-12-19T21:00:00Z", "4.02")),
        json_ok(sample_fred_json("DFF", "2026-12-19T21:00:00Z", "4.33")),
        json_ok(sample_fred_json(
            "DTWEXBGS",
            "2026-12-19T21:00:00Z",
            "126.45",
        )),
    ])
    .await;

    let secret_key = "fred_live_secret_token_9876543210";
    let mut cfg = FredProviderConfig::new("FRED Macro Series", &server.base_url);
    cfg.auth = ProviderAuth::QueryParam {
        name: "api_key".to_string(),
        value: secret_key.to_string(),
    };
    assert_eq!(cfg.provider_id, DEFAULT_FRED_PROVIDER_ID);

    let bus = RevocationBus::new();
    let adapter = FredMacroAdapter::new(fast_http_client(1), cfg, bus).expect("fred adapter");
    assert_eq!(adapter.configured_series(), DEFAULT_FRED_SERIES);

    let ctx = AdapterRequestContext::for_binding(principal("owner_1"), "bnd_fred_1", 1, now);
    let envelopes = adapter
        .fetch_configured_series(&ctx)
        .await
        .expect("fetch configured series");

    assert_eq!(envelopes.len(), 3);
    let expected = [("DGS10", 4.02), ("DFF", 4.33), ("DTWEXBGS", 126.45)];
    for (env, (series_id, expected_val)) in envelopes.iter().zip(expected.iter()) {
        assert_eq!(env.provider_id, DEFAULT_FRED_PROVIDER_ID);
        assert_eq!(env.provider_kind, LiveProviderKind::MacroFred);
        assert_eq!(env.source_kind, EvidenceSourceKind::MarketData);
        assert_eq!(env.freshness_status, EvidenceFreshnessStatus::Fresh);
        assert_eq!(env.cache_status, EvidenceCacheStatus::LiveFetch);
        assert_eq!(env.observation_time, Some(ts("2026-12-19T21:00:00Z")));
        assert_eq!(env.retrieved_at, now);
        assert_eq!(env.staleness_seconds, Some(25 * 3600));
        assert!(env.diagnostic_code.is_none());

        // Credentials must be completely stripped from locator and query metadata.
        assert!(!env.locator.contains(secret_key));
        assert!(!env.locator.contains("api_key"));
        assert!(!env.locator.contains('?'));
        assert!(!env.query.contains(secret_key));
        assert!(!env.query.contains("api_key"));
        assert!(env.query.contains(&format!("series_id={series_id}")));

        let payload = env.payload.as_ref().expect("fred payload present");
        assert_eq!(payload.series_id, *series_id);
        assert!((payload.latest_value - expected_val).abs() < 1e-9);
        assert_eq!(payload.observations.len(), 2);
    }

    // Confirm the wire request actually sent the credential query param.
    let raw_reqs = server.requests.lock().await;
    assert_eq!(raw_reqs.len(), 3);
    assert!(raw_reqs[0].contains(secret_key));
}

#[tokio::test]
async fn fred_rejects_unconfigured_series_and_invalid_series_ids() {
    let server = spawn_mock_server(vec![json_ok(sample_fred_json(
        "DGS10",
        "2026-12-19T21:00:00Z",
        "4.02",
    ))])
    .await;
    let cfg = FredProviderConfig::new("FRED Macro Series", &server.base_url);
    let adapter = FredMacroAdapter::new(fast_http_client(0), cfg, RevocationBus::new())
        .expect("fred adapter");
    let ctx =
        AdapterRequestContext::without_binding(principal("owner_1"), 1, ts("2026-12-20T22:00:00Z"));

    let err = adapter
        .fetch_series(&ctx, "UNRATE")
        .await
        .expect_err("unconfigured series rejected");
    assert!(matches!(
        err,
        FredAdapterError::UnconfiguredSeries { series_id } if series_id == "UNRATE"
    ));

    let err_bad = adapter
        .fetch_series(&ctx, "10-BAD!")
        .await
        .expect_err("invalid series ID rejected");
    assert!(matches!(err_bad, FredAdapterError::InvalidSeriesId { .. }));
    assert_eq!(server.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn fred_flags_stale_observations_outside_freshness_window() {
    let now = ts("2026-12-25T22:00:00Z");
    let server = spawn_mock_server(vec![json_ok(sample_fred_json(
        "DGS10",
        "2026-12-19T21:00:00Z",
        "4.02",
    ))])
    .await;

    let mut cfg = FredProviderConfig::new("FRED Macro Series", &server.base_url);
    cfg.freshness_window = Duration::from_secs(24 * 60 * 60);
    let adapter = FredMacroAdapter::new(fast_http_client(0), cfg, RevocationBus::new())
        .expect("fred adapter");
    let ctx = AdapterRequestContext::without_binding(principal("owner_1"), 1, now);

    let env = adapter
        .fetch_series(&ctx, "DGS10")
        .await
        .expect("stale envelope");
    assert_eq!(env.freshness_status, EvidenceFreshnessStatus::Stale);
    assert_eq!(
        env.diagnostic_code.as_deref(),
        Some("macro_observation_stale")
    );
    assert!(env.staleness_seconds.unwrap() > 24 * 3600);
    assert!(env.payload.is_some());
}

#[tokio::test]
async fn fred_rejects_unexpected_fields_duplicate_keys_and_non_finite_values() {
    let now = ts("2026-12-20T22:00:00Z");
    let bad_payloads = vec![
        // Unexpected top-level field
        json_ok(
            r#"{
                "series_id": "DGS10",
                "unexpected_field": 123,
                "observations": [{"date": "2026-12-19", "value": "4.02"}]
            }"#,
        ),
        // Unexpected nested field
        json_ok(
            r#"{
                "series_id": "DGS10",
                "observations": [{"date": "2026-12-19", "value": "4.02", "extra": true}]
            }"#,
        ),
        // Non-finite NaN string
        json_ok(
            r#"{
                "series_id": "DGS10",
                "observations": [{"date": "2026-12-19", "value": "NaN"}]
            }"#,
        ),
        // Non-finite Infinity string
        json_ok(
            r#"{
                "series_id": "DGS10",
                "observations": [{"date": "2026-12-19", "value": "Infinity"}]
            }"#,
        ),
        // Missing FRED dot value "."
        json_ok(
            r#"{
                "series_id": "DGS10",
                "observations": [{"date": "2026-12-19", "value": "."}]
            }"#,
        ),
        // Duplicate JSON key
        json_ok(
            r#"{
                "series_id": "DGS10",
                "series_id": "DGS10",
                "observations": [{"date": "2026-12-19", "value": "4.02"}]
            }"#,
        ),
    ];

    let server = spawn_mock_server(bad_payloads).await;
    let cfg = FredProviderConfig::new("FRED Macro Series", &server.base_url);
    let adapter = FredMacroAdapter::new(fast_http_client(0), cfg, RevocationBus::new())
        .expect("fred adapter");

    for i in 0..6 {
        let ctx = AdapterRequestContext::without_binding(principal("owner_1"), i + 1, now);
        let env = adapter
            .fetch_series(&ctx, "DGS10")
            .await
            .expect("schema drift yields unavailable envelope");
        assert_eq!(env.freshness_status, EvidenceFreshnessStatus::Unavailable);
        assert!(env.observation_time.is_none());
        assert!(env.payload.is_none());
        assert!(env.staleness_seconds.is_none());
        assert!(
            env.diagnostic_code
                .as_deref()
                .unwrap_or("")
                .starts_with("schema_drift_"),
            "case {i}: unexpected diagnostic_code {:?}",
            env.diagnostic_code
        );
    }
}

#[tokio::test]
async fn fred_cache_partitioning_revocation_and_credential_free_error_diagnostics() {
    let now = ts("2026-12-20T22:00:00Z");
    let secret_key = "fred_super_secret_key_xyz987";
    let server = spawn_mock_server(vec![
        json_ok(sample_fred_json("DFF", "2026-12-19T21:00:00Z", "4.33")),
        status_response("401 Unauthorized", "invalid api_key"),
    ])
    .await;

    let mut cfg = FredProviderConfig::new("FRED Macro Series", &server.base_url);
    cfg.auth = ProviderAuth::QueryParam {
        name: "api_key".to_string(),
        value: secret_key.to_string(),
    };
    let bus = RevocationBus::new();
    let adapter =
        FredMacroAdapter::new(fast_http_client(0), cfg, Arc::clone(&bus)).expect("fred adapter");

    let ctx_a = AdapterRequestContext::for_binding(principal("owner_a"), "bnd_fred_a", 1, now);
    let first = adapter.fetch_series(&ctx_a, "DFF").await.expect("live");
    assert_eq!(first.cache_status, EvidenceCacheStatus::LiveFetch);
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);

    // Same partition hits cache with zero extra HTTP calls.
    let second = adapter
        .fetch_series(&ctx_a, "DFF")
        .await
        .expect("cache hit");
    assert_eq!(second.cache_status, EvidenceCacheStatus::CacheHit);
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);

    // Distinct principal does not share cache and sees 401 -> Unavailable without leaking secret.
    let ctx_b = AdapterRequestContext::for_binding(principal("owner_b"), "bnd_fred_b", 1, now);
    let b_env = adapter.fetch_series(&ctx_b, "DFF").await.expect("401");
    assert_eq!(b_env.freshness_status, EvidenceFreshnessStatus::Unavailable);
    assert_eq!(server.hits.load(Ordering::SeqCst), 2);
    let diag = b_env.diagnostic_summary.as_deref().unwrap_or("");
    assert!(!diag.contains(secret_key));
    assert!(!b_env.locator.contains(secret_key));
    assert!(!b_env.query.contains(secret_key));

    // Revoking owner_a's binding immediately blocks cached access.
    bus.revoke_service_binding("bnd_fred_a", now);
    let revoked = adapter
        .fetch_series(&ctx_a, "DFF")
        .await
        .expect_err("revoked binding denied");
    assert!(matches!(
        revoked,
        FredAdapterError::Revoked {
            reason: RevocationReason::ServiceBindingRevoked { .. }
        }
    ));
}

#[test]
fn fred_parser_unit_edge_cases() {
    let now = ts("2026-12-20T22:00:00Z");
    assert_eq!(validate_fred_series_id(" dgs10 ").unwrap(), "DGS10");
    assert!(validate_fred_series_id("").is_err());

    // Numeric JSON values and negative macro spreads are accepted when finite;
    // omitted observation_time derives deterministic UTC midnight from latest date.
    let payload = parse_fred_series_json(
        r#"{
            "series_id": "T10Y2Y",
            "observations": [
                {"date": "2026-12-18", "value": -0.15},
                {"date": "2026-12-19", "value": 0.05}
            ]
        }"#,
        "T10Y2Y",
        now,
    )
    .expect("valid negative/numeric payload");
    assert_eq!(payload.observation_time, ts("2026-12-19T00:00:00Z"));
    assert!((payload.latest_value - 0.05).abs() < 1e-9);

    // Non-increasing dates rejected.
    let err = parse_fred_series_json(
        r#"{
            "series_id": "DGS10",
            "observations": [
                {"date": "2026-12-19", "value": "4.02"},
                {"date": "2026-12-19", "value": "4.05"}
            ]
        }"#,
        "DGS10",
        now,
    )
    .expect_err("duplicate dates rejected");
    assert!(matches!(err, FredParseError::SchemaDrift { .. }));

    // Historical observation carrying a current explicit observation_time must be rejected
    // so stale macro values cannot masquerade as fresh evidence.
    let err_stale_mask = parse_fred_series_json(
        r#"{
            "series_id": "DGS10",
            "observation_time": "2026-12-20T21:00:00Z",
            "observations": [
                {"date": "2020-01-01", "value": "1.88"}
            ]
        }"#,
        "DGS10",
        now,
    )
    .expect_err("mismatched explicit observation_time rejected");
    assert!(matches!(err_stale_mask, FredParseError::SchemaDrift { .. }));

    // Omitted observation_time with tomorrow's date exceeds future-skew bound.
    let early_now = ts("2026-12-20T00:05:00Z");
    let err_future_derived = parse_fred_series_json(
        r#"{
            "series_id": "DGS10",
            "observations": [
                {"date": "2026-12-21", "value": "4.02"}
            ]
        }"#,
        "DGS10",
        early_now,
    )
    .expect_err("future derived observation_time rejected");
    assert!(matches!(
        err_future_derived,
        FredParseError::SchemaDrift { .. }
    ));
}

// ---------------------------------------------------------------------------
// SEC EDGAR Filings & Consensus Adapter Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sec_edgar_retrieves_filings_and_consensus_with_closed_schema_validation() {
    let now = ts("2026-12-20T22:00:00Z");
    let server = spawn_mock_server(vec![
        json_ok(sample_sec_filings_json("AAPL", "2026-12-20T21:30:00Z")),
        json_ok(sample_consensus_json(
            "AAPL",
            "FY2026Q4",
            "2026-12-10T16:00:00Z",
        )),
    ])
    .await;

    let cfg = SecEdgarProviderConfig::new("SEC EDGAR Filings & Consensus", &server.base_url);
    assert_eq!(cfg.provider_id, DEFAULT_SEC_EDGAR_PROVIDER_ID);
    assert_eq!(
        cfg.consensus_freshness_window,
        DEFAULT_CONSENSUS_STALENESS_THRESHOLD
    );

    let adapter = SecEdgarAdapter::new(fast_http_client(1), cfg, RevocationBus::new())
        .expect("sec edgar adapter");
    let ctx = AdapterRequestContext::without_binding(principal("owner_1"), 1, now);

    // Fetch 10-K, 10-Q, 8-K filings.
    let filings_env = adapter
        .fetch_filings(&ctx, "aapl", &[])
        .await
        .expect("filings envelope");
    assert_eq!(filings_env.provider_id, DEFAULT_SEC_EDGAR_PROVIDER_ID);
    assert_eq!(filings_env.provider_kind, LiveProviderKind::SecEdgar);
    assert_eq!(filings_env.source_kind, EvidenceSourceKind::Filing);
    assert_eq!(filings_env.freshness_status, EvidenceFreshnessStatus::Fresh);
    assert_eq!(filings_env.cache_status, EvidenceCacheStatus::LiveFetch);
    assert_eq!(
        filings_env.observation_time,
        Some(ts("2026-12-20T21:30:00Z"))
    );
    assert_eq!(filings_env.retrieved_at, now);

    let filings_payload = filings_env.payload.as_ref().expect("filings payload");
    assert_eq!(filings_payload.symbol, "AAPL");
    assert_eq!(filings_payload.cik, "0000320193");
    assert_eq!(filings_payload.filings.len(), 3);
    assert_eq!(filings_payload.filings[0].form_type, SecFormType::Form10K);
    assert_eq!(
        filings_payload.filings[0].accession_number,
        "0000320193-25-000121"
    );
    assert_eq!(filings_payload.filings[0].sections.len(), 2);
    assert_eq!(filings_payload.filings[0].sections[0].page, Some(32));
    assert_eq!(filings_payload.filings[1].form_type, SecFormType::Form10Q);
    assert_eq!(filings_payload.filings[2].form_type, SecFormType::Form8K);

    // Fetch fresh consensus estimate (10 days old < 30 days).
    let consensus_env = adapter
        .fetch_consensus_estimate(&ctx, "AAPL", Some("FY2026Q4"))
        .await
        .expect("consensus envelope");
    assert_eq!(consensus_env.provider_kind, LiveProviderKind::SecEdgar);
    assert_eq!(consensus_env.source_kind, EvidenceSourceKind::MarketData);
    assert_eq!(
        consensus_env.freshness_status,
        EvidenceFreshnessStatus::Fresh
    );
    assert_eq!(
        consensus_env.observation_time,
        Some(ts("2026-12-10T16:00:00Z"))
    );
    let est = consensus_env.payload.as_ref().expect("consensus payload");
    assert_eq!(est.symbol, "AAPL");
    assert_eq!(est.fiscal_period, "FY2026Q4");
    assert_eq!(est.currency, "USD");
    assert!((est.eps_estimate - 2.48).abs() < 1e-9);
    assert_eq!(est.analyst_count, Some(28));
}

#[tokio::test]
async fn sec_edgar_marks_consensus_estimates_older_than_30_days_as_stale() {
    let now = ts("2026-12-20T22:00:00Z");
    // Exactly 30 days + 1 second old -> Stale!
    let stale_as_of = "2026-11-20T21:59:59Z";
    // Exactly 30 days old -> Fresh!
    let boundary_fresh_as_of = "2026-11-20T22:00:00Z";

    let server = spawn_mock_server(vec![
        json_ok(sample_consensus_json("AAPL", "FY2026Q4", stale_as_of)),
        json_ok(sample_consensus_json(
            "MSFT",
            "FY2026Q4",
            boundary_fresh_as_of,
        )),
    ])
    .await;

    let cfg = SecEdgarProviderConfig::new("SEC EDGAR Filings & Consensus", &server.base_url);
    let adapter = SecEdgarAdapter::new(fast_http_client(0), cfg, RevocationBus::new())
        .expect("sec edgar adapter");
    let ctx = AdapterRequestContext::without_binding(principal("owner_1"), 1, now);

    let stale_env = adapter
        .fetch_consensus_estimate(&ctx, "AAPL", Some("FY2026Q4"))
        .await
        .expect("stale consensus");
    assert_eq!(stale_env.freshness_status, EvidenceFreshnessStatus::Stale);
    assert_eq!(
        stale_env.diagnostic_code.as_deref(),
        Some("consensus_stale")
    );
    assert_eq!(stale_env.staleness_seconds, Some(30 * 86_400 + 1));
    assert!(stale_env.payload.is_some());

    let fresh_env = adapter
        .fetch_consensus_estimate(&ctx, "MSFT", Some("FY2026Q4"))
        .await
        .expect("boundary fresh consensus");
    assert_eq!(fresh_env.freshness_status, EvidenceFreshnessStatus::Fresh);
    assert_eq!(fresh_env.staleness_seconds, Some(30 * 86_400));
    assert!(fresh_env.diagnostic_code.is_none());
}

#[tokio::test]
async fn sec_edgar_retries_transient_503_and_degrades_unavailable_on_outage_without_synthetic_fallback()
 {
    let now = ts("2026-12-20T22:00:00Z");
    let server = spawn_mock_server(vec![
        // First call: 503 then 200 -> succeeds via bounded retry.
        status_response("503 Service Unavailable", "upstream busy"),
        json_ok(sample_sec_filings_json("AAPL", "2026-12-20T21:30:00Z")),
        // Second call (distinct symbol): persistent 503 across all attempts -> Unavailable.
        status_response("503 Service Unavailable", "still down"),
    ])
    .await;

    let cfg = SecEdgarProviderConfig::new("SEC EDGAR Filings & Consensus", &server.base_url);
    let adapter = SecEdgarAdapter::new(fast_http_client(2), cfg, RevocationBus::new())
        .expect("sec edgar adapter");
    let ctx = AdapterRequestContext::without_binding(principal("owner_1"), 1, now);

    let recovered = adapter
        .fetch_filings(
            &ctx,
            "AAPL",
            &[
                SecFormType::Form10K,
                SecFormType::Form10Q,
                SecFormType::Form8K,
            ],
        )
        .await
        .expect("recovered after retry");
    assert_eq!(recovered.freshness_status, EvidenceFreshnessStatus::Fresh);
    assert_eq!(server.hits.load(Ordering::SeqCst), 2);

    // Outage on NVDA: 1 initial attempt + 2 retries = 3 hits -> explicit Unavailable, zero synthetic filings.
    let outage = adapter
        .fetch_filings(&ctx, "NVDA", &[SecFormType::Form10K])
        .await
        .expect("unavailable envelope on outage");
    assert_eq!(
        outage.freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert!(outage.observation_time.is_none());
    assert!(outage.payload.is_none());
    assert!(outage.staleness_seconds.is_none());
    assert_eq!(outage.diagnostic_code.as_deref(), Some("http_server_error"));
    assert_eq!(server.hits.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn sec_edgar_enforces_total_deadline_timeout_and_zero_retry_on_4xx() {
    let now = ts("2026-12-20T22:00:00Z");
    let server = spawn_mock_server(vec![
        MockAction::SlowDrip {
            status_line: "200 OK".to_string(),
            delay: Duration::from_millis(600),
            body: sample_sec_filings_json("AAPL", "2026-12-20T21:30:00Z").into_bytes(),
        },
        status_response("403 Forbidden", "blocked"),
    ])
    .await;

    let http_cfg = HttpClientConfig {
        connect_timeout: Duration::from_millis(150),
        total_deadline: Duration::from_millis(250),
        max_response_bytes: 64 * 1024,
        max_retries: 2,
        initial_backoff: Duration::from_millis(10),
        max_backoff: Duration::from_millis(20),
        allow_loopback_http: true,
        retry_rate_limit_429: false,
        user_agent: "terminalq-live-test/0.1".to_string(),
    };
    let http = BoundedHttpClient::new(http_cfg).expect("tight deadline client");
    let cfg = SecEdgarProviderConfig::new("SEC EDGAR Filings & Consensus", &server.base_url);
    let adapter = SecEdgarAdapter::new(http, cfg, RevocationBus::new()).expect("sec edgar adapter");
    let ctx = AdapterRequestContext::without_binding(principal("owner_1"), 1, now);

    // Timeout degrades cleanly to Unavailable.
    let timed_out = adapter
        .fetch_filings(&ctx, "AAPL", &[SecFormType::Form10K])
        .await
        .expect("timeout yields unavailable");
    assert_eq!(
        timed_out.freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert!(timed_out.payload.is_none());
    assert_eq!(
        timed_out.diagnostic_code.as_deref(),
        Some("http_total_deadline_exceeded")
    );

    let hits_before_403 = server.hits.load(Ordering::SeqCst);
    let forbidden = adapter
        .fetch_filings(&ctx, "MSFT", &[SecFormType::Form10K])
        .await
        .expect("403 yields unavailable");
    assert_eq!(
        forbidden.freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert!(forbidden.payload.is_none());
    // 403 must incur zero retries.
    assert_eq!(server.hits.load(Ordering::SeqCst), hits_before_403 + 1);
}

#[tokio::test]
async fn sec_edgar_auth_partitioned_cache_and_policy_revocation() {
    let now = ts("2026-12-20T22:00:00Z");
    let server = spawn_mock_server(vec![
        json_ok(sample_sec_filings_json("AAPL", "2026-12-20T21:30:00Z")),
        json_ok(sample_sec_filings_json("AAPL", "2026-12-20T21:35:00Z")),
    ])
    .await;

    let bus = RevocationBus::new();
    let cfg = SecEdgarProviderConfig::new("SEC EDGAR Filings & Consensus", &server.base_url);
    let adapter = SecEdgarAdapter::new(fast_http_client(0), cfg, Arc::clone(&bus))
        .expect("sec edgar adapter");

    let ctx_v1 = AdapterRequestContext::without_binding(principal("owner_1"), 1, now);
    let first = adapter
        .fetch_filings(
            &ctx_v1,
            "AAPL",
            &[
                SecFormType::Form10K,
                SecFormType::Form10Q,
                SecFormType::Form8K,
            ],
        )
        .await
        .expect("live fetch");
    assert_eq!(first.cache_status, EvidenceCacheStatus::LiveFetch);
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);

    // Same principal/policy hits cache.
    let cached = adapter
        .fetch_filings(
            &ctx_v1,
            "AAPL",
            &[
                SecFormType::Form8K,
                SecFormType::Form10K,
                SecFormType::Form10Q,
            ],
        )
        .await
        .expect("canonical form order hits cache");
    assert_eq!(cached.cache_status, EvidenceCacheStatus::CacheHit);
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);

    // Different principal does not share cache.
    let ctx_other = AdapterRequestContext::without_binding(principal("owner_2"), 1, now);
    let other = adapter
        .fetch_filings(&ctx_other, "AAPL", &[])
        .await
        .expect("distinct principal live fetch");
    assert_eq!(other.cache_status, EvidenceCacheStatus::LiveFetch);
    assert_eq!(server.hits.load(Ordering::SeqCst), 2);

    // Advancing policy version for owner_1 immediately revokes v1.
    bus.advance_policy_version(&principal("owner_1"), 2, now);
    let revoked = adapter
        .fetch_filings(&ctx_v1, "AAPL", &[])
        .await
        .expect_err("superseded policy version rejected");
    assert!(matches!(
        revoked,
        SecEdgarAdapterError::Revoked {
            reason: RevocationReason::PolicyVersionSuperseded { .. }
        }
    ));
}

#[test]
fn sec_edgar_closed_schema_parser_rejects_drift_and_credentialed_locators() {
    let now = ts("2026-12-20T22:00:00Z");

    assert_eq!(
        validate_accession_number("0000320193-25-000121").unwrap(),
        "0000320193-25-000121"
    );
    assert!(validate_accession_number("320193-25-000121").is_err());
    assert_eq!(validate_cik("320193").unwrap(), "0000320193");
    assert!(validate_cik("0000000000").is_err());

    // Unknown field in filing rejected.
    let err_unknown = parse_sec_filings_json(
        r#"{
            "symbol": "AAPL",
            "cik": "320193",
            "observation_time": "2026-12-20T21:30:00Z",
            "unexpected": true,
            "filings": []
        }"#,
        "AAPL",
        &SecFormType::ALL,
        now,
    )
    .expect_err("unknown field rejected");
    assert!(matches!(err_unknown, SecEdgarParseError::MalformedJson));

    // Credentialed locator in section rejected.
    let err_cred = parse_sec_filings_json(
        r#"{
            "symbol": "AAPL",
            "cik": "320193",
            "observation_time": "2026-12-20T21:30:00Z",
            "filings": [
                {
                    "accession_number": "0000320193-25-000121",
                    "form_type": "10-K",
                    "filing_date": "2026-11-01",
                    "sections": [
                        {
                            "section_id": "revenue",
                            "title": "Revenue",
                            "page": 10,
                            "locator": "https://www.sec.gov/Archives/aapl.htm?api_key=secret123"
                        }
                    ]
                }
            ]
        }"#,
        "AAPL",
        &SecFormType::ALL,
        now,
    )
    .expect_err("credentialed locator rejected");
    assert!(matches!(err_cred, SecEdgarParseError::SchemaDrift { .. }));

    // Credentialed network-path reference (`//user:pass@...`) in document_locator rejected.
    let err_netpath_doc = parse_sec_filings_json(
        r#"{
            "symbol": "AAPL",
            "cik": "320193",
            "observation_time": "2026-12-20T21:30:00Z",
            "filings": [
                {
                    "accession_number": "0000320193-25-000121",
                    "form_type": "10-K",
                    "filing_date": "2026-11-01",
                    "document_locator": "//user:secret@sec.example.test/Archives/aapl.htm",
                    "sections": []
                }
            ]
        }"#,
        "AAPL",
        &SecFormType::ALL,
        now,
    )
    .expect_err("network-path document_locator rejected");
    assert!(matches!(
        err_netpath_doc,
        SecEdgarParseError::SchemaDrift { .. }
    ));

    // Backslash network-path variant (`/\user:pass@...`) in section.locator rejected.
    let err_backslash_sec = parse_sec_filings_json(
        r#"{
            "symbol": "AAPL",
            "cik": "320193",
            "observation_time": "2026-12-20T21:30:00Z",
            "filings": [
                {
                    "accession_number": "0000320193-25-000121",
                    "form_type": "10-K",
                    "filing_date": "2026-11-01",
                    "sections": [
                        {
                            "section_id": "revenue",
                            "title": "Revenue",
                            "page": 10,
                            "locator": "/\\user:secret@sec.example.test/Archives/aapl.htm"
                        }
                    ]
                }
            ]
        }"#,
        "AAPL",
        &SecFormType::ALL,
        now,
    )
    .expect_err("backslash network-path section locator rejected");
    assert!(matches!(
        err_backslash_sec,
        SecEdgarParseError::SchemaDrift { .. }
    ));

    // Relative filing locator embedding a secret-shaped path segment or credential fragment rejected.
    let err_rel_secret = parse_sec_filings_json(
        r#"{
            "symbol": "AAPL",
            "cik": "320193",
            "observation_time": "2026-12-20T21:30:00Z",
            "filings": [
                {
                    "accession_number": "0000320193-25-000121",
                    "form_type": "10-K",
                    "filing_date": "2026-11-01",
                    "document_locator": "/Archives/edgar/sk-live123456",
                    "sections": []
                }
            ]
        }"#,
        "AAPL",
        &SecFormType::ALL,
        now,
    )
    .expect_err("secret-shaped relative path segment rejected");
    assert!(matches!(
        err_rel_secret,
        SecEdgarParseError::SchemaDrift { .. }
    ));

    let err_rel_frag = parse_sec_filings_json(
        r#"{
            "symbol": "AAPL",
            "cik": "320193",
            "observation_time": "2026-12-20T21:30:00Z",
            "filings": [
                {
                    "accession_number": "0000320193-25-000121",
                    "form_type": "10-K",
                    "filing_date": "2026-11-01",
                    "sections": [
                        {
                            "section_id": "revenue",
                            "title": "Revenue",
                            "page": 10,
                            "locator": "/Archives/aapl.htm#api_key=secret123"
                        }
                    ]
                }
            ]
        }"#,
        "AAPL",
        &SecFormType::ALL,
        now,
    )
    .expect_err("credential fragment in relative section locator rejected");
    assert!(matches!(
        err_rel_frag,
        SecEdgarParseError::SchemaDrift { .. }
    ));

    // Percent-encoded credentials, alternate delimiters (';'), multiple '=' pairs,
    // and malformed percent-encodings rejected across relative and absolute locators.
    for bad_locator in [
        "/Archives/edgar/%73%6b-live123456",
        "/Archives/aapl.htm%3Fapi_key=secret123",
        "/Archives/aapl.htm#page=1;token=xyz987",
        "/Archives/aapl%ZZ.htm",
        "https://www.sec.gov/Archives/aapl.htm#section=7;api_key=secret123",
        "https://www.sec.gov/Archives/aapl.htm#a=b=token=xyz",
        "https://www.sec.gov/Archives/edgar/%73%6b-live123456",
    ] {
        let payload = format!(
            r#"{{
                "symbol": "AAPL",
                "cik": "320193",
                "observation_time": "2026-12-20T21:30:00Z",
                "filings": [
                    {{
                        "accession_number": "0000320193-25-000121",
                        "form_type": "10-K",
                        "filing_date": "2026-11-01",
                        "document_locator": "{bad_locator}",
                        "sections": []
                    }}
                ]
            }}"#
        );
        let err = parse_sec_filings_json(&payload, "AAPL", &SecFormType::ALL, now)
            .expect_err("encoded or alternate-delimiter credential locator must be rejected");
        assert!(
            matches!(err, SecEdgarParseError::SchemaDrift { .. }),
            "unexpected error for {bad_locator}: {err:?}"
        );
    }

    // Unsupported form type rejected.
    let err_form = parse_sec_filings_json(
        r#"{
            "symbol": "AAPL",
            "cik": "320193",
            "observation_time": "2026-12-20T21:30:00Z",
            "filings": [
                {
                    "accession_number": "0000320193-25-000121",
                    "form_type": "S-1",
                    "filing_date": "2026-11-01",
                    "sections": []
                }
            ]
        }"#,
        "AAPL",
        &SecFormType::ALL,
        now,
    )
    .expect_err("unsupported form rejected");
    assert!(matches!(err_form, SecEdgarParseError::MalformedJson));

    // Negative revenue_estimate in consensus rejected.
    let err_rev = parse_sec_consensus_json(
        r#"{
            "symbol": "AAPL",
            "fiscal_period": "FY2026Q4",
            "currency": "USD",
            "eps_estimate": 2.48,
            "revenue_estimate": -100.0,
            "analyst_count": 12,
            "estimate_as_of": "2026-12-10T16:00:00Z"
        }"#,
        "AAPL",
        Some("FY2026Q4"),
        now,
    )
    .expect_err("negative revenue rejected");
    assert!(matches!(err_rev, SecEdgarParseError::SchemaDrift { .. }));

    // Duplicate JSON key in consensus rejected.
    let err_dup = parse_sec_consensus_json(
        r#"{
            "symbol": "AAPL",
            "symbol": "AAPL",
            "fiscal_period": "FY2026Q4",
            "currency": "USD",
            "eps_estimate": 2.48,
            "estimate_as_of": "2026-12-10T16:00:00Z"
        }"#,
        "AAPL",
        Some("FY2026Q4"),
        now,
    )
    .expect_err("duplicate key rejected");
    assert!(matches!(err_dup, SecEdgarParseError::DuplicateJsonKey));
}
