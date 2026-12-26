//! TDD verification for multi-source conflict ledger aggregation and live
//! provider health evaluation (PRD R009 / D007 / D009).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use chrono::{DateTime, Utc};
use terminalq_finance::{
    EvidenceSourceKind, ProvenanceStatus, RiskBand, TOP_LEDGER_VISIBLE_ROWS, apply_cap_policy,
    demo_holdings, value_portfolio,
};
use terminalq_live::adapters::{
    ConsensusEstimate, EvidenceCacheStatus, EvidenceEnvelope, EvidenceFreshnessStatus,
    FredObservation, FredSeriesPayload, LiveProviderEndpointKind, LiveProviderKind,
    LiveProviderStatus, MarketQuote, MarketQuoteComparison, OhlcvBar, OhlcvSeries,
    SecFilingMetadata, SecFilingsPayload, SecFormType,
};
use terminalq_live::conflict_ledger::{
    ConflictKind, ConflictLedgerConfig, ConflictLedgerError, LedgerArtifactStatus,
    LiveLedgerArtifact, LiveObservationBatch, aggregate_conflict_ledger,
};
use terminalq_live::provider_health::{
    LiveOperatingMode, LiveOverallStatus, LiveProvidersStatus, ProviderHealthError,
    ProviderHealthInput, ProviderHealthSummary, ProviderObservationSignal,
    build_live_providers_status, evaluate_live_providers, evaluate_provider_health,
};

fn utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .expect("valid RFC3339 timestamp")
        .with_timezone(&Utc)
}

#[allow(clippy::too_many_arguments)]
fn quote_envelope(
    evidence_id: &str,
    provider_id: &str,
    symbol: &str,
    currency: &str,
    price: f64,
    obs_time: DateTime<Utc>,
    retrieved_at: DateTime<Utc>,
    freshness: EvidenceFreshnessStatus,
) -> EvidenceEnvelope<MarketQuote> {
    EvidenceEnvelope {
        evidence_id: evidence_id.to_string(),
        provider_id: provider_id.to_string(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: format!("Quotes ({provider_id})"),
        source_kind: EvidenceSourceKind::MarketData,
        locator: format!("https://quotes.example.test/{provider_id}/v1/quote"),
        query: format!("symbol={symbol}"),
        observation_time: Some(obs_time),
        retrieved_at,
        freshness_status: freshness,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(
            u64::try_from(
                retrieved_at
                    .signed_duration_since(obs_time)
                    .num_seconds()
                    .max(0),
            )
            .unwrap_or(0),
        ),
        diagnostic_code: (freshness == EvidenceFreshnessStatus::Stale)
            .then(|| "quote_stale".to_string()),
        diagnostic_summary: (freshness == EvidenceFreshnessStatus::Stale)
            .then(|| "Quote exceeds freshness window.".to_string()),
        payload: Some(MarketQuote {
            symbol: symbol.to_string(),
            currency: currency.to_string(),
            price,
            previous_close: Some(price - 1.0),
            day_open: Some(price - 0.5),
            day_high: Some(price + 1.0),
            day_low: Some(price - 1.5),
            volume: Some(1_000_000),
            exchange: Some("NASDAQ".to_string()),
            market_state: Some("REGULAR".to_string()),
            observation_time: obs_time,
        }),
    }
}

fn unavailable_quote_envelope(
    evidence_id: &str,
    provider_id: &str,
    symbol: &str,
    retrieved_at: DateTime<Utc>,
) -> EvidenceEnvelope<MarketQuote> {
    EvidenceEnvelope {
        evidence_id: evidence_id.to_string(),
        provider_id: provider_id.to_string(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: format!("Quotes ({provider_id})"),
        source_kind: EvidenceSourceKind::MarketData,
        locator: format!("https://quotes.example.test/{provider_id}/v1/quote"),
        query: format!("symbol={symbol}"),
        observation_time: None,
        retrieved_at,
        freshness_status: EvidenceFreshnessStatus::Unavailable,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: None,
        diagnostic_code: Some("upstream_503".to_string()),
        diagnostic_summary: Some("Upstream quote endpoint returned HTTP 503.".to_string()),
        payload: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn consensus_envelope(
    evidence_id: &str,
    provider_id: &str,
    symbol: &str,
    period: &str,
    currency: &str,
    eps: f64,
    estimate_as_of: DateTime<Utc>,
    retrieved_at: DateTime<Utc>,
    freshness: EvidenceFreshnessStatus,
) -> EvidenceEnvelope<ConsensusEstimate> {
    EvidenceEnvelope {
        evidence_id: evidence_id.to_string(),
        provider_id: provider_id.to_string(),
        provider_kind: LiveProviderKind::SecEdgar,
        source_name: format!("Consensus ({provider_id})"),
        source_kind: EvidenceSourceKind::MarketData,
        locator: format!("https://consensus.example.test/{provider_id}/v1/consensus"),
        query: format!("fiscal_period={period}&symbol={symbol}"),
        observation_time: Some(estimate_as_of),
        retrieved_at,
        freshness_status: freshness,
        cache_status: if freshness == EvidenceFreshnessStatus::Stale {
            EvidenceCacheStatus::StaleCache
        } else {
            EvidenceCacheStatus::LiveFetch
        },
        staleness_seconds: Some(
            u64::try_from(
                retrieved_at
                    .signed_duration_since(estimate_as_of)
                    .num_seconds()
                    .max(0),
            )
            .unwrap_or(0),
        ),
        diagnostic_code: (freshness == EvidenceFreshnessStatus::Stale)
            .then(|| "consensus_stale".to_string()),
        diagnostic_summary: (freshness == EvidenceFreshnessStatus::Stale)
            .then(|| "Consensus estimate exceeds 30-day freshness window.".to_string()),
        payload: Some(ConsensusEstimate {
            symbol: symbol.to_string(),
            fiscal_period: period.to_string(),
            currency: currency.to_string(),
            eps_estimate: eps,
            revenue_estimate: Some(95_000_000_000.0),
            analyst_count: Some(32),
            estimate_as_of,
        }),
    }
}

fn fred_envelope(
    evidence_id: &str,
    provider_id: &str,
    series_id: &str,
    latest_value: f64,
    obs_time: DateTime<Utc>,
    retrieved_at: DateTime<Utc>,
    freshness: EvidenceFreshnessStatus,
) -> EvidenceEnvelope<FredSeriesPayload> {
    EvidenceEnvelope {
        evidence_id: evidence_id.to_string(),
        provider_id: provider_id.to_string(),
        provider_kind: LiveProviderKind::MacroFred,
        source_name: "FRED Macro".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://macro.example.test/fred/series/observations".to_string(),
        query: format!("series_id={series_id}"),
        observation_time: Some(obs_time),
        retrieved_at,
        freshness_status: freshness,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(
            u64::try_from(
                retrieved_at
                    .signed_duration_since(obs_time)
                    .num_seconds()
                    .max(0),
            )
            .unwrap_or(0),
        ),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(FredSeriesPayload {
            series_id: series_id.to_string(),
            units: Some("Percent".to_string()),
            frequency: Some("Daily".to_string()),
            observation_time: obs_time,
            latest_value,
            observations: vec![FredObservation {
                date: obs_time.date_naive(),
                value: latest_value,
                realtime_start: None,
                realtime_end: None,
            }],
            omitted_missing_observations: 0,
        }),
    }
}

#[test]
fn conflict_ledger_flags_eps_spread_and_quote_discrepancy_in_top_3_with_exact_counts_and_evidence_ids()
 {
    let now = utc("2026-12-20T22:05:00Z");
    let fresh_obs = utc("2026-12-20T22:03:00Z");
    let stale_consensus_obs = utc("2026-11-10T16:00:00Z"); // 40 days old (> 30 days)

    let mut batch = LiveObservationBatch::new();

    // 1. Exact $0.01 EPS spread (2.15 - 2.14 in IEEE 754 is 0.009999999999999787; must still flag!)
    batch.consensus_estimates.push(consensus_envelope(
        "ev_sec_eps_aapl_1",
        "sec_edgar",
        "AAPL",
        "2026Q4",
        "USD",
        2.15,
        fresh_obs,
        now,
        EvidenceFreshnessStatus::Fresh,
    ));
    batch.consensus_estimates.push(consensus_envelope(
        "ev_alt_eps_aapl_2",
        "consensus_alt",
        "AAPL",
        "2026Q4",
        "USD",
        2.14,
        fresh_obs,
        now,
        EvidenceFreshnessStatus::Fresh,
    ));

    // 2. Quote discrepancy exceeding 50 bps tolerance (MSFT 420.00 vs 425.00 = ~118 bps -> flag)
    batch.push_quote_comparison(MarketQuoteComparison {
        primary: quote_envelope(
            "ev_q_msft_primary",
            "market_quotes",
            "MSFT",
            "USD",
            420.00,
            fresh_obs,
            now,
            EvidenceFreshnessStatus::Fresh,
        ),
        secondary: Some(quote_envelope(
            "ev_q_msft_secondary",
            "market_quotes_secondary",
            "MSFT",
            "USD",
            425.00,
            fresh_obs,
            now,
            EvidenceFreshnessStatus::Fresh,
        )),
    });

    // 3. Stale single-source consensus (>30d -> warn)
    batch.consensus_estimates.push(consensus_envelope(
        "ev_sec_eps_nvda_stale",
        "sec_edgar",
        "NVDA",
        "2026Q4",
        "USD",
        0.85,
        stale_consensus_obs,
        now,
        EvidenceFreshnessStatus::Stale,
    ));

    // 4. Single-source fresh quote (-> warn)
    batch.quotes.push(quote_envelope(
        "ev_q_nvda_single",
        "market_quotes",
        "NVDA",
        "USD",
        140.00,
        fresh_obs,
        now,
        EvidenceFreshnessStatus::Fresh,
    ));

    // 5. Corroborated fresh quote within tolerance (AAPL 230.00 vs 230.20 = ~8.7 bps -> ok)
    batch.push_quote_comparison(MarketQuoteComparison {
        primary: quote_envelope(
            "ev_q_aapl_primary",
            "market_quotes",
            "AAPL",
            "USD",
            230.00,
            fresh_obs,
            now,
            EvidenceFreshnessStatus::Fresh,
        ),
        secondary: Some(quote_envelope(
            "ev_q_aapl_secondary",
            "market_quotes_secondary",
            "AAPL",
            "USD",
            230.20,
            fresh_obs,
            now,
            EvidenceFreshnessStatus::Fresh,
        )),
    });

    // 6. Fresh FRED macro series (-> ok)
    batch.macro_series.push(fred_envelope(
        "ev_fred_dgs10",
        "fred_macro",
        "DGS10",
        4.25,
        fresh_obs,
        now,
        EvidenceFreshnessStatus::Fresh,
    ));

    let report = aggregate_conflict_ledger(&batch, &ConflictLedgerConfig::default(), now)
        .expect("aggregation succeeds");

    assert!(report.ledger.invariants_hold());
    assert!(
        report.ledger.entries.is_empty(),
        "baseline entries must remain []"
    );
    assert_eq!(report.ledger.conflict_count, 2);
    assert_eq!(report.conflicts.len(), 2);

    // Every flagged row must be within the first 3 rows (indices 0 and 1 here).
    let flag_positions: Vec<usize> = report
        .ledger
        .provenance_entries
        .iter()
        .enumerate()
        .filter_map(|(idx, row)| (row.status == ProvenanceStatus::Flag).then_some(idx))
        .collect();
    assert_eq!(flag_positions, vec![0, 1]);
    assert!(flag_positions.iter().all(|&i| i < TOP_LEDGER_VISIBLE_ROWS));

    // Ordering must strictly be Flag -> Warn -> Ok.
    let statuses: Vec<ProvenanceStatus> = report
        .ledger
        .provenance_entries
        .iter()
        .map(|r| r.status)
        .collect();
    assert_eq!(
        statuses,
        vec![
            ProvenanceStatus::Flag,
            ProvenanceStatus::Flag,
            ProvenanceStatus::Warn,
            ProvenanceStatus::Warn,
            ProvenanceStatus::Ok,
            ProvenanceStatus::Ok,
        ]
    );

    // Per-provider conflict counts track every conflicting provider accurately.
    assert_eq!(report.provider_conflict_counts.get("sec_edgar"), Some(&1));
    assert_eq!(
        report.provider_conflict_counts.get("consensus_alt"),
        Some(&1)
    );
    assert_eq!(
        report.provider_conflict_counts.get("market_quotes"),
        Some(&1)
    );
    assert_eq!(
        report
            .provider_conflict_counts
            .get("market_quotes_secondary"),
        Some(&1)
    );

    // Every input evidence_id must be preserved in provenance_entries.
    let preserved: BTreeSet<&str> = report
        .ledger
        .provenance_entries
        .iter()
        .flat_map(|row| row.evidence_ids.iter().map(String::as_str))
        .collect();
    let expected: BTreeSet<&str> = [
        "ev_sec_eps_aapl_1",
        "ev_alt_eps_aapl_2",
        "ev_q_msft_primary",
        "ev_q_msft_secondary",
        "ev_sec_eps_nvda_stale",
        "ev_q_nvda_single",
        "ev_q_aapl_primary",
        "ev_q_aapl_secondary",
        "ev_fred_dgs10",
    ]
    .into_iter()
    .collect();
    assert_eq!(preserved, expected);

    // Materialize `/api/v1` LedgerArtifact and verify exact wire JSON shape.
    let artifact = report
        .to_ledger_artifact(
            "art_ledger_live_001",
            "room_night_wire",
            3,
            now,
            LedgerArtifactStatus::Current,
        )
        .expect("artifact builds cleanly");
    assert!(artifact.invariants_hold());

    let wire_json = serde_json::to_value(&artifact).expect("serializes to JSON");
    assert_eq!(wire_json["kind"], "ledger");
    assert_eq!(wire_json["status"], "current");
    assert_eq!(wire_json["entries"], serde_json::json!([]));
    assert_eq!(wire_json["conflict_count"], 2);
    assert_eq!(wire_json["created_at"], "2026-12-20T22:05:00Z");

    // Roundtrip enforces closed schema (`deny_unknown_fields`).
    let roundtrip: LiveLedgerArtifact =
        serde_json::from_value(wire_json.clone()).expect("deserializes cleanly");
    assert_eq!(roundtrip, artifact);

    let mut extra_field = wire_json;
    extra_field["unexpected"] = serde_json::json!(true);
    assert!(serde_json::from_value::<LiveLedgerArtifact>(extra_field).is_err());
}

#[test]
fn conflict_ledger_compacts_more_than_three_conflicts_into_top_3_without_losing_evidence_ids() {
    let now = utc("2026-12-20T22:05:00Z");
    let obs = utc("2026-12-20T22:04:00Z");
    let mut batch = LiveObservationBatch::new();

    // Create 5 distinct quote conflicts across 5 symbols.
    for (idx, sym) in ["AAPL", "AMZN", "GOOGL", "META", "MSFT"].iter().enumerate() {
        let base = 100.0 + (idx as f64) * 10.0;
        batch.quotes.push(quote_envelope(
            &format!("ev_p1_{idx}"),
            "market_quotes",
            sym,
            "USD",
            base,
            obs,
            now,
            EvidenceFreshnessStatus::Fresh,
        ));
        batch.quotes.push(quote_envelope(
            &format!("ev_p2_{idx}"),
            "market_quotes_secondary",
            sym,
            "USD",
            base * 1.05, // 5% spread >> 50 bps
            obs,
            now,
            EvidenceFreshnessStatus::Fresh,
        ));
    }

    let report = aggregate_conflict_ledger(&batch, &ConflictLedgerConfig::default(), now)
        .expect("compaction keeps invariants intact");

    assert!(report.ledger.invariants_hold());
    assert_eq!(report.conflicts.len(), 5);
    assert_eq!(report.ledger.conflict_count, 5);
    assert_eq!(
        report
            .ledger
            .provenance_entries
            .iter()
            .filter(|row| row.status == ProvenanceStatus::Flag)
            .count(),
        TOP_LEDGER_VISIBLE_ROWS
    );

    // First 3 rows are all Flag, and no Flag appears at index >= 3.
    for (idx, row) in report.ledger.provenance_entries.iter().enumerate() {
        if idx < TOP_LEDGER_VISIBLE_ROWS {
            assert_eq!(row.status, ProvenanceStatus::Flag);
        } else {
            assert_ne!(row.status, ProvenanceStatus::Flag);
        }
    }

    // All 10 evidence_ids are preserved across the 3 compacted flag rows.
    let preserved: BTreeSet<&str> = report
        .ledger
        .provenance_entries
        .iter()
        .flat_map(|row| row.evidence_ids.iter().map(String::as_str))
        .collect();
    assert_eq!(preserved.len(), 10);
    for idx in 0..5 {
        assert!(preserved.contains(format!("ev_p1_{idx}").as_str()));
        assert!(preserved.contains(format!("ev_p2_{idx}").as_str()));
    }
}

#[test]
fn conflict_ledger_detects_currency_mismatch_cap_breaches_unavailable_and_sec_ohlcv_states() {
    let now = utc("2026-12-20T22:05:00Z");
    let obs = utc("2026-12-20T22:00:00Z");
    let mut batch = LiveObservationBatch::new();

    // Currency mismatch across providers for same symbol -> Flag.
    batch.quotes.push(quote_envelope(
        "ev_ccy_usd",
        "market_quotes",
        "ASML",
        "USD",
        720.0,
        obs,
        now,
        EvidenceFreshnessStatus::Fresh,
    ));
    batch.quotes.push(quote_envelope(
        "ev_ccy_eur",
        "market_quotes_secondary",
        "ASML",
        "EUR",
        720.0,
        obs,
        now,
        EvidenceFreshnessStatus::Fresh,
    ));

    // Unavailable quote -> Warn.
    batch.quotes.push(unavailable_quote_envelope(
        "ev_q_unavail_tsla",
        "market_quotes",
        "TSLA",
        now,
    ));

    // Fresh SEC filings + stale OHLCV.
    batch.sec_filings.push(EvidenceEnvelope {
        evidence_id: "ev_sec_filings_aapl".to_string(),
        provider_id: "sec_edgar".to_string(),
        provider_kind: LiveProviderKind::SecEdgar,
        source_name: "SEC EDGAR".to_string(),
        source_kind: EvidenceSourceKind::Filing,
        locator: "https://data.sec.gov/v1/sec/filings".to_string(),
        query: "symbol=AAPL".to_string(),
        observation_time: Some(obs),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::CacheHit,
        staleness_seconds: Some(300),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(SecFilingsPayload {
            symbol: "AAPL".to_string(),
            cik: "0000320193".to_string(),
            observation_time: obs,
            filings: vec![SecFilingMetadata {
                accession_number: "0000320193-26-000106".to_string(),
                form_type: SecFormType::Form10K,
                filing_date: obs.date_naive(),
                report_date: Some(obs.date_naive()),
                document_locator: Some(
                    "https://www.sec.gov/Archives/edgar/data/320193/aapl-10k.htm".to_string(),
                ),
                sections: vec![],
            }],
        }),
    });

    batch.ohlcv.push(EvidenceEnvelope {
        evidence_id: "ev_ohlcv_aapl_stale".to_string(),
        provider_id: "market_quotes".to_string(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: "Market OHLCV".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://quotes.example.test/v1/ohlcv".to_string(),
        query: "range=1y&symbol=AAPL".to_string(),
        observation_time: Some(utc("2026-12-10T21:00:00Z")),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Stale,
        cache_status: EvidenceCacheStatus::StaleCache,
        staleness_seconds: Some(864_000),
        diagnostic_code: Some("ohlcv_stale".to_string()),
        diagnostic_summary: Some("OHLCV series exceeded freshness window.".to_string()),
        payload: Some(OhlcvSeries {
            symbol: "AAPL".to_string(),
            currency: "USD".to_string(),
            interval: "1d".to_string(),
            range: "1y".to_string(),
            split_adjusted: true,
            observation_time: utc("2026-12-10T21:00:00Z"),
            bars: vec![OhlcvBar {
                date: utc("2026-12-10T21:00:00Z").date_naive(),
                open: 225.0,
                high: 228.0,
                low: 224.0,
                close: 227.0,
                adjusted_close: 227.0,
                volume: 500_000,
            }],
        }),
    });

    // Attach Conservative cap evaluation (emits MSFT secondary breach flag).
    let mut portfolio = value_portfolio("2026-12-20T22:00:00Z", "USD", &demo_holdings())
        .expect("demo portfolio values");
    let cap_eval = apply_cap_policy(&mut portfolio, RiskBand::Conservative).expect("cap eval");
    batch.cap_evaluation = Some(cap_eval);

    let report = aggregate_conflict_ledger(&batch, &ConflictLedgerConfig::default(), now)
        .expect("aggregates cleanly");

    assert!(report.ledger.invariants_hold());
    assert_eq!(report.conflicts.len(), 1);
    assert_eq!(report.conflicts[0].kind, ConflictKind::CurrencyMismatch);
    // 1 currency mismatch + 1 secondary cap breach (MSFT) = 2 flags in top 3.
    assert_eq!(report.ledger.conflict_count, 2);
    assert!(report.all_evidence_ids.contains(&"ev_ccy_usd".to_string()));
    assert!(report.all_evidence_ids.contains(&"ev_ccy_eur".to_string()));
    assert!(
        report
            .all_evidence_ids
            .contains(&"ev_q_unavail_tsla".to_string())
    );
    assert!(
        report
            .all_evidence_ids
            .contains(&"ev_sec_filings_aapl".to_string())
    );
    assert!(
        report
            .all_evidence_ids
            .contains(&"ev_ohlcv_aapl_stale".to_string())
    );
}

#[test]
fn conflict_ledger_fails_closed_on_invalid_config_and_identifiers() {
    let now = utc("2026-12-20T22:05:00Z");
    let batch = LiveObservationBatch::new();

    let bad_eps = ConflictLedgerConfig {
        eps_conflict_threshold: 0.0,
        ..Default::default()
    };
    assert!(matches!(
        aggregate_conflict_ledger(&batch, &bad_eps, now),
        Err(ConflictLedgerError::InvalidConfig { .. })
    ));

    let bad_bps = ConflictLedgerConfig {
        quote_tolerance_bps: f64::NAN,
        ..Default::default()
    };
    assert!(matches!(
        aggregate_conflict_ledger(&batch, &bad_bps, now),
        Err(ConflictLedgerError::InvalidConfig { .. })
    ));

    let report = aggregate_conflict_ledger(&batch, &ConflictLedgerConfig::default(), now)
        .expect("empty batch succeeds");
    assert!(matches!(
        report.to_ledger_artifact(
            "INVALID-ID",
            "room_live",
            1,
            now,
            LedgerArtifactStatus::Current
        ),
        Err(ConflictLedgerError::InvalidIdentifier {
            field: "artifact_id"
        })
    ));
    assert!(matches!(
        report.to_ledger_artifact(
            "art_ledger_001",
            "room_live",
            0,
            now,
            LedgerArtifactStatus::Current
        ),
        Err(ConflictLedgerError::InvalidRevision)
    ));
}

#[test]
fn provider_health_matches_openapi_example_schema_and_all_states() {
    // 1. Prove 100% compatibility with the canonical OpenAPI example fixture.
    let example_json = include_str!("../../../contracts/examples/provider-status.json");
    let parsed: LiveProvidersStatus =
        serde_json::from_str(example_json).expect("contracts/examples/provider-status.json parses");
    assert!(parsed.invariants_hold());
    assert_eq!(parsed.mode, LiveOperatingMode::Live);
    assert!(!parsed.synthetic_fallback_allowed);
    assert!(parsed.paid_api_disabled);
    assert_eq!(parsed.overall_status, LiveOverallStatus::Degraded);
    assert_eq!(parsed.providers.len(), 5);

    // 2. Evaluate healthy, stale, unconfigured, and unreachable providers.
    let checked_at = utc("2026-12-20T22:05:00Z");
    let fresh_obs = utc("2026-12-20T22:04:00Z");
    let stale_obs = utc("2026-11-10T16:00:00Z");

    let mut local_book = ProviderHealthInput::configured(
        "local_portfolio",
        LiveProviderKind::LocalPortfolio,
        "Local Portfolio Store (Read-Only)",
        LiveProviderEndpointKind::LocalStore,
    );
    local_book.provider_binding_id = Some("bnd_portfolio_001".to_string());
    local_book.vault_ref = Some("vlt_live_portfolio_001".to_string());
    local_book.last_observation_at = Some(utc("2026-12-20T22:00:00Z"));
    local_book.last_success_at = Some(utc("2026-12-20T22:00:00Z"));
    local_book.freshness_window = Some(Duration::from_secs(24 * 60 * 60));

    let mut quotes = ProviderHealthInput::configured(
        "market_quotes",
        LiveProviderKind::MarketQuotes,
        "Market Quotes & 1Y OHLCV",
        LiveProviderEndpointKind::ExternalReadonly,
    );
    quotes.provider_binding_id = Some("bnd_market_001".to_string());
    quotes.vault_ref = Some("vlt_live_market_001".to_string());
    quotes
        .observations
        .push(ProviderObservationSignal::from_envelope(&quote_envelope(
            "ev_q_aapl",
            "market_quotes",
            "AAPL",
            "USD",
            230.0,
            fresh_obs,
            checked_at,
            EvidenceFreshnessStatus::Fresh,
        )));

    let mut sec = ProviderHealthInput::configured(
        "sec_edgar",
        LiveProviderKind::SecEdgar,
        "SEC EDGAR Filings & Consensus",
        LiveProviderEndpointKind::ExternalReadonly,
    );
    sec.observations
        .push(ProviderObservationSignal::from_envelope(
            &consensus_envelope(
                "ev_sec_stale",
                "sec_edgar",
                "AAPL",
                "2026Q4",
                "USD",
                2.15,
                stale_obs,
                checked_at,
                EvidenceFreshnessStatus::Stale,
            ),
        ));

    let fred_unconfigured = ProviderHealthInput::unconfigured(
        "fred_macro",
        LiveProviderKind::MacroFred,
        "FRED Macro Series (DGS10/DFF/DTWEXBGS)",
        LiveProviderEndpointKind::ExternalReadonly,
    );

    let mut anvil_unreachable = ProviderHealthInput::configured(
        "local_anvil",
        LiveProviderKind::LocalAnvil,
        "Local Anvil Router (127.0.0.1)",
        LiveProviderEndpointKind::LoopbackLocal,
    );
    anvil_unreachable.unreachable = true;
    anvil_unreachable.probe_error_code = Some("transport_connect_refused".to_string());
    anvil_unreachable.probe_error_summary =
        Some("Loopback health probe failed to connect to 127.0.0.1.".to_string());

    let mut conflict_counts = BTreeMap::new();
    conflict_counts.insert("sec_edgar".to_string(), 1);

    let status = build_live_providers_status(
        LiveOperatingMode::Live,
        true,
        1,
        &[
            local_book,
            quotes,
            sec,
            fred_unconfigured,
            anvil_unreachable,
        ],
        &conflict_counts,
        checked_at,
    )
    .expect("live provider status synthesizes cleanly");

    assert!(status.invariants_hold());
    assert_eq!(status.overall_status, LiveOverallStatus::Degraded);
    assert!(!status.synthetic_fallback_allowed);
    assert!(status.paid_api_disabled);
    assert_eq!(status.conflict_count, 1);

    let by_id: BTreeMap<&str, &ProviderHealthSummary> = status
        .providers
        .iter()
        .map(|p| (p.provider_id.as_str(), p))
        .collect();

    assert_eq!(by_id["local_portfolio"].status, LiveProviderStatus::Healthy);
    assert_eq!(
        by_id["local_portfolio"].freshness_status,
        EvidenceFreshnessStatus::Fresh
    );
    assert_eq!(by_id["market_quotes"].status, LiveProviderStatus::Healthy);
    assert_eq!(by_id["sec_edgar"].status, LiveProviderStatus::Stale);
    assert_eq!(
        by_id["sec_edgar"].freshness_status,
        EvidenceFreshnessStatus::Stale
    );
    assert_eq!(by_id["sec_edgar"].conflict_count, 1);
    assert_eq!(by_id["fred_macro"].status, LiveProviderStatus::Unconfigured);
    assert!(!by_id["fred_macro"].configured);
    assert!(by_id["fred_macro"].last_observation_at.is_none());
    assert!(by_id["fred_macro"].last_success_at.is_none());
    assert!(by_id["fred_macro"].staleness_seconds.is_none());
    assert_eq!(by_id["local_anvil"].status, LiveProviderStatus::Unavailable);
    assert_eq!(
        by_id["local_anvil"].freshness_status,
        EvidenceFreshnessStatus::Unavailable
    );
    assert!(!status.remediation.is_empty());
}

#[test]
fn provider_health_redacts_credentials_raw_bodies_paths_and_private_holdings() {
    let checked_at = utc("2026-12-20T22:05:00Z");

    // Attempt to inject credentials, raw JSON body, personal path, and private holding symbol.
    let cases = vec![
        (
            "api_key_leak",
            "Upstream rejected api_key=super_secret_token_1234567890",
        ),
        (
            "raw_json_body",
            "Upstream returned {\"error\":\"invalid_grant\",\"account\":\"acct_999\"}",
        ),
        (
            "personal_path",
            "Failed reading /home/operator/private/holdings.csv",
        ),
        (
            "private_holding",
            "Quote fetch failed while refreshing MY_PRIVATE_HOLDING_XYZ position",
        ),
        (
            "userinfo_url",
            "Request to https://alice:hunter2@quotes.example.test/v1 failed",
        ),
    ];

    for (idx, (code, raw_summary)) in cases.into_iter().enumerate() {
        let mut input = ProviderHealthInput::configured(
            format!("provider_{idx}"),
            LiveProviderKind::MarketQuotes,
            "Market Quotes Provider",
            LiveProviderEndpointKind::ExternalReadonly,
        );
        input.unreachable = true;
        input.probe_error_code = Some(code.to_string());
        input.probe_error_summary = Some(raw_summary.to_string());
        input.redacted_terms = vec!["MY_PRIVATE_HOLDING_XYZ".to_string()];

        let summary =
            evaluate_provider_health(&input, checked_at).expect("sanitizes rather than leaking");
        assert!(summary.invariants_hold());

        let serialized = serde_json::to_string(&summary).expect("serializes");
        assert!(!serialized.contains("super_secret_token"));
        assert!(!serialized.contains("invalid_grant"));
        assert!(!serialized.contains("acct_999"));
        assert!(!serialized.contains("/home/operator"));
        assert!(!serialized.contains("MY_PRIVATE_HOLDING_XYZ"));
        assert!(!serialized.contains("hunter2"));
    }

    // Fail closed on invalid vault_ref, duplicate provider_id, and secret-shaped display_name.
    let mut bad_vault = ProviderHealthInput::configured(
        "market_quotes",
        LiveProviderKind::MarketQuotes,
        "Market Quotes",
        LiveProviderEndpointKind::ExternalReadonly,
    );
    bad_vault.vault_ref = Some("sk-live-not-a-vault-ref".to_string());
    assert!(matches!(
        evaluate_provider_health(&bad_vault, checked_at),
        Err(ProviderHealthError::InvalidVaultRef { .. })
    ));

    let dup_a = ProviderHealthInput::unconfigured(
        "fred_macro",
        LiveProviderKind::MacroFred,
        "FRED Macro",
        LiveProviderEndpointKind::ExternalReadonly,
    );
    let dup_b = dup_a.clone();
    assert!(matches!(
        evaluate_live_providers(&[dup_a, dup_b], &BTreeMap::new(), checked_at),
        Err(ProviderHealthError::DuplicateProviderId { .. })
    ));

    let bad_display = ProviderHealthInput::unconfigured(
        "fred_macro",
        LiveProviderKind::MacroFred,
        "FRED Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig",
        LiveProviderEndpointKind::ExternalReadonly,
    );
    assert!(matches!(
        evaluate_provider_health(&bad_display, checked_at),
        Err(ProviderHealthError::InvalidDisplayName { .. })
    ));
}

#[test]
fn review_regressions_redaction_probe_outage_whitespace_id_multibyte_and_benign_names() {
    let checked_at = utc("2026-12-20T22:05:00Z");
    let fresh_obs = utc("2026-12-20T22:04:00Z");

    // F001: colon-delimited and spaced-delimiter credentials must never reach the wire.
    // F002: secondary URL userinfo after a clean primary URL must never reach the wire.
    let redaction_cases = vec![
        ("colon_space_pwd", "Upstream auth failed: password: short"),
        ("spaced_eq_pwd", "Upstream auth failed: password = short"),
        ("spaced_colon_tok", "Upstream rejected token : abc123"),
        ("colon_inline_tok", "Upstream rejected token:abc123"),
        ("colon_space_key", "Rejected api_key: tiny"),
        (
            "multi_url_userinfo",
            "Primary https://primary.example.test/v1 failed; fallback https://alice:hunter2@fallback.example.test/v1 timed out",
        ),
    ];
    for (idx, (code, raw_summary)) in redaction_cases.into_iter().enumerate() {
        let mut input = ProviderHealthInput::configured(
            format!("redact_{idx}"),
            LiveProviderKind::MarketQuotes,
            "Quotes Feed",
            LiveProviderEndpointKind::ExternalReadonly,
        );
        input.unreachable = true;
        input.probe_error_code = Some(code.to_string());
        input.probe_error_summary = Some(raw_summary.to_string());

        let summary =
            evaluate_provider_health(&input, checked_at).expect("sanitizes rather than leaking");
        assert!(summary.invariants_hold());
        let wire = serde_json::to_string(&summary).expect("serializes");
        assert!(!wire.contains("short"));
        assert!(!wire.contains("abc123"));
        assert!(!wire.contains("tiny"));
        assert!(!wire.contains("hunter2"));
    }

    // F003: fresh cached observation must NOT mask an active probe outage.
    let mut cached_outage = ProviderHealthInput::configured(
        "market_quotes",
        LiveProviderKind::MarketQuotes,
        "Market Quotes",
        LiveProviderEndpointKind::ExternalReadonly,
    );
    cached_outage.unreachable = true;
    cached_outage.probe_error_code = Some("transport_connect_refused".to_string());
    cached_outage.probe_error_summary =
        Some("Live quote endpoint unreachable during health probe.".to_string());
    let mut cached_quote = quote_envelope(
        "ev_q_cached",
        "market_quotes",
        "AAPL",
        "USD",
        230.0,
        fresh_obs,
        checked_at,
        EvidenceFreshnessStatus::Fresh,
    );
    cached_quote.cache_status = EvidenceCacheStatus::CacheHit;
    cached_outage
        .observations
        .push(ProviderObservationSignal::from_envelope(&cached_quote));
    let summary = evaluate_provider_health(&cached_outage, checked_at).expect("evaluates");
    assert!(summary.invariants_hold());
    assert_eq!(summary.status, LiveProviderStatus::Degraded);
    assert_eq!(
        summary.diagnostic_code.as_deref(),
        Some("transport_connect_refused")
    );
    assert!(summary.last_observation_at.is_some());

    // F006: whitespace in provider_id still receives its canonical conflict_count.
    let mut ws_input = ProviderHealthInput::configured(
        " sec_edgar ",
        LiveProviderKind::SecEdgar,
        "SEC EDGAR",
        LiveProviderEndpointKind::ExternalReadonly,
    );
    ws_input.last_observation_at = Some(fresh_obs);
    let mut counts = BTreeMap::new();
    counts.insert("sec_edgar".to_string(), 2);
    let summaries =
        evaluate_live_providers(&[ws_input], &counts, checked_at).expect("normalizes id");
    assert_eq!(summaries[0].provider_id, "sec_edgar");
    assert_eq!(summaries[0].conflict_count, 2);
    assert_eq!(summaries[0].status, LiveProviderStatus::Degraded);

    // F007: valid 61-character multibyte UTF-8 display_name (122 bytes, 61 chars) succeeds.
    let localized_name = "é".repeat(61);
    let localized_input = ProviderHealthInput::unconfigured(
        "fred_macro",
        LiveProviderKind::MacroFred,
        localized_name,
        LiveProviderEndpointKind::ExternalReadonly,
    );
    let localized_summary =
        evaluate_provider_health(&localized_input, checked_at).expect("accepts 61-char UTF-8");
    assert!(localized_summary.invariants_hold());

    // F011: ordinary financial provider name containing "sk-" inside "Risk-Free" succeeds.
    let benign = ProviderHealthInput::unconfigured(
        "treasury_feed",
        LiveProviderKind::MacroFred,
        "Risk-Free Treasury Feed",
        LiveProviderEndpointKind::ExternalReadonly,
    );
    let benign_summary =
        evaluate_provider_health(&benign, checked_at).expect("accepts Risk-Free Treasury Feed");
    assert!(benign_summary.invariants_hold());
    assert_eq!(benign_summary.display_name, "Risk-Free Treasury Feed");

    // F015: mixed fresh + unavailable (`upstream_503`) observations must report a
    // partial-outage Degraded summary (never blanket unavailability), and an
    // unconfigured provider must never claim stale-cache service.
    let mut partial_provider = ProviderHealthInput::configured(
        "market_quotes",
        LiveProviderKind::MarketQuotes,
        "Market Quotes",
        LiveProviderEndpointKind::ExternalReadonly,
    );
    partial_provider
        .observations
        .push(ProviderObservationSignal::from_envelope(&quote_envelope(
            "ev_q_ok",
            "market_quotes",
            "AAPL",
            "USD",
            230.0,
            fresh_obs,
            checked_at,
            EvidenceFreshnessStatus::Fresh,
        )));
    partial_provider
        .observations
        .push(ProviderObservationSignal::from_envelope(
            &unavailable_quote_envelope("ev_q_503", "market_quotes", "MSFT", checked_at),
        ));
    let partial_summary =
        evaluate_provider_health(&partial_provider, checked_at).expect("evaluates partial outage");
    assert!(partial_summary.invariants_hold());
    assert_eq!(partial_summary.status, LiveProviderStatus::Degraded);
    assert_eq!(
        partial_summary.freshness_status,
        EvidenceFreshnessStatus::Fresh
    );
    assert_eq!(
        partial_summary.diagnostic_summary.as_deref(),
        Some("One or more observations from this provider were unavailable.")
    );

    let mut unconf_with_stale_code = ProviderHealthInput::unconfigured(
        "sec_edgar",
        LiveProviderKind::SecEdgar,
        "SEC EDGAR",
        LiveProviderEndpointKind::ExternalReadonly,
    );
    unconf_with_stale_code.probe_error_code = Some("stale_cache_fallback.upstream_503".to_string());
    let unconf_summary = evaluate_provider_health(&unconf_with_stale_code, checked_at)
        .expect("evaluates unconfigured");
    assert!(unconf_summary.invariants_hold());
    assert_eq!(unconf_summary.status, LiveProviderStatus::Unconfigured);
    assert_eq!(
        unconf_summary.diagnostic_summary.as_deref(),
        Some("Provider is not configured; live mode will not fall back to synthetic data.")
    );
}

#[test]
fn review_regressions_consensus_recomputed_age_custom_threshold_macro_overlap_and_partial_outages()
{
    // F004 & F008: consensus retrieved at age 29d and aggregated 3 days later (32d)
    // must become stale, and custom thresholds must not print hardcoded `> 30d window`.
    let retrieved_at = utc("2026-12-17T22:00:00Z");
    let estimate_as_of = utc("2026-11-18T22:00:00Z"); // 29d old at retrieved_at, 32d old at now
    let now = utc("2026-12-20T22:00:00Z");

    let mut batch = LiveObservationBatch::new();
    batch.consensus_estimates.push(consensus_envelope(
        "ev_eps_1",
        "sec_edgar",
        "AAPL",
        "2026Q4",
        "USD",
        2.10,
        estimate_as_of,
        retrieved_at,
        EvidenceFreshnessStatus::Fresh,
    ));
    batch.consensus_estimates.push(consensus_envelope(
        "ev_eps_2",
        "consensus_alt",
        "AAPL",
        "2026Q4",
        "USD",
        2.10,
        estimate_as_of,
        retrieved_at,
        EvidenceFreshnessStatus::Fresh,
    ));

    // F004 & F014: default 30-day threshold MUST catch expiry that happened after retrieval
    // (29d at retrieved_at -> 32d at aggregation now).
    let default_report = aggregate_conflict_ledger(&batch, &ConflictLedgerConfig::default(), now)
        .expect("recomputes age against now under default 30d window");
    assert_eq!(default_report.ledger.provenance_entries.len(), 1);
    assert_eq!(
        default_report.ledger.provenance_entries[0].status,
        ProvenanceStatus::Warn
    );
    assert!(
        default_report.ledger.provenance_entries[0]
            .text
            .contains("32d > 30d window"),
        "expected 32d > 30d window, got: {}",
        default_report.ledger.provenance_entries[0].text
    );

    // F008: sub-day overrun (30d + 1h = 2,595,600s > 2,592,000s) must never render `30d > 30d window`.
    let just_over_30d_now = utc("2026-12-18T23:00:00Z"); // 30d + 1h after 2026-11-18T22:00:00Z
    let subday_report =
        aggregate_conflict_ledger(&batch, &ConflictLedgerConfig::default(), just_over_30d_now)
            .expect("sub-day overrun formats strictly");
    assert_eq!(
        subday_report.ledger.provenance_entries[0].status,
        ProvenanceStatus::Warn
    );
    assert!(
        subday_report.ledger.provenance_entries[0]
            .text
            .contains("721h > 720h window"),
        "expected strict hour comparison, got: {}",
        subday_report.ledger.provenance_entries[0].text
    );

    // Custom 7-day threshold prints actual custom threshold, not hardcoded 30d.
    let custom_cfg = ConflictLedgerConfig {
        consensus_staleness_threshold: Duration::from_secs(7 * 86_400),
        ..Default::default()
    };
    let report =
        aggregate_conflict_ledger(&batch, &custom_cfg, now).expect("recomputes age against now");
    assert_eq!(report.ledger.provenance_entries.len(), 1);
    assert_eq!(
        report.ledger.provenance_entries[0].status,
        ProvenanceStatus::Warn
    );
    assert!(
        report.ledger.provenance_entries[0]
            .text
            .contains("> 7d window"),
        "expected actual custom threshold in warning text, got: {}",
        report.ledger.provenance_entries[0].text
    );

    // F005: macro series from two providers on different dates emit Warn (no false Flag),
    // while disagreement on the same date emits Flag.
    let mut macro_batch = LiveObservationBatch::new();
    macro_batch.macro_series.push(fred_envelope(
        "ev_fred_day1",
        "fred_primary",
        "DGS10",
        4.00,
        utc("2026-12-19T21:00:00Z"),
        now,
        EvidenceFreshnessStatus::Fresh,
    ));
    macro_batch.macro_series.push(fred_envelope(
        "ev_fred_day2",
        "fred_secondary",
        "DGS10",
        4.25,
        utc("2026-12-20T21:00:00Z"),
        now,
        EvidenceFreshnessStatus::Fresh,
    ));
    let non_overlap =
        aggregate_conflict_ledger(&macro_batch, &ConflictLedgerConfig::default(), now)
            .expect("disjoint macro dates warn");
    assert_eq!(non_overlap.ledger.conflict_count, 0);
    assert_eq!(
        non_overlap.ledger.provenance_entries[0].status,
        ProvenanceStatus::Warn
    );
    assert!(
        non_overlap.ledger.provenance_entries[0]
            .text
            .contains("non-overlapping")
    );

    // F013: disjoint macro dates + simultaneous third unavailable provider must report
    // BOTH non-overlapping dates AND partial availability.
    macro_batch.macro_series.push(EvidenceEnvelope {
        evidence_id: "ev_fred_unavail_3".to_string(),
        provider_id: "fred_tertiary".to_string(),
        provider_kind: LiveProviderKind::MacroFred,
        source_name: "FRED Tertiary".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://macro3.example.test/fred/series/observations".to_string(),
        query: "series_id=DGS10".to_string(),
        observation_time: None,
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Unavailable,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: None,
        diagnostic_code: Some("upstream_503".to_string()),
        diagnostic_summary: Some("Upstream 503.".to_string()),
        payload: None,
    });
    let non_overlap_partial =
        aggregate_conflict_ledger(&macro_batch, &ConflictLedgerConfig::default(), now)
            .expect("disjoint + unavailable warns with partial availability");
    assert_eq!(non_overlap_partial.ledger.conflict_count, 0);
    assert_eq!(
        non_overlap_partial.ledger.provenance_entries[0].status,
        ProvenanceStatus::Warn
    );
    assert!(
        non_overlap_partial.ledger.provenance_entries[0]
            .text
            .contains("non-overlapping")
            && non_overlap_partial.ledger.provenance_entries[0]
                .text
                .contains("partial availability")
    );

    // F012: disagreement on an earlier overlapping date MUST still flag even when the
    // latest overlapping date agrees.
    let mut earlier_conflict_batch = LiveObservationBatch::new();
    let mut p1 = fred_envelope(
        "ev_fred_hist_1",
        "fred_primary",
        "DGS10",
        4.10,
        utc("2026-12-20T21:00:00Z"),
        now,
        EvidenceFreshnessStatus::Fresh,
    );
    p1.payload.as_mut().unwrap().observations = vec![
        FredObservation {
            date: utc("2026-12-19T21:00:00Z").date_naive(),
            value: 4.00,
            realtime_start: None,
            realtime_end: None,
        },
        FredObservation {
            date: utc("2026-12-20T21:00:00Z").date_naive(),
            value: 4.10,
            realtime_start: None,
            realtime_end: None,
        },
    ];
    let mut p2 = fred_envelope(
        "ev_fred_hist_2",
        "fred_secondary",
        "DGS10",
        4.10,
        utc("2026-12-20T21:00:00Z"),
        now,
        EvidenceFreshnessStatus::Fresh,
    );
    p2.payload.as_mut().unwrap().observations = vec![
        FredObservation {
            date: utc("2026-12-19T21:00:00Z").date_naive(),
            value: 4.25,
            realtime_start: None,
            realtime_end: None,
        },
        FredObservation {
            date: utc("2026-12-20T21:00:00Z").date_naive(),
            value: 4.10,
            realtime_start: None,
            realtime_end: None,
        },
    ];
    earlier_conflict_batch.macro_series.push(p1);
    earlier_conflict_batch.macro_series.push(p2);
    let earlier_conflict = aggregate_conflict_ledger(
        &earlier_conflict_batch,
        &ConflictLedgerConfig::default(),
        now,
    )
    .expect("earlier overlapping disagreement flags");
    assert_eq!(earlier_conflict.ledger.conflict_count, 1);
    assert_eq!(
        earlier_conflict.conflicts[0].kind,
        ConflictKind::MacroSeriesDiscrepancy
    );

    // Same date disagreement -> Flag.
    let mut same_date_batch = LiveObservationBatch::new();
    same_date_batch.macro_series.push(fred_envelope(
        "ev_fred_same_1",
        "fred_primary",
        "DGS10",
        4.00,
        utc("2026-12-20T21:00:00Z"),
        now,
        EvidenceFreshnessStatus::Fresh,
    ));
    same_date_batch.macro_series.push(fred_envelope(
        "ev_fred_same_2",
        "fred_secondary",
        "DGS10",
        4.25,
        utc("2026-12-20T21:00:00Z"),
        now,
        EvidenceFreshnessStatus::Fresh,
    ));
    let overlap_conflict =
        aggregate_conflict_ledger(&same_date_batch, &ConflictLedgerConfig::default(), now)
            .expect("overlapping macro disagreement flags");
    assert_eq!(overlap_conflict.ledger.conflict_count, 1);
    assert_eq!(
        overlap_conflict.conflicts[0].kind,
        ConflictKind::MacroSeriesDiscrepancy
    );

    // F009 & F010: fresh SEC filings and fresh OHLCV paired with an unavailable envelope
    // for the same symbol must say "partial availability", never "stale".
    let mut partial_batch = LiveObservationBatch::new();
    partial_batch.sec_filings.push(EvidenceEnvelope {
        evidence_id: "ev_sec_fresh_msft".to_string(),
        provider_id: "sec_edgar".to_string(),
        provider_kind: LiveProviderKind::SecEdgar,
        source_name: "SEC EDGAR".to_string(),
        source_kind: EvidenceSourceKind::Filing,
        locator: "https://data.sec.gov/v1/sec/filings".to_string(),
        query: "symbol=MSFT".to_string(),
        observation_time: Some(now),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(0),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(SecFilingsPayload {
            symbol: "MSFT".to_string(),
            cik: "0000789019".to_string(),
            observation_time: now,
            filings: vec![],
        }),
    });
    partial_batch.sec_filings.push(EvidenceEnvelope {
        evidence_id: "ev_sec_unavail_msft".to_string(),
        provider_id: "sec_edgar_mirror".to_string(),
        provider_kind: LiveProviderKind::SecEdgar,
        source_name: "SEC Mirror".to_string(),
        source_kind: EvidenceSourceKind::Filing,
        locator: "https://sec-mirror.example.test/v1/sec/filings".to_string(),
        query: "symbol=MSFT".to_string(),
        observation_time: None,
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Unavailable,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: None,
        diagnostic_code: Some("upstream_503".to_string()),
        diagnostic_summary: Some("Upstream returned 503.".to_string()),
        payload: None,
    });
    partial_batch.ohlcv.push(EvidenceEnvelope {
        evidence_id: "ev_ohlcv_fresh_msft".to_string(),
        provider_id: "market_quotes".to_string(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: "Market OHLCV".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://quotes.example.test/v1/ohlcv".to_string(),
        query: "range=1y&symbol=MSFT".to_string(),
        observation_time: Some(now),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(0),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(OhlcvSeries {
            symbol: "MSFT".to_string(),
            currency: "USD".to_string(),
            interval: "1d".to_string(),
            range: "1y".to_string(),
            split_adjusted: true,
            observation_time: now,
            bars: vec![],
        }),
    });
    partial_batch.ohlcv.push(EvidenceEnvelope {
        evidence_id: "ev_ohlcv_unavail_msft".to_string(),
        provider_id: "market_quotes_secondary".to_string(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: "Market OHLCV 2".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://quotes2.example.test/v1/ohlcv".to_string(),
        query: "range=1y&symbol=MSFT".to_string(),
        observation_time: None,
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Unavailable,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: None,
        diagnostic_code: Some("upstream_503".to_string()),
        diagnostic_summary: Some("Upstream returned 503.".to_string()),
        payload: None,
    });

    let partial_report =
        aggregate_conflict_ledger(&partial_batch, &ConflictLedgerConfig::default(), now)
            .expect("partial outage report builds");
    for row in &partial_report.ledger.provenance_entries {
        assert_eq!(row.status, ProvenanceStatus::Warn);
        assert!(row.text.contains("partial availability"));
        assert!(!row.text.contains("stale"));
    }
}
