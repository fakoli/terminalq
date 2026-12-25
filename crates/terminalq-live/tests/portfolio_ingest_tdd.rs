use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{TimeZone, Utc};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::IdempotencyKey;
use terminalq_finance::{AssetClass, CapStatusKind, RiskBand};
use terminalq_live::{
    BindingAccessMode, CRATE_NAME, ImportPortfolioRequest, IngestError, LiveBookQueryState,
    LivePortfolioStore, LivePortfolioStoreError, PortfolioIngestFormat, PortfolioIngestOptions,
    ValidatedTargetMix, WatchlistPriority, ingest_portfolio_file, ingest_target_mix_file,
    ingest_watchlist_file, parse_portfolio_csv, parse_portfolio_json, parse_rfc4180_csv,
    parse_target_mix_csv, parse_target_mix_json, parse_watchlist_csv, parse_watchlist_json,
};
use terminalq_store::startup::open_local;

static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(1);

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new() -> Self {
        let seq = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("terminalq-live-tdd-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test tempdir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn fixed_options(allowed_root: Option<&Path>) -> PortfolioIngestOptions {
    PortfolioIngestOptions {
        reference_now: Utc.with_ymd_and_hms(2026, 12, 25, 12, 0, 0).unwrap(),
        max_bytes: 64 * 1024,
        allowed_root: allowed_root.map(Path::to_path_buf),
        risk_band: RiskBand::Balanced,
    }
}

fn valid_csv_book() -> &'static str {
    "\u{FEFF}symbol,name,asset_class,quantity,last_price,market_value,change_bps,currency,as_of\r\n\
AAPL,\"Apple, Inc. \"\"Core\"\"\",single_name_equity,100,200.00,20000.00,84,USD,2026-12-24\r\n\
VTI,Vanguard Total Stock ETF,broad_market_etf,200,250.00,50000.00,31,USD,2026-12-24\r\n\
BND,Vanguard Total Bond ETF,fixed_income_etf,200,100.00,20000.00,6,USD,2026-12-24\r\n\
CASH,Cash Reserve,cash,,,10000.00,,USD,2026-12-24\r\n"
}

fn valid_json_book() -> &'static str {
    r#"{
  "as_of": "2026-12-24T21:00:00Z",
  "currency": "USD",
  "holdings": [
    {
      "symbol": "AAPL",
      "name": "Apple Inc.",
      "asset_class": "single_name_equity",
      "quantity": 100,
      "last_price": 200.0,
      "market_value": 20000.0,
      "change_bps": 84
    },
    {
      "symbol": "VTI",
      "name": "Vanguard Total Stock ETF",
      "asset_class": "broad_market_etf",
      "quantity": 200,
      "last_price": 250.0,
      "market_value": 50000.0,
      "change_bps": 31
    },
    {
      "symbol": "BND",
      "name": "Vanguard Total Bond ETF",
      "asset_class": "fixed_income_etf",
      "quantity": 200,
      "last_price": 100.0,
      "market_value": 20000.0,
      "change_bps": 6
    },
    {
      "symbol": "CASH",
      "name": "Cash",
      "asset_class": "cash",
      "market_value": 10000.0
    }
  ],
  "target_mix": {
    "equity_pct": 65.0,
    "fixed_income_pct": 25.0,
    "cash_pct": 10.0
  }
}"#
}

#[tokio::test]
async fn valid_csv_target_mix_and_watchlist_ingest_finance_and_atomic_store_persistence() {
    assert_eq!(CRATE_NAME, "terminalq-live");
    let tmp = TestDir::new();
    let root = tmp.path().join("imports");
    fs::create_dir_all(&root).expect("create imports dir");

    let portfolio_path = root.join("book.csv");
    let targets_path = root.join("targets.csv");
    let watchlist_path = root.join("watchlist.csv");
    fs::write(&portfolio_path, valid_csv_book()).expect("write portfolio csv");
    fs::write(
        &targets_path,
        "equity_pct,fixed_income_pct,cash_pct\n65.0,25.0,10.0\n",
    )
    .expect("write targets csv");
    fs::write(
        &watchlist_path,
        "symbol,name,sector,priority,notes\nMSFT,Microsoft Corp.,Technology,high,\"Cloud, AI\"\nNVDA,NVIDIA Corp.,Semiconductors,medium,GPU demand\n",
    )
    .expect("write watchlist csv");

    let opts = fixed_options(Some(&root));
    let target_mix = ingest_target_mix_file(&targets_path, &opts).expect("valid target mix");
    let watchlist = ingest_watchlist_file(&watchlist_path, &opts).expect("valid watchlist");
    let book = ingest_portfolio_file(&portfolio_path, &opts)
        .expect("valid csv portfolio")
        .with_target_mix(target_mix)
        .expect("attach target mix")
        .with_watchlist(watchlist);

    // Explicit cap_eligible mapping: SingleNameEquity => true; ETFs & cash => false.
    let aapl = book.valued_portfolio.holding("AAPL").expect("AAPL");
    assert_eq!(aapl.name, "Apple, Inc. \"Core\"");
    assert_eq!(aapl.asset_class, AssetClass::SingleNameEquity);
    assert!(aapl.cap_eligible);
    assert_eq!(aapl.weight_tenths_pct, 200); // 20.0%
    assert!(aapl.flags.contains(&"cap".to_string()));

    let vti = book.valued_portfolio.holding("VTI").expect("VTI");
    assert_eq!(vti.asset_class, AssetClass::BroadMarketEtf);
    assert!(!vti.cap_eligible);
    assert_eq!(vti.weight_tenths_pct, 500); // 50.0% — NOT a cap breach because ETF is not cap_eligible
    assert!(!vti.flags.contains(&"cap".to_string()));

    let bnd = book.valued_portfolio.holding("BND").expect("BND");
    assert_eq!(bnd.asset_class, AssetClass::FixedIncomeEtf);
    assert!(!bnd.cap_eligible);

    let cash = book.valued_portfolio.holding("CASH").expect("CASH");
    assert_eq!(cash.asset_class, AssetClass::Cash);
    assert!(!cash.cap_eligible);

    // terminalq-finance cap evaluation & drift verification.
    let cap_status = book
        .cap_evaluation
        .book_cap_status
        .as_ref()
        .expect("cap status");
    assert_eq!(cap_status.status, CapStatusKind::Over);
    assert_eq!(cap_status.symbol, "AAPL");
    assert_eq!(cap_status.over_tenths_pct, 50); // 20.0% - 15.0% = +5.0 pts

    let drift = book.drift.as_ref().expect("drift computed");
    assert_eq!(drift.equity_tenths_pct, 700); // AAPL 20% + VTI 50% = 70.0%
    assert_eq!(drift.fixed_income_tenths_pct, 200); // BND 20.0%
    assert_eq!(drift.cash_tenths_pct, 100); // CASH 10.0%
    assert_eq!(drift.equity_drift_tenths_pct, 50); // 70.0% - 65.0% = +5.0 pts
    assert_eq!(drift.approx_transfer_dollars, 5000);

    let wl = book.watchlist.as_ref().expect("watchlist");
    assert_eq!(wl.entries.len(), 2);
    assert!(wl.contains_symbol("MSFT"));
    assert_eq!(wl.entries[0].priority, Some(WatchlistPriority::High));
    assert_eq!(wl.entries[0].notes.as_deref(), Some("Cloud, AI"));

    // Persist atomically into the isolated live SQLite store via AtomicMutationStore.
    let live_db = tmp.path().join("live").join("terminalq-live.sqlite3");
    fs::create_dir_all(live_db.parent().unwrap()).expect("create live dir");
    let store = LivePortfolioStore::open(&live_db)
        .await
        .expect("open live store");

    let owner = store.owner_principal_id().clone();
    let receipt = store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner.clone(),
            idempotency_key: IdempotencyKey::parse("imp_csv_book_0001").unwrap(),
            source_format: PortfolioIngestFormat::Csv,
            book: book.clone(),
            imported_at: Utc.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap(),
            vault_ref: Some("vault://local-owner/live-book".to_string()),
        })
        .await
        .expect("atomic live store import");

    assert!(!receipt.replayed);
    assert_eq!(receipt.room_revision, 1);
    assert_eq!(receipt.record.room_revision, 1);
    assert_eq!(receipt.entity_revision, 1);
    assert_eq!(
        receipt.record.service_binding.access_mode,
        BindingAccessMode::ReadOnly
    );
    assert!(!receipt.record.service_binding.automatic_bot_access);
    assert!(!receipt.record.service_binding.automatic_room_access);
    assert_eq!(
        receipt.record.service_binding.vault_ref.as_deref(),
        Some("vault://local-owner/live-book")
    );

    // Read back from store and verify exact persistence.
    let queried = store.latest_import(&owner).await.expect("query latest");
    match queried {
        LiveBookQueryState::Configured {
            room_revision,
            latest,
        } => {
            assert_eq!(room_revision, 1);
            assert_eq!(latest.import_id, receipt.import_id);
            assert_eq!(latest.room_revision, 1);
            assert_eq!(latest.book.valued_portfolio.total_value_cents, 10_000_000);
        }
        LiveBookQueryState::Unconfigured { .. } => panic!("expected configured live book"),
    }

    // Replaying the same idempotency_key with identical book returns replayed=true
    // and preserves the originally committed imported_at timestamp.
    let replay = store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner.clone(),
            idempotency_key: IdempotencyKey::parse("imp_csv_book_0001").unwrap(),
            source_format: PortfolioIngestFormat::Csv,
            book: book.clone(),
            imported_at: Utc.with_ymd_and_hms(2026, 12, 25, 10, 5, 0).unwrap(),
            vault_ref: Some("vault://local-owner/live-book".to_string()),
        })
        .await
        .expect("idempotent replay");
    assert!(replay.replayed);
    assert_eq!(replay.import_id, receipt.import_id);
    assert_eq!(replay.room_revision, 1);
    assert_eq!(replay.record.imported_at, receipt.record.imported_at);

    // Conflicting reuse of the same idempotency_key when reclassifying an ETF
    // (FixedIncomeEtf -> BroadMarketEtf, both cap_eligible=false!) MUST fail
    // closed with ImportConflict (409) even if caller leaves stale content_sha256.
    let mut reclassified_book = book.clone();
    reclassified_book
        .valued_portfolio
        .holdings
        .iter_mut()
        .find(|h| h.symbol == "BND")
        .expect("BND")
        .asset_class = AssetClass::BroadMarketEtf;
    let conflict_asset = store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner.clone(),
            idempotency_key: IdempotencyKey::parse("imp_csv_book_0001").unwrap(),
            source_format: PortfolioIngestFormat::Csv,
            book: reclassified_book,
            imported_at: Utc.with_ymd_and_hms(2026, 12, 25, 10, 6, 0).unwrap(),
            vault_ref: Some("vault://local-owner/live-book".to_string()),
        })
        .await
        .expect_err("reclassifying asset_class under same idempotency key must conflict");
    assert!(matches!(
        conflict_asset,
        LivePortfolioStoreError::ImportConflict { .. }
    ));

    // Conflicting reuse when changing watchlist priority/notes MUST also conflict.
    let mut edited_wl_book = book.clone();
    edited_wl_book
        .watchlist
        .as_mut()
        .expect("watchlist")
        .entries[0]
        .priority = Some(WatchlistPriority::Low);
    let conflict_wl = store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner.clone(),
            idempotency_key: IdempotencyKey::parse("imp_csv_book_0001").unwrap(),
            source_format: PortfolioIngestFormat::Csv,
            book: edited_wl_book,
            imported_at: Utc.with_ymd_and_hms(2026, 12, 25, 10, 7, 0).unwrap(),
            vault_ref: Some("vault://local-owner/live-book".to_string()),
        })
        .await
        .expect_err("mutating watchlist priority under same idempotency key must conflict");
    assert!(matches!(
        conflict_wl,
        LivePortfolioStoreError::ImportConflict { .. }
    ));

    // Committed live state remains untouched after conflicts.
    let after_conflict = store
        .require_latest_import(&owner)
        .await
        .expect("committed book unchanged");
    assert_eq!(after_conflict.import_id, receipt.import_id);
    assert_eq!(after_conflict.book.content_sha256, book.content_sha256);

    // Mutating watchlist entries and importing under a NEW idempotency key must
    // persist a refreshed nested `watchlist.content_sha256` (F-003).
    let mut refreshed_wl_book = book.clone();
    refreshed_wl_book
        .watchlist
        .as_mut()
        .expect("watchlist")
        .entries[0]
        .priority = Some(WatchlistPriority::Low);
    let refreshed_receipt = store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner.clone(),
            idempotency_key: IdempotencyKey::parse("imp_csv_book_0001b").unwrap(),
            source_format: PortfolioIngestFormat::Csv,
            book: refreshed_wl_book,
            imported_at: Utc.with_ymd_and_hms(2026, 12, 25, 10, 8, 0).unwrap(),
            vault_ref: Some("vault://local-owner/live-book".to_string()),
        })
        .await
        .expect("import with updated watchlist under fresh key");
    let persisted_wl = refreshed_receipt
        .record
        .book
        .watchlist
        .as_ref()
        .expect("persisted watchlist");
    assert_eq!(
        persisted_wl.content_sha256,
        persisted_wl.recompute_content_sha256()
    );
    assert_ne!(
        persisted_wl.content_sha256,
        book.watchlist.as_ref().unwrap().content_sha256
    );

    // Invalid vault_ref values must fail closed with InvalidIdentifier (F-004 / F-005).
    let oversized_vault_ref = format!("vault://{}", "a".repeat(125));
    for bad_vault_ref in [
        "",
        "   ",
        "not-a-vault-uri",
        "vault://owner/../escape",
        "vault://owner/./dot",
        "vault://owner//empty",
        "vault:///leading-slash",
        "vault://owner/trailing/",
        "vault://owner/book?token=secret",
        oversized_vault_ref.as_str(),
    ] {
        let err = store
            .import_book(ImportPortfolioRequest {
                owner_principal_id: owner.clone(),
                idempotency_key: IdempotencyKey::parse("imp_bad_vault_0001").unwrap(),
                source_format: PortfolioIngestFormat::Csv,
                book: book.clone(),
                imported_at: Utc.with_ymd_and_hms(2026, 12, 25, 10, 9, 0).unwrap(),
                vault_ref: Some(bad_vault_ref.to_string()),
            })
            .await
            .expect_err("invalid vault_ref must fail closed");
        assert!(
            matches!(err, LivePortfolioStoreError::InvalidIdentifier(_)),
            "expected InvalidIdentifier for {bad_vault_ref:?}, got {err:?}"
        );
    }

    // Benign filename with consecutive dots (`a..b`) is allowed by segment-based vault_ref validation.
    let benign_vault_receipt = store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner.clone(),
            idempotency_key: IdempotencyKey::parse("imp_benign_vault_01").unwrap(),
            source_format: PortfolioIngestFormat::Csv,
            book: book.clone(),
            imported_at: Utc.with_ymd_and_hms(2026, 12, 25, 10, 9, 30).unwrap(),
            vault_ref: Some("vault://local-owner/a..b".to_string()),
        })
        .await
        .expect("benign a..b segment must be accepted");
    assert_eq!(
        benign_vault_receipt
            .record
            .service_binding
            .vault_ref
            .as_deref(),
        Some("vault://local-owner/a..b")
    );

    // Commit-order test (F-001): a second import in the SAME second AND a third
    // import with a BACKDATED `imported_at` must always win `latest_import` by
    // monotonic committed `room_revision`.
    let second_book = parse_portfolio_csv(
        "symbol,name,asset_class,market_value,currency,as_of\nMSFT,Microsoft,single_name_equity,50000.00,USD,2026-12-24\n",
        &opts,
    )
    .expect("second book");
    let receipt2 = store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner.clone(),
            idempotency_key: IdempotencyKey::parse("imp_csv_book_0002").unwrap(),
            source_format: PortfolioIngestFormat::Csv,
            book: second_book,
            imported_at: Utc.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap(), // same second as receipt 1
            vault_ref: None,
        })
        .await
        .expect("second import");
    assert_eq!(receipt2.room_revision, 4);
    let latest2 = store.require_latest_import(&owner).await.expect("latest 2");
    assert_eq!(latest2.import_id, receipt2.import_id);
    assert_eq!(latest2.room_revision, 4);

    let third_book = parse_portfolio_csv(
        "symbol,name,asset_class,market_value,currency,as_of\nNVDA,NVIDIA,single_name_equity,75000.00,USD,2026-12-24\n",
        &opts,
    )
    .expect("third book");
    let receipt3 = store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner.clone(),
            idempotency_key: IdempotencyKey::parse("imp_csv_book_0003").unwrap(),
            source_format: PortfolioIngestFormat::Csv,
            book: third_book,
            imported_at: Utc.with_ymd_and_hms(2026, 12, 20, 8, 0, 0).unwrap(), // backdated
            vault_ref: None,
        })
        .await
        .expect("third import");
    assert_eq!(receipt3.room_revision, 5);
    let latest3 = store.require_latest_import(&owner).await.expect("latest 3");
    assert_eq!(latest3.import_id, receipt3.import_id);
    assert_eq!(latest3.room_revision, 5);

    store.close().await;
}

#[test]
fn valid_json_book_and_watchlist_ingest_and_target_mix_tolerance_bounds() {
    let opts = fixed_options(None);
    let book = parse_portfolio_json(valid_json_book(), &opts).expect("valid json book");
    assert_eq!(book.currency, "USD");
    assert_eq!(book.as_of, "2026-12-24T21:00:00Z");
    assert_eq!(book.valued_portfolio.total_value_cents, 10_000_000);
    assert!(book.drift.is_some());

    // Target mix 100.0 ± 0.1 acceptance (99.9 and 100.1 pass; 99.8 and 100.2 fail).
    let tm_low = ValidatedTargetMix::new(59.9, 30.0, 10.0).expect("99.9 within tolerance");
    assert_eq!(tm_low.to_finance_target_mix().equity_pct, 60);
    let tm_high = ValidatedTargetMix::new(60.1, 30.0, 10.0).expect("100.1 within tolerance");
    assert_eq!(tm_high.to_finance_target_mix().equity_pct, 60);

    // Deserializing an invalid ValidatedTargetMix fails closed (F-006 / F-010).
    let bad_deser = serde_json::from_str::<ValidatedTargetMix>(
        r#"{"equity_pct":0.0,"fixed_income_pct":0.0,"cash_pct":0.0,"sum_pct":0.0}"#,
    )
    .expect_err("invalid ValidatedTargetMix must fail deserialization");
    assert!(
        bad_deser
            .to_string()
            .contains("portfolio validation failed"),
        "unexpected error: {bad_deser}"
    );

    let err_low = parse_target_mix_json(
        r#"{"equity_pct": 59.8, "fixed_income_pct": 30.0, "cash_pct": 10.0}"#,
        4096,
    )
    .expect_err("99.8 must fail closed");
    assert!(
        err_low
            .issues()
            .iter()
            .any(|i| i.code == "target_mix_sum_out_of_tolerance")
    );

    let err_high = parse_target_mix_csv(
        "equity_pct,fixed_income_pct,cash_pct\n60.2,30.0,10.0\n",
        4096,
    )
    .expect_err("100.2 must fail closed");
    assert!(
        err_high
            .issues()
            .iter()
            .any(|i| i.code == "target_mix_sum_out_of_tolerance")
    );

    let wl = parse_watchlist_json(
        r#"{"symbols": ["MSFT", {"symbol": "nvda", "priority": "high", "thesis": "AI infra"}]}"#,
        4096,
    )
    .expect("valid json watchlist");
    assert_eq!(wl.entries.len(), 2);
    assert!(wl.contains_symbol("NVDA"));
}

#[tokio::test]
async fn fail_closed_on_malformed_invalid_oversized_and_symlink_escape_leaves_live_state_unchanged()
{
    let tmp = TestDir::new();
    let allowed_root = tmp.path().join("allowed");
    let outside_dir = tmp.path().join("outside");
    fs::create_dir_all(&allowed_root).expect("allowed root");
    fs::create_dir_all(&outside_dir).expect("outside dir");

    // Seed one valid committed book in the live store first.
    let live_db = tmp.path().join("live.sqlite3");
    let store = LivePortfolioStore::open(&live_db)
        .await
        .expect("open live store");
    let owner = store.owner_principal_id().clone();
    let opts = fixed_options(Some(&allowed_root));
    let baseline_book = parse_portfolio_csv(valid_csv_book(), &opts).expect("baseline book");
    let baseline_receipt = store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner.clone(),
            idempotency_key: IdempotencyKey::parse("imp_baseline_0001").unwrap(),
            source_format: PortfolioIngestFormat::Csv,
            book: baseline_book.clone(),
            imported_at: Utc.with_ymd_and_hms(2026, 12, 25, 9, 0, 0).unwrap(),
            vault_ref: None,
        })
        .await
        .expect("commit baseline");

    // 1. Malformed CSV (unclosed quote, ragged columns, quote in unquoted field).
    assert!(matches!(
        parse_rfc4180_csv("symbol,name\nAAPL,\"unclosed"),
        Err(IngestError::MalformedCsv { .. })
    ));
    assert!(matches!(
        parse_rfc4180_csv("symbol,name\nAAPL,Apple,ExtraCol\n"),
        Err(IngestError::MalformedCsv { .. })
    ));
    assert!(matches!(
        parse_rfc4180_csv("symbol,name\nAAPL,App\"le\n"),
        Err(IngestError::MalformedCsv { .. })
    ));

    // 2. Malformed JSON, unknown extra JSON fields, and duplicate JSON object keys (F-008).
    assert!(matches!(
        parse_portfolio_json("{not json", &opts),
        Err(IngestError::MalformedJson { .. })
    ));
    assert!(matches!(
        parse_portfolio_json(
            r#"{"as_of":"2026-12-24","currency":"USD","extra_field":1,"holdings":[]}"#,
            &opts
        ),
        Err(IngestError::MalformedJson { .. })
    ));
    let dup_port_err = parse_portfolio_json(
        r#"{"as_of":"2026-12-24","as_of":"2026-12-23","currency":"USD","holdings":[{"symbol":"AAPL","asset_class":"single_name_equity","market_value":1000}]}"#,
        &opts,
    )
    .expect_err("duplicate key in portfolio JSON must fail");
    assert!(matches!(
        dup_port_err,
        IngestError::MalformedJson { ref message } if message.contains("duplicate JSON object key")
    ));
    let dup_tm_err = parse_target_mix_json(
        r#"{"equity_pct":60.0,"equity_pct":70.0,"fixed_income_pct":20.0,"cash_pct":10.0}"#,
        4096,
    )
    .expect_err("duplicate key in target_mix JSON must fail");
    assert!(matches!(
        dup_tm_err,
        IngestError::MalformedJson { ref message } if message.contains("duplicate JSON object key")
    ));
    let dup_wl_err = parse_watchlist_json(r#"{"symbols":["AAPL"],"symbols":["MSFT"]}"#, 4096)
        .expect_err("duplicate key in watchlist JSON must fail");
    assert!(matches!(
        dup_wl_err,
        IngestError::MalformedJson { ref message } if message.contains("duplicate JSON object key")
    ));

    // 3. Top-level JSON as_of and currency must be validated even when holdings override them (F-004).
    let bad_top_json = parse_portfolio_json(
        r#"{
          "as_of": "2099-01-01",
          "currency": "BOGUS",
          "holdings": [
            {
              "symbol": "AAPL",
              "asset_class": "single_name_equity",
              "market_value": 1000.0,
              "currency": "USD",
              "as_of": "2026-12-24"
            }
          ]
        }"#,
        &opts,
    )
    .expect_err("invalid top-level JSON metadata must fail closed");
    assert!(
        bad_top_json
            .issues()
            .iter()
            .any(|i| i.field == "currency" && i.code == "invalid_currency")
    );
    assert!(
        bad_top_json
            .issues()
            .iter()
            .any(|i| i.field == "as_of" && i.code == "future_as_of")
    );

    // 4. Unknown currency and mixed currencies.
    let unknown_curr = parse_portfolio_csv(
        "symbol,asset_class,market_value,currency,as_of\nAAPL,single_name_equity,1000,XYZ,2026-12-24\n",
        &opts,
    )
    .expect_err("unknown currency must fail");
    assert!(
        unknown_curr
            .issues()
            .iter()
            .any(|i| i.field == "currency" && i.code == "invalid_currency")
    );

    let mixed_curr = parse_portfolio_csv(
        "symbol,asset_class,market_value,currency,as_of\n\
AAPL,single_name_equity,1000,USD,2026-12-24\n\
VTI,broad_market_etf,2000,EUR,2026-12-24\n",
        &opts,
    )
    .expect_err("mixed currencies must fail");
    assert!(
        mixed_curr
            .issues()
            .iter()
            .any(|i| i.field == "currency" && i.code == "mixed_currency")
    );

    // 5. Future as_of date and invalid calendar as_of date.
    let future_date = parse_portfolio_csv(
        "symbol,asset_class,market_value,currency,as_of\nAAPL,single_name_equity,1000,USD,2026-12-26\n",
        &opts,
    )
    .expect_err("future as_of must fail");
    assert!(
        future_date
            .issues()
            .iter()
            .any(|i| i.field == "as_of" && i.code == "future_as_of")
    );

    let invalid_date = parse_portfolio_csv(
        "symbol,asset_class,market_value,currency,as_of\nAAPL,single_name_equity,1000,USD,2026-02-30\n",
        &opts,
    )
    .expect_err("invalid calendar date must fail");
    assert!(
        invalid_date
            .issues()
            .iter()
            .any(|i| i.field == "as_of" && i.code == "invalid_as_of")
    );

    // 6. Negative, NaN, Inf, and i64::MAX boundary overflow numbers (F-007).
    for (bad_val, expected_code) in [
        ("-100.0", "negative_number"),
        ("NaN", "non_finite_number"),
        ("inf", "non_finite_number"),
        ("-inf", "non_finite_number"),
        ("92233720368547758.08", "numeric_overflow"),
    ] {
        let csv = format!(
            "symbol,asset_class,market_value,currency,as_of\nAAPL,single_name_equity,{bad_val},USD,2026-12-24\n"
        );
        let err = parse_portfolio_csv(&csv, &opts).expect_err("invalid numeric value must fail");
        assert!(
            err.issues().iter().any(|i| i.code == expected_code),
            "expected {expected_code} for {bad_val}, got {err:?}"
        );
    }

    // 7. Duplicate conflicting symbols (case-insensitive) in portfolio and watchlist.
    let dup_book = parse_portfolio_csv(
        "symbol,asset_class,market_value,currency,as_of\n\
AAPL,single_name_equity,1000,USD,2026-12-24\n\
aapl,single_name_equity,2000,USD,2026-12-24\n",
        &opts,
    )
    .expect_err("duplicate symbol must fail");
    assert!(
        dup_book
            .issues()
            .iter()
            .any(|i| i.field == "symbol" && i.code == "duplicate_symbol")
    );

    let dup_wl = parse_watchlist_csv("symbol\nMSFT\nmsft\n", 4096)
        .expect_err("duplicate watchlist symbol must fail");
    assert!(
        dup_wl
            .issues()
            .iter()
            .any(|i| i.field == "symbol" && i.code == "duplicate_symbol")
    );

    // 8. Missing valuation (never fabricates missing prices).
    let missing_price = parse_portfolio_csv(
        "symbol,asset_class,quantity,last_price,market_value,currency,as_of\n\
AAPL,single_name_equity,100,,,USD,2026-12-24\n",
        &opts,
    )
    .expect_err("missing valuation must fail closed");
    assert!(
        missing_price
            .issues()
            .iter()
            .any(|i| i.field == "market_value" && i.code == "missing_valuation")
    );

    // 9. Oversized payload.
    let small_opts = PortfolioIngestOptions {
        max_bytes: 32,
        ..fixed_options(Some(&allowed_root))
    };
    let big_path = allowed_root.join("oversized.csv");
    fs::write(&big_path, valid_csv_book()).expect("write oversized file");
    assert!(matches!(
        ingest_portfolio_file(&big_path, &small_opts),
        Err(IngestError::PayloadTooLarge { max_bytes: 32, .. })
    ));

    // 10. Symlink escape, hard-link escape, and parent traversal ('..') (F-005).
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let secret_outside = outside_dir.join("outside.csv");
        fs::write(&secret_outside, valid_csv_book()).expect("write outside file");

        let symlink_path = allowed_root.join("escape.csv");
        symlink(&secret_outside, &symlink_path).expect("create symlink");
        assert!(matches!(
            ingest_portfolio_file(&symlink_path, &opts),
            Err(IngestError::SymlinkEscape { .. })
        ));

        let hardlink_path = allowed_root.join("hardlink_escape.csv");
        fs::hard_link(&secret_outside, &hardlink_path).expect("create hard link");
        assert!(matches!(
            ingest_portfolio_file(&hardlink_path, &opts),
            Err(IngestError::SymlinkEscape { .. })
        ));

        let traversal_path = allowed_root.join("..").join("outside").join("outside.csv");
        assert!(matches!(
            ingest_portfolio_file(&traversal_path, &opts),
            Err(IngestError::SymlinkEscape { .. })
        ));
    }

    // Verify committed live state is completely unchanged after all failed ingestions.
    let after = store
        .require_latest_import(&owner)
        .await
        .expect("baseline remains committed");
    assert_eq!(after.import_id, baseline_receipt.import_id);
    assert_eq!(after.book.content_sha256, baseline_book.content_sha256);

    store.close().await;
}

#[tokio::test]
async fn live_store_before_import_returns_unconfigured_and_never_reads_synthetic_store() {
    let tmp = TestDir::new();
    let live_db = tmp.path().join("live-empty.sqlite3");
    let store = LivePortfolioStore::open(&live_db)
        .await
        .expect("open empty live store");
    let owner = store.owner_principal_id().clone();

    // Querying before any import returns explicit Unconfigured state, never demo holdings.
    let state = store.latest_import(&owner).await.expect("query empty live");
    assert!(matches!(state, LiveBookQueryState::Unconfigured { .. }));
    assert!(matches!(
        store.require_latest_import(&owner).await,
        Err(LivePortfolioStoreError::Unconfigured)
    ));

    // Unauthorized bot principal cannot read the owner-scoped live store.
    let bot = PrincipalId::parse("prn_bot_vigil").unwrap();
    assert!(matches!(
        store.latest_import(&bot).await,
        Err(LivePortfolioStoreError::Unauthorized)
    ));

    // Verify seeded "Demo Owner" display_name was replaced by "Local Owner" (F-006 / F-008).
    let snapshot = store
        .mutations()
        .authorized_room_snapshot(store.room_id(), &owner)
        .await
        .expect("room snapshot");
    assert_eq!(snapshot.participants()[0].display_name(), "Local Owner");

    store.close().await;

    // PrincipalId lacking '_' contract separator fails closed before DB open (F-003).
    let no_underscore_owner = PrincipalId::parse("alice").unwrap();
    let bad_owner_err = LivePortfolioStore::open_for_owner(
        &tmp.path().join("bad-owner.sqlite3"),
        no_underscore_owner,
        "Alice",
    )
    .await
    .expect_err("PrincipalId without '_' must fail closed");
    assert!(matches!(
        bad_owner_err,
        LivePortfolioStoreError::InvalidIdentifier(_)
    ));

    // Concurrent first-open calls on a fresh live DB succeed cleanly without PK race (F-002 / F-008).
    let concurrent_db = tmp.path().join("concurrent-live.sqlite3");
    let (res_a, res_b) = tokio::join!(
        LivePortfolioStore::open(&concurrent_db),
        LivePortfolioStore::open(&concurrent_db)
    );
    let store_a = res_a.expect("first concurrent open");
    let store_b = res_b.expect("second concurrent open");
    store_a.close().await;
    store_b.close().await;

    // Opening an existing live DB under a different owner fails closed (F-003).
    let other_owner = PrincipalId::parse("prn_other_human").unwrap();
    let wrong_owner_err = LivePortfolioStore::open_for_owner(&live_db, other_owner, "Other")
        .await
        .expect_err("different owner must fail closed");
    assert!(matches!(
        wrong_owner_err,
        LivePortfolioStoreError::Unauthorized
    ));

    // Pointing LivePortfolioStore at a directory or corrupt file fails closed before open_local (F-001 / F-008).
    assert!(matches!(
        LivePortfolioStore::open(tmp.path()).await,
        Err(LivePortfolioStoreError::Storage(_))
    ));
    let corrupt_db = tmp.path().join("corrupt.sqlite3");
    fs::write(&corrupt_db, b"not a sqlite database").expect("write corrupt file");
    assert!(matches!(
        LivePortfolioStore::open(&corrupt_db).await,
        Err(LivePortfolioStoreError::Storage(_))
    ));

    // Pointing LivePortfolioStore at a synthetic Night Wire database fails closed
    // read-only without mutating the synthetic database file or creating sidecars (F-003 / F-008).
    let synthetic_db = tmp.path().join("synthetic.sqlite3");
    let synth_pool = open_local(&synthetic_db, true)
        .await
        .expect("open synthetic db");
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(&synth_pool)
        .await
        .expect("checkpoint synthetic db");
    synth_pool.close().await;
    let wal_path = synthetic_db.with_extension("sqlite3-wal");
    let shm_path = synthetic_db.with_extension("sqlite3-shm");
    let _ = fs::remove_file(&wal_path);
    let _ = fs::remove_file(&shm_path);
    assert!(!wal_path.exists());
    assert!(!shm_path.exists());

    let before_bytes = fs::read(&synthetic_db).expect("read synthetic db bytes");
    let open_err = LivePortfolioStore::open(&synthetic_db)
        .await
        .expect_err("live mode must refuse synthetic database");
    assert!(matches!(
        open_err,
        LivePortfolioStoreError::SyntheticStoreForbidden
    ));
    let after_bytes = fs::read(&synthetic_db).expect("re-read synthetic db bytes");
    assert_eq!(before_bytes, after_bytes);
    assert!(!wal_path.exists());
    assert!(!shm_path.exists());

    // Symlinked DB or -wal sidecar fails closed before SQLite opens it (F-001 / F-006).
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let db_symlink = tmp.path().join("symlink-live.sqlite3");
        symlink(&live_db, &db_symlink).expect("symlink db");
        assert!(matches!(
            LivePortfolioStore::open(&db_symlink).await,
            Err(LivePortfolioStoreError::Storage(_))
        ));

        let sidecar_db = tmp.path().join("sidecar-test.sqlite3");
        fs::copy(&live_db, &sidecar_db).expect("copy live db");
        let wal_target = tmp.path().join("outside-wal");
        fs::write(&wal_target, b"fake wal").expect("write fake wal");
        symlink(&wal_target, sidecar_db.with_extension("sqlite3-wal")).expect("symlink wal");
        assert!(matches!(
            LivePortfolioStore::open(&sidecar_db).await,
            Err(LivePortfolioStoreError::Storage(_))
        ));

        // Hard-linked DB fails closed before SQLite opens it (F-005).
        let hardlink_db = tmp.path().join("hardlink-live.sqlite3");
        fs::hard_link(&live_db, &hardlink_db).expect("hardlink db");
        assert!(matches!(
            LivePortfolioStore::open(&hardlink_db).await,
            Err(LivePortfolioStoreError::Storage(_))
        ));

        // 0-byte DB with an unsafe symlinked -wal sidecar fails closed before open_local (F-002).
        let zero_db = tmp.path().join("zero-with-wal.sqlite3");
        fs::write(&zero_db, b"").expect("write 0-byte db");
        symlink(&wal_target, zero_db.with_extension("sqlite3-wal")).expect("symlink zero wal");
        assert!(matches!(
            LivePortfolioStore::open(&zero_db).await,
            Err(LivePortfolioStoreError::Storage(_))
        ));
    }

    // Uncheckpointed WAL-mode synthetic DB is still detected and rejected on the
    // disposable copy while an active writer holds WAL frames (F-006).
    let wal_synth_db = tmp.path().join("synthetic-wal.sqlite3");
    let wal_synth_pool = open_local(&wal_synth_db, true)
        .await
        .expect("open wal synthetic db");
    let wal_open_err = LivePortfolioStore::open(&wal_synth_db)
        .await
        .expect_err("uncheckpointed WAL synthetic DB must fail closed");
    assert!(matches!(
        wal_open_err,
        LivePortfolioStoreError::SyntheticStoreForbidden
    ));
    wal_synth_pool.close().await;

    // Non-seed owner whose display_name happens to be "Demo Owner" is preserved
    // unmodified (UPDATE is scoped strictly to SEED_OWNER_PRINCIPAL_ID, F-006).
    let custom_db = tmp.path().join("custom-owner-live.sqlite3");
    let custom_owner = PrincipalId::parse("prn_custom_owner").unwrap();
    let custom_store =
        LivePortfolioStore::open_for_owner(&custom_db, custom_owner.clone(), "Demo Owner")
            .await
            .expect("open custom owner store");
    let custom_snap = custom_store
        .mutations()
        .authorized_room_snapshot(custom_store.room_id(), &custom_owner)
        .await
        .expect("custom snapshot");
    assert_eq!(custom_snap.participants()[0].display_name(), "Demo Owner");
    custom_store.close().await;
}
