#![forbid(unsafe_code)]

//! End-to-end TDD suite for `terminalq-09-runtime-live-wiring:T904`:
//! - `TQ-117`: Fail-closed `ServiceBinding` revocation lookups on SQLite errors
//!   and durable revocation + monotonic epoch persistence across restarts with
//!   zero external adapter calls.
//! - `TQ-118`: Real St. Louis Fed FRED API JSON parsing (omitted `series_id`,
//!   standard FRED metadata envelope, `"."` bank-holiday skipping, exact
//!   observation timestamps & staleness, fail-closed on all-`"."` or mismatched
//!   `series_id`).
//! - `TQ-131`: Exact pre-rollup `conflict_count` in `ProvenanceLedger` /
//!   `ConflictLedgerReport` (>3 conflicts and >3 secondary cap breaches) and
//!   hardened `grounding.rs` numeric unit suffix binding, `_`-prefixed
//!   percentages, partial/ambiguous suffix rejection, citation suffix
//!   exactness, and cross-ticker subject binding.

use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::json;
use terminalq_domain::bot::BotId;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_finance::{
    AssetClass, Coverage, EvidenceSourceKind, HoldingInput, Horizon, MandateConfig, NightWireAgent,
    ProvenanceLedgerEntry, ProvenanceStatus, RiskBand, TOP_LEDGER_VISIBLE_ROWS, apply_cap_policy,
    build_provenance_ledger, value_portfolio,
};
use terminalq_live::adapters::{
    AdapterRequestContext, EvidenceCacheStatus, EvidenceEnvelope, EvidenceFreshnessStatus,
    FredAdapterError, FredMacroAdapter, FredParseError, FredProviderConfig, LiveProviderKind,
    MarketQuote, parse_fred_series_json,
};
use terminalq_live::{
    AdapterCacheKey, BoundedHttpClient, ConflictLedgerConfig, DenyAllDisclosureVerifier,
    DisclosureBarrier, DisclosureCheckRequest, DisclosureDenial, DisclosureFuture,
    DisclosureGateOutcome, DisclosureVerifier, GroundingAuthority, GroundingDiscrepancy,
    HttpClientConfig, InMemoryDisclosureRecord, InMemoryDisclosureVerifier, LedgerArtifactStatus,
    LiveAccessContext, LiveObservationBatch, NumericUnit, RevocationBus, RevocationReason,
    RevocationStoreError, SqliteRevocationStore, VerifiedDisclosureApproval,
    aggregate_conflict_ledger, compute_disclosure_content_sha256, extract_numeric_tokens,
    parse_dispatch_draft_from_contribution, validate_dispatch_draft,
};
use terminalq_runtime::revocation_bus::{
    DisclosureAudienceScope, ReauthorizationStage, RevocationBus as RuntimeRevocationBus,
    RevocationReason as RuntimeRevocationReason, WorkAuthorization,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = TEST_DIR_COUNTER.fetch_add(1, Ordering::SeqCst);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("tq-t904-{label}-{pid}-{seq}"));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[derive(Clone)]
struct MockHttpResponse {
    status_line: String,
    body: Vec<u8>,
}

struct MockFredServer {
    base_url: String,
    hits: Arc<AtomicUsize>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockFredServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_mock_fred_server(responses: Vec<MockHttpResponse>) -> MockFredServer {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback 127.0.0.1 mock server");
    let addr = listener.local_addr().expect("mock server addr");
    let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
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
                let resp = {
                    let mut guard = q.lock().await;
                    if guard.len() > 1 {
                        guard.pop_front()
                    } else {
                        guard.front().cloned()
                    }
                };
                if let Some(resp) = resp {
                    let head = format!(
                        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        resp.status_line,
                        resp.body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&resp.body).await;
                    let _ = stream.shutdown().await;
                }
            });
        }
    });

    MockFredServer {
        base_url: format!("http://{addr}"),
        hits,
        handle,
    }
}

fn json_ok(body: impl Into<String>) -> MockHttpResponse {
    MockHttpResponse {
        status_line: "200 OK".to_string(),
        body: body.into().into_bytes(),
    }
}

fn ts(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339)
        .expect("valid timestamp")
        .with_timezone(&Utc)
}

fn principal(id: &str) -> PrincipalId {
    PrincipalId::parse(id).expect("valid principal")
}

fn fast_http_client() -> BoundedHttpClient {
    BoundedHttpClient::new(HttpClientConfig {
        connect_timeout: Duration::from_secs(2),
        total_deadline: Duration::from_secs(5),
        max_response_bytes: 256 * 1024,
        max_retries: 0,
        initial_backoff: Duration::from_millis(10),
        max_backoff: Duration::from_millis(25),
        allow_loopback_http: true,
        retry_rate_limit_429: false,
        user_agent: "terminalq-live-t904-test/0.1".to_string(),
    })
    .expect("bounded http client")
}

fn real_fred_dgs10_with_holidays() -> &'static str {
    r#"{
        "realtime_start": "2026-12-20",
        "realtime_end": "2026-12-20",
        "observation_start": "1600-01-01",
        "observation_end": "9999-12-31",
        "units": "lin",
        "output_type": 1,
        "file_type": "json",
        "order_by": "observation_date",
        "sort_order": "asc",
        "count": 4,
        "offset": 0,
        "limit": 100000,
        "observations": [
            {
                "realtime_start": "2026-12-20",
                "realtime_end": "2026-12-20",
                "date": "2026-12-16",
                "value": "4.18"
            },
            {
                "realtime_start": "2026-12-20",
                "realtime_end": "2026-12-20",
                "date": "2026-12-17",
                "value": "."
            },
            {
                "realtime_start": "2026-12-20",
                "realtime_end": "2026-12-20",
                "date": "2026-12-18",
                "value": "4.24"
            },
            {
                "realtime_start": "2026-12-20",
                "realtime_end": "2026-12-20",
                "date": "2026-12-19",
                "value": "."
            }
        ]
    }"#
}

fn quote_envelope(
    evidence_id: &str,
    provider_id: &str,
    symbol: &str,
    price: f64,
    obs_time: DateTime<Utc>,
    now: DateTime<Utc>,
) -> EvidenceEnvelope<MarketQuote> {
    EvidenceEnvelope {
        evidence_id: evidence_id.to_string(),
        provider_id: provider_id.to_string(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: format!("Quote {provider_id}"),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://quotes.example.test/v1/quote".to_string(),
        query: format!("symbol={symbol}"),
        observation_time: Some(obs_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(60),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(MarketQuote {
            symbol: symbol.to_string(),
            currency: "USD".to_string(),
            price,
            previous_close: None,
            day_open: None,
            day_high: None,
            day_low: None,
            volume: None,
            exchange: Some("NASDAQ".to_string()),
            market_state: Some("REGULAR".to_string()),
            observation_time: obs_time,
        }),
    }
}

// ===========================================================================
// TQ-117: Fail-closed SQLite revocation errors & persistence across restarts
// ===========================================================================

#[tokio::test]
async fn sqlite_revocation_lookup_error_fails_closed_with_zero_external_adapter_calls() {
    let dir = TempDir::new("revocation-sqlite-fault");
    let db_path = dir.file("revocations.sqlite3");
    let now = ts("2026-12-20T18:00:00Z");

    let store = SqliteRevocationStore::open(&db_path)
        .await
        .expect("open durable revocation store");

    // Fault-inject: drop `live_revoked_bindings` so any revocation lookup hits a real SQLite error.
    sqlx::query("DROP TABLE live_revoked_bindings")
        .execute(store.pool())
        .await
        .expect("drop live_revoked_bindings for fault injection");

    // Direct lookup MUST return Err(Storage), NEVER Ok(false)!
    let direct_err = store
        .is_binding_revoked("bnd_fault_1")
        .await
        .expect_err("missing table must fail closed");
    assert!(matches!(direct_err, RevocationStoreError::Storage(_)));

    // Adapter wired to the faulted durable revocation bus MUST fail closed with ZERO HTTP hits.
    let server = spawn_mock_fred_server(vec![json_ok(real_fred_dgs10_with_holidays())]).await;
    let bus = RevocationBus::with_durable_store_unhydrated(Arc::new(store.clone()));
    let cfg = FredProviderConfig::new("FRED Macro", &server.base_url);
    let adapter = FredMacroAdapter::new(fast_http_client(), cfg, Arc::clone(&bus))
        .expect("build fred adapter");
    let ctx = AdapterRequestContext::for_binding(principal("usr_owner_1"), "bnd_fault_1", 1, now);

    let err = adapter
        .fetch_series(&ctx, "DGS10")
        .await
        .expect_err("SQLite revocation lookup failure must block adapter fetch");
    assert!(matches!(
        err,
        FredAdapterError::Revoked {
            reason: RevocationReason::RevocationStoreUnavailable { .. }
        }
    ));
    assert_eq!(
        server.hits.load(Ordering::SeqCst),
        0,
        "zero external adapter HTTP requests permitted when revocation lookup errors"
    );

    // DisclosureBarrier backed by the same faulted durable cache bus also fails closed.
    let barrier = DisclosureBarrier::new(
        RuntimeRevocationBus::new(),
        Arc::new(DenyAllDisclosureVerifier),
    )
    .with_live_cache_bus(bus);
    let access_ctx = LiveAccessContext {
        operation_id: "op_fault_1".to_string(),
        owner_principal_id: principal("usr_owner_1"),
        acting_bot_id: BotId::parse("bot_vigil").expect("bot id"),
        room_id: RoomId::parse("room_night_wire").expect("room id"),
        service_binding_id: Some("bnd_fault_1".to_string()),
        account_ref: None,
        grant_id: None,
        required_scopes: BTreeSet::new(),
        policy_version: 1,
        enqueued_epoch: 1,
        now,
    };
    let outcome = barrier
        .evaluate_publication(
            &access_ctx,
            false,
            "run_fault_1",
            "summary",
            DisclosureAudienceScope::RoomMembers,
            None,
        )
        .await;
    assert!(matches!(
        outcome,
        DisclosureGateOutcome::BlockedByRevocation { .. }
    ));
}

#[tokio::test]
async fn closed_sqlite_pool_blocks_cached_adapter_access_fail_closed() {
    let dir = TempDir::new("revocation-closed-pool");
    let db_path = dir.file("revocations.sqlite3");
    let now = ts("2026-12-20T18:00:00Z");

    let store = SqliteRevocationStore::open(&db_path)
        .await
        .expect("open durable store");
    let bus = store.open_live_bus().await.expect("open hydrated bus");
    let server = spawn_mock_fred_server(vec![json_ok(real_fred_dgs10_with_holidays())]).await;
    let cfg = FredProviderConfig::new("FRED Macro", &server.base_url);
    let adapter = FredMacroAdapter::new(fast_http_client(), cfg, bus).expect("build fred adapter");
    let ctx = AdapterRequestContext::for_binding(principal("usr_owner_1"), "bnd_pool_1", 1, now);

    // Prime the adapter cache while SQLite is healthy.
    let env = adapter
        .fetch_series(&ctx, "DGS10")
        .await
        .expect("initial live fetch succeeds");
    assert_eq!(env.cache_status, EvidenceCacheStatus::LiveFetch);
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);

    // Close the SQLite pool to simulate a database outage; even cached reads MUST fail closed!
    store.pool().close().await;
    let err = adapter
        .fetch_series(&ctx, "DGS10")
        .await
        .expect_err("closed revocation DB must fail closed even on cached entry");
    assert!(matches!(
        err,
        FredAdapterError::Revoked {
            reason: RevocationReason::RevocationStoreUnavailable { .. }
        }
    ));
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn revoked_binding_and_epochs_persist_across_full_restart_with_zero_external_calls() {
    let dir = TempDir::new("revocation-restart");
    let db_path = dir.file("revocations.sqlite3");
    let t0 = ts("2026-12-20T18:00:00Z");
    let t1 = ts("2026-12-20T18:05:00Z");
    let server = spawn_mock_fred_server(vec![json_ok(real_fred_dgs10_with_holidays())]).await;

    // --- Process lifetime 1: fetch succeeds, then revoke binding, principal, and policy version ---
    let expected_binding_epoch;
    let expected_final_epoch;
    {
        let store1 = SqliteRevocationStore::open(&db_path)
            .await
            .expect("open store 1");
        let bus1 = store1.open_live_bus().await.expect("open bus 1");
        assert_eq!(bus1.epoch(), 1);

        let cfg1 = FredProviderConfig::new("FRED Macro", &server.base_url);
        let adapter1 =
            FredMacroAdapter::new(fast_http_client(), cfg1, Arc::clone(&bus1)).expect("adapter 1");
        let ctx = AdapterRequestContext::for_binding(principal("usr_owner_1"), "bnd_live_1", 1, t0);
        let initial = adapter1
            .fetch_series(&ctx, "DGS10")
            .await
            .expect("authorized fetch succeeds before revocation");
        assert_eq!(initial.freshness_status, EvidenceFreshnessStatus::Fresh);
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);

        let ev_binding = bus1
            .revoke_service_binding_durable("usr_owner_1", "bnd_live_1", t0)
            .await
            .expect("durable binding revocation");
        expected_binding_epoch = ev_binding.epoch();
        assert_eq!(expected_binding_epoch, 2);

        let ev_principal = bus1
            .revoke_principal_durable(&principal("usr_revoked_2"), t0)
            .await
            .expect("durable principal revocation");
        assert_eq!(ev_principal.epoch(), 3);

        let ev_policy = bus1
            .advance_policy_version_durable(&principal("usr_policy_3"), 3, t0)
            .await
            .expect("durable policy version advance");
        expected_final_epoch = ev_policy.epoch();
        assert_eq!(expected_final_epoch, 4);

        store1.pool().close().await;
    }

    // --- Process lifetime 2: brand-new store, brand-new bus, brand-new adapter ---
    let store2 = SqliteRevocationStore::open(&db_path)
        .await
        .expect("reopen store 2 after restart");
    assert_eq!(
        store2.current_epoch().await.expect("persisted epoch"),
        expected_final_epoch
    );
    assert!(
        store2
            .is_binding_revoked("bnd_live_1")
            .await
            .expect("check revoked binding")
    );
    assert!(
        !store2
            .is_binding_revoked("bnd_other_active")
            .await
            .expect("check unrelated binding")
    );

    let bus2 = store2
        .open_live_bus()
        .await
        .expect("hydrate bus 2 after restart");
    assert_eq!(bus2.epoch(), expected_final_epoch);

    let cfg2 = FredProviderConfig::new("FRED Macro", &server.base_url);
    let adapter2 =
        FredMacroAdapter::new(fast_http_client(), cfg2, Arc::clone(&bus2)).expect("adapter 2");

    // 1. Revoked ServiceBinding stays denied across restart with ZERO external calls.
    let revoked_binding_ctx =
        AdapterRequestContext::for_binding(principal("usr_owner_1"), "bnd_live_1", 1, t1);
    let err_binding = adapter2
        .fetch_series(&revoked_binding_ctx, "DGS10")
        .await
        .expect_err("revoked binding must stay denied after restart");
    assert_eq!(
        err_binding,
        FredAdapterError::Revoked {
            reason: RevocationReason::ServiceBindingRevoked {
                service_binding_id: "bnd_live_1".to_string(),
                epoch: expected_binding_epoch,
            }
        }
    );

    // 2. Revoked principal stays denied across restart with ZERO external calls.
    let revoked_principal_ctx =
        AdapterRequestContext::without_binding(principal("usr_revoked_2"), 1, t1);
    let err_principal = adapter2
        .fetch_series(&revoked_principal_ctx, "DGS10")
        .await
        .expect_err("revoked principal must stay denied after restart");
    assert!(matches!(
        err_principal,
        FredAdapterError::Revoked {
            reason: RevocationReason::PrincipalRevoked { .. }
        }
    ));

    // 3. Superseded policy_version stays denied across restart with ZERO external calls.
    let stale_policy_ctx = AdapterRequestContext::without_binding(principal("usr_policy_3"), 2, t1);
    let err_policy = adapter2
        .fetch_series(&stale_policy_ctx, "DGS10")
        .await
        .expect_err("superseded policy version must stay denied after restart");
    assert!(matches!(
        err_policy,
        FredAdapterError::Revoked {
            reason: RevocationReason::PolicyVersionSuperseded {
                policy_version: 2,
                min_active_policy_version: 3,
                ..
            }
        }
    ));

    // 4. Out-of-band direct insert into `live_revoked_bindings` (mirroring API sidecar writer)
    //    is enforced immediately without restart and with ZERO external calls.
    sqlx::query(
        "INSERT OR REPLACE INTO live_revoked_bindings (binding_id, owner_principal_id, revoked_at)
         VALUES ('bnd_oob_revoked', 'usr_owner_1', '2026-12-20T18:04:00Z')",
    )
    .execute(store2.pool())
    .await
    .expect("insert out-of-band revoked binding");
    let oob_ctx =
        AdapterRequestContext::for_binding(principal("usr_owner_1"), "bnd_oob_revoked", 1, t1);
    let err_oob = adapter2
        .fetch_series(&oob_ctx, "DGS10")
        .await
        .expect_err("out-of-band revocation must fail closed immediately");
    assert!(matches!(
        err_oob,
        FredAdapterError::Revoked {
            reason: RevocationReason::ServiceBindingRevoked {
                service_binding_id,
                ..
            }
        } if service_binding_id == "bnd_oob_revoked"
    ));

    // Verify ZERO external HTTP hits occurred during all post-restart denials!
    assert_eq!(
        server.hits.load(Ordering::SeqCst),
        1,
        "no external adapter HTTP requests may occur for revoked bindings after restart"
    );

    // 5. Hydrating RuntimeRevocationBus from the same SQLite store also rejects `bnd_live_1`
    //    and `bnd_oob_revoked` via `reauthorize_pre_execution`.
    let runtime_bus = RuntimeRevocationBus::new();
    let hydrated_epoch = store2
        .hydrate_runtime_bus(&runtime_bus)
        .await
        .expect("hydrate runtime bus");
    assert_eq!(hydrated_epoch, expected_final_epoch);
    for revoked_id in ["bnd_live_1", "bnd_oob_revoked"] {
        let auth = WorkAuthorization {
            operation_id: format!("op_check_{revoked_id}"),
            owner_principal_id: principal("usr_owner_1"),
            acting_bot_id: None,
            room_id: None,
            binding_id: Some(revoked_id.to_string()),
            account_ref: None,
            grant_id: None,
            required_scopes: BTreeSet::new(),
            disclosure_id: None,
            expected_content_sha256: None,
            expected_audience_scope: None,
            policy_version: 1,
            enqueued_epoch: runtime_bus.epoch(),
        };
        let denied = runtime_bus
            .reauthorize_pre_execution(&auth, t1)
            .expect_err("hydrated runtime bus must reject revoked binding");
        assert!(matches!(
            denied.reason,
            RuntimeRevocationReason::ServiceBindingRevoked { ref binding_id, .. }
            if binding_id == revoked_id
        ));
    }
}

// ===========================================================================
// TQ-118: Real St. Louis Fed FRED JSON parsing & "." bank-holiday rows
// ===========================================================================

#[tokio::test]
async fn fred_adapter_parses_real_stlouisfed_json_skips_holiday_dots_and_tracks_staleness() {
    let server = spawn_mock_fred_server(vec![
        json_ok(real_fred_dgs10_with_holidays()),
        // Stale case: trailing "." holidays after an older 2026-12-10 valid observation.
        json_ok(
            r#"{
                "realtime_start": "2026-12-20",
                "realtime_end": "2026-12-20",
                "observation_start": "1600-01-01",
                "observation_end": "9999-12-31",
                "units": "lin",
                "output_type": 1,
                "file_type": "json",
                "order_by": "observation_date",
                "sort_order": "asc",
                "count": 3,
                "offset": 0,
                "limit": 100000,
                "observations": [
                    {"realtime_start": "2026-12-20", "realtime_end": "2026-12-20", "date": "2026-12-10", "value": "4.05"},
                    {"realtime_start": "2026-12-20", "realtime_end": "2026-12-20", "date": "2026-12-18", "value": "."},
                    {"realtime_start": "2026-12-20", "realtime_end": "2026-12-20", "date": "2026-12-19", "value": "."}
                ]
            }"#,
        ),
        // All-dot response -> must still fail closed.
        json_ok(
            r#"{
                "realtime_start": "2026-12-20",
                "realtime_end": "2026-12-20",
                "units": "lin",
                "count": 2,
                "limit": 100000,
                "observations": [
                    {"date": "2026-12-18", "value": "."},
                    {"date": "2026-12-19", "value": "."}
                ]
            }"#,
        ),
        // Mismatched explicit series_id -> must still fail closed.
        json_ok(
            r#"{
                "series_id": "DFF",
                "realtime_start": "2026-12-20",
                "realtime_end": "2026-12-20",
                "observations": [
                    {"date": "2026-12-18", "value": "4.33"}
                ]
            }"#,
        ),
    ])
    .await;

    let now = ts("2026-12-20T18:00:00Z");
    let cfg = FredProviderConfig::new("St. Louis Fed FRED", &server.base_url);
    let adapter =
        FredMacroAdapter::new(fast_http_client(), cfg, RevocationBus::new()).expect("fred adapter");

    // 1. Fresh real FRED response with omitted series_id & "." holiday rows.
    let ctx_1 = AdapterRequestContext::without_binding(principal("usr_fred_1"), 1, now);
    let fresh_env = adapter
        .fetch_series(&ctx_1, "DGS10")
        .await
        .expect("real FRED JSON parses cleanly");
    assert_eq!(fresh_env.freshness_status, EvidenceFreshnessStatus::Fresh);
    assert_eq!(fresh_env.observation_time, Some(ts("2026-12-18T00:00:00Z")));
    assert_eq!(fresh_env.staleness_seconds, Some(66 * 3600));
    assert!(fresh_env.diagnostic_code.is_none());

    let payload = fresh_env.payload.as_ref().expect("fred payload present");
    assert_eq!(payload.series_id, "DGS10");
    assert_eq!(payload.units.as_deref(), Some("lin"));
    assert!((payload.latest_value - 4.24).abs() < 1e-9);
    assert_eq!(payload.observations.len(), 2);
    assert_eq!(
        payload.observations[1].date,
        NaiveDate::from_ymd_opt(2026, 12, 18).unwrap()
    );
    assert_eq!(payload.omitted_missing_observations, 2);

    // 2. Trailing "." holidays do NOT mask staleness: observation_time is 2026-12-10 -> Stale!
    let ctx_2 = AdapterRequestContext::without_binding(principal("usr_fred_2"), 1, now);
    let stale_env = adapter
        .fetch_series(&ctx_2, "DGS10")
        .await
        .expect("stale FRED response parses with staleness warning");
    assert_eq!(stale_env.freshness_status, EvidenceFreshnessStatus::Stale);
    assert_eq!(
        stale_env.diagnostic_code.as_deref(),
        Some("macro_observation_stale")
    );
    assert_eq!(stale_env.observation_time, Some(ts("2026-12-10T00:00:00Z")));
    assert_eq!(stale_env.staleness_seconds, Some(10 * 86_400 + 18 * 3_600));
    let stale_payload = stale_env.payload.as_ref().expect("stale payload");
    assert!((stale_payload.latest_value - 4.05).abs() < 1e-9);
    assert_eq!(stale_payload.omitted_missing_observations, 2);

    // 3. All-"." response fails closed as Unavailable / schema_drift.
    let ctx_3 = AdapterRequestContext::without_binding(principal("usr_fred_3"), 1, now);
    let all_dots = adapter
        .fetch_series(&ctx_3, "DGS10")
        .await
        .expect("all-dot response degrades to unavailable envelope");
    assert_eq!(
        all_dots.freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert!(all_dots.payload.is_none());
    assert_eq!(
        all_dots.diagnostic_code.as_deref(),
        Some("schema_drift_validation_failed")
    );

    // 4. Mismatched explicit series_id fails closed.
    let ctx_4 = AdapterRequestContext::without_binding(principal("usr_fred_4"), 1, now);
    let mismatch = adapter
        .fetch_series(&ctx_4, "DGS10")
        .await
        .expect("mismatched series_id degrades to unavailable envelope");
    assert_eq!(
        mismatch.freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert!(mismatch.payload.is_none());
    assert_eq!(
        mismatch.diagnostic_code.as_deref(),
        Some("schema_drift_validation_failed")
    );
}

#[test]
fn fred_parser_supports_descending_sort_order_and_rejects_unknown_fields() {
    let now = ts("2026-12-20T18:00:00Z");
    let desc_payload = parse_fred_series_json(
        r#"{
            "realtime_start": "2026-12-20",
            "realtime_end": "2026-12-20",
            "units": "lin",
            "sort_order": "desc",
            "count": 3,
            "limit": 10,
            "observations": [
                {"date": "2026-12-19", "value": "."},
                {"date": "2026-12-18", "value": "4.24"},
                {"date": "2026-12-17", "value": "4.19"}
            ]
        }"#,
        "DGS10",
        now,
    )
    .expect("descending real FRED response parses and normalizes to ascending");

    assert_eq!(desc_payload.series_id, "DGS10");
    assert_eq!(desc_payload.observations.len(), 2);
    assert_eq!(
        desc_payload.observations[0].date,
        NaiveDate::from_ymd_opt(2026, 12, 17).unwrap()
    );
    assert_eq!(
        desc_payload.observations[1].date,
        NaiveDate::from_ymd_opt(2026, 12, 18).unwrap()
    );
    assert!((desc_payload.latest_value - 4.24).abs() < 1e-9);
    assert_eq!(desc_payload.omitted_missing_observations, 1);

    // Genuine schema drift (unknown field) still fails closed.
    let err = parse_fred_series_json(
        r#"{
            "realtime_start": "2026-12-20",
            "unexpected_meta": "boom",
            "observations": [{"date": "2026-12-18", "value": "4.24"}]
        }"#,
        "DGS10",
        now,
    )
    .expect_err("unknown field must still be rejected");
    assert_eq!(err, FredParseError::MalformedJson);
}

// ===========================================================================
// TQ-131: Conflict rollup exact pre-rollup counts & >3 cap breaches
// ===========================================================================

#[test]
fn conflict_rollup_reports_exact_pre_rollup_count_for_five_conflicts_and_five_cap_breaches() {
    let now = ts("2026-12-20T22:05:00Z");
    let obs = ts("2026-12-20T22:04:00Z");

    // 1. Feed 5 distinct cross-provider quote conflicts into aggregate_conflict_ledger.
    let mut batch = LiveObservationBatch::new();
    for (idx, sym) in ["AAPL", "AMZN", "GOOGL", "META", "MSFT"].iter().enumerate() {
        let base = 100.0 + (idx as f64) * 25.0;
        batch.quotes.push(quote_envelope(
            &format!("ev_primary_{idx}"),
            "market_quotes",
            sym,
            base,
            obs,
            now,
        ));
        batch.quotes.push(quote_envelope(
            &format!("ev_secondary_{idx}"),
            "market_quotes_alt",
            sym,
            base * 1.05,
            obs,
            now,
        ));
    }

    let report = aggregate_conflict_ledger(&batch, &ConflictLedgerConfig::default(), now)
        .expect("aggregate 5 conflicts");
    assert_eq!(report.conflicts.len(), 5);
    assert_eq!(
        report.ledger.conflict_count, 5,
        "conflict_count must reflect exact pre-rollup count (5), not truncated visible row count (3)"
    );
    assert!(report.ledger.invariants_hold());

    let visible_flags = report
        .ledger
        .provenance_entries
        .iter()
        .filter(|row| row.status == ProvenanceStatus::Flag)
        .count();
    assert_eq!(visible_flags, TOP_LEDGER_VISIBLE_ROWS);

    let artifact = report
        .to_ledger_artifact(
            "art_ledger_five_conflicts",
            "room_night_wire",
            1,
            now,
            LedgerArtifactStatus::Current,
        )
        .expect("materialize ledger artifact");
    assert_eq!(artifact.conflict_count, 5);
    assert!(artifact.invariants_hold());

    // All 10 evidence IDs remain attached across the 3 top-rail flag rows.
    let preserved: BTreeSet<&str> = artifact
        .provenance_entries
        .iter()
        .flat_map(|row| row.evidence_ids.iter().map(String::as_str))
        .collect();
    assert_eq!(preserved.len(), 10);

    // 2. Pass 5 equal-weight (20%) single-name cap breaches under Conservative (10% cap)
    //    plus 1 explicit conflict directly to build_provenance_ledger -> NO TooManyFlaggedLedgerEntries!
    let holdings: Vec<HoldingInput> = ["AAPL", "AMZN", "GOOGL", "META", "MSFT"]
        .iter()
        .map(|sym| HoldingInput {
            symbol: (*sym).to_string(),
            name: format!("{sym} Inc."),
            asset_class: AssetClass::SingleNameEquity,
            shares: Some(100.0),
            market_value_cents: 2_000_000,
            last_price_cents: Some(20_000),
            change_bps: Some(50),
            cost_basis_cents: None,
            sector: None,
            source_currency: None,
            source_market_value: None,
            fx_rate_applied: None,
            fx_as_of: None,
        })
        .collect();
    let mut valued = value_portfolio("2026-12-20T22:00:00Z", "USD", &holdings).expect("value book");
    let cap_eval = apply_cap_policy(&mut valued, RiskBand::Conservative).expect("apply cap");
    assert!(cap_eval.primary_breach.is_some());
    assert_eq!(cap_eval.secondary_breaches.len(), 4);

    let base_entries = vec![ProvenanceLedgerEntry {
        entry_id: "prov_eps_spread_aapl".to_string(),
        tag: "CONSENSUS".to_string(),
        text: "AAPL EPS differs $0.04".to_string(),
        status: ProvenanceStatus::Flag,
        recorded_at: Some("2026-12-20T22:00:00Z".to_string()),
        evidence_ids: vec!["ev_consensus_aapl".to_string()],
    }];
    let cap_ledger = build_provenance_ledger(
        base_entries,
        Some(&cap_eval),
        "2026-12-20T22:00:00Z",
        8,
        "Live read-only sources · not advice.",
    )
    .expect("5 flagged rows (1 base + 4 secondary cap breaches) must roll up without error");
    assert!(cap_ledger.invariants_hold());
    assert_eq!(cap_ledger.conflict_count, 5);
    assert_eq!(cap_ledger.provenance_entries.len(), TOP_LEDGER_VISIBLE_ROWS);
}

// ===========================================================================
// TQ-131: Grounding suffix binding, _-prefixed percentages & subject binding
// ===========================================================================

#[test]
fn grounding_extracts_unit_suffixes_and_rejects_mismatched_partial_suffixes_and_ticker_swaps() {
    let now = ts("2026-12-20T18:00:00Z");
    let obs_time = ts("2026-12-20T17:55:00Z");

    let mut batch = LiveObservationBatch::new();
    batch.quotes.push(quote_envelope(
        "ev_quote_aapl_exact",
        "market_quotes",
        "AAPL",
        224.18,
        obs_time,
        now,
    ));
    batch.quotes.push(quote_envelope(
        "ev_quote_nvda_exact",
        "market_quotes",
        "NVDA",
        135.50,
        obs_time,
        now,
    ));

    // Include a real FRED DGS10 payload with `units: "lin"` to verify percent grounding works.
    let fred_payload =
        parse_fred_series_json(real_fred_dgs10_with_holidays(), "DGS10", now).expect("parse FRED");
    batch.macro_series.push(EvidenceEnvelope {
        evidence_id: "ev_fred_dgs10_exact".to_string(),
        provider_id: "fred_macro".to_string(),
        provider_kind: LiveProviderKind::MacroFred,
        source_name: "St. Louis Fed FRED".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://api.stlouisfed.org/fred/series/observations".to_string(),
        query: "file_type=json&series_id=DGS10".to_string(),
        observation_time: Some(fred_payload.observation_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(66 * 3600),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(fred_payload),
    });

    let ledger = aggregate_conflict_ledger(&batch, &ConflictLedgerConfig::default(), now)
        .expect("aggregate ledger");
    let mandate = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);
    let auth = GroundingAuthority::from_live_context(&batch, &ledger, mandate, None, false)
        .expect("build grounding authority");

    // 1. Exact TQ-131 extraction requirement: all 4 suffixed / underscore-prefixed numbers extracted & rejected!
    let ungrounded_text = "Target is 999dollars, 250pct, 50usd, risk_88.8%.";
    let tokens = extract_numeric_tokens(ungrounded_text, &auth);
    let extracted_pairs: Vec<(NumericUnit, f64)> =
        tokens.iter().map(|t| (t.unit, t.value)).collect();
    assert_eq!(
        extracted_pairs,
        vec![
            (NumericUnit::Currency, 999.0),
            (NumericUnit::Percent, 250.0),
            (NumericUnit::Currency, 50.0),
            (NumericUnit::Percent, 88.8),
        ]
    );

    let draft_ungrounded = parse_dispatch_draft_from_contribution(
        NightWireAgent::Mara,
        &json!({
            "summary": ungrounded_text,
            "observations": ["DGS10 is 4.24%."],
            "interpretations": ["STANCE: neutral"],
            "citations": ["ev_fred_dgs10_exact"]
        }),
        false,
        None,
    )
    .expect("parse ungrounded draft");
    let rep_ungrounded = validate_dispatch_draft(&draft_ungrounded, &auth);
    assert!(!rep_ungrounded.passed);
    let ungrounded_vals: Vec<f64> = rep_ungrounded
        .discrepancies
        .iter()
        .filter_map(|d| match d {
            GroundingDiscrepancy::UngroundedNumber {
                parsed_value,
                field,
                ..
            } if field == "summary" => Some(*parsed_value),
            _ => None,
        })
        .collect();
    assert_eq!(ungrounded_vals, vec![999.0, 250.0, 50.0, 88.8]);

    // 2. Partial, ambiguous, or conflicting suffixes MUST fail closed (never silently skipped or matched!).
    let draft_bad_suffixes = parse_dispatch_draft_from_contribution(
        NightWireAgent::Mara,
        &json!({
            "summary": "AAPL is 224.18usdx and 224.18us with $224.18pct and DGS10 4.24pcts.",
            "observations": ["AAPL valuation is 15x while cap is 15%."],
            "interpretations": ["STANCE: neutral"],
            "citations": ["ev_quote_aapl_exact", "ev_fred_dgs10_exact"]
        }),
        false,
        None,
    )
    .expect("parse bad-suffix draft");
    let rep_bad_suffixes = validate_dispatch_draft(&draft_bad_suffixes, &auth);
    assert!(!rep_bad_suffixes.passed);
    let bad_raw_tokens: Vec<&str> = rep_bad_suffixes
        .discrepancies
        .iter()
        .filter_map(|d| match d {
            GroundingDiscrepancy::UngroundedNumber { raw_token, .. } => Some(raw_token.as_str()),
            _ => None,
        })
        .collect();
    assert!(bad_raw_tokens.contains(&"224.18usdx"), "{bad_raw_tokens:?}");
    assert!(bad_raw_tokens.contains(&"224.18us"), "{bad_raw_tokens:?}");
    assert!(bad_raw_tokens.contains(&"$224.18pct"), "{bad_raw_tokens:?}");
    assert!(bad_raw_tokens.contains(&"4.24pcts"), "{bad_raw_tokens:?}");
    assert!(
        bad_raw_tokens.contains(&"15x"),
        "15x (Scalar) must not match 15% (Percent): {bad_raw_tokens:?}"
    );

    // 3. Cross-entity swap: attributing AAPL's $224.18 price to NVDA fails closed!
    let draft_ticker_swap = parse_dispatch_draft_from_contribution(
        NightWireAgent::Mara,
        &json!({
            "summary": "NVDA trades at $224.18.",
            "observations": ["DGS10 is 4.24%."],
            "interpretations": ["STANCE: neutral"],
            "citations": ["ev_quote_nvda_exact", "ev_fred_dgs10_exact"]
        }),
        false,
        None,
    )
    .expect("parse swapped-ticker draft");
    let rep_swap = validate_dispatch_draft(&draft_ticker_swap, &auth);
    assert!(
        !rep_swap.passed,
        "NVDA claiming AAPL's $224.18 price must be rejected"
    );
    assert!(rep_swap.discrepancies.iter().any(|d| matches!(
        d,
        GroundingDiscrepancy::UngroundedNumber { raw_token, .. } if raw_token == "$224.18"
    )));

    // 4. Partial/ambiguous citation suffixes are rejected as InventedCitation.
    let draft_bad_citation = parse_dispatch_draft_from_contribution(
        NightWireAgent::Mara,
        &json!({
            "summary": "Per ev_fred_dgs10, DGS10 is 4.24percent and AAPL trades at 224.18usd.",
            "observations": ["NVDA is $135.50."],
            "interpretations": ["STANCE: neutral"],
            "citations": ["ev_fred_dgs10_exact_extra", "ev_quote_aapl"]
        }),
        false,
        None,
    )
    .expect("parse bad-citation draft");
    let rep_bad_cit = validate_dispatch_draft(&draft_bad_citation, &auth);
    assert!(!rep_bad_cit.passed);
    let invented: Vec<&str> = rep_bad_cit
        .discrepancies
        .iter()
        .filter_map(|d| match d {
            GroundingDiscrepancy::InventedCitation { citation } => Some(citation.as_str()),
            _ => None,
        })
        .collect();
    assert!(invented.contains(&"ev_fred_dgs10_exact_extra"));
    assert!(invented.contains(&"ev_quote_aapl"));
    assert!(invented.contains(&"ev_fred_dgs10"));

    // 5. Properly bound subjects, exact unit suffixes (`224.18usd`, `4.24percent`),
    //    and exact citations pass cleanly!
    let draft_valid = parse_dispatch_draft_from_contribution(
        NightWireAgent::Mara,
        &json!({
            "summary": "AAPL is 224.18usd, NVDA is $135.50, DGS10 is 4.24percent.",
            "observations": ["Mandate cap is 15% per ev_fred_dgs10_exact."],
            "interpretations": ["STANCE: neutral"],
            "citations": ["ev_quote_aapl_exact", "ev_quote_nvda_exact", "ev_fred_dgs10_exact"]
        }),
        false,
        None,
    )
    .expect("parse valid draft");
    let rep_valid = validate_dispatch_draft(&draft_valid, &auth);
    assert!(
        rep_valid.passed,
        "valid draft with exact suffixes and subject binding must pass: {:?}",
        rep_valid.discrepancies
    );
}

// ===========================================================================
// Round 2 Regressions (F1, F2, F3): Non-panicking decode, fail-closed runtime
// hydration, uppercase prose headings, 1-letter & dotted ticker subject binding
// ===========================================================================

#[tokio::test]
async fn corrupt_or_null_revocation_columns_fail_closed_without_panicking() {
    let dir = TempDir::new("revocation-corrupt-columns");
    let db_path = dir.file("corrupt.sqlite3");

    let store = SqliteRevocationStore::open(&db_path)
        .await
        .expect("open durable revocation store");

    // 1. Recreate `live_policy_version_floors` without NOT NULL / CHECK constraints
    //    and inject a NULL `min_policy_version` so row decoding fails cleanly via `try_get`.
    sqlx::query("DROP TABLE live_policy_version_floors")
        .execute(store.pool())
        .await
        .expect("drop floors table");
    sqlx::query(
        "CREATE TABLE live_policy_version_floors (
            principal_id TEXT,
            min_policy_version INTEGER,
            revocation_epoch INTEGER,
            updated_at TEXT
        )",
    )
    .execute(store.pool())
    .await
    .expect("recreate permissive floors table");
    sqlx::query(
        "INSERT INTO live_policy_version_floors (principal_id, min_policy_version, revocation_epoch, updated_at)
         VALUES ('usr_corrupt_1', NULL, 2, '2026-12-20T18:00:00Z')",
    )
    .execute(store.pool())
    .await
    .expect("insert null min_policy_version row");

    let key = AdapterCacheKey::for_binding(
        &principal("usr_corrupt_1"),
        "bnd_corrupt_1",
        1,
        "fred_macro",
        "series_id=DGS10",
    )
    .expect("valid cache key");

    let verify_err = store
        .verify_key_active(&key)
        .await
        .expect_err("NULL min_policy_version must fail closed without panicking");
    assert!(matches!(
        verify_err,
        RevocationReason::RevocationStoreUnavailable { .. }
    ));

    let snap_err = store
        .load_snapshot()
        .await
        .expect_err("load_snapshot must fail closed on NULL column without panicking");
    assert!(
        matches!(
            snap_err,
            RevocationStoreError::Storage(_) | RevocationStoreError::CorruptState(_)
        ),
        "expected Storage or CorruptState error, got {snap_err:?}"
    );

    // 2. Inject a NULL `revoked_at` TEXT column (which triggers sqlx UnexpectedNullError
    //    inside `row.try_get::<String, _>` and would have panicked under `row.get`),
    //    plus a corrupt non-integer string `revocation_epoch`.
    sqlx::query("DELETE FROM live_policy_version_floors")
        .execute(store.pool())
        .await
        .expect("clear floors table");
    sqlx::query("DROP TABLE live_revoked_bindings")
        .execute(store.pool())
        .await
        .expect("drop bindings table");
    sqlx::query(
        "CREATE TABLE live_revoked_bindings (
            binding_id TEXT,
            owner_principal_id TEXT,
            revoked_at TEXT
        )",
    )
    .execute(store.pool())
    .await
    .expect("recreate permissive bindings table");
    sqlx::query("DROP TABLE live_revoked_binding_epochs")
        .execute(store.pool())
        .await
        .expect("drop binding epochs table");
    sqlx::query(
        "CREATE TABLE live_revoked_binding_epochs (
            binding_id TEXT,
            owner_principal_id TEXT,
            revocation_epoch TEXT,
            revoked_at TEXT
        )",
    )
    .execute(store.pool())
    .await
    .expect("recreate corrupt binding epochs table");
    sqlx::query(
        "INSERT INTO live_revoked_bindings (binding_id, owner_principal_id, revoked_at)
         VALUES ('bnd_corrupt_1', 'usr_corrupt_1', NULL)",
    )
    .execute(store.pool())
    .await
    .expect("insert revoked binding with NULL revoked_at");
    sqlx::query(
        "INSERT INTO live_revoked_binding_epochs (binding_id, owner_principal_id, revocation_epoch, revoked_at)
         VALUES ('bnd_corrupt_1', 'usr_corrupt_1', 'not_an_integer', '2026-12-20T18:00:00Z')",
    )
    .execute(store.pool())
    .await
    .expect("insert corrupt string epoch");

    let binding_verify_err = store
        .verify_key_active(&key)
        .await
        .expect_err("wrong-type revocation_epoch must fail closed without panicking");
    assert!(matches!(
        binding_verify_err,
        RevocationReason::RevocationStoreUnavailable { .. }
    ));

    let binding_snap_err = store
        .load_snapshot()
        .await
        .expect_err("load_snapshot must fail closed on NULL TEXT column without panicking");
    assert!(matches!(binding_snap_err, RevocationStoreError::Storage(_)));
}

#[tokio::test]
async fn hydrate_runtime_bus_fails_closed_on_corrupt_rows_and_handles_idempotent_rehydration() {
    let dir = TempDir::new("revocation-hydrate-fail-closed");
    let now = ts("2026-12-20T18:00:00Z");

    // 1. Corrupt persisted `principal_id` in `live_revoked_principals` must fail closed.
    let bad_principal_store = SqliteRevocationStore::open(&dir.file("bad_principal.sqlite3"))
        .await
        .expect("open bad principal store");
    sqlx::query(
        "INSERT INTO live_revoked_principals (principal_id, revocation_epoch, revoked_at)
         VALUES ('INVALID PRINCIPAL!', 2, '2026-12-20T18:00:00Z')",
    )
    .execute(bad_principal_store.pool())
    .await
    .expect("insert corrupt principal row");

    let err_principal = bad_principal_store
        .hydrate_runtime_bus(&RuntimeRevocationBus::new())
        .await
        .expect_err("corrupt principal_id must fail closed instead of silently skipping");
    assert!(matches!(
        err_principal,
        RevocationStoreError::CorruptState(_)
    ));

    // 2. Corrupt unprefixed `binding_id` in `live_revoked_bindings` must fail closed.
    let bad_binding_store = SqliteRevocationStore::open(&dir.file("bad_binding.sqlite3"))
        .await
        .expect("open bad binding store");
    sqlx::query(
        "INSERT INTO live_revoked_bindings (binding_id, owner_principal_id, revoked_at)
         VALUES ('notprefixed', 'usr_owner_1', '2026-12-20T18:00:00Z')",
    )
    .execute(bad_binding_store.pool())
    .await
    .expect("insert corrupt binding row");

    let err_binding = bad_binding_store
        .hydrate_runtime_bus(&RuntimeRevocationBus::new())
        .await
        .expect_err("corrupt binding_id rejected by RuntimeRevocationBus must fail closed");
    assert!(matches!(err_binding, RevocationStoreError::CorruptState(_)));

    // 3. Valid write rejects unprefixed binding_id consistently too.
    let write_err = bad_binding_store
        .revoke_service_binding("usr_owner_1", "notprefixed", now)
        .await
        .expect_err("unprefixed binding_id must be rejected at write time");
    assert!(matches!(
        write_err,
        RevocationStoreError::InvalidIdentifier {
            field: "binding_id",
            ..
        }
    ));

    // 4. Re-hydrating an already-advanced RuntimeRevocationBus (policy version already >= stored floor)
    //    succeeds idempotently instead of failing on PolicyVersionRegression.
    let valid_store = SqliteRevocationStore::open(&dir.file("idempotent.sqlite3"))
        .await
        .expect("open valid store");
    valid_store
        .advance_policy_version(&principal("usr_owner_1"), 3, now)
        .await
        .expect("persist floor 3");

    let runtime_bus = RuntimeRevocationBus::new();
    runtime_bus
        .advance_policy_version(&principal("usr_owner_1"), 5, now)
        .expect("advance runtime bus to 5");
    let hydrated_epoch = valid_store
        .hydrate_runtime_bus(&runtime_bus)
        .await
        .expect("re-hydrating lower persisted floor into advanced bus is idempotent");
    assert_eq!(hydrated_epoch, 2);
}

#[test]
fn grounding_handles_uppercase_prose_labels_and_one_letter_or_dotted_tickers() {
    let now = ts("2026-12-20T18:00:00Z");
    let obs_time = ts("2026-12-20T17:55:00Z");

    let mut batch = LiveObservationBatch::new();
    batch.quotes.push(quote_envelope(
        "ev_quote_aapl_r2",
        "market_quotes",
        "AAPL",
        224.18,
        obs_time,
        now,
    ));
    batch.quotes.push(quote_envelope(
        "ev_quote_v_r2",
        "market_quotes",
        "V",
        310.00,
        obs_time,
        now,
    ));
    batch.quotes.push(quote_envelope(
        "ev_quote_f_r2",
        "market_quotes",
        "F",
        11.20,
        obs_time,
        now,
    ));
    batch.quotes.push(quote_envelope(
        "ev_quote_brkb_r2",
        "market_quotes",
        "BRK.B",
        450.00,
        obs_time,
        now,
    ));

    let fred_payload =
        parse_fred_series_json(real_fred_dgs10_with_holidays(), "DGS10", now).expect("parse FRED");
    batch.macro_series.push(EvidenceEnvelope {
        evidence_id: "ev_fred_dgs10_r2".to_string(),
        provider_id: "fred_macro".to_string(),
        provider_kind: LiveProviderKind::MacroFred,
        source_name: "St. Louis Fed FRED".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://api.stlouisfed.org/fred/series/observations".to_string(),
        query: "file_type=json&series_id=DGS10".to_string(),
        observation_time: Some(fred_payload.observation_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(66 * 3600),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(fred_payload),
    });

    let ledger = aggregate_conflict_ledger(&batch, &ConflictLedgerConfig::default(), now)
        .expect("aggregate ledger");
    let mandate = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);
    let auth = GroundingAuthority::from_live_context(&batch, &ledger, mandate, None, false)
        .expect("build grounding authority");

    // 1. Valid grounded clauses with uppercase prose labels ("PRICE", "YIELD", "CLOSE", "TRIM")
    //    or arbitrary uppercase heading words after a known subject MUST PASS!
    let valid_labels_draft = parse_dispatch_draft_from_contribution(
        NightWireAgent::Mara,
        &json!({
            "summary": "AAPL PRICE: $224.18; DGS10 YIELD: 4.24%.",
            "observations": [
                "AAPL CLOSE: $224.18 and AAPL MARKER: $224.18.",
                "V trades at $310.00, F trades at $11.20, and BRK.B trades at $450.00."
            ],
            "interpretations": ["STANCE: neutral"],
            "citations": [
                "ev_quote_aapl_r2",
                "ev_quote_v_r2",
                "ev_quote_f_r2",
                "ev_quote_brkb_r2",
                "ev_fred_dgs10_r2"
            ]
        }),
        false,
        None,
    )
    .expect("parse valid labels draft");
    let valid_rep = validate_dispatch_draft(&valid_labels_draft, &auth);
    assert!(
        valid_rep.passed,
        "uppercase prose labels and valid 1-letter/dotted tickers must pass: {:?}",
        valid_rep.discrepancies
    );

    // 2. Cross-ticker swaps on 1-letter (`V`, `F`) and dotted (`BRK.B`, unknown `BF.B`)
    //    tickers MUST FAIL CLOSED as UngroundedNumber!
    for swap_sentence in [
        "V trades at $224.18.",
        "F trades at $224.18.",
        "BRK.B trades at $224.18.",
        "BF.B trades at $224.18.",
    ] {
        let swap_draft = parse_dispatch_draft_from_contribution(
            NightWireAgent::Mara,
            &json!({
                "summary": swap_sentence,
                "observations": ["DGS10 YIELD: 4.24%."],
                "interpretations": ["STANCE: neutral"],
                "citations": ["ev_quote_aapl_r2", "ev_quote_v_r2", "ev_quote_f_r2", "ev_quote_brkb_r2", "ev_fred_dgs10_r2"]
            }),
            false,
            None,
        )
        .expect("parse swap draft");
        let rep = validate_dispatch_draft(&swap_draft, &auth);
        assert!(
            !rep.passed,
            "cross-ticker swap {swap_sentence:?} must be rejected"
        );
        assert!(
            rep.discrepancies.iter().any(|d| matches!(
                d,
                GroundingDiscrepancy::UngroundedNumber { raw_token, .. } if raw_token == "$224.18"
            )),
            "expected UngroundedNumber($224.18) for {swap_sentence:?}, got {:?}",
            rep.discrepancies
        );
    }
}

// ===========================================================================
// Round 3 Regressions (F1, F2, F3, F4): Nearest-ticker precedence, dotted
// abbreviations, real public tickers (NET/SPOT), and Step 6 TOCTOU revocation
// ===========================================================================

#[test]
fn grounding_enforces_nearest_ticker_precedence_dotted_abbreviations_and_public_tickers() {
    let now = ts("2026-12-20T18:00:00Z");
    let obs_time = ts("2026-12-20T17:55:00Z");

    // Only AAPL ($224.18) and DGS10 (4.24%) are authorized; NVDA, NET, SPOT, BF.B are absent.
    let mut batch = LiveObservationBatch::new();
    batch.quotes.push(quote_envelope(
        "ev_quote_aapl_r3",
        "market_quotes",
        "AAPL",
        224.18,
        obs_time,
        now,
    ));

    let fred_payload =
        parse_fred_series_json(real_fred_dgs10_with_holidays(), "DGS10", now).expect("parse FRED");
    batch.macro_series.push(EvidenceEnvelope {
        evidence_id: "ev_fred_dgs10_r3".to_string(),
        provider_id: "fred_macro".to_string(),
        provider_kind: LiveProviderKind::MacroFred,
        source_name: "St. Louis Fed FRED".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://api.stlouisfed.org/fred/series/observations".to_string(),
        query: "file_type=json&series_id=DGS10".to_string(),
        observation_time: Some(fred_payload.observation_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(66 * 3600),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(fred_payload),
    });

    let ledger = aggregate_conflict_ledger(&batch, &ConflictLedgerConfig::default(), now)
        .expect("aggregate ledger");
    let mandate = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);
    let auth = GroundingAuthority::from_live_context(&batch, &ledger, mandate, None, false)
        .expect("build grounding authority");

    // F1 + F3: All cross-ticker bypass patterns (including absent NVDA, NET, SPOT) MUST FAIL CLOSED.
    for bypass_sentence in [
        "AAPL rose and NVDA trades at $224.18.",
        "AAPL lagged NVDA at $224.18.",
        "AAPL (NVDA): $224.18.",
        "AAPL NVDA: $224.18.",
        "AAPL rose NVDA: $224.18.",
        "AAPL / NVDA: $224.18.",
        "AAPL [NVDA: $224.18].",
        "NVDA U.S. price is $224.18.",
        "NVDA 4:00 P.M. quote is $224.18.",
        "AAPL rose in the U.S. $224.18 for NVDA.",
        "NVDA 4:00 p.m. quote is $224.18.",
        "NVDA 4:00P.M. quote is $224.18.",
        "NVDA e.g. $224.18.",
        "NVDA U.S.A. price is $224.18.",
        "NVDA Inc. trades at $224.18.",
        "NVDA Corp. price is $224.18.",
        "NVDA — $224.18.",
        "NVDA – $224.18.",
        "$224.18 for NVDA on AAPL news.",
        "NET trades at $224.18.",
        "SPOT trades at $224.18.",
    ] {
        let draft = parse_dispatch_draft_from_contribution(
            NightWireAgent::Mara,
            &json!({
                "summary": bypass_sentence,
                "observations": ["DGS10 YIELD: 4.24%."],
                "interpretations": ["STANCE: neutral"],
                "citations": ["ev_quote_aapl_r3", "ev_fred_dgs10_r3"]
            }),
            false,
            None,
        )
        .expect("parse bypass draft");
        let rep = validate_dispatch_draft(&draft, &auth);
        assert!(
            !rep.passed,
            "cross-ticker bypass {bypass_sentence:?} must be rejected"
        );
        assert!(
            rep.discrepancies.iter().any(|d| matches!(
                d,
                GroundingDiscrepancy::UngroundedNumber { raw_token, .. } if raw_token == "$224.18"
            )),
            "expected UngroundedNumber($224.18) for {bypass_sentence:?}, got {:?}",
            rep.discrepancies
        );
    }

    // F1 + F2: Structural field labels (`AAPL PRICE:`, `DGS10 YIELD:`) and dotted
    // geographic/time abbreviations (`U.S.`) MUST PASS!
    let valid_draft = parse_dispatch_draft_from_contribution(
        NightWireAgent::Mara,
        &json!({
            "summary": "AAPL PRICE: $224.18; DGS10 YIELD: 4.24%.",
            "observations": [
                "U.S. 10-year yield is 4.24%.",
                "Rate is 4.24% in U.S. markets.",
                "AAPL rose — 10-year yield is 4.24%."
            ],
            "interpretations": ["STANCE: neutral"],
            "citations": ["ev_quote_aapl_r3", "ev_fred_dgs10_r3"]
        }),
        false,
        None,
    )
    .expect("parse valid draft");
    let valid_rep = validate_dispatch_draft(&valid_draft, &auth);
    assert!(
        valid_rep.passed,
        "uppercase field labels and U.S. abbreviation must pass: {:?}",
        valid_rep.discrepancies
    );

    // F3 + F4: Underscore-prefixed malformed numeric suffixes (`target_50usdx`) and
    // conflicting currency prefix/suffix (`$224.18eur`, `$224.18gbp`) MUST FAIL CLOSED!
    let malformed_draft = parse_dispatch_draft_from_contribution(
        NightWireAgent::Mara,
        &json!({
            "summary": "AAPL is $224.18eur and $224.18gbp with target_50usdx.",
            "observations": ["DGS10 YIELD: 4.24%."],
            "interpretations": ["STANCE: neutral"],
            "citations": ["ev_quote_aapl_r3", "ev_fred_dgs10_r3"]
        }),
        false,
        None,
    )
    .expect("parse malformed currency/underscore suffix draft");
    let malformed_rep = validate_dispatch_draft(&malformed_draft, &auth);
    assert!(!malformed_rep.passed);
    let malformed_tokens: Vec<&str> = malformed_rep
        .discrepancies
        .iter()
        .filter_map(|d| match d {
            GroundingDiscrepancy::UngroundedNumber { raw_token, .. } => Some(raw_token.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        malformed_tokens.contains(&"$224.18eur"),
        "expected $224.18eur rejected: {malformed_tokens:?}"
    );
    assert!(
        malformed_tokens.contains(&"$224.18gbp"),
        "expected $224.18gbp rejected: {malformed_tokens:?}"
    );
    assert!(
        malformed_tokens.contains(&"50usdx"),
        "expected target_50usdx rejected: {malformed_tokens:?}"
    );
}

struct OutOfBandRevokingVerifier {
    inner: InMemoryDisclosureVerifier,
    revocation_store: SqliteRevocationStore,
    binding_to_revoke: String,
    owner_principal_id: String,
}

impl DisclosureVerifier for OutOfBandRevokingVerifier {
    fn verify_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>> {
        self.inner.verify_approval(request)
    }

    fn verify_and_consume_approval<'a>(
        &'a self,
        request: &'a DisclosureCheckRequest,
    ) -> DisclosureFuture<'a, Result<VerifiedDisclosureApproval, DisclosureDenial>> {
        Box::pin(async move {
            let approval = self.inner.verify_and_consume_approval(request).await?;
            // Simulate an out-of-band SQLite revocation landing during async consumption await.
            sqlx::query(
                "INSERT OR REPLACE INTO live_revoked_bindings (binding_id, owner_principal_id, revoked_at)
                 VALUES (?, ?, '2026-12-20T18:01:00Z')",
            )
            .bind(&self.binding_to_revoke)
            .bind(&self.owner_principal_id)
            .execute(self.revocation_store.pool())
            .await
            .expect("insert out-of-band revocation during consume");
            Ok(approval)
        })
    }
}

#[tokio::test]
async fn disclosure_barrier_step6_blocks_out_of_band_sqlite_revocation_during_consume() {
    let dir = TempDir::new("disclosure-step6-toctou");
    let db_path = dir.file("revocations.sqlite3");
    let now = ts("2026-12-20T18:00:00Z");
    let expires_at = ts("2026-12-20T19:00:00Z");

    let store = SqliteRevocationStore::open(&db_path)
        .await
        .expect("open durable revocation store");
    let live_bus = store.open_live_bus().await.expect("open hydrated live bus");

    let owner = principal("usr_owner_1");
    let bot = BotId::parse("bot_vigil").expect("bot id");
    let room = RoomId::parse("room_night_wire").expect("room id");
    let binding_id = "bnd_step6_toctou".to_string();
    let summary = "Private portfolio summary for room publication.";
    let digest = compute_disclosure_content_sha256(summary);

    let inner = InMemoryDisclosureVerifier::new();
    inner.insert(InMemoryDisclosureRecord {
        disclosure_id: "disc_step6_1".to_string(),
        owner_principal_id: owner.clone(),
        requester_bot_id: bot.clone(),
        source_binding_id: binding_id.clone(),
        source_run_id: "run_step6_1".to_string(),
        destination_room_id: room.clone(),
        audience_scope: DisclosureAudienceScope::RoomMembers,
        proposed_summary: summary.to_string(),
        content_sha256: digest,
        policy_version: 1,
        approved: true,
        non_recallable_acknowledged: true,
        decider_principal_id: Some(owner.clone()),
        expires_at,
        consumed: false,
    });

    let verifier = Arc::new(OutOfBandRevokingVerifier {
        inner,
        revocation_store: store,
        binding_to_revoke: binding_id.clone(),
        owner_principal_id: owner.as_str().to_string(),
    });
    let barrier =
        DisclosureBarrier::new(RuntimeRevocationBus::new(), verifier).with_live_cache_bus(live_bus);

    let ctx = LiveAccessContext {
        operation_id: "op_step6_1".to_string(),
        owner_principal_id: owner,
        acting_bot_id: bot,
        room_id: room,
        service_binding_id: Some(binding_id.clone()),
        account_ref: None,
        grant_id: None,
        required_scopes: BTreeSet::new(),
        policy_version: 1,
        enqueued_epoch: 1,
        now,
    };

    let outcome = barrier
        .evaluate_publication(
            &ctx,
            true,
            "run_step6_1",
            summary,
            DisclosureAudienceScope::RoomMembers,
            Some("disc_step6_1"),
        )
        .await;
    assert!(
        matches!(
            outcome,
            DisclosureGateOutcome::BlockedByRevocation {
                stage: ReauthorizationStage::PrePersistence,
                reason: RuntimeRevocationReason::ServiceBindingRevoked {
                    binding_id: ref blocked_id,
                    ..
                },
            } if blocked_id == &binding_id
        ),
        "out-of-band SQLite revocation during verify_and_consume_approval must block in Step 6, got {outcome:?}"
    );
}
