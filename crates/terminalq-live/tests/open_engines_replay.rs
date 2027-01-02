//! Offline end-to-end replay and fault-injection suite for PRD-12 open
//! primary-source financial data engines (T1213).
//!
//! Guarantees:
//! - 100% deterministic and strictly offline: zero external network requests,
//!   zero ambient `*_API_KEY` env reads, loopback `tokio::net::TcpListener`
//!   mocks and inline fixtures only.
//! - Verifies every engine degrades honestly on outages (`503`), rate limits
//!   (`429` + `Retry-After`), schema drift, malformed XML/JSON, XXE, and disk
//!   cap exhaustion without panics, unbounded retries, or synthetic data
//!   substitution.

#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use terminalq_live::adapters::bls::{
    BLS_PROVIDER_ID, BlsError, fetch_bls_series_cached, merge_bls_vintages, parse_bls_v2_json,
};
use terminalq_live::adapters::frankfurter_fx::{
    FRANKFURTER_ATTRIBUTION_TEXT, fetch_frankfurter_cached, parse_frankfurter_latest_json,
};
use terminalq_live::adapters::macro_extra::{
    BEA_PROVIDER_ID, BeaAdapter, DISABLED_UNCONFIGURED_STATUS, EIA_PROVIDER_ID, EiaAdapter,
};
use terminalq_live::adapters::release_calendar::{
    ReleaseAgency, parse_release_calendar_json, parse_release_calendar_lines, upcoming_releases,
};
use terminalq_live::adapters::rss_atom::{
    MIN_FEED_POLL_INTERVAL, fetch_feed_cached, parse_feed_xml,
};
use terminalq_live::adapters::searxng::{
    LoopbackSearxngConfig, execute_searxng_search, parse_searxng_json,
};
use terminalq_live::adapters::treasury::{
    TreasuryCurveKind, fetch_treasury_xml_cached, parse_treasury_nominal_xml,
    parse_treasury_tips_xml,
};
use terminalq_live::adapters::{
    LiveProviderStatus, SecFilingsError, XbrlMetricValue, extract_8k_item_202,
    normalize_companyfacts_json, parse_13f_info_table_xml, parse_form4_xml,
};
use terminalq_live::archival_cache::{
    ArchivalCache, ArchivalCacheError, ArchivalLookup, CacheTier, PutOptions,
};
use terminalq_live::http_client::{
    BoundedHttpClient, HttpClientConfig, HttpTransportError, ReadOnlyRequest,
};
use terminalq_live::optional_provider::{
    DisabledOptionalProvider, LicenseClass, LicenseClassOption, OptionalProviderAdapter,
    OptionalProviderCategory, OptionalProviderConfig, OptionalProviderError, OptionalProviderQuery,
    validate_optional_vault_ref,
};
use terminalq_live::quota_store::{BLS_KEYLESS_DAILY_LIMIT, QuotaError, SqliteQuotaStore};
use terminalq_live::rate_limit::{
    CircuitState, EgressRateLimiter, HARD_CAP_SEC_MAX_RPS, RateLimitConfig, domain_family_for_host,
    parse_retry_after,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("tq-open-replay-{label}-{nanos}-{seq}"));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct MockServer {
    base_url: String,
    hits: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl MockServer {
    async fn spawn<F>(responder: F) -> Self
    where
        F: Fn(usize) -> (u16, &'static str, Vec<(&'static str, String)>, String)
            + Send
            + Sync
            + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let responder = Arc::new(responder);

        let task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hit_idx = hits_srv.fetch_add(1, Ordering::SeqCst);
                let resp_fn = Arc::clone(&responder);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    let (status, reason, headers, body) = resp_fn(hit_idx);
                    let mut raw = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                        body.len()
                    );
                    for (k, v) in headers {
                        raw.push_str(&format!("{k}: {v}\r\n"));
                    }
                    raw.push_str("\r\n");
                    raw.push_str(&body);
                    let _ = sock.write_all(raw.as_bytes()).await;
                });
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            hits,
            task,
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn fixed_utc(ts: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(ts)
        .expect("valid RFC3339 timestamp")
        .with_timezone(&Utc)
}

#[test]
fn sec_xbrl_normalization_and_schema_drift_fail_closed() {
    let companyfacts = r#"{
        "cik": 320193,
        "entityName": "Acme Corp",
        "facts": {
            "us-gaap": {
                "Revenues": {
                    "label": "Revenues",
                    "description": "Total revenue",
                    "units": {
                        "USD": [
                            {
                                "start": "2024-10-01",
                                "end": "2025-09-30",
                                "val": 1000.0,
                                "accn": "0000320193-25-000100",
                                "fy": 2025,
                                "fp": "FY",
                                "form": "10-K",
                                "filed": "2025-11-01"
                            },
                            {
                                "start": "2024-10-01",
                                "end": "2025-09-30",
                                "val": 1050.0,
                                "accn": "0000320193-26-000100",
                                "fy": 2026,
                                "fp": "FY",
                                "form": "10-K",
                                "filed": "2026-11-01"
                            }
                        ]
                    }
                },
                "NetCashProvidedByUsedInOperatingActivities": {
                    "units": {
                        "USD": [
                            {
                                "start": "2024-10-01",
                                "end": "2025-09-30",
                                "val": 400.0,
                                "accn": "0000320193-25-000100",
                                "fy": 2025,
                                "fp": "FY",
                                "form": "10-K",
                                "filed": "2025-11-01"
                            }
                        ]
                    }
                },
                "PaymentsToAcquirePropertyPlantAndEquipment": {
                    "units": {
                        "USD": [
                            {
                                "start": "2024-10-01",
                                "end": "2025-09-30",
                                "val": -100.0,
                                "accn": "0000320193-25-000100",
                                "fy": 2025,
                                "fp": "FY",
                                "form": "10-K",
                                "filed": "2025-11-01"
                            }
                        ]
                    }
                }
            }
        }
    }"#;

    let normalized = normalize_companyfacts_json(companyfacts).expect("valid companyfacts");
    assert_eq!(normalized.cik, "0000320193");
    assert_eq!(normalized.annual.len(), 1);
    let fy25 = &normalized.annual[0];
    assert_eq!(fy25.fiscal_year, Some(2025));

    // Revised revenue retains restatement marker; never silently ignores divergence.
    match &fy25.income_statement.revenue {
        XbrlMetricValue::Available {
            value, citations, ..
        } => {
            assert_eq!(*value, 1050.0);
            assert!(citations.iter().any(|c| c.restated));
        }
        XbrlMetricValue::Unavailable { reason } => panic!("expected revenue, got {reason}"),
    }

    // Negative-reported capex is subtracted by magnitude (400 - abs(-100) = 300).
    match &fy25.cash_flow.free_cash_flow {
        XbrlMetricValue::Available { value, .. } => assert_eq!(*value, 300.0),
        XbrlMetricValue::Unavailable { reason } => panic!("expected FCF, got {reason}"),
    }

    // Missing concepts emit explicit Unavailable rather than zero-filling.
    assert!(matches!(
        fy25.income_statement.net_income,
        XbrlMetricValue::Unavailable { .. }
    ));

    // Malformed / schema-drift / missing-field / oversized payloads fail closed without panics.
    assert!(normalize_companyfacts_json("{not valid json").is_err());
    assert!(normalize_companyfacts_json(r#"[]"#).is_err());
    assert!(normalize_companyfacts_json(r#"{"cik": 320193}"#).is_err());
    assert!(normalize_companyfacts_json(r#"{"unexpected": true}"#).is_err());
    assert!(
        terminalq_live::adapters::normalize_companyfacts_json_bounded(companyfacts, 64).is_err()
    );
}

#[test]
fn sec_filings_form4_13f_8k_and_xxe_rejection() {
    let form4_xml = r#"<?xml version="1.0"?>
<ownershipDocument>
  <periodOfReport>2026-12-15</periodOfReport>
  <issuer>
    <issuerCik>0000320193</issuerCik>
    <issuerName>Acme Corp</issuerName>
    <issuerTradingSymbol>ACME</issuerTradingSymbol>
  </issuer>
  <reportingOwner>
    <reportingOwnerId>
      <rptOwnerCik>0001111111</rptOwnerCik>
      <rptOwnerName>Jane Doe</rptOwnerName>
    </reportingOwnerId>
    <reportingOwnerRelationship>
      <isDirector>0</isDirector>
      <isOfficer>1</isOfficer>
      <isTenPercentOwner>0</isTenPercentOwner>
      <officerTitle>CFO</officerTitle>
    </reportingOwnerRelationship>
  </reportingOwner>
  <nonDerivativeTable>
    <nonDerivativeTransaction>
      <securityTitle><value>Common Stock</value></securityTitle>
      <transactionDate><value>2026-12-15</value></transactionDate>
      <transactionCoding><transactionCode>P</transactionCode></transactionCoding>
      <transactionAmounts>
        <transactionShares><value>1000</value></transactionShares>
        <transactionPricePerShare><value>150.25</value></transactionPricePerShare>
        <transactionAcquiredDisposedCode><value>A</value></transactionAcquiredDisposedCode>
      </transactionAmounts>
      <postTransactionAmounts>
        <sharesOwnedFollowingTransaction><value>12000</value></sharesOwnedFollowingTransaction>
      </postTransactionAmounts>
      <ownershipNature><directOrIndirectOwnership><value>D</value></directOrIndirectOwnership></ownershipNature>
    </nonDerivativeTransaction>
  </nonDerivativeTable>
</ownershipDocument>"#;
    let form4 = parse_form4_xml(form4_xml, "0000320193-26-000101").expect("form4");
    assert_eq!(form4.transactions.len(), 1);
    assert_eq!(form4.transactions[0].transaction_code.as_deref(), Some("P"));

    let info_13f = r#"<?xml version="1.0" encoding="UTF-8"?>
<ns1:informationTable xmlns:ns1="http://www.sec.gov/edgar/document/thirteenf/informationtable">
  <ns1:infoTable>
    <ns1:nameOfIssuer>ACME CORP</ns1:nameOfIssuer>
    <ns1:titleOfClass>COM</ns1:titleOfClass>
    <ns1:cusip>000000100</ns1:cusip>
    <ns1:value>250000</ns1:value>
    <ns1:shrsOrPrnAmt>
      <ns1:sshPrnamt>1500</ns1:sshPrnamt>
      <ns1:sshPrnamtType>SH</ns1:sshPrnamtType>
    </ns1:shrsOrPrnAmt>
    <ns1:investmentDiscretion>SOLE</ns1:investmentDiscretion>
    <ns1:votingAuthority>
      <ns1:Sole>1500</ns1:Sole>
      <ns1:Shared>0</ns1:Shared>
      <ns1:None>0</ns1:None>
    </ns1:votingAuthority>
  </ns1:infoTable>
</ns1:informationTable>"#;
    let report_13f =
        parse_13f_info_table_xml(info_13f, "0000106798-26-000001", "2026-11-14", false, None)
            .expect("13f");
    assert_eq!(report_13f.holdings.len(), 1);
    assert_eq!(report_13f.holdings[0].cusip, "000000100");

    let html_8k = r#"<html><body>
      <p>Item 2.02 Results of Operations and Financial Condition.</p>
      <p>Consolidated revenue rose 12 percent year over year with disciplined cost controls.</p>
      <p>Item 9.01 Financial Statements and Exhibits.</p>
    </body></html>"#;
    let excerpt = extract_8k_item_202(html_8k, "0000320193-26-000202", "2026-10-30", 500)
        .expect("8k item 2.02");
    assert!(
        excerpt
            .excerpt
            .contains("Consolidated revenue rose 12 percent")
    );
    assert!(!excerpt.excerpt.contains("Item 9.01"));

    // DTD/XXE payloads fail closed across XML parsers.
    let xxe = r#"<!DOCTYPE x [<!ENTITY e SYSTEM "file:///etc/passwd">]><ownershipDocument>&e;</ownershipDocument>"#;
    assert!(matches!(
        parse_form4_xml(xxe, "0000320193-26-000101"),
        Err(SecFilingsError::UnsafeMarkup { .. })
    ));
}

#[tokio::test]
async fn treasury_nominal_and_tips_xml_cached_zero_second_hit() {
    let nominal_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:m="http://schemas.microsoft.com/ado/2007/08/dataservices/metadata" xmlns:d="http://schemas.microsoft.com/ado/2007/08/dataservices">
  <entry>
    <content type="application/xml">
      <m:properties>
        <d:NEW_DATE>2025-12-31T00:00:00</d:NEW_DATE>
        <d:BC_1MONTH>4.10</d:BC_1MONTH>
        <d:BC_2YEAR>4.25</d:BC_2YEAR>
        <d:BC_10YEAR>4.55</d:BC_10YEAR>
        <d:BC_30YEAR></d:BC_30YEAR>
      </m:properties>
    </content>
  </entry>
</feed>"#;
    let tips_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:m="http://schemas.microsoft.com/ado/2007/08/dataservices/metadata" xmlns:d="http://schemas.microsoft.com/ado/2007/08/dataservices">
  <entry>
    <content type="application/xml">
      <m:properties>
        <d:NEW_DATE>2025-12-31T00:00:00</d:NEW_DATE>
        <d:TC_5YEAR>1.85</d:TC_5YEAR>
        <d:TC_10YEAR>2.10</d:TC_10YEAR>
      </m:properties>
    </content>
  </entry>
</feed>"#;

    let parsed_nom = parse_treasury_nominal_xml(nominal_xml).expect("nominal xml");
    assert_eq!(parsed_nom.len(), 1);
    assert_eq!(parsed_nom[0].y10, Some(4.55));
    assert_eq!(parsed_nom[0].y30, None); // No interpolation or zero-fill.

    let parsed_tips = parse_treasury_tips_xml(tips_xml).expect("tips xml");
    assert_eq!(parsed_tips.len(), 1);
    assert_eq!(parsed_tips[0].y10, Some(2.10));

    let body = nominal_xml.to_owned();
    let srv = MockServer::spawn(move |_| {
        (
            200,
            "OK",
            vec![("Content-Type", "application/xml".to_owned())],
            body.clone(),
        )
    })
    .await;

    let dir = TempDirGuard::new("treasury");
    let cache = ArchivalCache::open(&dir.path().join("cache"), 8 * 1024 * 1024)
        .await
        .expect("cache");
    let http = BoundedHttpClient::new(HttpClientConfig::default()).expect("http");
    let now = fixed_utc("2027-01-02T12:00:00Z");

    // Past year (2025 < 2027) is stored immutably: second fetch makes 0 outbound hits.
    let (obs1, hit1) = fetch_treasury_xml_cached(
        &srv.base_url,
        &http,
        &cache,
        TreasuryCurveKind::NominalPar,
        2025,
        now,
    )
    .await
    .expect("first treasury fetch");
    assert!(!hit1);
    assert_eq!(obs1.len(), 1);
    assert_eq!(srv.hits(), 1);

    let (obs2, hit2) = fetch_treasury_xml_cached(
        &srv.base_url,
        &http,
        &cache,
        TreasuryCurveKind::NominalPar,
        2025,
        now,
    )
    .await
    .expect("cached treasury fetch");
    assert!(hit2);
    assert_eq!(obs2.len(), 1);
    assert_eq!(srv.hits(), 1);

    // Malformed Treasury XML fails cleanly without panics.
    assert!(parse_treasury_nominal_xml("<!DOCTYPE bad><feed/>").is_err());
    assert!(parse_treasury_tips_xml("<feed><entry><content><properties><NEW_DATE>2025-12-31</NEW_DATE><TC_10YEAR>NaN</TC_10YEAR></properties></content></entry></feed>").is_err());
}

#[tokio::test]
async fn frankfurter_fx_cached_zero_second_hit_and_cache_cap_exceeded() {
    let fx_json = r#"{
        "amount": 1.0,
        "base": "USD",
        "date": "2026-12-30",
        "rates": { "EUR": 0.92, "JPY": 154.5 }
    }"#;
    let parsed = parse_frankfurter_latest_json(fx_json).expect("fx parse");
    assert_eq!(parsed.attribution_text, FRANKFURTER_ATTRIBUTION_TEXT);
    assert_eq!(parsed.observations.len(), 2);

    let body = fx_json.to_owned();
    let srv = MockServer::spawn(move |_| {
        (
            200,
            "OK",
            vec![("Content-Type", "application/json".to_owned())],
            body.clone(),
        )
    })
    .await;

    let dir = TempDirGuard::new("fx-cache");
    let cache = ArchivalCache::open(&dir.path().join("cache"), 8 * 1024 * 1024)
        .await
        .expect("cache");
    let http = BoundedHttpClient::new(HttpClientConfig::default()).expect("http");
    let now = fixed_utc("2027-01-02T12:00:00Z");

    let (snap1, hit1) = fetch_frankfurter_cached(
        &srv.base_url,
        &http,
        &cache,
        "USD",
        &["EUR", "JPY"],
        Some("2026-12-30"),
        now,
    )
    .await
    .expect("first fx fetch");
    assert!(!hit1);
    assert_eq!(
        snap1.attribution_text,
        "reference rate — not a tradable quote"
    );
    assert_eq!(srv.hits(), 1);

    let (snap2, hit2) = fetch_frankfurter_cached(
        &srv.base_url,
        &http,
        &cache,
        "USD",
        &["JPY", "EUR"],
        Some("2026-12-30"),
        now,
    )
    .await
    .expect("cached fx fetch");
    assert!(hit2);
    assert_eq!(snap2.observations.len(), 2);
    assert_eq!(srv.hits(), 1);

    // Schema drift / duplicate key rejection.
    assert!(
        parse_frankfurter_latest_json(
            r#"{"amount":1,"base":"USD","date":"2026-12-30","rates":{"EUR":0.9,"EUR":0.91}}"#
        )
        .is_err()
    );

    // Fail-closed cache_cap_exceeded when immutable blobs fill the cap.
    let cap_dir = TempDirGuard::new("cap-exceeded");
    let tiny = ArchivalCache::open(&cap_dir.path().join("cache"), 64)
        .await
        .expect("tiny cache");
    tiny.put(
        "imm:keep",
        "sec_filings",
        CacheTier::Immutable,
        &[b'a'; 48],
        PutOptions::default(),
        now,
    )
    .await
    .expect("first immutable write fits");

    let err = tiny
        .put(
            "imm:overflow",
            "sec_filings",
            CacheTier::Immutable,
            &[b'b'; 32],
            PutOptions::default(),
            now,
        )
        .await
        .expect_err("overflow must fail closed");
    assert!(matches!(err, ArchivalCacheError::CacheCapExceeded { .. }));
    assert_eq!(err.diagnostic_code(), "cache_cap_exceeded");

    // Existing immutable read continues to succeed.
    assert!(matches!(
        tiny.get("imm:keep", now).await.expect("get keep"),
        ArchivalLookup::Hit { .. }
    ));
}

#[tokio::test]
async fn bls_vintage_retention_sqlite_quota_persistence_and_release_calendar() {
    let t1 = fixed_utc("2026-12-04T13:30:00Z");
    let t2 = fixed_utc("2027-01-08T13:30:00Z");
    let v1_json = r#"{
        "status": "REQUEST_SUCCEEDED",
        "responseTime": 20,
        "message": [],
        "Results": {
            "series": [{
                "seriesID": "CES0000000001",
                "data": [{
                    "year": "2026",
                    "period": "M11",
                    "periodName": "November",
                    "value": "159100",
                    "footnotes": [{"code": "P", "text": "preliminary"}]
                }]
            }]
        }
    }"#;
    let v2_json = r#"{
        "status": "REQUEST_SUCCEEDED",
        "responseTime": 21,
        "message": [],
        "Results": {
            "series": [{
                "seriesID": "CES0000000001",
                "data": [{
                    "year": "2026",
                    "period": "M11",
                    "periodName": "November",
                    "value": "159225",
                    "footnotes": [{"code": "R", "text": "revised"}]
                }]
            }]
        }
    }"#;

    let v1 = parse_bls_v2_json(v1_json, t1).expect("bls v1");
    let v2 = parse_bls_v2_json(v2_json, t2).expect("bls v2");
    let merged = merge_bls_vintages(&v1[0].observations, &v2[0].observations);
    assert_eq!(merged[0].original_value, Some(159100.0));
    assert_eq!(merged[0].revised_value, Some(159225.0));

    let v1_body = v1_json.to_owned();
    let v2_body = v2_json.to_owned();
    let srv = MockServer::spawn(move |idx| {
        let body = if idx == 0 {
            v1_body.clone()
        } else {
            v2_body.clone()
        };
        (
            200,
            "OK",
            vec![("Content-Type", "application/json".to_owned())],
            body,
        )
    })
    .await;

    let dir = TempDirGuard::new("bls-quota");
    let cache = ArchivalCache::open(&dir.path().join("cache"), 8 * 1024 * 1024)
        .await
        .expect("cache");
    let quota_db = dir.path().join("quota.sqlite");
    let quota = SqliteQuotaStore::open(&quota_db).await.expect("quota open");
    let http = BoundedHttpClient::new(HttpClientConfig::default()).expect("http");

    // Registered-key mode fails closed without consuming quota or making HTTP calls.
    let reg_err = fetch_bls_series_cached(
        &srv.base_url,
        &http,
        &cache,
        &quota,
        "CES0000000001",
        2026,
        2026,
        true,
        t1,
    )
    .await
    .expect_err("registered key transport disabled");
    assert!(matches!(reg_err, BlsError::InvalidRequest(_)));
    assert_eq!(srv.hits(), 0);

    // First fetch consumes 1 keyless slot and populates volatile cache.
    let (snap1, hit1) = fetch_bls_series_cached(
        &srv.base_url,
        &http,
        &cache,
        &quota,
        "CES0000000001",
        2026,
        2026,
        false,
        t1,
    )
    .await
    .expect("bls fetch 1");
    assert!(!hit1);
    assert_eq!(snap1.observations[0].value, 159100.0);
    assert_eq!(srv.hits(), 1);

    // Reopening SQLite quota store preserves daily usage across restart.
    drop(quota);
    let reopened = SqliteQuotaStore::open(&quota_db)
        .await
        .expect("quota reopen");
    let rem = reopened
        .remaining(BLS_PROVIDER_ID, BLS_KEYLESS_DAILY_LIMIT, t1)
        .await
        .expect("remaining");
    assert_eq!(rem, BLS_KEYLESS_DAILY_LIMIT - 1);

    // Refresh after TTL expiry retains revision vintage and hits upstream once more.
    let (snap2, hit2) = fetch_bls_series_cached(
        &srv.base_url,
        &http,
        &cache,
        &reopened,
        "CES0000000001",
        2026,
        2026,
        false,
        t2,
    )
    .await
    .expect("bls fetch 2");
    assert!(!hit2);
    assert_eq!(snap2.observations[0].original_value, Some(159100.0));
    assert_eq!(snap2.observations[0].revised_value, Some(159225.0));
    assert_eq!(srv.hits(), 2);

    // Exhaust quota for t2 and verify fail-closed QuotaExceeded.
    reopened
        .try_consume(
            BLS_PROVIDER_ID,
            BLS_KEYLESS_DAILY_LIMIT - 1,
            BLS_KEYLESS_DAILY_LIMIT,
            t2,
        )
        .await
        .expect("drain remaining quota");
    let over = reopened
        .try_consume(BLS_PROVIDER_ID, 1, BLS_KEYLESS_DAILY_LIMIT, t2)
        .await
        .expect_err("must reject over quota");
    assert!(matches!(over, QuotaError::QuotaExceeded { .. }));

    // Release calendar UTC normalization across EST and EDT transitions.
    let cal_json = r#"{
        "events": [
            {"agency": "fomc", "event_name": "FOMC Statement", "date": "2027-01-27", "time": "14:00", "timezone": "ET"},
            {"agency": "bls", "event_name": "CPI Release", "date": "2027-06-10", "time": "08:30", "timezone": "ET"}
        ]
    }"#;
    let events = parse_release_calendar_json(cal_json).expect("calendar json");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].agency, ReleaseAgency::Fomc);
    assert_eq!(events[0].release_at_utc, "2027-01-27T19:00:00Z"); // EST (+5h)
    assert_eq!(events[1].agency, ReleaseAgency::Bls);
    assert_eq!(events[1].release_at_utc, "2027-06-10T12:30:00Z"); // EDT (+4h)

    let line_events =
        parse_release_calendar_lines("2027-02-05 08:30 ET BLS Employment Situation\n")
            .expect("lines");
    assert_eq!(line_events[0].release_at_utc, "2027-02-05T13:30:00Z");
    let upcoming = upcoming_releases(&events, fixed_utc("2027-02-01T00:00:00Z"));
    assert_eq!(upcoming.len(), 1);
    assert_eq!(upcoming[0].event_name, "CPI Release");
}

#[tokio::test]
async fn optional_providers_bea_eia_disabled_by_default_and_vault_ref_boundary() {
    let bea = BeaAdapter::unconfigured();
    let eia = EiaAdapter::unconfigured();
    let q = OptionalProviderQuery {
        symbol: "GDP".to_owned(),
        category: OptionalProviderCategory::Custom,
    };

    for (id, status, err) in [
        (
            BEA_PROVIDER_ID,
            bea.status_snapshot(),
            bea.fetch(&q).await.expect_err("bea disabled"),
        ),
        (
            EIA_PROVIDER_ID,
            eia.status_snapshot(),
            eia.fetch(&q).await.expect_err("eia disabled"),
        ),
    ] {
        assert_eq!(status.provider_id, id);
        assert_eq!(status.status, LiveProviderStatus::Unconfigured);
        assert_eq!(status.diagnostic_status, DISABLED_UNCONFIGURED_STATUS);
        assert!(!status.enabled);
        assert!(matches!(
            err,
            OptionalProviderError::DisabledByDefault { .. }
        ));
    }

    // Reject literal secrets and unsupported schemes in vault_ref.
    assert!(validate_optional_vault_ref("sk-live-secret-12345").is_err());
    assert!(validate_optional_vault_ref("env://SOME_API_KEY").is_err());
    assert!(validate_optional_vault_ref("keyring://terminalq/bea/api_key").is_ok());

    // Enabling BEA/EIA without a valid vault_ref fails closed.
    let bad_cfg = OptionalProviderConfig {
        provider_id: BEA_PROVIDER_ID.to_owned(),
        display_name: "BEA".to_owned(),
        category: OptionalProviderCategory::Custom,
        enabled: true,
        vault_ref: None,
        license_class: LicenseClassOption(LicenseClass::OpenGovernment),
        redistribution_allowed: true,
        attribution_text: "BEA".to_owned(),
    };
    assert!(BeaAdapter::from_config(bad_cfg).is_err());

    // DisabledOptionalProvider boundary guarantees zero outbound I/O.
    let disabled = DisabledOptionalProvider::new(OptionalProviderConfig {
        provider_id: "opt_quotes".to_owned(),
        display_name: "Optional Exchange Feed".to_owned(),
        category: OptionalProviderCategory::ExchangeRealtimeQuotes,
        enabled: false,
        vault_ref: None,
        license_class: LicenseClassOption(LicenseClass::ByoCommercial),
        redistribution_allowed: false,
        attribution_text: "Exchange license required".to_owned(),
    });
    assert!(!disabled.is_enabled());
    assert_eq!(disabled.status(), LiveProviderStatus::Unconfigured);
    assert!(matches!(
        disabled.fetch(&q).await,
        Err(OptionalProviderError::DisabledByDefault { .. })
    ));
}

#[tokio::test]
async fn rss_atom_polling_floor_xxe_and_searxng_loopback_boundary() {
    let rss = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Policy Feed</title>
<item><title>Decision</title><link>https://example.test/p</link><description>&lt;b&gt;Hold&lt;/b&gt;</description></item>
</channel></rss>"#;

    let body = rss.to_owned();
    let srv = MockServer::spawn(move |_| {
        (
            200,
            "OK",
            vec![("Content-Type", "application/rss+xml".to_owned())],
            body.clone(),
        )
    })
    .await;

    let dir = TempDirGuard::new("rss");
    let cache = ArchivalCache::open(&dir.path().join("cache"), 8 * 1024 * 1024)
        .await
        .expect("cache");
    let http = BoundedHttpClient::new(HttpClientConfig::default()).expect("http");
    let t0 = fixed_utc("2027-01-02T12:00:00Z");

    let feed_url = format!("{}/feed.xml", srv.base_url);
    let (_, hit1) = fetch_feed_cached(&feed_url, &http, &cache, Some(Duration::from_secs(5)), t0)
        .await
        .expect("feed fetch 1");
    assert!(!hit1);
    assert_eq!(srv.hits(), 1);

    // 5 minutes later (< 15m floor): served from cache with 0 additional HTTP hits.
    let t5 = t0 + chrono::Duration::minutes(5);
    let (_, hit2) = fetch_feed_cached(&feed_url, &http, &cache, None, t5)
        .await
        .expect("feed fetch cached");
    assert!(hit2);
    assert_eq!(srv.hits(), 1);

    // After 15m floor expires, upstream is polled again.
    let t16 = t0 + chrono::Duration::seconds(MIN_FEED_POLL_INTERVAL.as_secs() as i64 + 60);
    let (_, hit3) = fetch_feed_cached(&feed_url, &http, &cache, None, t16)
        .await
        .expect("feed refetch");
    assert!(!hit3);
    assert_eq!(srv.hits(), 2);

    // DTD/XXE rejected in Atom feeds.
    let xxe = r#"<!DOCTYPE feed [<!ENTITY x SYSTEM "file:///etc/passwd">]><feed><entry><title>&x;</title></entry></feed>"#;
    assert!(parse_feed_xml(xxe, t0).is_err());

    // Loopback SearXNG validation rejects non-loopback, localhost, traversal, backslashes, and control chars.
    for bad in [
        "http://example.test:8080",
        "https://127.0.0.1:8080",
        "http://localhost:8080",
        "http://user:pass@127.0.0.1:8080",
        "http://127.0.0.1:8080/../admin",
        "http://127.0.0.1:8080/searxng\\..\\admin",
        "http://127.0.0.1:8080/searxng/.\t./admin",
    ] {
        assert!(
            LoopbackSearxngConfig::parse(bad, 5).is_err(),
            "expected rejection for {bad}"
        );
    }

    let search_json = r#"{
        "query": "macro",
        "results": [
            {"title": "<b>Valid</b>", "url": "https://example.test/doc", "content": "<p>Clean</p>", "engine": "ddg"},
            {"title": "Bad", "url": "javascript:alert(1)", "content": "drop"}
        ]
    }"#;
    let parsed_search = parse_searxng_json(search_json, "macro", 5).expect("search json");
    assert_eq!(parsed_search.results.len(), 1);
    assert_eq!(parsed_search.results[0].title, "Valid");

    let sx_body = search_json.to_owned();
    let sx_srv = MockServer::spawn(move |_| {
        (
            200,
            "OK",
            vec![("Content-Type", "application/json".to_owned())],
            sx_body.clone(),
        )
    })
    .await;
    let sx_cfg = LoopbackSearxngConfig::parse(&sx_srv.base_url, 5).expect("sx cfg");
    let sx_resp = execute_searxng_search(&sx_cfg, &http, "macro")
        .await
        .expect("sx search");
    assert_eq!(sx_resp.results.len(), 1);
    assert_eq!(sx_resp.results[0].snippet, "Clean");
}

#[tokio::test]
async fn fault_injection_outages_429_retry_after_and_schema_drift() {
    // 1. Domain-family rate limit bucket groups all *.sec.gov subdomains and clamps <= 8 req/s.
    assert_eq!(domain_family_for_host("data.sec.gov"), "sec.gov");
    assert_eq!(domain_family_for_host("www.sec.gov"), "sec.gov");
    assert_eq!(domain_family_for_host("efts.sec.gov"), "sec.gov");
    let cfg = RateLimitConfig {
        sec_max_rps: 99,
        default_host_max_rps: 10,
        circuit_failure_threshold: 2,
        circuit_open_cooldown: Duration::from_secs(30),
        ..RateLimitConfig::default()
    };
    let limiter = EgressRateLimiter::new(cfg).expect("limiter");
    assert_eq!(
        limiter
            .config()
            .effective_rps_for_family("sec.gov", "data.sec.gov"),
        HARD_CAP_SEC_MAX_RPS
    );
    assert_eq!(
        parse_retry_after("120", fixed_utc("2027-01-02T12:00:00Z")),
        Some(Duration::from_secs(120))
    );

    // 2. Outage (503) uses bounded retries and trips per-host circuit breaker.
    let srv_503 = MockServer::spawn(|_| {
        (
            503,
            "Service Unavailable",
            vec![("Content-Type", "text/plain".to_owned())],
            "upstream down".to_owned(),
        )
    })
    .await;
    let http_503 = BoundedHttpClient::new(HttpClientConfig {
        max_retries: 1,
        initial_backoff: Duration::from_millis(5),
        max_backoff: Duration::from_millis(10),
        total_deadline: Duration::from_secs(5),
        ..HttpClientConfig::default()
    })
    .expect("http 503")
    .with_rate_limiter(limiter.clone());

    let req_503 = ReadOnlyRequest::get(format!("{}/data", srv_503.base_url));
    let err1 = http_503.execute(&req_503).await.expect_err("503 fails");
    assert!(matches!(
        err1,
        HttpTransportError::UpstreamServerError { status: 503, .. }
    ));
    let hits_after_first = srv_503.hits();
    assert_eq!(hits_after_first, 2); // 1 initial + 1 bounded retry -> opens breaker at threshold 2.

    // Next call fails fast from CircuitBreakerOpen with 0 extra wire requests.
    let err2 = http_503.execute(&req_503).await.expect_err("breaker open");
    assert!(matches!(
        err2,
        HttpTransportError::CircuitBreakerOpen { .. }
    ));
    assert_eq!(srv_503.hits(), hits_after_first);

    let snap = limiter.snapshot();
    assert!(snap.iter().any(|h| h.circuit_state == CircuitState::Open));

    // 3. HTTP 429 with Retry-After degrades cleanly without unbounded retries.
    let srv_429 = MockServer::spawn(|_| {
        (
            429,
            "Too Many Requests",
            vec![("Retry-After", "60".to_owned())],
            "slow down".to_owned(),
        )
    })
    .await;
    let limiter_429 = EgressRateLimiter::new(RateLimitConfig::default()).expect("limiter 429");
    let http_429 = BoundedHttpClient::new(HttpClientConfig {
        max_retries: 2,
        retry_rate_limit_429: false,
        ..HttpClientConfig::default()
    })
    .expect("http 429")
    .with_rate_limiter(limiter_429.clone());

    let req_429 = ReadOnlyRequest::get(format!("{}/limited", srv_429.base_url));
    let err_429 = http_429.execute(&req_429).await.expect_err("429 fails");
    assert!(matches!(err_429, HttpTransportError::RateLimited { .. }));
    assert_eq!(srv_429.hits(), 1);
    let snap_429 = limiter_429.snapshot();
    assert!(snap_429.iter().any(|h| h.rate_limited_429_count >= 1));

    // Retry-After cooldown blocks an immediate follow-up on the same host bucket with 0 wire hits.
    let cooled = http_429
        .execute(&req_429)
        .await
        .expect_err("cooldown rejects immediate retry");
    assert!(matches!(
        cooled,
        HttpTransportError::TotalDeadlineExceeded { attempts: 0, .. }
    ));
    assert_eq!(srv_429.hits(), 1);

    // 4. Schema drift from upstream returns typed parse error, never panics or synthetic values.
    let srv_drift = MockServer::spawn(|_| {
        (
            200,
            "OK",
            vec![("Content-Type", "application/json".to_owned())],
            r#"{"status":"DRIFT","unexpected":42}"#.to_owned(),
        )
    })
    .await;
    let http_drift = BoundedHttpClient::new(HttpClientConfig::default()).expect("http drift");
    let resp_drift = http_drift
        .execute(&ReadOnlyRequest::get(format!(
            "{}/drift",
            srv_drift.base_url
        )))
        .await
        .expect("200 drift");
    assert!(parse_bls_v2_json(&resp_drift.body, fixed_utc("2027-01-02T12:00:00Z")).is_err());
    assert!(parse_frankfurter_latest_json(&resp_drift.body).is_err());
    let sx_drift = parse_searxng_json(&resp_drift.body, "x", 5).expect("extra keys ignored");
    assert!(sx_drift.results.is_empty());
    assert!(parse_searxng_json(r#"{"results": "not-an-array"}"#, "x", 5).is_err());
}
