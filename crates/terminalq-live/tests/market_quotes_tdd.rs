#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use terminalq_domain::identity::PrincipalId;
use terminalq_finance::EvidenceSourceKind;
use terminalq_live::{
    AdapterCacheKey, AdapterRequestContext, AuthPartitionedCache, BoundedHttpClient, CacheError,
    CacheLookup, DEFAULT_MARKET_QUOTES_PROVIDER_ID, EvidenceCacheStatus, EvidenceFreshnessStatus,
    HttpClientConfig, HttpConfigError, HttpTransportError, LiveProviderKind, MarketQuoteError,
    MarketQuoteParseError, MarketQuotesAdapter, MarketQuotesProviderConfig, ProviderAuth,
    ReadOnlyRequest, RevocationBus, RevocationEvent, RevocationReason,
    canonicalize_sanitized_query, parse_ohlcv_1y_json, parse_quote_json,
};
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
    Chunked {
        status_line: String,
        chunks: Vec<Vec<u8>>,
        chunk_delay: Duration,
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
                    MockAction::Chunked {
                        status_line,
                        chunks,
                        chunk_delay,
                    } => {
                        let head = format!(
                            "HTTP/1.1 {status_line}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                        );
                        if stream.write_all(head.as_bytes()).await.is_err() {
                            return;
                        }
                        for chunk in chunks {
                            if !chunk_delay.is_zero() {
                                tokio::time::sleep(chunk_delay).await;
                            }
                            let frame = format!("{:x}\r\n", chunk.len());
                            if stream.write_all(frame.as_bytes()).await.is_err() {
                                return;
                            }
                            if stream.write_all(&chunk).await.is_err() {
                                return;
                            }
                            if stream.write_all(b"\r\n").await.is_err() {
                                return;
                            }
                            let _ = stream.flush().await;
                        }
                        let _ = stream.write_all(b"0\r\n\r\n").await;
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

fn json_action(status_line: &str, body: &str) -> MockAction {
    MockAction::Response {
        status_line: status_line.to_string(),
        headers: vec![("Content-Type".to_string(), "application/json".to_string())],
        body: body.as_bytes().to_vec(),
    }
}

fn fast_http_config() -> HttpClientConfig {
    HttpClientConfig {
        connect_timeout: Duration::from_millis(500),
        total_deadline: Duration::from_secs(2),
        max_response_bytes: 64 * 1024,
        max_retries: 2,
        initial_backoff: Duration::from_millis(10),
        max_backoff: Duration::from_millis(40),
        allow_loopback_http: true,
        retry_rate_limit_429: false,
        user_agent: "terminalq-live-test/0.1".to_string(),
    }
}

fn utc(ts: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(ts)
        .expect("valid test rfc3339")
        .with_timezone(&Utc)
}

fn principal(id: &str) -> PrincipalId {
    PrincipalId::parse(id).expect("valid test principal")
}

// ---------------------------------------------------------------------------
// 1. Bounded HTTP Transport Tests (R006 / T704 AC1)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn http_client_executes_read_only_get_and_head_and_sanitizes_locators() {
    let server = spawn_mock_server(vec![
        json_action("200 OK", r#"{"ok":true}"#),
        MockAction::Response {
            status_line: "200 OK".to_string(),
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: Vec::new(),
        },
    ])
    .await;

    let client = BoundedHttpClient::new(fast_http_config()).expect("build client");

    let get_req = ReadOnlyRequest::get(format!("{}/v1/quote", server.base_url))
        .with_query_param("symbol", "AAPL")
        .with_query_param("api_key", "sk_live_must_never_appear")
        .with_sensitive_header("Authorization", "Bearer top_secret_bearer");

    let debug_text = format!("{get_req:?}");
    assert!(!debug_text.contains("sk_live_must_never_appear"));
    assert!(!debug_text.contains("top_secret_bearer"));

    let resp = client.execute(&get_req).await.expect("GET succeeds");
    assert_eq!(resp.status, 200);
    assert_eq!(resp.attempts, 1);
    assert_eq!(resp.body, r#"{"ok":true}"#);
    assert_eq!(resp.safe_locator, format!("{}/v1/quote", server.base_url));
    assert_eq!(resp.sanitized_query, "symbol=AAPL");
    assert!(!resp.safe_locator.contains("api_key"));
    assert!(!resp.sanitized_query.contains("sk_live_must_never_appear"));

    let head_req = ReadOnlyRequest::head(format!("{}/v1/quote", server.base_url));
    let head_resp = client.execute(&head_req).await.expect("HEAD succeeds");
    assert_eq!(head_resp.status, 200);
    assert!(head_resp.body.is_empty());
    assert_eq!(server.hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn http_client_rejects_disallowed_schemes_non_loopback_http_and_userinfo() {
    let client = BoundedHttpClient::new(fast_http_config()).expect("build client");

    for bad_url in [
        "http://quotes.example.test/v1/quote",
        "http://localhost:9999/v1/quote",
        "file:///etc/hosts",
        "ftp://quotes.example.test/data",
    ] {
        let err = client
            .execute(&ReadOnlyRequest::get(bad_url))
            .await
            .expect_err("must reject disallowed scheme");
        assert!(
            matches!(err, HttpTransportError::DisallowedScheme { .. }),
            "unexpected error for {bad_url}: {err:?}"
        );
        assert_eq!(err.attempts(), 0);
    }

    for invalid_url in [
        "https://alice:hunter2@quotes.example.test/v1/quote",
        "https://quotes.example.test/v1/quote#frag",
        "",
    ] {
        let err = client
            .execute(&ReadOnlyRequest::get(invalid_url))
            .await
            .expect_err("must reject invalid url");
        assert!(
            matches!(err, HttpTransportError::InvalidUrl { .. }),
            "unexpected error for {invalid_url}: {err:?}"
        );
        assert!(!err.to_string().contains("hunter2"));
    }
}

#[tokio::test]
async fn http_client_rejects_redirects_without_retry_or_location_echo() {
    let server = spawn_mock_server(vec![MockAction::Response {
        status_line: "302 Found".to_string(),
        headers: vec![(
            "Location".to_string(),
            "https://evil.example.test/steal?token=redirect_secret_token".to_string(),
        )],
        body: Vec::new(),
    }])
    .await;

    let client = BoundedHttpClient::new(fast_http_config()).expect("build client");
    let err = client
        .execute(&ReadOnlyRequest::get(format!(
            "{}/v1/quote?api_key=query_secret_123",
            server.base_url
        )))
        .await
        .expect_err("302 redirect must be rejected");

    assert!(matches!(
        err,
        HttpTransportError::RedirectRejected {
            status: 302,
            attempts: 1,
            ..
        }
    ));
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
    let rendered = format!("{err} | {err:?}");
    assert!(!rendered.contains("redirect_secret_token"));
    assert!(!rendered.contains("evil.example.test"));
    assert!(!rendered.contains("query_secret_123"));
}

#[tokio::test]
async fn http_client_retries_transient_5xx_with_bounds_and_never_retries_4xx() {
    // 1. Transient 503 twice, then 200 on 3rd attempt -> succeeds within max_retries=2.
    let recovery_server = spawn_mock_server(vec![
        json_action("503 Service Unavailable", "upstream_secret_body_1"),
        json_action("502 Bad Gateway", "upstream_secret_body_2"),
        json_action("200 OK", r#"{"recovered":true}"#),
    ])
    .await;
    let client = BoundedHttpClient::new(fast_http_config()).expect("build client");
    let resp = client
        .execute(&ReadOnlyRequest::get(format!(
            "{}/v1/quote",
            recovery_server.base_url
        )))
        .await
        .expect("should recover on 3rd attempt");
    assert_eq!(resp.attempts, 3);
    assert_eq!(recovery_server.hits.load(Ordering::SeqCst), 3);

    // 2. Persistent 503 exhausts max_retries=2 -> stops at 3 attempts, scrubs body & credentials.
    let outage_server = spawn_mock_server(vec![json_action(
        "503 Service Unavailable",
        "leaked_upstream_error_secret_777",
    )])
    .await;
    let err = client
        .execute(
            &ReadOnlyRequest::get(format!("{}/v1/quote", outage_server.base_url))
                .with_sensitive_query_param("api_key", "sk_secret_query_888")
                .with_sensitive_header("Authorization", "Bearer header_secret_999"),
        )
        .await
        .expect_err("persistent 503 must fail");
    assert!(matches!(
        err,
        HttpTransportError::UpstreamServerError {
            status: 503,
            attempts: 3,
            ..
        }
    ));
    assert_eq!(outage_server.hits.load(Ordering::SeqCst), 3);
    let diag = format!("{err} | {err:?}");
    assert!(!diag.contains("leaked_upstream_error_secret_777"));
    assert!(!diag.contains("sk_secret_query_888"));
    assert!(!diag.contains("header_secret_999"));

    // 3. Zero retries on ALL 4xx status codes (400, 401, 403, 404, 422, 429) by default.
    for status_line in [
        "400 Bad Request",
        "401 Unauthorized",
        "403 Forbidden",
        "404 Not Found",
        "422 Unprocessable Entity",
        "429 Too Many Requests",
    ] {
        let s = spawn_mock_server(vec![json_action(status_line, "client_err_secret")]).await;
        let err = client
            .execute(&ReadOnlyRequest::get(format!("{}/v1/quote", s.base_url)))
            .await
            .expect_err("4xx must fail");
        assert_eq!(
            s.hits.load(Ordering::SeqCst),
            1,
            "4xx {status_line} must incur ZERO retries"
        );
        assert_eq!(err.attempts(), 1);
        assert!(!err.to_string().contains("client_err_secret"));
    }

    // 4. Explicit opt-in for bounded 429 retries still never retries 401/403.
    let mut cfg_429 = fast_http_config();
    cfg_429.retry_rate_limit_429 = true;
    let client_429 = BoundedHttpClient::new(cfg_429).expect("build 429 client");
    let s_429 = spawn_mock_server(vec![json_action("429 Too Many Requests", "slow down")]).await;
    let err = client_429
        .execute(&ReadOnlyRequest::get(format!(
            "{}/v1/quote",
            s_429.base_url
        )))
        .await
        .expect_err("persistent 429 exhausts retries");
    assert!(matches!(
        err,
        HttpTransportError::RateLimited { attempts: 3, .. }
    ));
    assert_eq!(s_429.hits.load(Ordering::SeqCst), 3);

    let s_401 = spawn_mock_server(vec![json_action("401 Unauthorized", "denied")]).await;
    let err_401 = client_429
        .execute(&ReadOnlyRequest::get(format!(
            "{}/v1/quote",
            s_401.base_url
        )))
        .await
        .expect_err("401 never retried");
    assert_eq!(err_401.attempts(), 1);
    assert_eq!(s_401.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn http_client_enforces_response_utf8_and_byte_caps() {
    let mut cfg = fast_http_config();
    cfg.max_response_bytes = 64;
    let client = BoundedHttpClient::new(cfg).expect("build bounded client");

    // 1. Preflight Content-Length > cap.
    let big_cl = spawn_mock_server(vec![json_action("200 OK", &"x".repeat(128))]).await;
    let err = client
        .execute(&ReadOnlyRequest::get(format!(
            "{}/v1/quote",
            big_cl.base_url
        )))
        .await
        .expect_err("oversized Content-Length rejected");
    assert!(
        matches!(
            err,
            HttpTransportError::ResponseTooLarge {
                max_bytes: 64,
                attempts: 1,
                ..
            }
        ),
        "expected Content-Length rejection, got {err:?}"
    );

    // 2. Chunked streaming body exceeding cap without Content-Length.
    let big_chunked = spawn_mock_server(vec![MockAction::Chunked {
        status_line: "200 OK".to_string(),
        chunks: vec![vec![b'a'; 40], vec![b'b'; 40]],
        chunk_delay: Duration::ZERO,
    }])
    .await;
    let err = client
        .execute(&ReadOnlyRequest::get(format!(
            "{}/v1/quote",
            big_chunked.base_url
        )))
        .await
        .expect_err("oversized chunked stream rejected");
    assert!(
        matches!(
            err,
            HttpTransportError::ResponseTooLarge {
                max_bytes: 64,
                attempts: 1,
                ..
            }
        ),
        "expected streaming size rejection, got {err:?}"
    );

    // 3. Invalid UTF-8 bytes fail closed without echoing raw bytes.
    let bad_utf8 = spawn_mock_server(vec![MockAction::Response {
        status_line: "200 OK".to_string(),
        headers: vec![("Content-Type".to_string(), "application/json".to_string())],
        body: vec![0xff, 0xfe, 0xfd, b'{', b'}'],
    }])
    .await;
    let err = client
        .execute(&ReadOnlyRequest::get(format!(
            "{}/v1/quote",
            bad_utf8.base_url
        )))
        .await
        .expect_err("invalid UTF-8 rejected");
    assert!(
        matches!(
            err,
            HttpTransportError::InvalidUtf8 {
                byte_len: 5,
                attempts: 1,
                ..
            }
        ),
        "expected invalid UTF-8 rejection, got {err:?}"
    );
}

#[tokio::test]
async fn http_client_enforces_total_deadline_during_body_read() {
    // Only the slow response needs a deadline shorter than the mock's delay.
    let mut cfg = fast_http_config();
    cfg.total_deadline = Duration::from_millis(250);
    cfg.connect_timeout = Duration::from_millis(200);
    let client = BoundedHttpClient::new(cfg).expect("build bounded client");
    let slow_server = spawn_mock_server(vec![MockAction::SlowDrip {
        status_line: "200 OK".to_string(),
        delay: Duration::from_secs(2),
        body: b"{}".to_vec(),
    }])
    .await;
    let started = std::time::Instant::now();
    let err = client
        .execute(&ReadOnlyRequest::get(format!(
            "{}/v1/quote",
            slow_server.base_url
        )))
        .await
        .expect_err("slow-drip must time out at total_deadline");
    assert!(
        matches!(
            err,
            HttpTransportError::TotalDeadlineExceeded {
                deadline_ms: 250,
                ..
            }
        ),
        "expected TotalDeadlineExceeded, got {err:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "slow-drip must abort promptly at total_deadline"
    );
}

// ---------------------------------------------------------------------------
// 2. Auth-Partitioned Revocation-Aware Cache Tests (R007 / T704 AC2)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cache_partitions_by_full_5_tuple_and_invalidates_immediately_on_revocation() {
    let bus = RevocationBus::new();
    let mut rx = bus.subscribe();
    let cache: AuthPartitionedCache<String> =
        AuthPartitionedCache::new(Arc::clone(&bus), 16).expect("create cache");
    let now = utc("2026-12-26T12:00:00Z");

    let alice = principal("prn_human_alice");
    let bob = principal("prn_human_bob");

    let k_alice_v1 = AdapterCacheKey::for_binding(
        &alice,
        "bnd_market_alice",
        1,
        "market_quotes",
        "endpoint=quote&symbol=AAPL",
    )
    .expect("valid key");
    let k_bob_same_query = AdapterCacheKey::for_binding(
        &bob,
        "bnd_market_alice",
        1,
        "market_quotes",
        "endpoint=quote&symbol=AAPL",
    )
    .expect("valid key");
    let k_alice_v2 = AdapterCacheKey::for_binding(
        &alice,
        "bnd_market_alice",
        2,
        "market_quotes",
        "endpoint=quote&symbol=AAPL",
    )
    .expect("valid key");
    let k_alice_other_binding = AdapterCacheKey::for_binding(
        &alice,
        "bnd_market_other",
        1,
        "market_quotes",
        "endpoint=quote&symbol=AAPL",
    )
    .expect("valid key");
    let k_alice_other_provider = AdapterCacheKey::for_binding(
        &alice,
        "bnd_market_alice",
        1,
        "market_quotes_secondary",
        "endpoint=quote&symbol=AAPL",
    )
    .expect("valid key");

    cache
        .put(
            k_alice_v1.clone(),
            "alice_v1_payload".to_string(),
            now,
            Duration::from_secs(60),
            Some(Duration::from_secs(120)),
        )
        .expect("insert alice v1");
    cache
        .put(
            k_alice_other_binding.clone(),
            "alice_other_binding".to_string(),
            now,
            Duration::from_secs(60),
            None,
        )
        .expect("insert other binding");

    // Distinct principal, policy version, binding, or provider never shares entries.
    assert_eq!(
        cache.get(&k_alice_v1, now),
        CacheLookup::Fresh("alice_v1_payload".to_string())
    );
    assert_eq!(cache.get(&k_bob_same_query, now), CacheLookup::Miss);
    assert_eq!(cache.get(&k_alice_v2, now), CacheLookup::Miss);
    assert_eq!(cache.get(&k_alice_other_provider, now), CacheLookup::Miss);

    // Reject credential-shaped canonical_query inside cache keys (both k=v and bare segments).
    let bad_key = AdapterCacheKey::for_binding(
        &alice,
        "bnd_market_alice",
        1,
        "market_quotes",
        "symbol=AAPL&api_key=sk_live_secret",
    );
    assert!(matches!(bad_key, Err(CacheError::InvalidKey { .. })));
    let bad_bare = AdapterCacheKey::for_binding(
        &alice,
        "bnd_market_alice",
        1,
        "market_quotes",
        "sk_live_bare_secret_token",
    );
    assert!(matches!(bad_bare, Err(CacheError::InvalidKey { .. })));

    // Overflowing TTL durations return Err(CacheError::InvalidTtl) instead of panicking.
    let overflow_ttl = cache.put(
        k_alice_v2.clone(),
        "overflow".to_string(),
        now,
        Duration::from_secs(u64::MAX),
        None,
    );
    assert_eq!(overflow_ttl, Err(CacheError::InvalidTtl));
    let overflow_stale = cache.put(
        k_alice_v2.clone(),
        "overflow_stale".to_string(),
        now,
        Duration::from_secs(60),
        Some(Duration::from_secs(i64::MAX as u64 / 2)),
    );
    assert_eq!(overflow_stale, Err(CacheError::InvalidTtl));

    // Revoking `bnd_market_alice` synchronously purges its entries while preserving unrelated bindings.
    let event = bus.revoke_service_binding("bnd_market_alice", now);
    assert!(matches!(
        event,
        RevocationEvent::ServiceBindingRevoked { ref service_binding_id, .. }
            if service_binding_id == "bnd_market_alice"
    ));
    let received = rx.try_recv().expect("broadcast revocation event");
    assert_eq!(received, event);

    assert!(matches!(
        cache.get(&k_alice_v1, now),
        CacheLookup::Revoked(RevocationReason::ServiceBindingRevoked { .. })
    ));
    // Unrelated binding remains cached and accessible.
    assert_eq!(
        cache.get(&k_alice_other_binding, now),
        CacheLookup::Fresh("alice_other_binding".to_string())
    );
    // Attempting to re-populate revoked binding fails closed.
    let put_after_revoke = cache.put(
        k_alice_v1.clone(),
        "stale_reinsert".to_string(),
        now,
        Duration::from_secs(60),
        None,
    );
    assert!(matches!(put_after_revoke, Err(CacheError::Revoked { .. })));

    // Advancing policy_version immediately purges older policy_version entries for that principal.
    bus.advance_policy_version(&alice, 2, now);
    assert!(matches!(
        cache.get(&k_alice_other_binding, now),
        CacheLookup::Revoked(RevocationReason::PolicyVersionSuperseded {
            policy_version: 1,
            min_active_policy_version: 2,
            ..
        })
    ));
}

// ---------------------------------------------------------------------------
// 3. Market Quote & 1y Split-Adjusted OHLCV Adapter Tests (R008 / T704 AC3)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn market_quotes_adapter_fetches_caches_and_honors_revocation_for_quotes_and_ohlcv() {
    let now = utc("2026-12-26T15:00:00Z");
    let valid_quote = r#"{
        "symbol": "AAPL",
        "currency": "USD",
        "price": 248.50,
        "previous_close": 245.10,
        "day_open": 246.00,
        "day_high": 249.25,
        "day_low": 245.75,
        "volume": 51234000,
        "observation_time": "2026-12-26T14:58:00Z",
        "exchange": "NASDAQ",
        "market_state": "REGULAR"
    }"#;
    let valid_ohlcv = r#"{
        "symbol": "AAPL",
        "currency": "USD",
        "interval": "1d",
        "range": "1y",
        "split_adjusted": true,
        "observation_time": "2026-12-26T14:58:00Z",
        "bars": [
            {
                "date": "2025-12-26",
                "open": 210.0,
                "high": 214.0,
                "low": 209.5,
                "close": 213.25,
                "adjusted_close": 212.10,
                "volume": 41000000
            },
            {
                "date": "2026-12-24",
                "open": 246.0,
                "high": 249.25,
                "low": 245.75,
                "close": 248.50,
                "adjusted_close": 248.50,
                "volume": 51234000
            }
        ]
    }"#;

    let server = spawn_mock_server(vec![
        json_action("200 OK", valid_quote),
        json_action("200 OK", valid_ohlcv),
        json_action("200 OK", valid_quote),
    ])
    .await;

    let bus = RevocationBus::new();
    let http = BoundedHttpClient::new(fast_http_config()).expect("build http client");
    let mut provider_cfg = MarketQuotesProviderConfig::new(
        DEFAULT_MARKET_QUOTES_PROVIDER_ID,
        "Loopback Market Quotes",
        &server.base_url,
    );
    provider_cfg.auth = ProviderAuth::QueryParam {
        name: "api_key".to_string(),
        value: "sk_live_provider_secret_001".to_string(),
    };
    let adapter =
        MarketQuotesAdapter::new(http, provider_cfg, Arc::clone(&bus)).expect("build adapter");

    let alice_ctx =
        AdapterRequestContext::for_binding(principal("prn_human_alice"), "bnd_mkt_001", 1, now);
    let bob_ctx =
        AdapterRequestContext::for_binding(principal("prn_human_bob"), "bnd_mkt_001", 1, now);

    // 1. First quote fetch -> live_fetch, fresh, sanitized query & credential-free locator.
    let env1 = adapter
        .fetch_quote(&alice_ctx, "aapl")
        .await
        .expect("quote fetch succeeds");
    assert_eq!(env1.provider_id, "market_quotes");
    assert_eq!(env1.provider_kind, LiveProviderKind::MarketQuotes);
    assert_eq!(env1.source_kind, EvidenceSourceKind::MarketData);
    assert_eq!(env1.freshness_status, EvidenceFreshnessStatus::Fresh);
    assert_eq!(env1.cache_status, EvidenceCacheStatus::LiveFetch);
    assert_eq!(env1.observation_time, Some(utc("2026-12-26T14:58:00Z")));
    assert_eq!(env1.retrieved_at, now);
    assert_eq!(env1.staleness_seconds, Some(120));
    assert_eq!(env1.query, "endpoint=quote&symbol=AAPL");
    assert_eq!(env1.locator, format!("{}/v1/quote", server.base_url));
    assert!(!env1.locator.contains("sk_live_provider_secret_001"));
    assert!(!env1.query.contains("sk_live_provider_secret_001"));
    assert_eq!(env1.payload.as_ref().expect("payload").price, 248.50);
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);

    // Confirm the wire request carried the brokered auth param while the envelope scrubbed it.
    let recorded = server.requests.lock().await;
    assert!(recorded[0].contains("api_key=sk_live_provider_secret_001"));
    drop(recorded);

    // 2. Second fetch by same principal + binding + policy -> cache_hit (no upstream call).
    let env2 = adapter
        .fetch_quote(&alice_ctx, "AAPL")
        .await
        .expect("cached quote succeeds");
    assert_eq!(env2.cache_status, EvidenceCacheStatus::CacheHit);
    assert_eq!(env2.freshness_status, EvidenceFreshnessStatus::Fresh);
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);

    // 3. Valid 1y split-adjusted OHLCV fetch -> live_fetch then cache_hit.
    let ohlcv1 = adapter
        .fetch_ohlcv_1y(&alice_ctx, "AAPL")
        .await
        .expect("ohlcv fetch succeeds");
    assert_eq!(ohlcv1.freshness_status, EvidenceFreshnessStatus::Fresh);
    assert_eq!(ohlcv1.cache_status, EvidenceCacheStatus::LiveFetch);
    assert_eq!(
        ohlcv1.query,
        "endpoint=ohlcv&interval=1d&range=1y&split_adjusted=true&symbol=AAPL"
    );
    let series = ohlcv1.payload.as_ref().expect("ohlcv payload");
    assert!(series.split_adjusted);
    assert_eq!(series.bars.len(), 2);
    assert_eq!(server.hits.load(Ordering::SeqCst), 2);

    let ohlcv2 = adapter
        .fetch_ohlcv_1y(&alice_ctx, "AAPL")
        .await
        .expect("ohlcv cache hit");
    assert_eq!(ohlcv2.cache_status, EvidenceCacheStatus::CacheHit);
    assert_eq!(server.hits.load(Ordering::SeqCst), 2);

    // 4. Different principal (bob) does NOT share alice's cached quote -> performs live fetch.
    let bob_env = adapter
        .fetch_quote(&bob_ctx, "AAPL")
        .await
        .expect("bob quote succeeds");
    assert_eq!(bob_env.cache_status, EvidenceCacheStatus::LiveFetch);
    assert_eq!(server.hits.load(Ordering::SeqCst), 3);

    // 5. Revoking ServiceBinding immediately blocks both quote & OHLCV with zero upstream calls.
    bus.revoke_service_binding("bnd_mkt_001", now);
    let revoked_q = adapter
        .fetch_quote(&alice_ctx, "AAPL")
        .await
        .expect_err("revoked binding must fail closed");
    assert!(matches!(
        revoked_q,
        MarketQuoteError::Revoked {
            reason: RevocationReason::ServiceBindingRevoked { .. }
        }
    ));
    let revoked_ohlcv = adapter
        .fetch_ohlcv_1y(&alice_ctx, "AAPL")
        .await
        .expect_err("revoked binding must fail closed for ohlcv");
    assert!(matches!(revoked_ohlcv, MarketQuoteError::Revoked { .. }));
    assert_eq!(
        server.hits.load(Ordering::SeqCst),
        3,
        "revoked requests must never reach upstream"
    );
}

#[tokio::test]
async fn market_quotes_adapter_degrades_explicitly_on_stale_outage_and_schema_drift() {
    let now = utc("2026-12-26T15:00:00Z");

    // 1. Stale quote (2 hours old vs 15-minute freshness window) -> freshness_status=stale.
    let stale_quote = r#"{
        "symbol": "NVDA",
        "currency": "USD",
        "price": 135.40,
        "observation_time": "2026-12-26T13:00:00Z"
    }"#;
    // 2. Schema-drifted quote (unknown field `renamed_price`) -> unavailable, payload=None.
    let unknown_field_quote = r#"{
        "symbol": "MSFT",
        "currency": "USD",
        "price": 420.00,
        "renamed_price": 420.00,
        "observation_time": "2026-12-26T14:59:00Z"
    }"#;
    // 3. Null price -> unavailable, payload=None (never coerces null to 0.0).
    let null_price_quote = r#"{
        "symbol": "GOOG",
        "currency": "USD",
        "price": null,
        "observation_time": "2026-12-26T14:59:00Z"
    }"#;
    // 4. Negative price -> unavailable, payload=None.
    let negative_price_quote = r#"{
        "symbol": "META",
        "currency": "USD",
        "price": -12.50,
        "observation_time": "2026-12-26T14:59:00Z"
    }"#;
    // 5. Upstream 503 outage -> unavailable, payload=None, observation_time=None.
    // 6. Unadjusted OHLCV (`split_adjusted: false`) -> unavailable, payload=None.
    let unadjusted_ohlcv = r#"{
        "symbol": "NVDA",
        "currency": "USD",
        "interval": "1d",
        "range": "1y",
        "split_adjusted": false,
        "observation_time": "2026-12-26T14:59:00Z",
        "bars": [
            {
                "date": "2026-12-24",
                "open": 134.0,
                "high": 136.0,
                "low": 133.5,
                "close": 135.4,
                "adjusted_close": 135.4,
                "volume": 30000000
            }
        ]
    }"#;

    let server = spawn_mock_server(vec![
        json_action("200 OK", stale_quote),
        json_action("200 OK", unknown_field_quote),
        json_action("200 OK", null_price_quote),
        json_action("200 OK", negative_price_quote),
        json_action("503 Service Unavailable", "outage"),
        json_action("503 Service Unavailable", "outage"),
        json_action("503 Service Unavailable", "outage"),
        json_action("200 OK", unadjusted_ohlcv),
    ])
    .await;

    let bus = RevocationBus::new();
    let http = BoundedHttpClient::new(fast_http_config()).expect("build http client");
    let cfg = MarketQuotesProviderConfig::new(
        DEFAULT_MARKET_QUOTES_PROVIDER_ID,
        "Loopback Quotes",
        &server.base_url,
    );
    let adapter = MarketQuotesAdapter::new(http, cfg, bus).expect("build adapter");
    let ctx =
        AdapterRequestContext::for_binding(principal("prn_human_owner"), "bnd_mkt_002", 1, now);

    // Stale quote retains true price & observation_time with explicit `stale` status.
    let nvda = adapter
        .fetch_quote(&ctx, "NVDA")
        .await
        .expect("stale quote degrades cleanly");
    assert_eq!(nvda.freshness_status, EvidenceFreshnessStatus::Stale);
    assert_eq!(nvda.staleness_seconds, Some(7200));
    assert_eq!(nvda.observation_time, Some(utc("2026-12-26T13:00:00Z")));
    assert_eq!(nvda.payload.as_ref().expect("stale payload").price, 135.40);
    assert_eq!(
        nvda.diagnostic_code.as_deref(),
        Some("quote_observation_stale")
    );

    // Schema drift, null price, negative price, and 503 outage all degrade to `unavailable` with payload=None.
    for sym in ["MSFT", "GOOG", "META", "AMZN"] {
        let env = adapter
            .fetch_quote(&ctx, sym)
            .await
            .expect("degradation returns Unavailable envelope");
        assert_eq!(
            env.freshness_status,
            EvidenceFreshnessStatus::Unavailable,
            "symbol {sym} must be unavailable"
        );
        assert!(
            env.payload.is_none(),
            "symbol {sym} must never invent a price"
        );
        assert!(
            env.observation_time.is_none(),
            "symbol {sym} must not fabricate observation_time"
        );
        assert!(env.diagnostic_code.is_some());
    }

    // Unadjusted OHLCV degrades to `unavailable` with payload=None.
    let ohlcv = adapter
        .fetch_ohlcv_1y(&ctx, "NVDA")
        .await
        .expect("unadjusted ohlcv degrades cleanly");
    assert_eq!(ohlcv.freshness_status, EvidenceFreshnessStatus::Unavailable);
    assert!(ohlcv.payload.is_none());
    assert!(ohlcv.observation_time.is_none());
    assert_eq!(
        ohlcv.diagnostic_code.as_deref(),
        Some("schema_drift_validation_failed")
    );
}

#[tokio::test]
async fn market_quotes_adapter_supports_stale_cache_fallback_on_outage_and_secondary_comparison() {
    let t0 = utc("2026-12-26T15:00:00Z");
    let t_stale = utc("2026-12-26T15:02:00Z");

    let primary_server = spawn_mock_server(vec![
        json_action(
            "200 OK",
            r#"{"symbol":"AAPL","currency":"USD","price":248.50,"observation_time":"2026-12-26T14:59:30Z"}"#,
        ),
        json_action("503 Service Unavailable", "primary down"),
        json_action("503 Service Unavailable", "primary down"),
        json_action("503 Service Unavailable", "primary down"),
    ])
    .await;

    let secondary_server = spawn_mock_server(vec![json_action(
        "200 OK",
        r#"{"symbol":"AAPL","currency":"USD","price":249.15,"observation_time":"2026-12-26T14:59:45Z"}"#,
    )])
    .await;

    let bus = RevocationBus::new();
    let http = BoundedHttpClient::new(fast_http_config()).expect("build http client");

    let mut primary_cfg = MarketQuotesProviderConfig::new(
        "market_quotes",
        "Primary Quotes",
        &primary_server.base_url,
    );
    primary_cfg.quote_cache_ttl = Duration::from_secs(60);
    primary_cfg.stale_cache_ttl = Some(Duration::from_secs(300));

    let secondary_cfg = MarketQuotesProviderConfig::new(
        "market_quotes_secondary",
        "Secondary Quotes",
        &secondary_server.base_url,
    );

    let adapter = MarketQuotesAdapter::new(http, primary_cfg, bus)
        .expect("build primary")
        .with_secondary(secondary_cfg)
        .expect("attach secondary");

    let ctx0 =
        AdapterRequestContext::for_binding(principal("prn_human_owner"), "bnd_mkt_003", 1, t0);
    let cmp = adapter
        .fetch_quote_with_secondary(&ctx0, "AAPL")
        .await
        .expect("comparison succeeds");
    assert_eq!(cmp.primary.provider_id, "market_quotes");
    assert_eq!(cmp.primary.payload.as_ref().expect("primary").price, 248.50);
    let sec = cmp.secondary.expect("secondary configured");
    assert_eq!(sec.provider_id, "market_quotes_secondary");
    assert_eq!(sec.payload.as_ref().expect("secondary").price, 249.15);

    // At t_stale (past 60s fresh TTL, within 300s stale grace), primary returns 503 -> explicit stale_cache fallback.
    let ctx_stale =
        AdapterRequestContext::for_binding(principal("prn_human_owner"), "bnd_mkt_003", 1, t_stale);
    let fallback = adapter
        .fetch_quote(&ctx_stale, "AAPL")
        .await
        .expect("stale cache fallback succeeds");
    assert_eq!(fallback.freshness_status, EvidenceFreshnessStatus::Stale);
    assert_eq!(fallback.cache_status, EvidenceCacheStatus::StaleCache);
    assert_eq!(
        fallback.payload.as_ref().expect("cached quote").price,
        248.50
    );
    assert!(
        fallback
            .diagnostic_code
            .as_deref()
            .is_some_and(|c| c.starts_with("stale_cache_fallback."))
    );
}

#[test]
fn closed_schema_parsers_reject_duplicate_keys_symbol_mismatch_and_invalid_bars() {
    let now = utc("2026-12-26T15:00:00Z");

    // Duplicate JSON key rejected specifically as DuplicateJsonKey.
    let dup = r#"{"symbol":"AAPL","currency":"USD","price":100.0,"price":200.0,"observation_time":"2026-12-26T14:55:00Z"}"#;
    assert_eq!(
        parse_quote_json(dup, "AAPL", now),
        Err(MarketQuoteParseError::DuplicateJsonKey)
    );

    // Truncated JSON and HTML 200 error pages are classified as MalformedJson (never DuplicateJsonKey).
    assert_eq!(
        parse_quote_json(r#"{"symbol":"AAPL","price":"#, "AAPL", now),
        Err(MarketQuoteParseError::MalformedJson)
    );
    assert_eq!(
        parse_quote_json("<html><body>502 Bad Gateway</body></html>", "AAPL", now),
        Err(MarketQuoteParseError::MalformedJson)
    );
    assert_eq!(
        parse_ohlcv_1y_json("<html><body>maintenance</body></html>", "AAPL", now),
        Err(MarketQuoteParseError::MalformedJson)
    );

    // Symbol mismatch rejected as SchemaDrift.
    let wrong_sym = r#"{"symbol":"MSFT","currency":"USD","price":420.0,"observation_time":"2026-12-26T14:55:00Z"}"#;
    assert!(matches!(
        parse_quote_json(wrong_sym, "AAPL", now),
        Err(MarketQuoteParseError::SchemaDrift { .. })
    ));

    // Future observation_time rejected as SchemaDrift.
    let future_obs = r#"{"symbol":"AAPL","currency":"USD","price":248.0,"observation_time":"2026-12-27T15:00:00Z"}"#;
    assert!(matches!(
        parse_quote_json(future_obs, "AAPL", now),
        Err(MarketQuoteParseError::SchemaDrift { .. })
    ));

    // OHLCV with low > high or non-monotonic dates rejected as SchemaDrift.
    let bad_bar = r#"{
        "symbol": "AAPL",
        "currency": "USD",
        "interval": "1d",
        "range": "1y",
        "split_adjusted": true,
        "observation_time": "2026-12-26T14:55:00Z",
        "bars": [
            {"date":"2026-12-24","open":250.0,"high":248.0,"low":249.0,"close":248.5,"adjusted_close":248.5,"volume":100}
        ]
    }"#;
    assert!(matches!(
        parse_ohlcv_1y_json(bad_bar, "AAPL", now),
        Err(MarketQuoteParseError::SchemaDrift { .. })
    ));

    let unsorted_bars = r#"{
        "symbol": "AAPL",
        "currency": "USD",
        "interval": "1d",
        "range": "1y",
        "split_adjusted": true,
        "observation_time": "2026-12-26T14:55:00Z",
        "bars": [
            {"date":"2026-12-24","open":246.0,"high":249.0,"low":245.0,"close":248.5,"adjusted_close":248.5,"volume":100},
            {"date":"2026-12-24","open":246.0,"high":249.0,"low":245.0,"close":248.5,"adjusted_close":248.5,"volume":100}
        ]
    }"#;
    assert!(matches!(
        parse_ohlcv_1y_json(unsorted_bars, "AAPL", now),
        Err(MarketQuoteParseError::SchemaDrift { .. })
    ));

    // Bounds validation: excessive HTTP backoff and oversized adapter TTLs fail closed at config time.
    let mut bad_http = fast_http_config();
    bad_http.max_backoff = Duration::from_secs(u64::MAX);
    assert_eq!(
        BoundedHttpClient::new(bad_http).unwrap_err(),
        HttpConfigError::InvalidBackoff
    );

    let http = BoundedHttpClient::new(fast_http_config()).expect("valid http");
    let mut bad_provider =
        MarketQuotesProviderConfig::new("market_quotes", "Quotes", "https://quotes.example.test");
    bad_provider.quote_cache_ttl = Duration::from_secs(u64::MAX);
    assert!(matches!(
        MarketQuotesAdapter::new(http, bad_provider, RevocationBus::new()),
        Err(MarketQuoteError::InvalidConfig { .. })
    ));

    // Percent-encoding prevents parameter smuggling via '&'/'=' inside query values.
    let sanitized = canonicalize_sanitized_query(&[("symbol", "AAPL&api_key=leak")]);
    assert_eq!(sanitized, "symbol=AAPL%26api_key%3Dleak");
    assert!(!sanitized.contains("&api_key="));
}

#[tokio::test]
async fn mid_flight_revocation_blocks_delivery_and_cache_insertion_and_lru_is_bounded() {
    let now = utc("2026-12-26T15:00:00Z");

    // 1. Bounded LRU capacity check.
    let lru_bus = RevocationBus::new();
    let lru_cache: AuthPartitionedCache<u64> =
        AuthPartitionedCache::new(Arc::clone(&lru_bus), 2).expect("build bounded cache");
    let owner = principal("prn_human_owner");
    let k1 = AdapterCacheKey::for_binding(&owner, "bnd_lru_1", 1, "market_quotes", "symbol=AAPL")
        .expect("k1");
    let k2 = AdapterCacheKey::for_binding(&owner, "bnd_lru_1", 1, "market_quotes", "symbol=MSFT")
        .expect("k2");
    let k3 = AdapterCacheKey::for_binding(&owner, "bnd_lru_1", 1, "market_quotes", "symbol=NVDA")
        .expect("k3");

    lru_cache
        .put(k1.clone(), 1, now, Duration::from_secs(60), None)
        .expect("put k1");
    lru_cache
        .put(k2.clone(), 2, now, Duration::from_secs(60), None)
        .expect("put k2");
    // Touch k1 so k2 becomes least-recently-used.
    assert_eq!(lru_cache.get(&k1, now), CacheLookup::Fresh(1));
    lru_cache
        .put(k3.clone(), 3, now, Duration::from_secs(60), None)
        .expect("put k3");
    assert_eq!(lru_cache.len(), 2);
    assert_eq!(lru_cache.get(&k2, now), CacheLookup::Miss);
    assert_eq!(lru_cache.get(&k1, now), CacheLookup::Fresh(1));
    assert_eq!(lru_cache.get(&k3, now), CacheLookup::Fresh(3));

    // Principal revocation purges all entries for owner.
    lru_bus.revoke_principal(&owner, now);
    assert!(lru_cache.is_empty());
    assert!(matches!(
        lru_cache.get(&k1, now),
        CacheLookup::Revoked(RevocationReason::PrincipalRevoked { .. })
    ));

    // 2. Mid-flight revocation during upstream fetch blocks response delivery and cache write.
    let slow_valid_server = spawn_mock_server(vec![MockAction::SlowDrip {
        status_line: "200 OK".to_string(),
        delay: Duration::from_millis(120),
        body: br#"{"symbol":"AAPL","currency":"USD","price":248.50,"observation_time":"2026-12-26T14:59:00Z"}"#
            .to_vec(),
    }])
    .await;

    let bus = RevocationBus::new();
    let http = BoundedHttpClient::new(fast_http_config()).expect("build http client");
    let cfg = MarketQuotesProviderConfig::new(
        DEFAULT_MARKET_QUOTES_PROVIDER_ID,
        "Slow Valid Quotes",
        &slow_valid_server.base_url,
    );
    let adapter = MarketQuotesAdapter::new(http, cfg, Arc::clone(&bus)).expect("build adapter");
    let ctx =
        AdapterRequestContext::for_binding(principal("prn_human_alice"), "bnd_mid_001", 1, now);

    let bus_for_task = Arc::clone(&bus);
    let revoker = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        bus_for_task.revoke_service_binding("bnd_mid_001", now);
    });

    let result = adapter.fetch_quote(&ctx, "AAPL").await;
    revoker.await.expect("revoker joined");
    assert!(matches!(
        result,
        Err(MarketQuoteError::Revoked {
            reason: RevocationReason::ServiceBindingRevoked { .. }
        })
    ));
}
