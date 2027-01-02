//! End-to-end TDD suite for `terminalq-09-runtime-live-wiring:T903`:
//! - Unified `LivePortfolioStore` persistence between CLI-style `import_book`
//!   and API-style `import_book_with_options` / read-only readers across full
//!   database close & reopen (restart), preserving exact fractional shares,
//!   `content_sha256`, OpenAPI `PortfolioAssetClass` mapping, and optional FX
//!   provenance (`source_currency`, `source_market_value`, `fx_rate_applied`,
//!   `fx_as_of`) via both `StaticSyntheticFxProvider` and live loopback
//!   `FredFxRateProvider::prefetch_from_http` (`TQ-105`, `TQ-132`, `D004`).
//! - Canonical `TERMINALQ_LIVE_OPT_IN` (`parse_live_opt_in`, `LiveNightWireOptIn`)
//!   and IPv4 loopback URL validation (`validate_loopback_endpoint`,
//!   `is_loopback_host`, `probe_loopback_endpoint`, `DestinationGuard`)
//!   producing 100% identical allow/deny verdicts (`TQ-130`).
//! - Real SQLite-backed `StoreDisclosureVerifier` allowing an approved
//!   single-use disclosure once and failing closed on already-consumed (even
//!   across restart), unapproved, denied, expired, and revoked disclosures,
//!   plus real `OptInLiveObservationSource` failing closed with zero sockets
//!   when not opted in and fetching real cached/degraded observations from a
//!   loopback HTTP stub when opted in (`TQ-106`).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::json;
use terminalq_domain::bot::BotId;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{IdempotencyKey, Revision};
use terminalq_domain::room::RoomId;
use terminalq_finance::AssetClass;
use terminalq_live::adapters::{EvidenceCacheStatus, EvidenceFreshnessStatus};
use terminalq_live::cache::RevocationBus as LiveCacheRevocationBus;
use terminalq_live::disclosure::{
    DisclosureCheckRequest, DisclosureDenial, DisclosureVerifier, compute_disclosure_content_sha256,
};
use terminalq_live::fx::{
    DEFAULT_FRED_FX_OBSERVATIONS_PATH, FredFxRateProvider, StaticSyntheticFxProvider,
};
use terminalq_live::http_client::{BoundedHttpClient, HttpClientConfig};
use terminalq_live::live_adapters::{
    LiveObservationAdaptersConfig, OptInLiveObservationSource, StoreDisclosureVerifier,
};
use terminalq_live::live_policy::{
    DEFAULT_LOOPBACK_PROBE_TIMEOUT, is_loopback_host, parse_live_opt_in, probe_loopback_endpoint,
    validate_loopback_endpoint,
};
use terminalq_live::live_smoke::LiveNightWireOptIn;
use terminalq_live::portfolio_ingest::{
    PortfolioIngestFormat, PortfolioIngestOptions, parse_portfolio_json_with_fx,
};
use terminalq_live::portfolio_store::{
    ImportPortfolioRequest, LivePortfolioStore, LivePortfolioStoreError, PortfolioImportOptions,
};
use terminalq_runtime::harness::DestinationGuard;
use terminalq_runtime::revocation_bus::DisclosureAudienceScope;
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::startup::open_local;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

static NEXT_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

fn utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .expect("valid RFC3339 timestamp")
        .with_timezone(&Utc)
}

struct ScratchDir {
    root: PathBuf,
}

impl ScratchDir {
    fn new(label: &str) -> Self {
        let seq = NEXT_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut root = std::env::temp_dir();
        root.push(format!(
            "tq-live-unity-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create scratch dir");
        Self { root }
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

type StubHandler = Arc<dyn Fn(&str) -> (u16, String) + Send + Sync>;

struct LoopbackStubServer {
    base_url: String,
    request_count: Arc<AtomicUsize>,
    handle: tokio::task::JoinHandle<()>,
}

impl LoopbackStubServer {
    async fn start(handler: StubHandler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback stub");
        let port = listener.local_addr().expect("stub addr").port();
        let request_count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&request_count);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let h = Arc::clone(&handler);
                let c = Arc::clone(&counter);
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    c.fetch_add(1, Ordering::SeqCst);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let target = first_line.split_whitespace().nth(1).unwrap_or("/");
                    let (status, body) = h(target);
                    let reason = match status {
                        200 => "OK",
                        404 => "Not Found",
                        503 => "Service Unavailable",
                        _ => "Error",
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            request_count,
            handle,
        }
    }

    fn hits(&self) -> usize {
        self.request_count.load(Ordering::SeqCst)
    }
}

impl Drop for LoopbackStubServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

// ============================================================================
// 1. Unified LivePortfolioStore persistence across restart with fractional
//    shares, FX provenance, synthetic + live FRED FX, and multi-owner isolation
// ============================================================================

#[tokio::test]
async fn unified_live_portfolio_store_preserves_fractional_shares_and_fx_across_restart() {
    let scratch = ScratchDir::new("store-unity");
    let live_db_path = scratch.root.join("live").join("store.sqlite3");
    std::fs::create_dir_all(live_db_path.parent().unwrap()).expect("live dir");

    let opts = PortfolioIngestOptions {
        reference_now: utc("2026-12-22T12:00:00Z"),
        ..PortfolioIngestOptions::default()
    };

    // Mixed-currency book with fractional shares (USD + EUR + GBP) normalized via
    // live loopback FRED FX series (`DEXUSEU`, `DEXUSUK`), including a "." bank holiday row.
    let fred_stub = LoopbackStubServer::start(Arc::new(|target| {
        if target.contains("series_id=DEXUSEU") {
            (
                200,
                json!({
                    "series_id": "DEXUSEU",
                    "observations": [
                        { "date": "2026-12-19", "value": "." },
                        { "date": "2026-12-18", "value": "1.10" }
                    ]
                })
                .to_string(),
            )
        } else if target.contains("series_id=DEXUSUK") {
            (
                200,
                json!({
                    "series_id": "DEXUSUK",
                    "observations": [
                        { "date": "2026-12-18", "value": "1.25" }
                    ]
                })
                .to_string(),
            )
        } else {
            (503, r#"{"error":"series_unavailable"}"#.to_owned())
        }
    }))
    .await;

    let http = BoundedHttpClient::new(HttpClientConfig {
        allow_loopback_http: true,
        ..HttpClientConfig::default()
    })
    .expect("loopback http client");
    let fred_fx = FredFxRateProvider::prefetch_from_http(
        &http,
        &fred_stub.base_url,
        DEFAULT_FRED_FX_OBSERVATIONS_PATH,
        None,
        &["USD", "EUR", "GBP"],
        Some("2026-12-20"),
    )
    .await
    .expect("prefetch FRED FX rates");

    let mixed_json = json!({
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
                "quantity": 7.875,
                "market_value": 1000.0,
                "currency": "EUR",
                "cost_basis": 900.0,
                "sector": "Enterprise Software"
            },
            {
                "symbol": "AZN",
                "name": "AstraZeneca PLC",
                "asset_class": "equity_etf",
                "quantity": 4.25,
                "market_value": 800.0,
                "currency": "GBP"
            }
        ]
    })
    .to_string();

    let cli_book = parse_portfolio_json_with_fx(&mixed_json, &opts, &fred_fx)
        .expect("normalize mixed-currency fractional-share book via FRED FX");

    // 1. CLI-style write via `LivePortfolioStore::open` + `import_book`.
    let cli_store = LivePortfolioStore::open(&live_db_path)
        .await
        .expect("open live store as CLI");
    let owner = cli_store.owner_principal_id().clone();
    let cli_receipt = cli_store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner.clone(),
            idempotency_key: IdempotencyKey::parse("cli-unity-key-0001").unwrap(),
            source_format: PortfolioIngestFormat::Json,
            book: cli_book.clone(),
            imported_at: utc("2026-12-22T12:00:00Z"),
            vault_ref: Some("vlt_cli_unity_book_01".to_owned()),
        })
        .await
        .expect("commit CLI import");
    assert!(!cli_receipt.replayed);
    assert_eq!(cli_receipt.room_revision, 1);

    // Simulate full process/server restart by closing the store completely.
    cli_store.close().await;

    // 2. API-style read-only authoritative lookup after restart returns IDENTICAL rows.
    let loaded =
        LivePortfolioStore::read_latest_for_owner_readonly(&live_db_path, owner.as_str(), None)
            .await
            .expect("read latest after restart")
            .expect("CLI import must be visible to API reader after restart");

    assert_eq!(loaded.import.import_id, cli_receipt.import_id);
    assert_eq!(loaded.import.room_revision, 1);
    assert_eq!(loaded.import.book.content_sha256, cli_book.content_sha256);
    assert_eq!(
        loaded.import.service_binding.vault_ref.as_deref(),
        Some("vlt_cli_unity_book_01")
    );

    let imported_holdings = loaded.import.book.imported_holdings();
    assert_eq!(imported_holdings.len(), 3);

    let aapl = imported_holdings
        .iter()
        .find(|h| h.symbol == "AAPL")
        .unwrap();
    assert!((aapl.quantity - 12.3456).abs() < 1e-12);
    assert_eq!(aapl.asset_class, AssetClass::SingleNameEquity);
    assert_eq!(aapl.currency, "USD");
    assert_eq!(aapl.source_currency, None);
    assert_eq!(aapl.fx_rate_applied, None);

    let sap = imported_holdings
        .iter()
        .find(|h| h.symbol == "SAP")
        .unwrap();
    assert!((sap.quantity - 7.875).abs() < 1e-12);
    assert!((sap.market_value - 1100.0).abs() < 1e-9);
    assert_eq!(sap.currency, "USD");
    assert_eq!(sap.source_currency.as_deref(), Some("EUR"));
    assert_eq!(sap.source_market_value, Some(1000.0));
    assert_eq!(sap.fx_rate_applied, Some(1.10));
    assert_eq!(sap.fx_as_of.as_deref(), Some("2026-12-18"));

    let azn = imported_holdings
        .iter()
        .find(|h| h.symbol == "AZN")
        .unwrap();
    assert!((azn.quantity - 4.25).abs() < 1e-12);
    assert!((azn.market_value - 1000.0).abs() < 1e-9);
    assert_eq!(azn.asset_class, AssetClass::BroadMarketEtf);
    assert_eq!(azn.source_currency.as_deref(), Some("GBP"));
    assert_eq!(azn.source_market_value, Some(800.0));
    assert_eq!(azn.fx_rate_applied, Some(1.25));
    assert_eq!(azn.fx_as_of.as_deref(), Some("2026-12-18"));

    // Verify OpenAPI PortfolioAssetClass wire mapping ("equity_etf" for BroadMarketEtf).
    let azn_wire = serde_json::to_value(azn).expect("serialize imported holding");
    assert_eq!(azn_wire["asset_class"], "equity_etf");
    assert_eq!(azn_wire["source_currency"], "GBP");
    assert_eq!(azn_wire["fx_rate_applied"], 1.25);

    // Health-level unauthenticated `read_any_latest_readonly` sees the exact same record.
    let any_latest = LivePortfolioStore::read_any_latest_readonly(&live_db_path)
        .await
        .expect("read any latest")
        .expect("local_portfolio must be configured after CLI import");
    assert_eq!(any_latest.import.import_id, cli_receipt.import_id);

    // 3. API-style `open_owner_scoped` + `import_book_with_options` advances revision
    //    atomically on the exact same store, enforcing optimistic concurrency (`StaleRevision`)
    //    and multi-owner isolation.
    let api_store = LivePortfolioStore::open_owner_scoped(&live_db_path, owner.clone(), "Owner")
        .await
        .expect("open owner-scoped store");
    assert_eq!(api_store.current_room_revision().await.unwrap(), 1);

    let synth_fx =
        StaticSyntheticFxProvider::with_as_of(NaiveDate::from_ymd_opt(2026, 12, 20).unwrap());
    let book_v2 = parse_portfolio_json_with_fx(&mixed_json, &opts, &synth_fx)
        .expect("normalize via synthetic fx");

    // Stale expected_room_revision = 0 must fail closed with StaleRevision.
    let stale_err = api_store
        .import_book_with_options(
            ImportPortfolioRequest {
                owner_principal_id: owner.clone(),
                idempotency_key: IdempotencyKey::parse("api-unity-stale-0001").unwrap(),
                source_format: PortfolioIngestFormat::Json,
                book: book_v2.clone(),
                imported_at: utc("2026-12-22T12:05:00Z"),
                vault_ref: Some("vlt_api_unity_02".to_owned()),
            },
            PortfolioImportOptions {
                expected_room_revision: Some(Revision::zero()),
                ..PortfolioImportOptions::default()
            },
        )
        .await
        .expect_err("stale revision must fail closed");
    assert!(matches!(
        stale_err,
        LivePortfolioStoreError::StaleRevision {
            expected: 0,
            actual: 1
        }
    ));

    // Matching expected_room_revision = 1 succeeds atomically at revision 2.
    let fp = RequestFingerprint::from_bytes(b"api-unity-v2-fp");
    let v2_receipt = api_store
        .import_book_with_options(
            ImportPortfolioRequest {
                owner_principal_id: owner.clone(),
                idempotency_key: IdempotencyKey::parse("api-unity-key-0002").unwrap(),
                source_format: PortfolioIngestFormat::Json,
                book: book_v2.clone(),
                imported_at: utc("2026-12-22T12:05:00Z"),
                vault_ref: Some("vlt_api_unity_02".to_owned()),
            },
            PortfolioImportOptions {
                account_label: Some("API Unified Account".to_owned()),
                provider_binding_id: Some("bnd_portfolio_unity02".to_owned()),
                expected_room_revision: Some(Revision::new(1).unwrap()),
                request_fingerprint_override: Some(fp.clone()),
                holding_asset_class_overrides: BTreeMap::new(),
                ..PortfolioImportOptions::default()
            },
        )
        .await
        .expect("commit revision 2");
    assert_eq!(v2_receipt.room_revision, 2);
    assert_eq!(
        v2_receipt.record.account_label.as_deref(),
        Some("API Unified Account")
    );
    api_store.close().await;

    // Reopen and confirm binding filter + revision 2 persist across restart.
    let filtered = LivePortfolioStore::read_latest_for_owner_readonly(
        &live_db_path,
        owner.as_str(),
        Some("bnd_portfolio_unity02"),
    )
    .await
    .expect("read filtered after restart")
    .expect("revision 2 record must persist");
    assert_eq!(filtered.import.room_revision, 2);
    assert_eq!(filtered.import.book.content_sha256, book_v2.content_sha256);

    // 4. Fail-closed FX errors: unsupported currency -> 400; unavailable live FX -> 503.
    let unsupported_json = json!({
        "as_of": "2026-12-20",
        "currency": "USD",
        "holdings": [
            { "symbol": "AAPL", "asset_class": "single_name_equity", "quantity": 5.0, "market_value": 1000.0, "currency": "USD" },
            { "symbol": "VALE", "asset_class": "single_name_equity", "quantity": 10.0, "market_value": 500.0, "currency": "BRL" }
        ]
    })
    .to_string();
    let unsupported_err = parse_portfolio_json_with_fx(&unsupported_json, &opts, &fred_fx)
        .expect_err("unsupported currency must fail closed");
    assert_eq!(unsupported_err.http_status(), 400);

    let missing_live_fx_json = json!({
        "as_of": "2026-12-20",
        "currency": "USD",
        "holdings": [
            { "symbol": "AAPL", "asset_class": "single_name_equity", "quantity": 5.0, "market_value": 1000.0, "currency": "USD" },
            { "symbol": "SONY", "asset_class": "single_name_equity", "quantity": 10.0, "market_value": 150000.0, "currency": "JPY" }
        ]
    })
    .to_string();
    let unavailable_err = parse_portfolio_json_with_fx(&missing_live_fx_json, &opts, &fred_fx)
        .expect_err("unavailable live FX rate must fail closed with 503");
    assert_eq!(unavailable_err.http_status(), 503);
    assert!(unavailable_err.is_fx_rate_unavailable());
}

// ============================================================================
// 2. Canonical TERMINALQ_LIVE_OPT_IN and Loopback URL Validation Parity (TQ-130)
// ============================================================================

#[tokio::test]
async fn canonical_live_opt_in_and_loopback_validators_agree_100_percent() {
    // 2a. TERMINALQ_LIVE_OPT_IN truth table: ONLY exact "1" is allowed.
    let opt_in_cases = [
        (Some("1"), true),
        (None, false),
        (Some(""), false),
        (Some("0"), false),
        (Some("true"), false),
        (Some("TRUE"), false),
        (Some("yes"), false),
        (Some("YES"), false),
        (Some(" 1 "), false),
        (Some("1\n"), false),
        (Some("on"), false),
        (Some("garbage"), false),
    ];
    for (raw, expected) in opt_in_cases {
        assert_eq!(
            parse_live_opt_in(raw),
            expected,
            "parse_live_opt_in({raw:?}) mismatch"
        );
        assert_eq!(
            LiveNightWireOptIn::from_env_value(raw).is_enabled(),
            expected,
            "LiveNightWireOptIn::from_env_value({raw:?}) mismatch"
        );
        assert_eq!(
            LiveObservationAdaptersConfig::from_opt_in_value(raw).opt_in,
            expected,
            "LiveObservationAdaptersConfig::from_opt_in_value({raw:?}) mismatch"
        );
    }

    // 2b. Loopback host check: ONLY canonical "127.0.0.1".
    assert!(is_loopback_host("127.0.0.1"));
    for bad_host in [
        "localhost",
        "::1",
        "[::1]",
        "127.0.0.2",
        "0.0.0.0",
        "100.64.0.10",
        "example.test",
        " 127.0.0.1 ",
        "",
    ] {
        assert!(
            !is_loopback_host(bad_host),
            "is_loopback_host({bad_host:?}) must reject non-canonical host"
        );
    }

    // 2c. Loopback endpoint URL validation & probing parity with DestinationGuard.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();

    let valid_urls = [
        format!("http://127.0.0.1:{port}"),
        format!("http://127.0.0.1:{port}/v1"),
        format!("http://127.0.0.1:{port}/smoke"),
    ];
    for url in &valid_urls {
        assert!(
            validate_loopback_endpoint(url).is_ok(),
            "valid loopback URL {url:?} must pass"
        );
        assert!(
            DestinationGuard::validate_loopback_url(url).is_ok(),
            "DestinationGuard must agree on {url:?}"
        );
        assert_eq!(
            probe_loopback_endpoint(url, DEFAULT_LOOPBACK_PROBE_TIMEOUT).ok(),
            Some(true),
            "live listener at {url:?} must probe reachable"
        );
    }

    let invalid_urls = [
        format!("http://localhost:{port}"),
        format!("http://[::1]:{port}"),
        format!("http://127.0.0.2:{port}"),
        format!("https://127.0.0.1:{port}"),
        format!("http://user:pass@127.0.0.1:{port}"),
        format!("http://127.0.0.1@example.test:{port}"),
        format!("http://user@127.0.0.1:{port}/v1"),
        "http://127.0.0.1:0".to_owned(),
        format!("http://127.0.0.1:0{port}"),
        format!("http://127.0.0.1:{port}?api_key=secret"),
        format!("http://127.0.0.1:{port}#frag"),
        format!("http://127.0.0.1:{port}/../etc"),
        format!(" http://127.0.0.1:{port} "),
        "http://example.test:8080".to_owned(),
        "http://100.64.0.10:30000".to_owned(),
        "".to_owned(),
    ];
    for url in &invalid_urls {
        assert!(
            validate_loopback_endpoint(url).is_err(),
            "invalid loopback URL {url:?} must be rejected"
        );
        assert!(
            DestinationGuard::validate_loopback_url(url).is_err(),
            "DestinationGuard must also reject {url:?}"
        );
        assert!(
            probe_loopback_endpoint(url, DEFAULT_LOOPBACK_PROBE_TIMEOUT).is_err(),
            "probe_loopback_endpoint must reject {url:?} before any socket connect"
        );
    }
    drop(listener);
}

// ============================================================================
// 3. Real SQLite-backed StoreDisclosureVerifier (TQ-106)
// ============================================================================

#[tokio::test]
async fn store_disclosure_verifier_allows_approved_once_and_denies_all_invalid_states() {
    let scratch = ScratchDir::new("disclosure-verifier");
    let store_path = scratch.root.join("live").join("store.sqlite3");
    let consumption_path = scratch
        .root
        .join("live")
        .join("data")
        .join("live_disclosure_consumptions.sqlite3");
    std::fs::create_dir_all(store_path.parent().unwrap()).expect("live dir");

    let pool = open_local(&store_path, false)
        .await
        .expect("open live v6 db");
    let owner_id = "usr_owner_unity";
    let room_id = "rm_unity_desk";
    let binding_id = "bnd_portfolio_unity";
    let bot_id = "bot_nw_atlas";

    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES (?, 'human', 'Unity Owner', '2026-12-22T20:00:00Z')",
    )
    .bind(owner_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES (?, ?, 'Unity Live Desk', '2026-12-22T20:00:00Z')",
    )
    .bind(room_id)
    .bind(owner_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO service_bindings (
            binding_id, owner_principal_id, provider, account_ref, account_label,
            granted_scopes_json, read_only, status, vault_ref, vault_status,
            processing_policy_json, revocation_epoch, policy_version, revision,
            created_at, updated_at
         ) VALUES (
            ?, ?, 'portfolio', 'acct_unity_01', 'Unity Book',
            '[\"portfolio:read\"]', 1, 'connected', 'vlt_unity_01', 'available',
            '{\"default_destination\":{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}}',
            0, 1, 1, '2026-12-22T20:00:00Z', '2026-12-22T20:00:00Z'
         )",
    )
    .bind(binding_id)
    .bind(owner_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO privacy_policy_epochs (owner_principal_id, policy_version, revocation_epoch, updated_at)
         VALUES (?, 1, 1, '2026-12-22T20:00:00Z')",
    )
    .bind(owner_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO service_binding_bot_grants (
            binding_id, bot_id, granted_scopes_json, granted_by_principal_id,
            policy_version, created_at, updated_at
         ) VALUES (?, ?, '[\"portfolio:read\"]', ?, 1, '2026-12-22T20:00:00Z', '2026-12-22T20:00:00Z')",
    )
    .bind(binding_id)
    .bind(bot_id)
    .bind(owner_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO service_binding_room_grants (
            binding_id, room_id, granted_by_principal_id, policy_version, created_at
         ) VALUES (?, ?, ?, 1, '2026-12-22T20:00:00Z')",
    )
    .bind(binding_id)
    .bind(room_id)
    .bind(owner_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE room_privacy_policies
         SET allow_service_invocations = 1,
             allowed_service_providers_json = '[\"portfolio\"]',
             updated_by_principal_id = ?,
             updated_at = '2026-12-22T20:00:00Z'
         WHERE room_id = ?",
    )
    .bind(owner_id)
    .bind(room_id)
    .execute(&pool)
    .await
    .unwrap();

    let summary = "Redacted portfolio cap summary for room discussion.";
    let sha = compute_disclosure_content_sha256(summary);

    let insert_proposal = |id: &str, run_id: &str, expires_at: &str| {
        sqlx::query(
            "INSERT INTO disclosure_proposals (
                disclosure_id, owner_principal_id, requester_bot_id, requester_display_name,
                initiating_principal_id, source_binding_id, source_run_id, destination_room_id,
                audience_scope, proposed_summary, content_sha256, non_recallable_notice,
                processing_destination_json, policy_version, status, revision, expires_at,
                created_at, updated_at
             ) VALUES (
                ?, ?, ?, 'Atlas',
                ?, ?, ?, ?,
                'room_members', ?, ?, 'Room disclosures cannot be recalled once published.',
                '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}', 1, 'pending', 1,
                ?, '2026-12-22T21:00:00Z', '2026-12-22T21:00:00Z'
             )",
        )
        .bind(id.to_owned())
        .bind(owner_id)
        .bind(bot_id)
        .bind(owner_id)
        .bind(binding_id)
        .bind(run_id.to_owned())
        .bind(room_id)
        .bind(summary)
        .bind(sha.clone())
        .bind(expires_at.to_owned())
    };

    // Seed: approved, pending, denied, expired, and approved-for-revocation proposals.
    for (id, run_id, exp) in [
        ("dsc_unity_approved", "run_unity_01", "2026-12-22T22:00:00Z"),
        ("dsc_unity_pending", "run_unity_02", "2026-12-22T22:00:00Z"),
        ("dsc_unity_denied", "run_unity_03", "2026-12-22T22:00:00Z"),
        ("dsc_unity_expired", "run_unity_04", "2026-12-22T21:05:00Z"),
        ("dsc_unity_revoked", "run_unity_05", "2026-12-22T22:00:00Z"),
    ] {
        insert_proposal(id, run_id, exp)
            .execute(&pool)
            .await
            .unwrap();
    }

    // Approve dsc_unity_approved, dsc_unity_expired, and dsc_unity_revoked; deny dsc_unity_denied.
    for approved_id in [
        "dsc_unity_approved",
        "dsc_unity_expired",
        "dsc_unity_revoked",
    ] {
        sqlx::query(
            "UPDATE disclosure_proposals
             SET status = 'approved',
                 decider_principal_id = ?,
                 decision = 'approve_once',
                 decision_policy_version = 1,
                 non_recallable_acknowledged = 1,
                 decided_at = '2026-12-22T21:01:00Z',
                 revision = 2,
                 updated_at = '2026-12-22T21:01:00Z'
             WHERE disclosure_id = ?",
        )
        .bind(owner_id)
        .bind(approved_id)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "UPDATE disclosure_proposals
         SET status = 'denied',
             decider_principal_id = ?,
             decision = 'deny',
             decision_policy_version = 1,
             decided_at = '2026-12-22T21:01:00Z',
             revision = 2,
             updated_at = '2026-12-22T21:01:00Z'
         WHERE disclosure_id = 'dsc_unity_denied'",
    )
    .bind(owner_id)
    .execute(&pool)
    .await
    .unwrap();

    let make_req =
        |disclosure_id: &str, source_run_id: &str, now_ts: &str| DisclosureCheckRequest {
            disclosure_id: disclosure_id.to_owned(),
            owner_principal_id: PrincipalId::parse(owner_id).unwrap(),
            requester_bot_id: BotId::parse(bot_id).unwrap(),
            source_binding_id: binding_id.to_owned(),
            source_run_id: source_run_id.to_owned(),
            destination_room_id: RoomId::parse(room_id).unwrap(),
            audience_scope: DisclosureAudienceScope::RoomMembers,
            proposed_summary: summary.to_owned(),
            content_sha256: sha.clone(),
            policy_version: 1,
            now: utc(now_ts),
        };

    let verifier = StoreDisclosureVerifier::new(store_path.clone(), consumption_path.clone());

    // 1. Approved single-use disclosure passes ONCE.
    let approved = verifier
        .verify_and_consume_approval(&make_req(
            "dsc_unity_approved",
            "run_unity_01",
            "2026-12-22T21:10:00Z",
        ))
        .await
        .expect("approved single-use disclosure must pass once");
    assert_eq!(approved.disclosure_id, "dsc_unity_approved");
    assert_eq!(approved.decider_principal_id, owner_id);

    // 2. Replaying the same disclosure fails closed (`AlreadyConsumed`), even after restart!
    let restarted_verifier =
        StoreDisclosureVerifier::new(store_path.clone(), consumption_path.clone());
    let replay_err = restarted_verifier
        .verify_and_consume_approval(&make_req(
            "dsc_unity_approved",
            "run_unity_01",
            "2026-12-22T21:11:00Z",
        ))
        .await
        .expect_err("already-consumed disclosure must fail closed across restart");
    assert!(matches!(
        replay_err,
        DisclosureDenial::AlreadyConsumed { .. }
    ));

    // 3. Pending (unapproved) fails closed.
    let pending_err = restarted_verifier
        .verify_and_consume_approval(&make_req(
            "dsc_unity_pending",
            "run_unity_02",
            "2026-12-22T21:10:00Z",
        ))
        .await
        .expect_err("pending disclosure must fail closed");
    assert!(matches!(pending_err, DisclosureDenial::NotApproved { .. }));

    // 4. Denied fails closed.
    let denied_err = restarted_verifier
        .verify_and_consume_approval(&make_req(
            "dsc_unity_denied",
            "run_unity_03",
            "2026-12-22T21:10:00Z",
        ))
        .await
        .expect_err("denied disclosure must fail closed");
    assert!(matches!(denied_err, DisclosureDenial::NotApproved { .. }));

    // 5. Expired fails closed (`now >= expires_at`).
    let expired_err = restarted_verifier
        .verify_and_consume_approval(&make_req(
            "dsc_unity_expired",
            "run_unity_04",
            "2026-12-22T21:10:00Z",
        ))
        .await
        .expect_err("expired disclosure must fail closed");
    assert!(matches!(expired_err, DisclosureDenial::Expired { .. }));

    // 6. Revoked service binding fails closed even when disclosure proposal was approved.
    sqlx::query(
        "UPDATE service_bindings
         SET status = 'revoked', vault_status = 'revoked', revoked_at = '2026-12-22T21:12:00Z',
             revision = 2, updated_at = '2026-12-22T21:12:00Z'
         WHERE binding_id = ?",
    )
    .bind(binding_id)
    .execute(&pool)
    .await
    .unwrap();

    let revoked_err = restarted_verifier
        .verify_and_consume_approval(&make_req(
            "dsc_unity_revoked",
            "run_unity_05",
            "2026-12-22T21:13:00Z",
        ))
        .await
        .expect_err("revoked binding disclosure must fail closed");
    assert!(matches!(
        revoked_err,
        DisclosureDenial::ServiceBindingRevoked { .. }
    ));

    pool.close().await;
}

// ============================================================================
// 4. OptInLiveObservationSource: Fail-Closed Without Opt-In, Real Loopback
//    Fetches + Caching + Honest Unavailable Degradation When Opted In (TQ-106)
// ============================================================================

#[tokio::test]
async fn opt_in_live_observation_source_gates_network_and_fetches_real_loopback_observations() {
    let fail_upstream = Arc::new(AtomicBool::new(false));
    let fail_flag = Arc::clone(&fail_upstream);

    let stub = LoopbackStubServer::start(Arc::new(move |target| {
        if fail_flag.load(Ordering::SeqCst) {
            return (503, r#"{"error":"upstream_down"}"#.to_owned());
        }
        if target.starts_with("/v1/quote") {
            (
                200,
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
                200,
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
            (404, r#"{"error":"not_found"}"#.to_owned())
        }
    }))
    .await;

    let owner = PrincipalId::parse("usr_owner_obs").unwrap();
    let now = utc("2026-12-22T21:00:00Z");
    let symbols = vec!["AAPL".to_owned(), "CASH".to_owned()];

    // 1. Not opted in (`opt_in: false`): ZERO network calls, empty batch, never fabricates prices.
    let disabled_cfg = LiveObservationAdaptersConfig {
        opt_in: false,
        market_quotes_base_url: Some(stub.base_url.clone()),
        fred_base_url: Some(stub.base_url.clone()),
        fred_series: vec!["DGS10".to_owned()],
        sec_edgar_base_url: None,
        allow_loopback_http: true,
        model_id: None,
        ..Default::default()
    };
    let disabled_source =
        OptInLiveObservationSource::new(disabled_cfg, LiveCacheRevocationBus::new());
    let disabled_batch = disabled_source
        .fetch_observations(&owner, 1, &symbols, now)
        .await;
    assert_eq!(disabled_batch.total_envelopes(), 0);
    assert_eq!(
        stub.hits(),
        0,
        "opt_in=false must open ZERO network sockets"
    );

    // 2. Opted in (`TERMINALQ_LIVE_OPT_IN=1` -> `opt_in: true`): fetches real observations!
    let enabled_cfg = LiveObservationAdaptersConfig {
        opt_in: parse_live_opt_in(Some("1")),
        market_quotes_base_url: Some(stub.base_url.clone()),
        fred_base_url: Some(stub.base_url.clone()),
        fred_series: vec!["DGS10".to_owned()],
        sec_edgar_base_url: None,
        allow_loopback_http: true,
        model_id: None,
        ..Default::default()
    };
    let enabled_source =
        OptInLiveObservationSource::new(enabled_cfg, LiveCacheRevocationBus::new());
    assert!(enabled_source.has_market_quotes());
    assert!(enabled_source.has_fred_macro());
    assert!(!enabled_source.has_sec_edgar());

    let batch = enabled_source
        .fetch_observations(&owner, 1, &symbols, now)
        .await;
    assert_eq!(batch.quotes.len(), 1);
    assert_eq!(
        batch.quotes[0].freshness_status,
        EvidenceFreshnessStatus::Fresh
    );
    assert_eq!(batch.quotes[0].cache_status, EvidenceCacheStatus::LiveFetch);
    assert_eq!(
        batch.quotes[0].payload.as_ref().map(|q| q.price),
        Some(212.50)
    );
    assert_eq!(batch.macro_series.len(), 1);
    assert_eq!(
        batch.macro_series[0].freshness_status,
        EvidenceFreshnessStatus::Fresh
    );
    let hits_after_first = stub.hits();
    assert_eq!(hits_after_first, 2);

    // Repeat fetch inside cache TTL returns `CacheHit` with ZERO additional upstream calls.
    let cached_batch = enabled_source
        .fetch_observations(&owner, 1, &symbols, now + chrono::Duration::seconds(10))
        .await;
    assert_eq!(
        cached_batch.quotes[0].cache_status,
        EvidenceCacheStatus::CacheHit
    );
    assert_eq!(
        cached_batch.macro_series[0].cache_status,
        EvidenceCacheStatus::CacheHit
    );
    assert_eq!(stub.hits(), hits_after_first);

    // 3. When upstream fails (503) for an uncached symbol, adapter reports honest
    //    `Unavailable` with `payload: None` — never synthesizing fake prices!
    fail_upstream.store(true, Ordering::SeqCst);
    let outage_batch = enabled_source
        .fetch_observations(&owner, 1, &["MSFT".to_owned()], now)
        .await;
    assert_eq!(outage_batch.quotes.len(), 1);
    assert_eq!(
        outage_batch.quotes[0].freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert!(outage_batch.quotes[0].payload.is_none());
    let health_inputs = enabled_source.provider_health_inputs_from_batch(&outage_batch, now);
    let quotes_health = health_inputs
        .iter()
        .find(|h| h.provider_id == "market_quotes")
        .expect("quotes health signal");
    assert!(quotes_health.unreachable);
}

#[tokio::test]
async fn unprobed_configured_adapters_report_unavailable_and_failed_fetches_degrade_health() {
    use terminalq_live::adapters::LiveProviderStatus;
    use terminalq_live::provider_health::evaluate_live_providers;

    let fail_upstream = Arc::new(AtomicBool::new(false));
    let fail_flag = Arc::clone(&fail_upstream);

    let stub = LoopbackStubServer::start(Arc::new(move |target| {
        if fail_flag.load(Ordering::SeqCst) {
            return (503, r#"{"error":"upstream_down"}"#.to_owned());
        }
        if target.starts_with("/v1/quote") {
            (
                200,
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
                200,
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
            (404, r#"{"error":"not_found"}"#.to_owned())
        }
    }))
    .await;

    let now = utc("2026-12-22T21:00:00Z");
    let owner = PrincipalId::parse("usr_owner_f01").unwrap();
    let revocation_bus = LiveCacheRevocationBus::new();
    let cfg = LiveObservationAdaptersConfig {
        opt_in: true,
        market_quotes_base_url: Some(stub.base_url.clone()),
        fred_base_url: Some(stub.base_url.clone()),
        fred_series: vec!["DGS10".to_owned()],
        sec_edgar_base_url: None,
        allow_loopback_http: true,
        model_id: None,
        ..Default::default()
    };
    let source = OptInLiveObservationSource::new(cfg, Arc::clone(&revocation_bus));

    // 1. Before any verified fetch succeeds, configured adapters MUST report
    //    `Unavailable` with `provider_not_yet_observed` (never `Healthy`).
    let no_conflicts = BTreeMap::new();
    let initial_inputs = source.configured_provider_health_inputs(now);
    assert_eq!(initial_inputs.len(), 2);
    let initial_eval =
        evaluate_live_providers(&initial_inputs, &no_conflicts, now).expect("initial eval");
    for provider_id in ["market_quotes", "fred_macro"] {
        let entry = initial_eval
            .iter()
            .find(|p| p.provider_id == provider_id)
            .expect("configured provider present");
        assert!(entry.configured);
        assert_eq!(
            entry.status,
            LiveProviderStatus::Unavailable,
            "unprobed {provider_id} must report Unavailable, not Healthy"
        );
        assert_eq!(
            entry.diagnostic_code.as_deref(),
            Some("provider_not_yet_observed"),
            "unprobed {provider_id} diagnostic_code mismatch"
        );
    }

    // 2. After a verified live fetch succeeds, both providers transition to `Healthy`.
    let ok_batch = source
        .fetch_observations_for_binding(&owner, Some("bnd_f01_01"), 1, &["AAPL".to_owned()], now)
        .await;
    let ok_eval = evaluate_live_providers(
        &source.provider_health_inputs_from_batch(&ok_batch, now),
        &no_conflicts,
        now,
    )
    .expect("ok eval");
    for provider_id in ["market_quotes", "fred_macro"] {
        let entry = ok_eval
            .iter()
            .find(|p| p.provider_id == provider_id)
            .expect("healthy provider present");
        assert_eq!(entry.status, LiveProviderStatus::Healthy);
    }

    // 3. After an adapter `Err(...)` (e.g. revocation) on a subsequent fetch,
    //    `fetch_observations_for_binding` MUST NOT drop errors and MUST surface
    //    `Unavailable` health inputs to downgrade previously `Healthy` providers.
    revocation_bus.revoke_service_binding("bnd_f01_01", now);
    let err_batch = source
        .fetch_observations_for_binding(
            &owner,
            Some("bnd_f01_01"),
            1,
            &["AAPL".to_owned()],
            now + chrono::Duration::seconds(1),
        )
        .await;
    assert_eq!(err_batch.quotes.len(), 1);
    assert_eq!(err_batch.macro_series.len(), 1);
    assert_eq!(
        err_batch.quotes[0].freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert_eq!(
        err_batch.quotes[0].diagnostic_code.as_deref(),
        Some("adapter_revoked")
    );
    assert_eq!(
        err_batch.macro_series[0].freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert_eq!(
        err_batch.macro_series[0].diagnostic_code.as_deref(),
        Some("adapter_revoked")
    );

    let failed_eval = evaluate_live_providers(
        &source.provider_health_inputs_from_batch(&err_batch, now + chrono::Duration::seconds(1)),
        &no_conflicts,
        now + chrono::Duration::seconds(1),
    )
    .expect("failed eval");
    for provider_id in ["market_quotes", "fred_macro"] {
        let entry = failed_eval
            .iter()
            .find(|p| p.provider_id == provider_id)
            .expect("failed provider present");
        assert_eq!(
            entry.status,
            LiveProviderStatus::Unavailable,
            "failed fetch must downgrade {provider_id} from Healthy to Unavailable"
        );
        assert_eq!(entry.diagnostic_code.as_deref(), Some("adapter_revoked"));
    }
}
