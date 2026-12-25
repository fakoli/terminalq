//! TDD verification suite for `terminalq-finance` (PRD `terminalq-06-night-wire:T602`).

use std::str::FromStr;

use terminalq_finance::{
    AssetClass, CapStatusKind, Coverage, EM_DASH, FinanceError, HoldingInput, Horizon,
    MandateConfig, NBSP, RiskBand, TargetMix, apply_cap_policy, compute_demo_megacap_cluster,
    compute_megacap_cluster, compute_portfolio_drift, evaluate_cap_policy, format_approx_usd_50,
    format_change_bps, format_price_cents, format_usd_cents, value_demo_book, value_portfolio,
};

#[test]
fn demo_book_valuation_totals_weights_and_null_quote_rendering() {
    let book = value_demo_book();

    assert_eq!(book.currency, "USD");
    assert_eq!(book.total_value_cents, 12_189_005);
    assert_eq!(book.total_value_display, "$121,890.05");
    assert!(
        book.is_weight_sum_within_tolerance(),
        "weight sum {} must be within 100.0 ± 0.1",
        book.weight_sum_pct
    );
    assert!((book.weight_sum_pct - 100.0).abs() <= 0.100001);
    assert_eq!(book.holdings.len(), 7);

    let expected_weights = [
        ("AAPL", 22.1, "22.1%", "224.18", "+0.84%", true),
        ("MSFT", 14.9, "14.9%", "412.55", "−0.42%", true),
        ("VTI", 42.4, "42.4%", "287.20", "+0.31%", false),
        ("NVDA", 8.0, "8.0%", "178.40", "+1.92%", true),
        ("VXUS", 5.8, "5.8%", "64.10", "−0.18%", false),
        ("BND", 5.1, "5.1%", "73.85", "+0.06%", false),
        ("CASH", 1.6, "1.6%", EM_DASH, EM_DASH, false),
    ];

    for (sym, weight, weight_disp, last_disp, chg_disp, eligible) in expected_weights {
        let h = book.holding(sym).expect("expected holding in demo book");
        assert_eq!(h.weight_pct, weight, "weight mismatch for {sym}");
        assert_eq!(h.weight_display, weight_disp, "weight display for {sym}");
        assert_eq!(h.last_display, last_disp, "last display for {sym}");
        assert_eq!(h.change_display, chg_disp, "change display for {sym}");
        assert_eq!(h.cap_eligible, eligible, "cap_eligible mismatch for {sym}");
    }

    let cash = book.holding("CASH").unwrap();
    assert_eq!(cash.last_price, None);
    assert_eq!(cash.change_pct, None);
    assert_eq!(cash.last_display, "—");
    assert_eq!(cash.change_display, "—");

    // Missing-quote equity fixture must also render em-dashes without inventing 0.00.
    let missing_quote_book = value_portfolio(
        "2026-12-22T21:00:00Z",
        "USD",
        &[
            HoldingInput::with_missing_quote(
                "AAPL",
                "Apple Inc.",
                AssetClass::SingleNameEquity,
                500_000,
            ),
            HoldingInput::cash(500_000),
        ],
    )
    .expect("missing-quote book should value cleanly");
    let aapl = missing_quote_book.holding("AAPL").unwrap();
    assert_eq!(aapl.last_price, None);
    assert_eq!(aapl.change_pct, None);
    assert_eq!(aapl.last_display, "—");
    assert_eq!(aapl.change_display, "—");
    assert_eq!(missing_quote_book.total_value_display, "$10,000.00");
}

#[test]
fn single_name_cap_eligibility_across_all_three_risk_bands() {
    // 1. Balanced (15% cap): only AAPL breaches; VTI (42.4%) is excluded.
    let mut balanced_book = value_demo_book();
    let balanced = apply_cap_policy(&mut balanced_book, RiskBand::Balanced).unwrap();
    assert_eq!(balanced.cap_pct, 15);
    assert_eq!(balanced.breaching_symbols, vec!["AAPL"]);
    assert!(balanced.secondary_breaches.is_empty());

    let primary_bal = balanced.primary_breach.as_ref().unwrap();
    assert_eq!(primary_bal.symbol, "AAPL");
    assert_eq!(primary_bal.over_tenths_pct, 71);
    assert_eq!(primary_bal.over_pts, 7.1);
    assert_eq!(primary_bal.over_pts_display, "+7.1 pts");
    assert_eq!(primary_bal.approx_trim_dollars, 8_650);
    assert_eq!(primary_bal.approx_trim_display, format!("≈{NBSP}$8,650"));
    assert_eq!(
        primary_bal.trim_move_summary,
        format!("−7.1 pts to 15% · ≈{NBSP}$8,650")
    );
    assert!(!primary_bal.within_tolerance);

    let status_bal = balanced.book_cap_status.as_ref().unwrap();
    assert_eq!(status_bal.status, CapStatusKind::Over);
    assert_eq!(status_bal.symbol, "AAPL");
    assert_eq!(
        status_bal.text,
        "AAPL 22.1% — 7.1 pts over the 15% single-name cap"
    );
    assert_eq!(balanced_book.holding("AAPL").unwrap().flags, vec!["cap"]);
    assert!(balanced_book.holding("MSFT").unwrap().flags.is_empty());
    assert!(balanced_book.holding("VTI").unwrap().flags.is_empty());

    // 2. Conservative (10% cap): AAPL primary breach (+12.1 pts -> ≈ $14,750),
    //    MSFT secondary breach (+4.9 pts), BOTH tagged with flags: ["cap"], VTI never flagged.
    let mut conservative_book = value_demo_book();
    let conservative = apply_cap_policy(&mut conservative_book, RiskBand::Conservative).unwrap();
    assert_eq!(conservative.cap_pct, 10);
    assert_eq!(conservative.breaching_symbols, vec!["AAPL", "MSFT"]);

    let primary_con = conservative.primary_breach.as_ref().unwrap();
    assert_eq!(primary_con.symbol, "AAPL");
    assert_eq!(primary_con.over_tenths_pct, 121);
    assert_eq!(primary_con.over_pts_display, "+12.1 pts");
    assert_eq!(primary_con.approx_trim_dollars, 14_750);
    assert_eq!(primary_con.approx_trim_display, format!("≈{NBSP}$14,750"));
    assert_eq!(
        primary_con.trim_move_summary,
        format!("−12.1 pts to 10% · ≈{NBSP}$14,750")
    );

    assert_eq!(conservative.secondary_breaches.len(), 1);
    let secondary_msft = &conservative.secondary_breaches[0];
    assert_eq!(secondary_msft.symbol, "MSFT");
    assert_eq!(secondary_msft.over_tenths_pct, 49);
    assert_eq!(secondary_msft.over_pts, 4.9);
    assert_eq!(secondary_msft.approx_trim_dollars, 5_950);
    assert_eq!(secondary_msft.approx_trim_display, format!("≈{NBSP}$5,950"));

    assert_eq!(
        conservative_book.holding("AAPL").unwrap().flags,
        vec!["cap"]
    );
    assert_eq!(
        conservative_book.holding("MSFT").unwrap().flags,
        vec!["cap"]
    );
    assert!(conservative_book.holding("NVDA").unwrap().flags.is_empty());
    assert!(conservative_book.holding("VTI").unwrap().flags.is_empty());
    assert!(conservative_book.holding("VXUS").unwrap().flags.is_empty());
    assert!(conservative_book.holding("BND").unwrap().flags.is_empty());
    assert!(conservative_book.holding("CASH").unwrap().flags.is_empty());

    // 3. Active (22% cap): AAPL at 22.1% (+0.1 pts) is over cap in BookArtifact.cap_status
    //    but within the <= 0.5 pt forced-trim tolerance band (PRD D008).
    let mut active_book = value_demo_book();
    let active = apply_cap_policy(&mut active_book, RiskBand::Active).unwrap();
    assert_eq!(active.cap_pct, 22);
    assert_eq!(active.breaching_symbols, vec!["AAPL"]);
    let primary_act = active.primary_breach.as_ref().unwrap();
    assert_eq!(primary_act.symbol, "AAPL");
    assert_eq!(primary_act.over_tenths_pct, 1);
    assert!(primary_act.within_tolerance);
    assert_eq!(primary_act.trim_move_summary, "no forced trim · cap 22%");

    let status_act = active.book_cap_status.as_ref().unwrap();
    assert_eq!(status_act.status, CapStatusKind::Over);
    assert!(status_act.within_tolerance);
    assert_eq!(
        status_act.text,
        "AAPL 22.1% — 0.1 pts over the 22% single-name cap"
    );
    assert_eq!(active_book.holding("AAPL").unwrap().flags, vec!["cap"]);
    assert!(active_book.holding("MSFT").unwrap().flags.is_empty());

    // 4. Re-applying a relaxed cap clears stale "cap" flags cleanly in place.
    let relaxed = apply_cap_policy(&mut conservative_book, RiskBand::Balanced).unwrap();
    assert_eq!(relaxed.breaching_symbols, vec!["AAPL"]);
    assert_eq!(
        conservative_book.holding("AAPL").unwrap().flags,
        vec!["cap"]
    );
    assert!(
        conservative_book.holding("MSFT").unwrap().flags.is_empty(),
        "stale cap flag on MSFT must be cleared when relaxing from Conservative to Balanced"
    );

    // 5. Inside-cap book clears all "cap" flags when relaxed from breaching to inside.
    let mut inside_book = value_portfolio(
        "2026-12-22T21:00:00Z",
        "USD",
        &[
            HoldingInput::from_shares_and_price(
                "AAPL",
                "Apple Inc.",
                AssetClass::SingleNameEquity,
                12,
                10_000,
                Some(50),
            )
            .unwrap(),
            HoldingInput::from_shares_and_price(
                "VTI",
                "Vanguard Total Stock Market ETF",
                AssetClass::BroadMarketEtf,
                88,
                10_000,
                Some(20),
            )
            .unwrap(),
        ],
    )
    .unwrap();
    apply_cap_policy(&mut inside_book, RiskBand::Conservative).unwrap();
    assert_eq!(inside_book.holding("AAPL").unwrap().flags, vec!["cap"]);

    let inside_eval = apply_cap_policy(&mut inside_book, RiskBand::Balanced).unwrap();
    assert!(inside_eval.primary_breach.is_none());
    assert!(inside_eval.breaching_symbols.is_empty());
    assert!(inside_book.holding("AAPL").unwrap().flags.is_empty());
    let inside_status = inside_eval.book_cap_status.as_ref().unwrap();
    assert_eq!(inside_status.status, CapStatusKind::Inside);
    assert_eq!(inside_status.status.mandate_cap_status(), "within_cap");
    assert_eq!(
        inside_status.text,
        "AAPL 12.0% — inside the 15% single-name cap"
    );
    assert_eq!(
        evaluate_cap_policy(&inside_book, RiskBand::Balanced).unwrap(),
        inside_eval
    );
}

#[test]
fn portfolio_drift_megacap_cluster_and_mandate_vocabulary() {
    let book = value_demo_book();
    let target = TargetMix::demo_default();
    assert_eq!(target.display(), "Target 84% eq · 15% FI · 1% cash");

    let drift = compute_portfolio_drift(&book, target).unwrap();
    assert_eq!(drift.equity_value_cents, 11_361_280);
    assert_eq!(drift.fixed_income_value_cents, 627_725);
    assert_eq!(drift.cash_value_cents, 200_000);
    assert_eq!(drift.equity_pct, 93.2);
    assert_eq!(drift.fixed_income_pct, 5.1);
    assert_eq!(drift.cash_pct, 1.6);
    assert_eq!(drift.equity_drift_tenths_pct, 92);
    assert_eq!(drift.equity_drift_pts, 9.2);
    assert_eq!(drift.equity_drift_display, "+9.2 pts");
    assert_eq!(drift.approx_transfer_dollars, 11_200);
    assert_eq!(drift.approx_transfer_display, format!("≈{NBSP}$11,200"));
    assert_eq!(drift.target_mix_display, "Target 84% eq · 15% FI · 1% cash");

    // Megacap cluster: AAPL 22.1% + MSFT 14.9% + NVDA 8.0% = 45.0% (PRD D003).
    let cluster = compute_demo_megacap_cluster(&book);
    assert_eq!(cluster.symbols, vec!["AAPL", "MSFT", "NVDA"]);
    assert_eq!(cluster.total_weight_tenths_pct, 450);
    assert_eq!(cluster.total_weight_pct, 45.0);
    assert_eq!(
        cluster.breakdown_display,
        "AAPL 22.1% + MSFT 14.9% + NVDA 8.0% = 45.0%"
    );

    // Duplicate symbols in megacap cluster input are deduplicated rather than double-counted.
    let dedup_cluster = compute_megacap_cluster(&book, &["AAPL", "AAPL", "MSFT", "NVDA", "MSFT"]);
    assert_eq!(dedup_cluster, cluster);

    // Server-owned mandate vocabulary and verbatim summaries.
    let balanced = MandateConfig::default();
    assert_eq!(balanced.summary(), "Balanced · 15% cap · 10Y · US+DM");
    assert_eq!(balanced.header_badge(), "Balanced · 15%");

    let conservative = MandateConfig::new(RiskBand::Conservative, Horizon::FiveYear, Coverage::Us);
    assert_eq!(conservative.summary(), "Conservative · 10% cap · 5Y · US");

    let active = MandateConfig::new(RiskBand::Active, Horizon::TwentyYear, Coverage::Global);
    assert_eq!(active.summary(), "Active · 22% cap · 15Y+ · GLOBAL");

    let options = MandateConfig::options();
    assert_eq!(options.risk_bands.len(), 3);
    assert_eq!(options.risk_bands[0].value, "conservative");
    assert_eq!(options.risk_bands[0].label, "Conservative");
    assert_eq!(options.risk_bands[0].cap_pct, 10);
    assert_eq!(options.risk_bands[1].value, "balanced");
    assert_eq!(options.risk_bands[1].label, "Balanced");
    assert_eq!(options.risk_bands[1].cap_pct, 15);
    assert_eq!(options.risk_bands[2].value, "active");
    assert_eq!(options.risk_bands[2].label, "Active");
    assert_eq!(options.risk_bands[2].cap_pct, 22);

    assert_eq!(
        options
            .horizons
            .iter()
            .map(|h| (h.value.as_str(), h.short.as_str()))
            .collect::<Vec<_>>(),
        vec![("5y", "5Y"), ("10y", "10Y"), ("20y", "15Y+")]
    );
    assert_eq!(
        options
            .coverages
            .iter()
            .map(|c| (c.value.as_str(), c.short.as_str()))
            .collect::<Vec<_>>(),
        vec![("us", "US"), ("usdm", "US+DM"), ("global", "GLOBAL")]
    );
}

#[test]
fn validation_and_formatting_edge_cases() {
    assert_eq!(format_usd_cents(12_189_005), "$121,890.05");
    assert_eq!(format_usd_cents(0), "$0.00");
    assert_eq!(format_usd_cents(-505), "−$5.05");
    assert_eq!(format_price_cents(Some(123_456)), "1,234.56");
    assert_eq!(format_price_cents(None), "—");
    assert_eq!(format_change_bps(Some(0)), "0.00%");
    assert_eq!(format_change_bps(Some(84)), "+0.84%");
    assert_eq!(format_change_bps(Some(-42)), "−0.42%");
    assert_eq!(format_change_bps(None), "—");

    assert_eq!(
        format_approx_usd_50(71, 12_189_005).unwrap(),
        format!("≈{NBSP}$8,650")
    );
    assert_eq!(
        format_approx_usd_50(121, 12_189_005).unwrap(),
        format!("≈{NBSP}$14,750")
    );
    assert_eq!(
        format_approx_usd_50(92, 12_189_005).unwrap(),
        format!("≈{NBSP}$11,200")
    );

    assert_eq!(
        value_portfolio("2026-12-22", "USD", &[]),
        Err(FinanceError::EmptyBook)
    );
    assert_eq!(
        TargetMix::new(80, 15, 1),
        Err(FinanceError::InvalidTargetMix {
            equity_pct: 80,
            fixed_income_pct: 15,
            cash_pct: 1,
        })
    );
    // Deserializing an invalid TargetMix or unknown field must fail closed.
    assert!(
        serde_json::from_str::<TargetMix>(
            r#"{"equity_pct":80,"fixed_income_pct":15,"cash_pct":1}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<TargetMix>(
            r#"{"equity_pct":84,"fixed_income_pct":15,"cash_pct":1,"extra":true}"#
        )
        .is_err()
    );
    assert_eq!(
        serde_json::from_str::<TargetMix>(
            r#"{"equity_pct":84,"fixed_income_pct":15,"cash_pct":1}"#
        )
        .unwrap(),
        TargetMix::demo_default()
    );
    // compute_portfolio_drift also re-validates TargetMix even if constructed via struct literal.
    let book = value_demo_book();
    let invalid_literal = TargetMix {
        equity_pct: 80,
        fixed_income_pct: 15,
        cash_pct: 1,
    };
    assert_eq!(
        compute_portfolio_drift(&book, invalid_literal),
        Err(FinanceError::InvalidTargetMix {
            equity_pct: 80,
            fixed_income_pct: 15,
            cash_pct: 1,
        })
    );
    // Duplicate holding symbols must fail closed in value_portfolio.
    assert_eq!(
        value_portfolio(
            "2026-12-22",
            "USD",
            &[
                HoldingInput::with_missing_quote(
                    "AAPL",
                    "Apple Inc. Lot 1",
                    AssetClass::SingleNameEquity,
                    120_000,
                ),
                HoldingInput::with_missing_quote(
                    "AAPL",
                    "Apple Inc. Lot 2",
                    AssetClass::SingleNameEquity,
                    120_000,
                ),
            ],
        ),
        Err(FinanceError::DuplicateSymbol {
            symbol: "AAPL".to_string(),
        })
    );
    assert!(RiskBand::from_str("balanced").is_ok());
    assert!(RiskBand::from_str("aggressive").is_err());
    assert!(Horizon::from_str("10y").is_ok());
    assert!(Horizon::from_str("30y").is_err());
    assert!(Coverage::from_str("usdm").is_ok());
    assert!(Coverage::from_str("emea").is_err());
}

#[test]
fn crate_dependency_purity_forbids_unsafe_and_runtime_io_deps() {
    let manifest = include_str!("../Cargo.toml");
    let lib_rs = include_str!("../src/lib.rs");
    assert!(lib_rs.contains("#![forbid(unsafe_code)]"));
    assert!(manifest.contains("[lints]\nworkspace = true"));
    for forbidden in ["axum", "tokio", "sqlx", "tower", "reqwest", "hyper"] {
        assert!(
            !manifest.contains(forbidden),
            "terminalq-finance Cargo.toml must not depend on {forbidden}"
        );
    }
}
