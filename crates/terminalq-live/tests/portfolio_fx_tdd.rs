//! TDD verification suite for mixed-currency portfolio FX normalization and
//! fractional-share preservation (PRD `terminalq-09-runtime-live-wiring:T908`,
//! `D004`, `TQ-132`).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{NaiveDate, TimeZone, Utc};
use terminalq_domain::ids::{EventId, IdempotencyKey};
use terminalq_domain::room::ResourceId;
use terminalq_finance::{
    AssetClass, FinanceError, HoldingInput, NBSP, RiskBand, TargetMix, compute_portfolio_drift,
    format_currency_minor_units, value_portfolio,
};
use terminalq_live::{
    BindingAccessMode, BoundedHttpClient, DEFAULT_FRED_FX_OBSERVATIONS_PATH,
    DEFAULT_SYNTHETIC_FX_AS_OF, FredFxRateProvider, FxError, FxRateProvider, HttpClientConfig,
    ImportPortfolioRequest, InMemoryFredFixtureFetcher, LIVE_PORTFOLIO_OPERATION,
    LivePortfolioStore, LivePortfolioStoreError, PersistedPortfolioImport, PortfolioIngestFormat,
    PortfolioIngestOptions, PortfolioServiceBinding, StaticSyntheticFxProvider,
    fred_fx_series_for_currency, ingest_portfolio_file_with_fx, parse_portfolio_csv,
    parse_portfolio_csv_with_fx, parse_portfolio_json, parse_portfolio_json_with_fx,
};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::tx::{CreateResourceMutation, NewEvent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

static NEXT_FX_TEST_DIR: AtomicU64 = AtomicU64::new(1);

struct FxTestDir {
    path: PathBuf,
}

impl FxTestDir {
    fn new() -> Self {
        let seq = NEXT_FX_TEST_DIR.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("terminalq-fx-tdd-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create fx test tempdir");
        Self { path }
    }
}

impl Drop for FxTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn fixed_options() -> PortfolioIngestOptions {
    PortfolioIngestOptions {
        reference_now: Utc.with_ymd_and_hms(2026, 12, 25, 12, 0, 0).unwrap(),
        max_bytes: 64 * 1024,
        allowed_root: None,
        risk_band: RiskBand::Balanced,
    }
}

fn fred_series_json(rows: &[(&str, &str)]) -> String {
    let obs: Vec<serde_json::Value> = rows
        .iter()
        .map(|(date, val)| {
            serde_json::json!({
                "realtime_start": "2026-12-20",
                "realtime_end": "2026-12-20",
                "date": date,
                "value": val
            })
        })
        .collect();
    serde_json::json!({
        "realtime_start": "2026-12-20",
        "realtime_end": "2026-12-20",
        "observation_start": "2026-12-01",
        "observation_end": "2026-12-20",
        "units": "lin",
        "output_type": 1,
        "file_type": "json",
        "order_by": "observation_date",
        "sort_order": "asc",
        "count": obs.len(),
        "offset": 0,
        "limit": 100000,
        "observations": obs
    })
    .to_string()
}

#[test]
fn mixed_currency_json_import_normalizes_with_fx_provenance_and_fractional_shares() {
    let opts = fixed_options();
    let fx = StaticSyntheticFxProvider::with_as_of(NaiveDate::from_ymd_opt(2026, 12, 20).unwrap());

    let payload = r#"{
      "as_of": "2026-12-20",
      "currency": "USD",
      "holdings": [
        {
          "symbol": "AAPL",
          "name": "Apple Inc.",
          "asset_class": "single_name_equity",
          "quantity": 12.3456,
          "market_value": 10000.0,
          "cost_basis": 8000.0,
          "sector": "Information Technology",
          "currency": "USD"
        },
        {
          "symbol": "SAP",
          "name": "SAP SE",
          "asset_class": "broad_market_etf",
          "quantity": 15.5,
          "market_value": 5000.0,
          "cost_basis": 4000.0,
          "currency": "EUR"
        },
        {
          "symbol": "AZN",
          "name": "AstraZeneca PLC",
          "asset_class": "single_name_equity",
          "quantity": 25.25,
          "market_value": 4000.0,
          "cost_basis": 3500.0,
          "currency": "GBP"
        }
      ]
    }"#;

    let book = parse_portfolio_json_with_fx(payload, &opts, &fx)
        .expect("mixed-currency JSON import should normalize deterministically");
    assert_eq!(book.currency, "USD");
    // 10,000 USD + (5,000 * 1.08 = 5,400 USD) + (4,000 * 1.27 = 5,080 USD) = 20,480 USD
    assert_eq!(book.valued_portfolio.total_value_cents, 2_048_000);
    assert_eq!(book.valued_portfolio.total_value_display, "$20,480.00");
    assert!(book.valued_portfolio.is_weight_sum_within_tolerance());
    assert_eq!(book.valued_portfolio.weight_sum_tenths_pct, 1000);

    let imported = book.imported_holdings();
    assert_eq!(imported.len(), 3);

    // Same-currency holding keeps all 4 FX provenance fields as None.
    let aapl = imported.iter().find(|h| h.symbol == "AAPL").expect("AAPL");
    assert_eq!(aapl.currency, "USD");
    assert!((aapl.quantity - 12.3456).abs() < 1e-12);
    assert_eq!(aapl.market_value, 10_000.0);
    assert_eq!(aapl.cost_basis, Some(8_000.0));
    assert_eq!(aapl.sector.as_deref(), Some("Information Technology"));
    assert_eq!(aapl.source_currency, None);
    assert_eq!(aapl.source_market_value, None);
    assert_eq!(aapl.fx_rate_applied, None);
    assert_eq!(aapl.fx_as_of, None);

    // Serialized same-currency holding omits optional FX provenance keys (golden compatibility)
    // and preserves sector when supplied.
    let aapl_json = serde_json::to_value(aapl).expect("serialize AAPL");
    let aapl_obj = aapl_json.as_object().expect("JSON object");
    assert_eq!(aapl_obj["asset_class"], "single_name_equity");
    assert_eq!(aapl_obj["sector"], "Information Technology");
    assert!(!aapl_obj.contains_key("source_currency"));
    assert!(!aapl_obj.contains_key("source_market_value"));
    assert!(!aapl_obj.contains_key("fx_rate_applied"));
    assert!(!aapl_obj.contains_key("fx_as_of"));

    // EUR holding normalized into USD with full FX provenance, normalized cost_basis,
    // and OpenAPI PortfolioAssetClass vocabulary ("equity_etf" for BroadMarketEtf, F1).
    let sap = imported.iter().find(|h| h.symbol == "SAP").expect("SAP");
    assert_eq!(sap.currency, "USD");
    assert!((sap.quantity - 15.5).abs() < 1e-12);
    assert_eq!(sap.market_value, 5_400.0);
    assert_eq!(sap.cost_basis, Some(4_320.0));
    assert_eq!(sap.sector, None);
    assert_eq!(sap.source_currency.as_deref(), Some("EUR"));
    assert_eq!(sap.source_market_value, Some(5_000.0));
    assert_eq!(sap.fx_rate_applied, Some(1.08));
    assert_eq!(sap.fx_as_of.as_deref(), Some("2026-12-20"));
    let sap_json = serde_json::to_value(sap).expect("serialize SAP");
    let sap_obj = sap_json.as_object().expect("SAP JSON object");
    assert_eq!(
        sap_obj["asset_class"], "equity_etf",
        "BroadMarketEtf must serialize as OpenAPI PortfolioAssetClass 'equity_etf'"
    );
    assert!(!sap_obj.contains_key("sector"));

    // GBP holding normalized into USD with full FX provenance and normalized cost_basis.
    let azn = imported.iter().find(|h| h.symbol == "AZN").expect("AZN");
    assert_eq!(azn.currency, "USD");
    assert!((azn.quantity - 25.25).abs() < 1e-12);
    assert_eq!(azn.market_value, 5_080.0);
    assert_eq!(azn.cost_basis, Some(4_445.0));
    assert_eq!(azn.source_currency.as_deref(), Some("GBP"));
    assert_eq!(azn.source_market_value, Some(4_000.0));
    assert_eq!(azn.fx_rate_applied, Some(1.27));
    assert_eq!(azn.fx_as_of.as_deref(), Some("2026-12-20"));

    // Fractional share change MUST produce a distinct content_sha256 even with identical market_value.
    let modified_shares_payload = payload.replace("12.3456", "12.3457");
    let modified_book = parse_portfolio_json_with_fx(&modified_shares_payload, &opts, &fx)
        .expect("modified shares book");
    assert_eq!(
        modified_book.valued_portfolio.total_value_cents,
        book.valued_portfolio.total_value_cents
    );
    assert_ne!(
        modified_book.content_sha256, book.content_sha256,
        "changing fractional shares must change content_sha256"
    );

    // Whole-share change with identical market_value (TQ-132) MUST also change content_sha256.
    let shares_10 = parse_portfolio_json(
        r#"{"as_of":"2026-12-20","currency":"USD","holdings":[{"symbol":"VTI","asset_class":"broad_market_etf","quantity":10,"market_value":2500.0}]}"#,
        &opts,
    )
    .expect("10 shares");
    let shares_20 = parse_portfolio_json(
        r#"{"as_of":"2026-12-20","currency":"USD","holdings":[{"symbol":"VTI","asset_class":"broad_market_etf","quantity":20,"market_value":2500.0}]}"#,
        &opts,
    )
    .expect("20 shares");
    assert_ne!(shares_10.content_sha256, shares_20.content_sha256);

    // Changing a holding's source currency (even to equivalent USD market value) MUST change content_sha256.
    let eur_holding = parse_portfolio_json_with_fx(
        r#"{"as_of":"2026-12-20","currency":"USD","holdings":[{"symbol":"SAP","asset_class":"single_name_equity","quantity":10,"market_value":1000.0,"currency":"EUR"}]}"#,
        &opts,
        &fx,
    )
    .expect("EUR normalized to 1080 USD");
    let usd_holding = parse_portfolio_json_with_fx(
        r#"{"as_of":"2026-12-20","currency":"USD","holdings":[{"symbol":"SAP","asset_class":"single_name_equity","quantity":10,"market_value":1080.0,"currency":"USD"}]}"#,
        &opts,
        &fx,
    )
    .expect("USD native 1080 USD");
    assert_eq!(
        eur_holding.valued_portfolio.total_value_cents,
        usd_holding.valued_portfolio.total_value_cents
    );
    assert_ne!(
        eur_holding.content_sha256, usd_holding.content_sha256,
        "changing holding source currency must change content_sha256"
    );
}

#[test]
fn mixed_currency_csv_and_file_import_support_cross_rates_and_derived_fractional_valuations() {
    let opts = fixed_options();
    let fx = StaticSyntheticFxProvider::with_as_of(NaiveDate::from_ymd_opt(2026, 12, 20).unwrap());

    // Mix USD, EUR, GBP, JPY, CAD, CHF, AUD into a USD base book, including fractional
    // shares with derived market_value = quantity * last_price.
    let csv = "\
symbol,name,asset_class,quantity,last_price,market_value,cost_basis,currency,as_of
AAPL,Apple Inc.,single_name_equity,12.3456,100.00,,1000.00,USD,2026-12-20
SAP,SAP SE,single_name_equity,10.5,200.00,,1800.00,EUR,2026-12-20
AZN,AstraZeneca,single_name_equity,20.25,,2000.00,1500.00,GBP,2026-12-20
SONY,Sony Group,single_name_equity,15.5,,155000,124000,JPY,2026-12-20
RY,Royal Bank,single_name_equity,8.25,,1380.00,,CAD,2026-12-20
NESN,Nestle,single_name_equity,6.75,,880.00,,CHF,2026-12-20
BHP,BHP Group,single_name_equity,30.125,,1000.00,,AUD,2026-12-20
";

    let book = parse_portfolio_csv_with_fx(csv, &opts, Some("USD"), &fx)
        .expect("mixed-currency CSV import should normalize all 7 currencies");
    assert_eq!(book.currency, "USD");
    assert!(book.valued_portfolio.is_weight_sum_within_tolerance());

    // AAPL: 12.3456 * 100.00 = $1,234.56 (same currency => None provenance)
    let aapl = book.valued_portfolio.holding("AAPL").expect("AAPL");
    assert_eq!(aapl.shares, Some(12.3456));
    assert_eq!(aapl.market_value_cents, 123_456);
    assert_eq!(aapl.source_currency, None);

    // SAP: 10.5 * 200.00 EUR = 2,100.00 EUR * 1.08 = $2,268.00; cost_basis 1800 * 1.08 = $1,944.00
    let sap = book.valued_portfolio.holding("SAP").expect("SAP");
    assert_eq!(sap.shares, Some(10.5));
    assert_eq!(sap.market_value_cents, 226_800);
    assert_eq!(sap.cost_basis_cents, Some(194_400));
    assert_eq!(sap.source_currency.as_deref(), Some("EUR"));
    assert_eq!(sap.source_market_value, Some(2_100.0));
    assert_eq!(sap.fx_rate_applied, Some(1.08));
    assert_eq!(sap.fx_as_of.as_deref(), Some("2026-12-20"));

    // AZN: 2,000 GBP * 1.27 = $2,540.00
    let azn = book.valued_portfolio.holding("AZN").expect("AZN");
    assert_eq!(azn.market_value_cents, 254_000);
    assert_eq!(azn.source_currency.as_deref(), Some("GBP"));

    // SONY: 155,000 JPY / 155 = $1,000.00; cost_basis 124,000 JPY / 155 = $800.00
    let sony = book.valued_portfolio.holding("SONY").expect("SONY");
    assert_eq!(sony.market_value_cents, 100_000);
    assert_eq!(sony.cost_basis_cents, Some(80_000));
    assert_eq!(sony.source_currency.as_deref(), Some("JPY"));
    assert_eq!(sony.source_market_value, Some(155_000.0));

    // RY: 1,380 CAD / 1.38 = $1,000.00
    let ry = book.valued_portfolio.holding("RY").expect("RY");
    assert_eq!(ry.market_value_cents, 100_000);
    assert_eq!(ry.source_currency.as_deref(), Some("CAD"));

    // NESN: 880 CHF / 0.88 = $1,000.00
    let nesn = book.valued_portfolio.holding("NESN").expect("NESN");
    assert_eq!(nesn.market_value_cents, 100_000);
    assert_eq!(nesn.source_currency.as_deref(), Some("CHF"));

    // BHP: 1,000 AUD * 0.65 = $650.00
    let bhp = book.valued_portfolio.holding("BHP").expect("BHP");
    assert_eq!(bhp.market_value_cents, 65_000);
    assert_eq!(bhp.source_currency.as_deref(), Some("AUD"));

    // Non-USD base currency (EUR) cross-rates via USD via file ingestion.
    let tmp = FxTestDir::new();
    let csv_path = tmp.path.join("mixed-eur-base.csv");
    fs::write(&csv_path, csv).expect("write csv");
    let eur_book = ingest_portfolio_file_with_fx(&csv_path, &opts, Some("EUR"), &fx)
        .expect("EUR-base file ingest");
    assert_eq!(eur_book.currency, "EUR");
    assert!(
        eur_book
            .valued_portfolio
            .total_value_display
            .starts_with('€')
    );
    let sap_eur = eur_book.valued_portfolio.holding("SAP").expect("SAP");
    assert_eq!(sap_eur.source_currency, None);
    assert_eq!(sap_eur.market_value_cents, 210_000);
    let azn_eur = eur_book.valued_portfolio.holding("AZN").expect("AZN");
    assert_eq!(azn_eur.source_currency.as_deref(), Some("GBP"));
    let expected_gbp_eur = 1.27 / 1.08;
    assert!((azn_eur.fx_rate_applied.unwrap() - expected_gbp_eur).abs() < 1e-12);
    assert!(eur_book.valued_portfolio.is_weight_sum_within_tolerance());
}

#[test]
fn fred_fx_resolver_handles_all_six_series_bank_holidays_and_cross_rates() {
    for (ccy, expected_series) in [
        ("EUR", "DEXUSEU"),
        ("GBP", "DEXUSUK"),
        ("JPY", "DEXJPUS"),
        ("CAD", "DEXCAUS"),
        ("CHF", "DEXSZUS"),
        ("AUD", "DEXUSAL"),
    ] {
        let spec = fred_fx_series_for_currency(ccy).expect("supported currency");
        assert_eq!(spec.series_id, expected_series);
    }

    let fixtures = InMemoryFredFixtureFetcher::new()
        .with_series(
            "DEXUSEU",
            fred_series_json(&[
                ("2026-12-18", "1.0850"),
                ("2026-12-19", "."), // Bank holiday dot must be skipped cleanly
                ("2026-12-20", "1.1000"),
            ]),
        )
        .with_series(
            "DEXUSUK",
            fred_series_json(&[
                ("2026-12-18", "1.2500"),
                ("2026-12-19", "."),
                ("2026-12-20", "."), // Falls back to latest valid observation 2026-12-18
            ]),
        )
        .with_series("DEXJPUS", fred_series_json(&[("2026-12-20", "150.00")]))
        .with_series("DEXCAUS", fred_series_json(&[("2026-12-20", "1.4000")]))
        .with_series("DEXSZUS", fred_series_json(&[("2026-12-20", "0.9000")]))
        .with_series("DEXUSAL", fred_series_json(&[("2026-12-20", "0.6600")]));

    let fred = FredFxRateProvider::from_fixtures(fixtures);

    // Direct USD-per-foreign leg (DEXUSEU)
    let eur_usd = fred
        .rate("EUR", "USD", Some("2026-12-20"))
        .expect("EUR->USD");
    assert_eq!(eur_usd.rate, 1.10);
    assert_eq!(eur_usd.as_of, "2026-12-20");
    assert_eq!(eur_usd.source, "fred:DEXUSEU");

    // Direct foreign-per-USD leg (DEXJPUS: 150 JPY per 1 USD)
    let jpy_usd = fred
        .rate("JPY", "USD", Some("2026-12-20"))
        .expect("JPY->USD");
    assert!((jpy_usd.rate - (1.0 / 150.0)).abs() < 1e-12);
    let usd_jpy = fred
        .rate("USD", "JPY", Some("2026-12-20"))
        .expect("USD->JPY");
    assert!((usd_jpy.rate - 150.0).abs() < 1e-12);

    // Cross-rate EUR -> GBP uses conservative older observation date (min(2026-12-20, 2026-12-18) = 2026-12-18).
    let eur_gbp = fred
        .rate("EUR", "GBP", Some("2026-12-20"))
        .expect("EUR->GBP");
    assert!((eur_gbp.rate - (1.10 / 1.25)).abs() < 1e-12);
    assert_eq!(eur_gbp.as_of, "2026-12-18");
    assert_eq!(eur_gbp.source, "fred:DEXUSEU/DEXUSUK");

    // End-to-end JSON ingestion using FRED fixtures.
    let opts = fixed_options();
    let json = r#"{
      "as_of": "2026-12-20",
      "currency": "USD",
      "holdings": [
        {"symbol": "VTI", "asset_class": "broad_market_etf", "quantity": 10.5, "market_value": 2000.0, "currency": "USD"},
        {"symbol": "SAP", "asset_class": "single_name_equity", "quantity": 4.25, "market_value": 1000.0, "currency": "EUR"},
        {"symbol": "AZN", "asset_class": "single_name_equity", "quantity": 5.5, "market_value": 1000.0, "currency": "GBP"},
        {"symbol": "SONY", "asset_class": "single_name_equity", "quantity": 12.125, "market_value": 150000.0, "currency": "JPY"}
      ]
    }"#;
    let book = parse_portfolio_json_with_fx(json, &opts, &fred).expect("FRED FX ingest");
    // 2000 + 1100 + 1250 + 1000 = 5350 USD
    assert_eq!(book.valued_portfolio.total_value_cents, 535_000);
    let azn = book.valued_portfolio.holding("AZN").expect("AZN");
    assert_eq!(azn.fx_as_of.as_deref(), Some("2026-12-18"));
    assert_eq!(azn.fx_rate_applied, Some(1.25));
}

#[test]
fn unsupported_currencies_and_unavailable_fx_rates_fail_closed_never_substituting_one() {
    let opts = fixed_options();
    let synthetic_fx = StaticSyntheticFxProvider::default();

    // 1. Direct provider checks: invalid or unsupported currencies return 400, even on identity pair.
    for bad in ["XYZ", "ZZZ", "US", "EURO", "", "BRL"] {
        let err = synthetic_fx
            .rate(bad, "USD", None)
            .expect_err("unsupported currency must fail closed");
        assert!(matches!(err, FxError::UnsupportedCurrency { .. }));
        assert_eq!(err.http_status(), 400);

        let same_err = synthetic_fx
            .rate(bad, bad, None)
            .expect_err("unsupported identity pair must never return 1.0");
        assert!(matches!(same_err, FxError::UnsupportedCurrency { .. }));
        assert_eq!(same_err.http_status(), 400);
    }

    // 2. Ingestion with unknown currency code XYZ fails closed (HTTP 400).
    let xyz_json = r#"{
      "as_of": "2026-12-20",
      "currency": "USD",
      "holdings": [
        {"symbol": "AAPL", "asset_class": "single_name_equity", "quantity": 10, "market_value": 1000.0, "currency": "USD"},
        {"symbol": "MYST", "asset_class": "single_name_equity", "quantity": 5, "market_value": 500.0, "currency": "XYZ"}
      ]
    }"#;
    let xyz_err = parse_portfolio_json_with_fx(xyz_json, &opts, &synthetic_fx)
        .expect_err("XYZ currency must fail closed");
    assert_eq!(xyz_err.http_status(), 400);
    assert!(
        xyz_err
            .issues()
            .iter()
            .any(|i| i.code == "invalid_currency")
    );

    // 3. Ingestion with valid ISO currency unsupported by FX table (BRL mixed with USD) fails closed (HTTP 400).
    let brl_csv = "\
symbol,asset_class,quantity,market_value,currency,as_of
AAPL,single_name_equity,10,1000.00,USD,2026-12-20
VALE,single_name_equity,20,500.00,BRL,2026-12-20
";
    let brl_err = parse_portfolio_csv_with_fx(brl_csv, &opts, Some("USD"), &synthetic_fx)
        .expect_err("BRL mixed into USD without FX support must fail closed");
    assert_eq!(brl_err.http_status(), 400);
    assert!(
        brl_err
            .issues()
            .iter()
            .any(|i| i.code == "unsupported_currency")
    );

    // 4. Missing / unavailable FRED FX series fails closed with HTTP 503 (NEVER 1.0).
    let unavailable_fred = FredFxRateProvider::from_fixtures(
        InMemoryFredFixtureFetcher::new()
            .with_unavailable("DEXUSEU", "upstream FRED returned HTTP 503"),
    );
    let eur_err = unavailable_fred
        .rate("EUR", "USD", Some("2026-12-20"))
        .expect_err("unavailable FRED series must fail closed");
    assert!(matches!(eur_err, FxError::RateUnavailable { .. }));
    assert_eq!(eur_err.http_status(), 503);

    let missing_series_err = unavailable_fred
        .rate("GBP", "USD", Some("2026-12-20"))
        .expect_err("missing FRED series must fail closed");
    assert!(matches!(
        missing_series_err,
        FxError::RateUnavailable { .. }
    ));
    assert_eq!(missing_series_err.http_status(), 503);

    let mixed_eur_json = r#"{
      "as_of": "2026-12-20",
      "currency": "USD",
      "holdings": [
        {"symbol": "AAPL", "asset_class": "single_name_equity", "quantity": 10.5, "market_value": 1000.0, "currency": "USD"},
        {"symbol": "SAP", "asset_class": "single_name_equity", "quantity": 4.25, "market_value": 500.0, "currency": "EUR"}
      ]
    }"#;
    let ingest_503 = parse_portfolio_json_with_fx(mixed_eur_json, &opts, &unavailable_fred)
        .expect_err("missing live FX rate must fail closed");
    assert!(ingest_503.is_fx_rate_unavailable());
    assert_eq!(ingest_503.http_status(), 503);
    assert!(
        ingest_503
            .issues()
            .iter()
            .any(|i| i.code == "fx_rate_unavailable")
    );

    // 5. FRED series containing only "." bank-holiday rows or zero/negative rates fails closed (503).
    let dots_only_fred = FredFxRateProvider::from_fixtures(
        InMemoryFredFixtureFetcher::new()
            .with_series(
                "DEXUSEU",
                fred_series_json(&[("2026-12-19", "."), ("2026-12-20", ".")]),
            )
            .with_series("DEXUSUK", fred_series_json(&[("2026-12-20", "0.0")])),
    );
    assert_eq!(
        dots_only_fred
            .rate("EUR", "USD", Some("2026-12-20"))
            .expect_err("dot-only FRED series must fail closed")
            .http_status(),
        503
    );
    assert_eq!(
        dots_only_fred
            .rate("GBP", "USD", Some("2026-12-20"))
            .expect_err("zero FRED rate must fail closed")
            .http_status(),
        503
    );
}

#[test]
fn terminalq_finance_preserves_fractional_shares_and_formats_jpy_without_100x_distortion() {
    // 1. Fractional share valuation via terminalq-finance directly.
    let vti = HoldingInput::from_fractional_shares_and_price(
        "VTI",
        "Vanguard Total Stock ETF",
        AssetClass::BroadMarketEtf,
        12.3456,
        10_000, // $100.00
        Some(25),
    )
    .expect("fractional share holding");
    assert_eq!(vti.shares, Some(12.3456));
    assert_eq!(vti.market_value_cents, 123_456); // Exact $1,234.56

    let valued = value_portfolio("2026-12-20", "USD", &[vti, HoldingInput::cash(76_544)])
        .expect("value fractional portfolio");
    assert_eq!(valued.total_value_cents, 200_000);
    assert_eq!(valued.total_value_display, "$2,000.00");
    let vti_valued = valued.holding("VTI").expect("VTI");
    assert_eq!(vti_valued.shares, Some(12.3456));
    assert_eq!(vti_valued.market_value_display, "$1,234.56");

    // 2. Single-currency JPY portfolio displays ¥ with zero decimals and zero 100x distortion (TQ-132).
    let opts = fixed_options();
    let jpy_csv = "\
symbol,name,asset_class,quantity,last_price,market_value,currency,as_of
SONY,Sony Group,single_name_equity,10.5,15000,157500,JPY,2026-12-20
CASH,JPY Cash,cash,,,42500,JPY,2026-12-20
";
    let jpy_book = parse_portfolio_csv(jpy_csv, &opts).expect("valid JPY portfolio");
    assert_eq!(jpy_book.currency, "JPY");
    assert_eq!(jpy_book.valued_portfolio.total_value_cents, 200_000);
    assert_eq!(jpy_book.valued_portfolio.total_value, 200_000.0);
    assert_eq!(jpy_book.valued_portfolio.total_value_display, "¥200,000");

    let sony = jpy_book.valued_portfolio.holding("SONY").expect("SONY");
    assert_eq!(sony.shares, Some(10.5));
    assert_eq!(sony.market_value, 157_500.0);
    assert_eq!(sony.market_value_display, "¥157,500");
    assert_eq!(sony.last_display, "15,000");

    // Verify cap-trim and drift-transfer approximations for zero-decimal JPY have zero 100x
    // distortion and use the ¥ symbol (F3):
    // SONY is 78.8% vs 15% cap => +63.8 pts of ¥200,000 = ¥127,600.
    let jpy_breach = jpy_book
        .cap_evaluation
        .primary_breach
        .as_ref()
        .expect("SONY breaches 15% cap");
    assert_eq!(jpy_breach.approx_trim_dollars, 127_600);
    assert_eq!(jpy_breach.approx_trim_display, format!("≈{NBSP}¥127,600"));
    let jpy_drift = compute_portfolio_drift(
        &jpy_book.valued_portfolio,
        TargetMix::new(60, 20, 20).unwrap(),
    )
    .expect("JPY drift");
    // 78.8% - 60.0% = +18.8 pts of ¥200,000 = ¥37,600.
    assert_eq!(jpy_drift.approx_transfer_dollars, 37_600);
    assert_eq!(jpy_drift.approx_transfer_display, format!("≈{NBSP}¥37,600"));

    assert_eq!(format_currency_minor_units(150_000, "JPY"), "¥150,000");
    assert_eq!(format_currency_minor_units(-500, "JPY"), "−¥500");
    assert_eq!(format_currency_minor_units(123_456, "EUR"), "€1,234.56");
    assert_eq!(format_currency_minor_units(123_456, "GBP"), "£1,234.56");
}

#[tokio::test]
async fn fred_fx_prefetch_over_loopback_http_normalizes_and_fails_closed_on_503() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("local addr");

    let eur_body = fred_series_json(&[("2025-06-13", "."), ("2025-06-14", "1.1200")]);
    let server = tokio::spawn(async move {
        // Serve requests: DEXUSEU (200 OK only when observation_end=2025-06-15 is forwarded)
        // and DEXUSUK (503 Service Unavailable).
        for _ in 0..4 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let response = if req.contains("series_id=DEXUSEU")
                && req.contains("observation_end=2025-06-15")
            {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    eur_body.len(),
                    eur_body
                )
            } else {
                let err_body = r#"{"error_code":503,"error_message":"Service Unavailable"}"#;
                format!(
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    err_body.len(),
                    err_body
                )
            };
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });

    let http = BoundedHttpClient::new(HttpClientConfig {
        connect_timeout: Duration::from_secs(2),
        total_deadline: Duration::from_secs(5),
        max_retries: 0,
        allow_loopback_http: true,
        ..HttpClientConfig::default()
    })
    .expect("build loopback http client");

    let base_url = format!("http://{addr}");

    // Malformed as_of must fail closed upfront with HTTP 400 (F5 / F6).
    let bad_as_of_err = FredFxRateProvider::prefetch_from_http(
        &http,
        &base_url,
        DEFAULT_FRED_FX_OBSERVATIONS_PATH,
        None,
        &["USD", "EUR"],
        Some("not-a-date"),
    )
    .await
    .expect_err("malformed as_of must fail closed before HTTP prefetch");
    assert!(matches!(bad_as_of_err, FxError::InvalidAsOf { .. }));
    assert_eq!(bad_as_of_err.http_status(), 400);

    // Historical as_of forwards observation_end=2025-06-15 and resolves cleanly (F5).
    let provider = FredFxRateProvider::prefetch_from_http(
        &http,
        &base_url,
        DEFAULT_FRED_FX_OBSERVATIONS_PATH,
        None,
        &["USD", "EUR", "GBP"],
        Some("2025-06-15"),
    )
    .await
    .expect("prefetch completes with per-series status");

    let eur = provider
        .rate("EUR", "USD", Some("2025-06-15"))
        .expect("EUR rate resolved via loopback FRED with historical observation_end");
    assert_eq!(eur.rate, 1.12);
    assert_eq!(eur.as_of, "2025-06-14");

    let gbp_err = provider
        .rate("GBP", "USD", Some("2025-06-15"))
        .expect_err("GBP 503 from FRED must fail closed");
    assert!(matches!(gbp_err, FxError::RateUnavailable { .. }));
    assert_eq!(gbp_err.http_status(), 503);

    server.abort();
}

#[test]
fn ingest_json_file_applies_and_validates_base_currency_and_avoids_double_rounding() {
    let opts = fixed_options();
    let fx = StaticSyntheticFxProvider::with_as_of(NaiveDate::from_ymd_opt(2026, 12, 20).unwrap());
    let tmp = FxTestDir::new();
    let json_path = tmp.path.join("mixed-book.json");
    fs::write(
        &json_path,
        r#"{
          "as_of": "2026-12-20",
          "currency": "USD",
          "holdings": [
            {"symbol": "AAPL", "asset_class": "single_name_equity", "quantity": 10.0, "market_value": 1080.0},
            {"symbol": "SAP", "asset_class": "single_name_equity", "quantity": 5.0, "market_value": 1000.0, "currency": "EUR"}
          ]
        }"#,
    )
    .expect("write json book");

    // F2: base_currency override applies to JSON files; holdings without explicit currency
    // inherit the JSON top-level currency ("USD") and convert into "EUR".
    let eur_book = ingest_portfolio_file_with_fx(&json_path, &opts, Some("EUR"), &fx)
        .expect("JSON base_currency override should normalize into EUR");
    assert_eq!(eur_book.currency, "EUR");
    assert_eq!(eur_book.valued_portfolio.total_value_cents, 200_000);
    assert_eq!(eur_book.valued_portfolio.total_value_display, "€2,000.00");
    let aapl = eur_book.valued_portfolio.holding("AAPL").expect("AAPL");
    assert_eq!(aapl.source_currency.as_deref(), Some("USD"));
    assert_eq!(aapl.source_market_value, Some(1_080.0));
    assert_eq!(aapl.market_value_cents, 100_000);
    let sap = eur_book.valued_portfolio.holding("SAP").expect("SAP");
    assert_eq!(sap.source_currency, None);
    assert_eq!(sap.market_value_cents, 100_000);

    // F2: invalid base_currency on JSON file fails closed with HTTP 400.
    let bad_base = ingest_portfolio_file_with_fx(&json_path, &opts, Some("INVALID"), &fx)
        .expect_err("invalid base_currency must fail closed for JSON");
    assert_eq!(bad_base.http_status(), 400);
    assert!(
        bad_base
            .issues()
            .iter()
            .any(|i| i.code == "invalid_currency")
    );

    // F8: cross-currency derived market value avoids double-rounding:
    // 1.004 shares * 1.00 EUR = 1.004 EUR; at 1.50 USD/EUR => 1.506 USD -> 151 cents ($1.51).
    // Pre-rounding 1.004 EUR to 1.00 EUR before FX multiplication would wrongly yield 150 cents.
    let mut custom_rates = BTreeMap::new();
    custom_rates.insert("EUR".to_string(), 1.50);
    let custom_fx = StaticSyntheticFxProvider::from_usd_rates(
        NaiveDate::from_ymd_opt(2026, 12, 20).unwrap(),
        custom_rates,
    )
    .expect("custom FX table");
    let single_round_json = r#"{
      "as_of": "2026-12-20",
      "currency": "USD",
      "holdings": [
        {"symbol": "FRAC", "asset_class": "single_name_equity", "quantity": 1.004, "last_price": 1.0, "currency": "EUR"}
      ]
    }"#;
    let book = parse_portfolio_json_with_fx(single_round_json, &opts, &custom_fx)
        .expect("single-round cross-currency book");
    let frac = book.valued_portfolio.holding("FRAC").expect("FRAC");
    assert_eq!(frac.market_value_cents, 151);
    assert!((frac.source_market_value.unwrap() - 1.004).abs() < 1e-12);
}

#[test]
fn fx_as_of_validation_identity_date_and_fx_provenance_tuple_completeness() {
    // F6: malformed as_of fails closed with InvalidAsOf (HTTP 400) on both providers.
    let synthetic = StaticSyntheticFxProvider::default();
    let fred = FredFxRateProvider::from_fixtures(InMemoryFredFixtureFetcher::new());
    for bad_date in ["", "   ", "not-a-date", "2026-02-30"] {
        let s_err = synthetic
            .rate("EUR", "USD", Some(bad_date))
            .expect_err("synthetic provider must reject malformed as_of");
        assert!(matches!(s_err, FxError::InvalidAsOf { .. }));
        assert_eq!(s_err.http_status(), 400);

        let f_err = fred
            .rate("USD", "USD", Some(bad_date))
            .expect_err("FRED provider must reject malformed as_of");
        assert!(matches!(f_err, FxError::InvalidAsOf { .. }));
        assert_eq!(f_err.http_status(), 400);
    }

    // F6: live FRED identity quote without as_of must not stamp DEFAULT_SYNTHETIC_FX_AS_OF.
    let identity = fred.rate("USD", "USD", None).expect("live identity quote");
    assert_eq!(identity.rate, 1.0);
    assert_ne!(
        identity.as_of, DEFAULT_SYNTHETIC_FX_AS_OF,
        "live FRED identity quote must not emit hardcoded synthetic date"
    );

    // F9: value_portfolio enforces all-or-none FX provenance tuple completeness and validity.
    let partial = HoldingInput {
        symbol: "SAP".to_string(),
        name: "SAP SE".to_string(),
        asset_class: AssetClass::SingleNameEquity,
        shares: Some(10.0),
        market_value_cents: 108_000,
        last_price_cents: None,
        change_bps: None,
        cost_basis_cents: None,
        sector: None,
        source_currency: Some("EUR".to_string()),
        source_market_value: Some(1_000.0),
        fx_rate_applied: None,
        fx_as_of: None,
    };
    assert!(matches!(
        value_portfolio("2026-12-20", "USD", &[partial]),
        Err(FinanceError::InvalidFxProvenance { .. })
    ));

    let bad_ccy = HoldingInput {
        symbol: "SAP".to_string(),
        name: "SAP SE".to_string(),
        asset_class: AssetClass::SingleNameEquity,
        shares: Some(10.0),
        market_value_cents: 108_000,
        last_price_cents: None,
        change_bps: None,
        cost_basis_cents: None,
        sector: None,
        source_currency: Some("eur".to_string()),
        source_market_value: Some(1_000.0),
        fx_rate_applied: Some(1.08),
        fx_as_of: Some("2026-12-20".to_string()),
    };
    assert!(matches!(
        value_portfolio("2026-12-20", "USD", &[bad_ccy]),
        Err(FinanceError::InvalidFxProvenance { .. })
    ));

    let bad_fx_date = HoldingInput {
        symbol: "SAP".to_string(),
        name: "SAP SE".to_string(),
        asset_class: AssetClass::SingleNameEquity,
        shares: Some(10.0),
        market_value_cents: 108_000,
        last_price_cents: None,
        change_bps: None,
        cost_basis_cents: None,
        sector: None,
        source_currency: Some("EUR".to_string()),
        source_market_value: Some(1_000.0),
        fx_rate_applied: Some(1.08),
        fx_as_of: Some("2026-02-30".to_string()),
    };
    assert!(matches!(
        value_portfolio("2026-12-20", "USD", &[bad_fx_date]),
        Err(FinanceError::InvalidFxProvenance { .. })
    ));
}

#[tokio::test]
async fn live_portfolio_store_replays_historical_v2_idempotency_and_conflicts_on_v3_share_change() {
    let tmp = FxTestDir::new();
    let live_db = tmp.path.join("legacy-v2-compat.sqlite3");
    let store = LivePortfolioStore::open(&live_db)
        .await
        .expect("open live store");
    let owner = store.owner_principal_id().clone();
    let opts = fixed_options();

    let book = parse_portfolio_json(
        r#"{"as_of":"2026-12-20","currency":"USD","holdings":[{"symbol":"VTI","asset_class":"broad_market_etf","quantity":10,"market_value":2500.0}]}"#,
        &opts,
    )
    .expect("valid single-currency book");

    // Seed a historical pre-T908 v2 record directly into AtomicMutationStore with v2 fingerprint.
    let v2_sha256 = book.recompute_content_sha256_v2();
    assert_ne!(v2_sha256, book.content_sha256);

    let mut legacy_book = book.clone();
    legacy_book.content_sha256 = v2_sha256.clone();
    let legacy_key = IdempotencyKey::parse("imp_legacy_v2_0001").unwrap();
    let legacy_fp_bytes = serde_json::to_vec(&serde_json::json!({
        "operation": LIVE_PORTFOLIO_OPERATION,
        "owner_principal_id": owner.as_str(),
        "room_id": store.room_id().as_str(),
        "source_format": PortfolioIngestFormat::Json,
        "book_sha256": v2_sha256,
        "vault_ref": serde_json::Value::Null,
    }))
    .unwrap();
    let legacy_record = PersistedPortfolioImport {
        kind: "live_portfolio_import".to_string(),
        import_id: "book_live_legacy0001".to_string(),
        room_revision: 0,
        owner_principal_id: owner.as_str().to_string(),
        source_format: PortfolioIngestFormat::Json,
        imported_at: "2026-12-20T12:00:00Z".to_string(),
        service_binding: PortfolioServiceBinding {
            binding_id: "svc_live_portfolio_legacy01".to_string(),
            owner_principal_id: owner.as_str().to_string(),
            access_mode: BindingAccessMode::ReadOnly,
            automatic_bot_access: false,
            automatic_room_access: false,
            vault_ref: None,
        },
        book: legacy_book,
    };
    let legacy_event = NewEvent::new(
        EventId::parse("evt_live_book_legacy01").unwrap(),
        "artifact.published",
        serde_json::json!({
            "artifact_id": "book_live_legacy0001",
            "artifact_kind": "book",
            "revision": 1u64,
            "version": 1u64,
            "status": "current",
        })
        .to_string(),
        "2026-12-20T12:00:00Z",
    )
    .unwrap();
    store
        .mutations()
        .create_resource(CreateResourceMutation {
            actor_principal_id: owner.clone(),
            operation: LIVE_PORTFOLIO_OPERATION.to_string(),
            idempotency_key: legacy_key.clone(),
            request_fingerprint: RequestFingerprint::from_bytes(&legacy_fp_bytes),
            room_id: store.room_id().clone(),
            resource_id: ResourceId::parse("book_live_legacy0001").unwrap(),
            expected_room_revision: None,
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: Some("/room_revision".to_string()),
            state_json: serde_json::to_string(&legacy_record).unwrap(),
            occurred_at: "2026-12-20T12:00:00Z".to_string(),
            events: vec![legacy_event],
        })
        .await
        .expect("seed legacy v2 record");

    // F7: Retrying the unchanged historical book with the same idempotency key replays cleanly.
    let replayed = store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner.clone(),
            idempotency_key: legacy_key.clone(),
            source_format: PortfolioIngestFormat::Json,
            book: book.clone(),
            imported_at: Utc.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap(),
            vault_ref: None,
        })
        .await
        .expect("unchanged historical v2 import must replay cleanly");
    assert!(replayed.replayed);
    assert_eq!(replayed.import_id, "book_live_legacy0001");

    // Modifying market_value under the legacy key still fails closed with ImportConflict (409).
    let changed_mv_book = parse_portfolio_json(
        r#"{"as_of":"2026-12-20","currency":"USD","holdings":[{"symbol":"VTI","asset_class":"broad_market_etf","quantity":10,"market_value":3000.0}]}"#,
        &opts,
    )
    .expect("changed market value book");
    let legacy_conflict = store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner.clone(),
            idempotency_key: legacy_key,
            source_format: PortfolioIngestFormat::Json,
            book: changed_mv_book,
            imported_at: Utc.with_ymd_and_hms(2026, 12, 25, 10, 5, 0).unwrap(),
            vault_ref: None,
        })
        .await
        .expect_err("changed historical book must conflict");
    assert!(matches!(
        legacy_conflict,
        LivePortfolioStoreError::ImportConflict { .. }
    ));

    // New v3 import: changing only fractional shares under the same key fails closed with ImportConflict.
    let v3_key = IdempotencyKey::parse("imp_v3_shares_0001").unwrap();
    let v3_first = store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner.clone(),
            idempotency_key: v3_key.clone(),
            source_format: PortfolioIngestFormat::Json,
            book,
            imported_at: Utc.with_ymd_and_hms(2026, 12, 25, 10, 10, 0).unwrap(),
            vault_ref: None,
        })
        .await
        .expect("v3 import");
    assert!(!v3_first.replayed);

    let v3_diff_shares = parse_portfolio_json(
        r#"{"as_of":"2026-12-20","currency":"USD","holdings":[{"symbol":"VTI","asset_class":"broad_market_etf","quantity":10.5,"market_value":2500.0}]}"#,
        &opts,
    )
    .expect("different fractional shares");
    let v3_conflict = store
        .import_book(ImportPortfolioRequest {
            owner_principal_id: owner.clone(),
            idempotency_key: v3_key,
            source_format: PortfolioIngestFormat::Json,
            book: v3_diff_shares,
            imported_at: Utc.with_ymd_and_hms(2026, 12, 25, 10, 11, 0).unwrap(),
            vault_ref: None,
        })
        .await
        .expect_err("v3 fractional share change under same key must conflict");
    assert!(matches!(
        v3_conflict,
        LivePortfolioStoreError::ImportConflict { .. }
    ));

    store.close().await;
}
