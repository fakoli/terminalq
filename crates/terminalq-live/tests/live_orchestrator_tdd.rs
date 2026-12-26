//! Offline loopback TDD verification for live five-agent Night Wire
//! orchestration (`MARA`, `VIGIL`, `QUILL`, `LEDGER` -> `ATLAS`), grounding
//! validation with single bounded repair retry, D003 strict completion,
//! `04-memory-services` read-vs-disclosure consent & `RevocationBus` barriers,
//! and versioned live mandate re-briefing (PRD R010–R012 / D002 / D003 / D006).

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{Value, json};
use terminalq_domain::bot::{BotId, ProcessingDestination};
use terminalq_domain::bot_run::{ExecutionGeneration, TurnId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::policy::ServiceScope;
use terminalq_domain::room::RoomId;
use terminalq_finance::{
    Coverage, EvidenceSourceKind, Horizon, MandateConfig, NightWireAgent, RiskBand,
};
use terminalq_live::adapters::{
    ConsensusEstimate, EvidenceCacheStatus, EvidenceEnvelope, EvidenceFreshnessStatus,
    FredObservation, FredSeriesPayload, LiveProviderKind, MarketQuote, OhlcvBar, OhlcvSeries,
    SecFilingMetadata, SecFilingsPayload, SecFormType,
};
use terminalq_live::cache::RevocationBus as LiveCacheRevocationBus;
use terminalq_live::conflict_ledger::{ConflictLedgerConfig, LiveObservationBatch};
use terminalq_live::disclosure::{
    DenyAllDisclosureVerifier, DisclosureBarrier, DisclosureCheckRequest, DisclosureDenial,
    DisclosureFuture, DisclosureGateOutcome, DisclosureVerifier, InMemoryDisclosureRecord,
    InMemoryDisclosureVerifier, LiveAccessContext, LiveBriefingHistory, LiveBriefingStatus,
    MAX_DISCLOSURE_PROPOSED_SUMMARY_LEN, PublicationVisibility, SqliteDisclosureVerifier,
    VerifiedDisclosureApproval, canonical_disclosure_payload_summary,
    checked_disclosure_payload_summary, compute_disclosure_content_sha256,
};
use terminalq_live::grounding::{
    GroundingDiscrepancy, NumericUnit, extract_numeric_tokens, validate_dispatch_draft,
    validate_lede_draft,
};
use terminalq_live::orchestrator::{
    LiveNightWireOrchestrator, LiveNightWireRequest, LiveOrchestratorConfig, LivePortfolioContext,
    OrchestrationError, PARALLEL_SPECIALISTS, detect_stripped_paid_api_env_names,
    sanitized_live_env_vars,
};
use terminalq_live::portfolio_ingest::{
    PortfolioIngestOptions, ValidatedPortfolioBook, parse_portfolio_csv,
};
use terminalq_live::prompts::{
    LIVE_PROMPT_SCHEMA_VERSION, dispatch_draft_schema, lede_draft_schema,
};
use terminalq_runtime::revocation_bus::{
    AccountRef, DisclosureAudienceScope, RevocationBus as RuntimeRevocationBus,
    ServiceBindingRegistration,
};
use terminalq_store::startup::open_local;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const TEST_MODEL_ID: &str = "anvil/llm.primary";
const TEST_OWNER_ID: &str = "usr_owner_live";
const TEST_ROOM_ID: &str = "rm_night_wire_live";
const TEST_BINDING_ID: &str = "bnd_portfolio_01";
const TEST_PORTFOLIO_EVIDENCE_ID: &str = "ev_live_portfolio_01";

fn utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .expect("valid RFC3339 timestamp")
        .with_timezone(&Utc)
}

fn human_owner() -> Principal {
    Principal::new(
        PrincipalId::parse(TEST_OWNER_ID).expect("valid owner id"),
        PrincipalKind::Human,
        "Owner",
    )
    .expect("valid human principal")
}

struct TempSqliteCleanup(PathBuf);

impl Drop for TempSqliteCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sample_live_book(now: DateTime<Utc>) -> ValidatedPortfolioBook {
    // Total value = $100,000.00 (distinct from synthetic demo $121,890.05).
    // AAPL = $22,000 (22.0% -> breaches Balanced 15% cap by +7.0 pts, trim ≈ $7,000;
    //         within Active 25% cap!).
    // MSFT = $18,000 (18.0% -> breaches Balanced 15% cap by +3.0 pts, trim ≈ $3,000).
    // BND  = $40,000 (40.0%, fixed_income, cap_eligible = false).
    // SGOV = $20,000 (20.0%, cash, cap_eligible = false).
    let csv = "\
symbol,name,asset_class,shares,last_price,market_value,currency,as_of
AAPL,Apple Inc.,single_name_equity,110,200.00,22000.00,USD,2026-12-22
MSFT,Microsoft Corp.,single_name_equity,45,400.00,18000.00,USD,2026-12-22
BND,Total Bond ETF,fixed_income_etf,500,80.00,40000.00,USD,2026-12-22
SGOV,0-3 Month Treasury ETF,cash,200,100.00,20000.00,USD,2026-12-22
";
    let opts = PortfolioIngestOptions {
        reference_now: now,
        risk_band: RiskBand::Balanced,
        ..PortfolioIngestOptions::default()
    };
    parse_portfolio_csv(csv, &opts).expect("valid live test portfolio CSV")
}

fn sample_observations(now: DateTime<Utc>) -> LiveObservationBatch {
    let obs_time = utc("2026-12-22T21:00:00Z");
    let mut batch = LiveObservationBatch::new();
    batch.quotes.push(EvidenceEnvelope {
        evidence_id: "ev_quote_aapl_primary".to_string(),
        provider_id: "quotes_primary".to_string(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: "Quotes Primary".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://quotes.example.test/v1/quote".to_string(),
        query: "symbol=AAPL".to_string(),
        observation_time: Some(obs_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(300),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(MarketQuote {
            symbol: "AAPL".to_string(),
            currency: "USD".to_string(),
            price: 200.00,
            previous_close: Some(196.00),
            day_open: Some(197.50),
            day_high: Some(201.00),
            day_low: Some(196.50),
            volume: Some(42_000_000),
            exchange: Some("NASDAQ".to_string()),
            market_state: Some("REGULAR".to_string()),
            observation_time: obs_time,
        }),
    });
    batch.ohlcv.push(EvidenceEnvelope {
        evidence_id: "ev_ohlcv_aapl_1y".to_string(),
        provider_id: "quotes_primary".to_string(),
        provider_kind: LiveProviderKind::MarketQuotes,
        source_name: "Quotes Primary OHLCV".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://quotes.example.test/v1/ohlcv".to_string(),
        query: "range=1y&symbol=AAPL".to_string(),
        observation_time: Some(obs_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(300),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(OhlcvSeries {
            symbol: "AAPL".to_string(),
            currency: "USD".to_string(),
            interval: "1d".to_string(),
            range: "1y".to_string(),
            split_adjusted: true,
            observation_time: obs_time,
            bars: vec![
                OhlcvBar {
                    date: NaiveDate::from_ymd_opt(2026, 1, 2).unwrap(),
                    open: 180.00,
                    high: 182.00,
                    low: 179.00,
                    close: 180.00,
                    adjusted_close: 180.00,
                    volume: 30_000_000,
                },
                OhlcvBar {
                    date: NaiveDate::from_ymd_opt(2026, 12, 22).unwrap(),
                    open: 197.50,
                    high: 201.00,
                    low: 196.50,
                    close: 200.00,
                    adjusted_close: 200.00,
                    volume: 42_000_000,
                },
            ],
        }),
    });
    batch.macro_series.push(EvidenceEnvelope {
        evidence_id: "ev_fred_dgs10".to_string(),
        provider_id: "fred_macro".to_string(),
        provider_kind: LiveProviderKind::MacroFred,
        source_name: "FRED".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://fred.example.test/series/observations".to_string(),
        query: "series_id=DGS10".to_string(),
        observation_time: Some(obs_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(300),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(FredSeriesPayload {
            series_id: "DGS10".to_string(),
            units: Some("Percent".to_string()),
            frequency: Some("Daily".to_string()),
            observation_time: obs_time,
            latest_value: 4.32,
            observations: vec![FredObservation {
                date: NaiveDate::from_ymd_opt(2026, 12, 22).unwrap(),
                value: 4.32,
                realtime_start: None,
                realtime_end: None,
            }],
        }),
    });
    batch.sec_filings.push(EvidenceEnvelope {
        evidence_id: "ev_sec_aapl_10k".to_string(),
        provider_id: "sec_edgar".to_string(),
        provider_kind: LiveProviderKind::SecEdgar,
        source_name: "SEC EDGAR".to_string(),
        source_kind: EvidenceSourceKind::Filing,
        locator: "https://sec.example.test/submissions".to_string(),
        query: "symbol=AAPL".to_string(),
        observation_time: Some(obs_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(300),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(SecFilingsPayload {
            symbol: "AAPL".to_string(),
            cik: "0000320193".to_string(),
            observation_time: obs_time,
            filings: vec![SecFilingMetadata {
                accession_number: "0000320193-26-000010".to_string(),
                form_type: SecFormType::Form10K,
                filing_date: chrono::NaiveDate::from_ymd_opt(2026, 11, 1).unwrap(),
                report_date: Some(chrono::NaiveDate::from_ymd_opt(2026, 9, 26).unwrap()),
                document_locator: Some("https://sec.example.test/aapl-10k.htm".to_string()),
                sections: Vec::new(),
            }],
        }),
    });
    batch.consensus_estimates.push(EvidenceEnvelope {
        evidence_id: "ev_consensus_aapl_a".to_string(),
        provider_id: "sec_consensus_a".to_string(),
        provider_kind: LiveProviderKind::SecEdgar,
        source_name: "Consensus A".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://consensus.example.test/v1/eps".to_string(),
        query: "symbol=AAPL".to_string(),
        observation_time: Some(obs_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(300),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(ConsensusEstimate {
            symbol: "AAPL".to_string(),
            fiscal_period: "Q4 FY2026".to_string(),
            currency: "USD".to_string(),
            eps_estimate: 2.15,
            revenue_estimate: Some(95_400_000_000.0),
            analyst_count: Some(38),
            estimate_as_of: obs_time,
        }),
    });
    batch.consensus_estimates.push(EvidenceEnvelope {
        evidence_id: "ev_consensus_aapl_b".to_string(),
        provider_id: "sec_consensus_b".to_string(),
        provider_kind: LiveProviderKind::SecEdgar,
        source_name: "Consensus B".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://consensus-b.example.test/v1/eps".to_string(),
        query: "symbol=AAPL".to_string(),
        observation_time: Some(obs_time),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(300),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(ConsensusEstimate {
            symbol: "AAPL".to_string(),
            fiscal_period: "Q4 FY2026".to_string(),
            currency: "USD".to_string(),
            eps_estimate: 2.18,
            revenue_estimate: Some(95_400_000_000.0),
            analyst_count: Some(36),
            estimate_as_of: obs_time,
        }),
    });
    batch
}

#[derive(Debug, Clone)]
struct RecordedChatRequest {
    agent: String,
    body: Value,
    user_content: String,
}

type RouterHandler = Arc<dyn Fn(&str, usize, &Value) -> (u16, Value) + Send + Sync + 'static>;

struct LoopbackAnvilReplayServer {
    endpoint_url: String,
    recorded: Arc<Mutex<Vec<RecordedChatRequest>>>,
    _task: tokio::task::JoinHandle<()>,
}

impl LoopbackAnvilReplayServer {
    async fn start(handler: RouterHandler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind 127.0.0.1 ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        let endpoint_url = format!("http://127.0.0.1:{}", addr.port());
        let recorded: Arc<Mutex<Vec<RecordedChatRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded_clone = Arc::clone(&recorded);
        let attempt_counts: Arc<Mutex<HashMap<String, usize>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                let recorded = Arc::clone(&recorded_clone);
                let attempt_counts = Arc::clone(&attempt_counts);
                tokio::spawn(async move {
                    let Some(raw_body) = read_http_request_body(&mut stream).await else {
                        return;
                    };
                    let req_json: Value =
                        serde_json::from_slice(&raw_body).unwrap_or_else(|_| json!({}));
                    let user_content = req_json["messages"]
                        .as_array()
                        .and_then(|arr| arr.get(1))
                        .and_then(|m| m.get("content"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let agent = detect_agent_from_prompt(&user_content);
                    let attempt = {
                        let mut map = attempt_counts.lock().unwrap();
                        let entry = map.entry(agent.clone()).or_insert(0);
                        *entry += 1;
                        *entry
                    };
                    recorded.lock().unwrap().push(RecordedChatRequest {
                        agent: agent.clone(),
                        body: req_json.clone(),
                        user_content: user_content.clone(),
                    });

                    let (status, resp_json) = handler(&agent, attempt, &req_json);
                    let body_bytes = serde_json::to_vec(&resp_json).unwrap();
                    let status_text = if status == 200 { "OK" } else { "ERROR" };
                    let response = format!(
                        "HTTP/1.1 {status} {status_text}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body_bytes.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.write_all(&body_bytes).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        Self {
            endpoint_url,
            recorded,
            _task: task,
        }
    }

    fn requests(&self) -> Vec<RecordedChatRequest> {
        self.recorded.lock().unwrap().clone()
    }
}

async fn read_http_request_body(stream: &mut tokio::net::TcpStream) -> Option<Vec<u8>> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]);
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, val) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                val.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    Some(buf[header_end..header_end + content_length].to_vec())
}

fn detect_agent_from_prompt(user_content: &str) -> String {
    for line in user_content.lines() {
        if let Some(rest) = line.strip_prefix("AGENT:") {
            if let Some(word) = rest.split_whitespace().next() {
                return word.to_string();
            }
        }
    }
    "UNKNOWN".to_string()
}

fn chat_completion_ok(model: &str, content_json: Value) -> (u16, Value) {
    (
        200,
        json!({
            "id": "chatcmpl_live_replay",
            "object": "chat.completion",
            "model": model,
            "choices": [{
                "index": 0,
                "finish_reason": "stop",
                "message": {
                    "role": "assistant",
                    "content": serde_json::to_string(&content_json).unwrap()
                }
            }],
            "usage": {
                "prompt_tokens": 120,
                "completion_tokens": 64,
                "total_tokens": 184
            }
        }),
    )
}

fn grounded_specialist_payload(agent: &str, active_cap_25: bool) -> Value {
    match agent {
        "MARA" => json!({
            "summary": "10Y Treasury yield DGS10 sits at 4.32% while AAPL trades at $200.00.",
            "observations": [
                "FRED DGS10 latest yield is 4.32%.",
                "AAPL market quote is $200.00 versus previous close $196.00."
            ],
            "interpretations": [
                "TITLE: Rates & Dollar Backdrop",
                "STANCE: neutral",
                "Higher long-end rates keep duration sensitivity elevated."
            ],
            "citations": ["ev_fred_dgs10", "ev_quote_aapl_primary"]
        }),
        "VIGIL" if !active_cap_25 => json!({
            "summary": "AAPL at 22.0% breaches the 15% balanced cap by 7.0 pts, requiring a $7,000 trim.",
            "observations": [
                "Live book total value is $100,000.00 with AAPL at $22,000.00 (22.0%).",
                "Under Balanced 15% cap, AAPL exceeds limit by 7.0 pts (trim $7,000) and MSFT at 18.0% exceeds by 3.0 pts (trim $3,000)."
            ],
            "interpretations": [
                "TITLE: Single-Name Cap Breach Dissent",
                "STANCE: challenges",
                "DISSENT: true",
                "Concentration risk dominates heading into earnings."
            ],
            "citations": [TEST_PORTFOLIO_EVIDENCE_ID, "ev_quote_aapl_primary"]
        }),
        "VIGIL" => json!({
            "summary": "Under Active 22% cap, AAPL at 22.0% and MSFT at 18.0% are within single-name limits.",
            "observations": [
                "Live book total value is $100,000.00 with AAPL at 22.0% and MSFT at 18.0%.",
                "Active mandate raises single-name cap to 22%, clearing prior breaches."
            ],
            "interpretations": [
                "TITLE: Active Mandate Cap Clearance",
                "STANCE: supports",
                "DISSENT: false",
                "No forced trim is required under Active 22% cap."
            ],
            "citations": [TEST_PORTFOLIO_EVIDENCE_ID, "ev_quote_aapl_primary"]
        }),
        "QUILL" => json!({
            "summary": "AAPL 10-K is filed and consensus EPS spans $2.15 to $2.18 across two feeds.",
            "observations": [
                "SEC EDGAR 10-K filing recorded for CIK 0000320193.",
                "Consensus Q4 FY2026 EPS sits at $2.15 (38 analysts) vs $2.18 (36 analysts)."
            ],
            "interpretations": [
                "TITLE: Filings & EPS Consensus",
                "STANCE: supports",
                "Providers diverge by $0.03 on Q4 EPS."
            ],
            "citations": ["ev_sec_aapl_10k", "ev_consensus_aapl_a", "ev_consensus_aapl_b"]
        }),
        "LEDGER" => json!({
            "summary": "Conflict ledger flags a $0.03 EPS spread across consensus feeds.",
            "observations": [
                "Two consensus providers disagree on AAPL EPS ($2.15 vs $2.18, spread $0.03).",
                "All live quotes and macro observations are fresh."
            ],
            "interpretations": [
                "TITLE: Provenance & Conflict Audit",
                "STANCE: neutral",
                "EPS conflict is pinned to top ledger rows."
            ],
            "citations": ["ev_consensus_aapl_a", "ev_consensus_aapl_b", "ev_quote_aapl_primary"]
        }),
        "ATLAS" if !active_cap_25 => json!({
            "summary": "AAPL at $200.00 sits at 22.0% against the 15% cap ($7,000 trim) with a $0.03 EPS feed conflict.",
            "observations": [
                "VIGIL dissents on single-name concentration: AAPL 22.0% breaches the 15% cap by 7.0 pts ($7,000 trim).",
                "QUILL and LEDGER flag a $0.03 consensus EPS spread ($2.15 vs $2.18); MARA notes DGS10 at 4.32%."
            ],
            "interpretations": [
                "HEADLINE: Trim AAPL toward 15% cap into earnings",
                "VERDICT: Trim AAPL by $7,000",
                "VERDICT_CODE: trim_to_cap",
                "CONFIDENCE: Grounded · live",
                "DISSENT: VIGIL challenges holding 22.0% AAPL above the 15% cap."
            ],
            "citations": [
                TEST_PORTFOLIO_EVIDENCE_ID,
                "ev_quote_aapl_primary",
                "ev_fred_dgs10",
                "ev_consensus_aapl_a",
                "ev_consensus_aapl_b"
            ]
        }),
        "ATLAS" => json!({
            "summary": "Under the Active 22% cap, AAPL at 22.0% ($200.00) clears cap limits while the $0.03 EPS conflict stays flagged.",
            "observations": [
                "VIGIL confirms AAPL 22.0% and MSFT 18.0% are within the Active 22% cap.",
                "QUILL and LEDGER retain the $0.03 EPS spread ($2.15 vs $2.18); DGS10 holds at 4.32%."
            ],
            "interpretations": [
                "HEADLINE: Hold AAPL under Active 22% cap",
                "VERDICT: Hold under Active cap",
                "VERDICT_CODE: hold_active",
                "CONFIDENCE: Grounded · live"
            ],
            "citations": [
                TEST_PORTFOLIO_EVIDENCE_ID,
                "ev_quote_aapl_primary",
                "ev_fred_dgs10",
                "ev_consensus_aapl_a",
                "ev_consensus_aapl_b"
            ]
        }),
        _ => json!({
            "summary": "Unexpected agent",
            "observations": ["None"],
            "interpretations": [],
            "citations": ["ev_quote_aapl_primary"]
        }),
    }
}

fn default_request(now: DateTime<Utc>, mandate: MandateConfig) -> LiveNightWireRequest {
    LiveNightWireRequest {
        room_id: RoomId::parse(TEST_ROOM_ID).unwrap(),
        owner_principal: human_owner(),
        turn_id: TurnId::parse("turn_live_01").unwrap(),
        execution_generation: ExecutionGeneration::initial(),
        user_prompt: "How exposed am I to AAPL into the earnings print?".to_string(),
        mandate,
        policy_version: 1,
        enqueued_epoch: 1,
        now,
        observations: sample_observations(now),
        conflict_ledger_config: ConflictLedgerConfig::default(),
        portfolio_context: Some(LivePortfolioContext {
            book: sample_live_book(now),
            service_binding_id: TEST_BINDING_ID.to_string(),
            account_ref: Some(AccountRef::parse("acct_local_book_01").unwrap()),
            grant_id: None,
            portfolio_evidence_id: TEST_PORTFOLIO_EVIDENCE_ID.to_string(),
        }),
        target_audience: DisclosureAudienceScope::RoomMembers,
        disclosure_id: None,
        required_provider_kinds: vec![
            LiveProviderKind::LocalPortfolio,
            LiveProviderKind::MarketQuotes,
            LiveProviderKind::MacroFred,
            LiveProviderKind::SecEdgar,
        ],
    }
}

#[tokio::test]
async fn live_five_agent_convening_enforces_loopback_schema_isolation_and_owner_only_default() {
    let now = utc("2026-12-22T21:05:00Z");
    let server = LoopbackAnvilReplayServer::start(Arc::new(|agent, _attempt, _req| {
        chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, false))
    }))
    .await;

    let runtime_bus = RuntimeRevocationBus::new();
    runtime_bus
        .register_service_binding(ServiceBindingRegistration {
            binding_id: TEST_BINDING_ID.to_string(),
            owner_principal_id: PrincipalId::parse(TEST_OWNER_ID).unwrap(),
            account_ref: AccountRef::parse("acct_local_book_01").unwrap(),
            policy_version: 1,
        })
        .unwrap();

    let barrier = Arc::new(DisclosureBarrier::new(
        Arc::clone(&runtime_bus),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let orchestrator = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&server.endpoint_url, TEST_MODEL_ID),
        barrier,
    )
    .expect("valid loopback orchestrator");

    let mandate = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);
    let result = orchestrator
        .convene(default_request(now, mandate))
        .await
        .expect("live 5-agent convening should succeed");

    // 1. Canonical specialist order + ATLAS Chief synthesis + zero paid spend.
    assert_eq!(result.dispatches.len(), 4);
    assert_eq!(
        result
            .dispatches
            .iter()
            .map(|d| d.agent)
            .collect::<Vec<_>>(),
        PARALLEL_SPECIALISTS.to_vec()
    );
    assert_eq!(result.agent_receipts.len(), 5);
    assert_eq!(result.paid_spend_microunits, 0);
    assert!(result.agent_receipts.iter().all(|r| {
        r.attempts == 1
            && !r.repair_retry_used
            && r.selected_model == TEST_MODEL_ID
            && r.actual_model == TEST_MODEL_ID
            && r.grounding_report.passed
    }));

    // 2. Private portfolio findings stay strictly owner-visible without disclosure approval.
    assert_eq!(result.visibility, PublicationVisibility::OwnerOnly);
    assert!(!result.room_published);
    assert!(result.disclosure_approval.is_none());
    let pending = result
        .pending_disclosure
        .as_ref()
        .expect("pending disclosure requirement emitted");
    assert_eq!(pending.source_binding_id, TEST_BINDING_ID);
    let expected_canonical = canonical_disclosure_payload_summary(&result.lede, &result.dispatches);
    assert_eq!(pending.proposed_summary, expected_canonical);
    assert_eq!(
        pending.content_sha256,
        compute_disclosure_content_sha256(&expected_canonical)
    );
    assert!(result.dispatches[1].contains_private_portfolio); // VIGIL
    assert!(!result.dispatches[0].contains_private_portfolio); // MARA
    assert!(!result.dispatches[2].contains_private_portfolio); // QUILL
    assert!(!result.dispatches[3].contains_private_portfolio); // LEDGER
    assert!(result.lede.contains_private_portfolio); // ATLAS

    // 3. Verify wire HTTP requests sent to LocalAnvilAdapter.
    let reqs = server.requests();
    assert_eq!(reqs.len(), 5);
    // ATLAS must execute strictly AFTER all four parallel specialists.
    assert_eq!(reqs.last().unwrap().agent, "ATLAS");
    for req in &reqs {
        assert_eq!(req.body["tools"], json!([]));
        assert_eq!(req.body["tool_choice"], json!("none"));
        assert_eq!(req.body["parallel_tool_calls"], json!(false));
        assert_eq!(req.body["response_format"]["type"], json!("json_schema"));
        assert_eq!(
            req.body["response_format"]["json_schema"]["strict"],
            json!(true)
        );
        assert!(req.user_content.contains(LIVE_PROMPT_SCHEMA_VERSION));

        // Privacy scoping: MARA, QUILL, LEDGER prompts never contain private portfolio holdings.
        if matches!(req.agent.as_str(), "MARA" | "QUILL" | "LEDGER") {
            assert!(!req.user_content.contains("PRIVATE_PORTFOLIO_CALCULATIONS"));
            assert!(!req.user_content.contains(TEST_PORTFOLIO_EVIDENCE_ID));
            assert!(!req.user_content.contains("$100,000.00"));
        } else {
            assert!(req.user_content.contains("PRIVATE_PORTFOLIO_CALCULATIONS"));
        }
    }

    // 4. Prompt schemas declare strict closed JSON Schema objects.
    assert_eq!(
        dispatch_draft_schema()["additionalProperties"],
        json!(false)
    );
    assert_eq!(lede_draft_schema()["additionalProperties"], json!(false));
}

#[test]
fn refuses_non_loopback_external_paid_destinations_and_strips_paid_api_env_vars() {
    let barrier = Arc::new(DisclosureBarrier::new(
        RuntimeRevocationBus::new(),
        Arc::new(DenyAllDisclosureVerifier),
    ));

    // Non-loopback, localhost, HTTPS, external, and paid endpoints are all rejected fail-closed.
    for bad_url in [
        "https://api.openai.com/v1",
        "http://localhost:30000",
        "http://10.0.0.5:30000",
        "http://100.64.0.10:30000",
        "https://127.0.0.1:30000",
    ] {
        let err = LiveNightWireOrchestrator::new(
            LiveOrchestratorConfig::loopback(bad_url, TEST_MODEL_ID),
            Arc::clone(&barrier),
        )
        .expect_err("non-loopback endpoint must fail closed");
        assert!(matches!(err, OrchestrationError::DestinationRefused { .. }));
    }

    // PaidApi destination rejected under NoPaidSpend.
    let paid_cfg = LiveOrchestratorConfig::loopback("http://127.0.0.1:30000", TEST_MODEL_ID)
        .with_requested_destination(
            ProcessingDestination::paid_api("openai", "gpt-5").expect("valid paid dest"),
        );
    let err = LiveNightWireOrchestrator::new(paid_cfg, Arc::clone(&barrier))
        .expect_err("paid destination must fail closed");
    assert!(matches!(err, OrchestrationError::PaidSpendRefused { .. }));

    // External destination rejected without explicit policy authorization.
    let ext_cfg = LiveOrchestratorConfig::loopback("http://127.0.0.1:30000", TEST_MODEL_ID)
        .with_requested_destination(
            ProcessingDestination::external("cloud_relay").expect("valid external dest"),
        );
    let err = LiveNightWireOrchestrator::new(ext_cfg, Arc::clone(&barrier))
        .expect_err("external destination must fail closed");
    assert!(matches!(err, OrchestrationError::DestinationRefused { .. }));

    // Repair retry cap > 1 rejected fail-closed.
    let bad_retry_cfg = LiveOrchestratorConfig::loopback("http://127.0.0.1:30000", TEST_MODEL_ID)
        .with_max_repair_retries(2);
    let err = LiveNightWireOrchestrator::new(bad_retry_cfg, Arc::clone(&barrier))
        .expect_err("max_repair_retries > 1 must fail closed");
    assert!(matches!(err, OrchestrationError::InvalidConfig { .. }));

    // Sub-millisecond timeout rejected fail-closed (never truncates to 0ms budget).
    let sub_ms_cfg = LiveOrchestratorConfig::loopback("http://127.0.0.1:30000", TEST_MODEL_ID)
        .with_per_agent_timeout(Duration::from_micros(500));
    let err = LiveNightWireOrchestrator::new(sub_ms_cfg, Arc::clone(&barrier))
        .expect_err("sub-millisecond timeout must fail closed");
    assert!(matches!(err, OrchestrationError::InvalidConfig { .. }));

    // Ambient *_API_KEY env var stripping.
    let raw_env = [
        ("PATH", "/usr/bin"),
        ("ANTHROPIC_API_KEY", "sk-ant-forbidden"),
        ("OPENAI_API_KEY", "sk-openai-forbidden"),
        ("OPENROUTER_API_KEY", "sk-or-forbidden"),
        ("GEMINI_API_KEY", "AIza-forbidden"),
        ("CUSTOM_VENDOR_API_KEY", "secret-val"),
        ("TERMINALQ_MODE", "live"),
    ];
    let sanitized = sanitized_live_env_vars(raw_env);
    assert_eq!(sanitized.len(), 2);
    assert_eq!(sanitized.get("PATH").map(String::as_str), Some("/usr/bin"));
    assert_eq!(
        sanitized.get("TERMINALQ_MODE").map(String::as_str),
        Some("live")
    );
    let stripped = detect_stripped_paid_api_env_names(raw_env.iter().map(|(k, _)| *k));
    assert_eq!(stripped.len(), 5);
}

#[tokio::test]
async fn grounding_withholds_ungrounded_draft_and_succeeds_on_single_bounded_repair_retry() {
    let now = utc("2026-12-22T21:05:00Z");
    let server = LoopbackAnvilReplayServer::start(Arc::new(|agent, attempt, _req| {
        if agent == "VIGIL" && attempt == 1 {
            // Attempt 1: invented citation + ungrounded weight (29.9% instead of 22.0%).
            chat_completion_ok(
                TEST_MODEL_ID,
                json!({
                    "summary": "AAPL sits at 29.9% weight, breaching the 15% cap.",
                    "observations": [
                        "AAPL weight is 29.9% based on synthetic filing ev_invented_99."
                    ],
                    "interpretations": [
                        "TITLE: Ungrounded Attempt",
                        "STANCE: challenges",
                        "DISSENT: true"
                    ],
                    "citations": [TEST_PORTFOLIO_EVIDENCE_ID, "ev_invented_99"]
                }),
            )
        } else {
            chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, false))
        }
    }))
    .await;

    let barrier = Arc::new(DisclosureBarrier::new(
        RuntimeRevocationBus::new(),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let orchestrator = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&server.endpoint_url, TEST_MODEL_ID),
        barrier,
    )
    .unwrap();

    let mandate = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);
    let result = orchestrator
        .convene(default_request(now, mandate))
        .await
        .expect("convening should succeed after single repair retry");

    // VIGIL took exactly 2 attempts (1 initial + 1 repair retry); all others took 1.
    let vigil_receipt = result
        .agent_receipts
        .iter()
        .find(|r| r.agent == NightWireAgent::Vigil)
        .expect("VIGIL receipt");
    assert_eq!(vigil_receipt.attempts, 2);
    assert!(vigil_receipt.repair_retry_used);
    assert!(vigil_receipt.grounding_report.passed);

    // Confirm repair retry prompt attached exact discrepancies.
    let vigil_reqs: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|r| r.agent == "VIGIL")
        .collect();
    assert_eq!(vigil_reqs.len(), 2);
    assert!(
        vigil_reqs[1]
            .user_content
            .contains("REPAIR RETRY (FINAL ATTEMPT 2 OF 2)")
    );
    assert!(vigil_reqs[1].user_content.contains("ev_invented_99"));
    assert!(vigil_reqs[1].user_content.contains("29.9%"));
}

#[tokio::test]
async fn strict_completion_fails_honestly_after_repair_retry_exhausted_with_zero_synthetic_fallback()
 {
    let now = utc("2026-12-22T21:05:00Z");
    let server = LoopbackAnvilReplayServer::start(Arc::new(|agent, _attempt, _req| {
        if agent == "QUILL" {
            // Persistently emits ungrounded EPS ($9.99) and synthetic demo total ($121,890.05).
            chat_completion_ok(
                TEST_MODEL_ID,
                json!({
                    "summary": "Consensus EPS is $9.99 against a $121,890.05 demo book.",
                    "observations": [
                        "Fabricated EPS $9.99 contradicts live feeds."
                    ],
                    "interpretations": ["STANCE: neutral"],
                    "citations": ["ev_consensus_aapl_a"]
                }),
            )
        } else {
            chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, false))
        }
    }))
    .await;

    let barrier = Arc::new(DisclosureBarrier::new(
        RuntimeRevocationBus::new(),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let orchestrator = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&server.endpoint_url, TEST_MODEL_ID),
        barrier,
    )
    .unwrap();

    let mandate = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);
    let err = orchestrator
        .convene(default_request(now, mandate))
        .await
        .expect_err("strict completion must fail when QUILL remains ungrounded");

    match err {
        OrchestrationError::StrictCompletionFailed {
            failed_agents,
            missing_sources,
            ..
        } => {
            assert!(missing_sources.is_empty());
            assert_eq!(failed_agents.len(), 1);
            assert_eq!(failed_agents[0].agent, NightWireAgent::Quill);
            assert_eq!(failed_agents[0].attempts, 2);
            assert!(failed_agents[0].discrepancies.iter().any(|d| matches!(
                d,
                GroundingDiscrepancy::UngroundedNumber { raw_token, .. } if raw_token == "$9.99"
            )));
            assert!(failed_agents[0].discrepancies.iter().any(|d| matches!(
                d,
                GroundingDiscrepancy::SyntheticFallbackLeak { marker, .. } if marker == "$121,890.05"
            )));
        }
        other => panic!("expected StrictCompletionFailed, got {other:?}"),
    }

    // Strict completion guarantees: QUILL called at most twice, ATLAS never invoked.
    let reqs = server.requests();
    assert_eq!(reqs.iter().filter(|r| r.agent == "QUILL").count(), 2);
    assert_eq!(reqs.iter().filter(|r| r.agent == "ATLAS").count(), 0);
}

#[tokio::test]
async fn rejects_suppressed_dissent_native_tool_calls_silent_model_swap_and_missing_required_sources()
 {
    let now = utc("2026-12-22T21:05:00Z");

    // 1. ATLAS suppresses VIGIL dissent on attempt 1, then fixes on repair retry attempt 2.
    let server = LoopbackAnvilReplayServer::start(Arc::new(|agent, attempt, _req| {
        if agent == "ATLAS" && attempt == 1 {
            chat_completion_ok(
                TEST_MODEL_ID,
                json!({
                    "summary": "All specialists agree AAPL at $200.00 is fine.",
                    "observations": ["DGS10 is 4.32% and consensus EPS is $2.15 vs $2.18."],
                    "interpretations": ["HEADLINE: Unanimous view"],
                    "citations": ["ev_quote_aapl_primary", "ev_fred_dgs10", "ev_consensus_aapl_a", "ev_consensus_aapl_b"]
                }),
            )
        } else {
            chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, false))
        }
    }))
    .await;

    let barrier = Arc::new(DisclosureBarrier::new(
        RuntimeRevocationBus::new(),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let orchestrator = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&server.endpoint_url, TEST_MODEL_ID),
        Arc::clone(&barrier),
    )
    .unwrap();
    let mandate = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);
    let result = orchestrator
        .convene(default_request(now, mandate))
        .await
        .expect("ATLAS should repair suppressed dissent on attempt 2");
    let atlas_receipt = result
        .agent_receipts
        .iter()
        .find(|r| r.agent == NightWireAgent::Atlas)
        .unwrap();
    assert_eq!(atlas_receipt.attempts, 2);
    assert!(atlas_receipt.repair_retry_used);

    // 2. Native tool execution attempt from upstream router is rejected fail-closed.
    let tool_server = LoopbackAnvilReplayServer::start(Arc::new(|agent, _attempt, _req| {
        if agent == "MARA" {
            (
                200,
                json!({
                    "id": "chatcmpl_tool_attempt",
                    "object": "chat.completion",
                    "model": TEST_MODEL_ID,
                    "choices": [{
                        "index": 0,
                        "finish_reason": "tool_calls",
                        "message": {
                            "role": "assistant",
                            "content": null,
                            "tool_calls": [{
                                "id": "call_1",
                                "type": "function",
                                "function": { "name": "shell_exec", "arguments": "{}" }
                            }]
                        }
                    }]
                }),
            )
        } else {
            chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, false))
        }
    }))
    .await;

    let tool_orch = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&tool_server.endpoint_url, TEST_MODEL_ID),
        Arc::clone(&barrier),
    )
    .unwrap();
    let err = tool_orch
        .convene(default_request(now, mandate))
        .await
        .expect_err("native tool_calls must be rejected");
    assert!(matches!(
        err,
        OrchestrationError::StrictCompletionFailed { .. }
    ));

    // 3. Silent model substitution is rejected fail-closed.
    let swap_server = LoopbackAnvilReplayServer::start(Arc::new(|agent, _attempt, _req| {
        let model = if agent == "LEDGER" {
            "other/substituted-model"
        } else {
            TEST_MODEL_ID
        };
        chat_completion_ok(model, grounded_specialist_payload(agent, false))
    }))
    .await;
    let swap_orch = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&swap_server.endpoint_url, TEST_MODEL_ID),
        Arc::clone(&barrier),
    )
    .unwrap();
    let err = swap_orch
        .convene(default_request(now, mandate))
        .await
        .expect_err("silent model substitution must fail closed");
    assert!(matches!(
        err,
        OrchestrationError::StrictCompletionFailed { .. }
    ));

    // 4. Missing required live source fails D003 strict completion BEFORE any LLM call.
    let zero_call_server = LoopbackAnvilReplayServer::start(Arc::new(|agent, _attempt, _req| {
        chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, false))
    }))
    .await;
    let zero_orch = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&zero_call_server.endpoint_url, TEST_MODEL_ID),
        Arc::clone(&barrier),
    )
    .unwrap();
    let mut missing_req = default_request(now, mandate);
    missing_req.observations.quotes.clear();
    let err = zero_orch
        .convene(missing_req)
        .await
        .expect_err("missing required quotes must fail strict completion");
    match err {
        OrchestrationError::StrictCompletionFailed {
            missing_sources,
            failed_agents,
            ..
        } => {
            assert!(missing_sources.iter().any(|s| s.contains("MarketQuotes")));
            assert!(failed_agents.is_empty());
        }
        other => panic!("expected StrictCompletionFailed, got {other:?}"),
    }
    assert!(zero_call_server.requests().is_empty());
}

#[tokio::test]
async fn sqlite_disclosure_verifier_enforces_exact_summary_audience_invocation_and_single_use() {
    let now = utc("2026-12-22T21:05:00Z");
    let mut tmp_dir = std::env::temp_dir();
    tmp_dir.push(format!("tq-live-disc-tdd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
    let _cleanup = TempSqliteCleanup(tmp_dir.clone());
    let db_path = tmp_dir.join("live-disclosure.sqlite");
    let pool = open_local(&db_path, false)
        .await
        .expect("migrate real terminalq-store v6 database");

    // Seed human owner, room, and connected ServiceBinding in v6 SQLite schema.
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES (?, 'human', 'Owner', '2026-12-22T20:00:00Z')",
    )
    .bind(TEST_OWNER_ID)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES (?, ?, 'Live Desk', '2026-12-22T20:00:00Z')",
    )
    .bind(TEST_ROOM_ID)
    .bind(TEST_OWNER_ID)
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
            ?, ?, 'portfolio', 'acct_local_book_01', 'Owner Local Book',
            '[\"portfolio:read\"]', 1, 'connected', 'vlt_live_book_01', 'available',
            '{\"default_destination\":{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}}',
            0, 1, 1, '2026-12-22T20:00:00Z', '2026-12-22T20:00:00Z'
         )",
    )
    .bind(TEST_BINDING_ID)
    .bind(TEST_OWNER_ID)
    .execute(&pool)
    .await
    .unwrap();

    // Seed active v6 bot grant, room grant, policy epoch, and room privacy policy.
    sqlx::query(
        "INSERT INTO privacy_policy_epochs (owner_principal_id, policy_version, revocation_epoch, updated_at)
         VALUES (?, 1, 1, '2026-12-22T20:00:00Z')",
    )
    .bind(TEST_OWNER_ID)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO service_binding_bot_grants (
            binding_id, bot_id, granted_scopes_json, granted_by_principal_id,
            policy_version, created_at, updated_at
         ) VALUES (?, 'bot_nw_atlas', '[\"portfolio:read\"]', ?, 1, '2026-12-22T20:00:00Z', '2026-12-22T20:00:00Z')",
    )
    .bind(TEST_BINDING_ID)
    .bind(TEST_OWNER_ID)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO service_binding_room_grants (
            binding_id, room_id, granted_by_principal_id, policy_version, created_at
         ) VALUES (?, ?, ?, 1, '2026-12-22T20:00:00Z')",
    )
    .bind(TEST_BINDING_ID)
    .bind(TEST_ROOM_ID)
    .bind(TEST_OWNER_ID)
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
    .bind(TEST_OWNER_ID)
    .bind(TEST_ROOM_ID)
    .execute(&pool)
    .await
    .unwrap();

    let server = LoopbackAnvilReplayServer::start(Arc::new(|agent, _attempt, _req| {
        chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, false))
    }))
    .await;

    let runtime_bus = RuntimeRevocationBus::new();
    let consumption_db_path = tmp_dir.join("live-disclosure-consumptions.sqlite");
    // F11 defense-in-depth: pointing consumption_pool at the managed v6 store fails closed.
    let same_db_err = SqliteDisclosureVerifier::open_with_consumption_db(pool.clone(), &db_path)
        .await
        .expect_err("consumption DB must refuse targeting managed v6 terminalq-store");
    assert!(matches!(same_db_err, DisclosureDenial::StorageError { .. }));

    let verifier = Arc::new(
        SqliteDisclosureVerifier::open_with_consumption_db(pool.clone(), &consumption_db_path)
            .await
            .expect("open separate consumption ledger DB"),
    );
    let barrier = Arc::new(DisclosureBarrier::new(
        Arc::clone(&runtime_bus),
        verifier.clone(),
    ));
    let orchestrator = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&server.endpoint_url, TEST_MODEL_ID),
        Arc::clone(&barrier),
    )
    .unwrap();

    let mandate = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);

    // 0. Run once without disclosure_id to obtain the exact canonical payload summary
    //    (binding ALL lede fields + VIGIL's private portfolio dispatch).
    let preview_res = orchestrator
        .convene(default_request(now, mandate))
        .await
        .unwrap();
    assert_eq!(preview_res.visibility, PublicationVisibility::OwnerOnly);
    let pending_req = preview_res.pending_disclosure.as_ref().unwrap();
    let expected_summary = pending_req.proposed_summary.clone();
    let expected_sha = pending_req.content_sha256.clone();
    let expected_run_id = pending_req.source_run_id.clone();
    let disclosure_id = "dsc_live_nw_01";

    // Insert pending proposal (enforcing v6 trigger: initial status = 'pending', human owner/initiator).
    sqlx::query(
        "INSERT INTO disclosure_proposals (
            disclosure_id, owner_principal_id, requester_bot_id, requester_display_name,
            initiating_principal_id, source_binding_id, source_run_id, destination_room_id,
            audience_scope, proposed_summary, content_sha256, non_recallable_notice,
            processing_destination_json, policy_version, status, revision, expires_at,
            created_at, updated_at
         ) VALUES (
            ?, ?, 'bot_nw_atlas', 'Atlas',
            ?, ?, ?, ?,
            'room_members', ?, ?, 'Room disclosures cannot be recalled once published.',
            '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}', 1, 'pending', 1,
            '2026-12-22T22:00:00Z', '2026-12-22T21:00:00Z', '2026-12-22T21:00:00Z'
         )",
    )
    .bind(disclosure_id)
    .bind(TEST_OWNER_ID)
    .bind(TEST_OWNER_ID)
    .bind(TEST_BINDING_ID)
    .bind(&expected_run_id)
    .bind(TEST_ROOM_ID)
    .bind(&expected_summary)
    .bind(&expected_sha)
    .execute(&pool)
    .await
    .unwrap();

    // 1. Pending (unapproved) proposal keeps private findings strictly owner-only.
    let mut req_pending = default_request(now, mandate);
    req_pending.disclosure_id = Some(disclosure_id.to_string());
    let res_pending = orchestrator.convene(req_pending).await.unwrap();
    assert_eq!(res_pending.visibility, PublicationVisibility::OwnerOnly);
    assert!(!res_pending.room_published);
    assert!(matches!(
        res_pending
            .pending_disclosure
            .as_ref()
            .and_then(|p| p.denial_reason.as_ref()),
        Some(DisclosureDenial::NotApproved { .. })
    ));

    // 2. Owner approves disclosure proposal in SQLite (`approve_once` + non_recallable_acknowledged = 1).
    sqlx::query(
        "UPDATE disclosure_proposals
         SET status = 'approved',
             decision = 'approve_once',
             decider_principal_id = ?,
             decision_policy_version = 1,
             non_recallable_acknowledged = 1,
             decided_at = '2026-12-22T21:04:00Z',
             revision = revision + 1,
             updated_at = '2026-12-22T21:04:00Z'
         WHERE disclosure_id = ?",
    )
    .bind(TEST_OWNER_ID)
    .bind(disclosure_id)
    .execute(&pool)
    .await
    .unwrap();

    // 3. Mismatched audience scope (`RoomAllParticipants` != approved `RoomMembers`) stays OwnerOnly!
    let mut req_wrong_audience = default_request(now, mandate);
    req_wrong_audience.target_audience = DisclosureAudienceScope::RoomAllParticipants;
    req_wrong_audience.disclosure_id = Some(disclosure_id.to_string());
    let res_wrong_aud = orchestrator.convene(req_wrong_audience).await.unwrap();
    assert_eq!(res_wrong_aud.visibility, PublicationVisibility::OwnerOnly);
    assert!(!res_wrong_aud.room_published);
    assert!(matches!(
        res_wrong_aud
            .pending_disclosure
            .as_ref()
            .and_then(|p| p.denial_reason.as_ref()),
        Some(DisclosureDenial::AudienceMismatch { .. })
    ));

    // 3b. Out-of-range policy_version (> i64::MAX) fails closed with PolicyVersionMismatch.
    let overflow_err = terminalq_live::disclosure::DisclosureVerifier::verify_approval(
        verifier.as_ref(),
        &DisclosureCheckRequest {
            disclosure_id: disclosure_id.to_string(),
            owner_principal_id: PrincipalId::parse(TEST_OWNER_ID).unwrap(),
            requester_bot_id: BotId::parse("bot_nw_atlas").unwrap(),
            source_binding_id: TEST_BINDING_ID.to_string(),
            source_run_id: expected_run_id.clone(),
            destination_room_id: RoomId::parse(TEST_ROOM_ID).unwrap(),
            audience_scope: DisclosureAudienceScope::RoomMembers,
            proposed_summary: expected_summary.clone(),
            content_sha256: expected_sha.clone(),
            policy_version: u64::MAX,
            now,
        },
    )
    .await
    .expect_err("u64::MAX policy_version must fail closed");
    assert!(matches!(
        overflow_err,
        DisclosureDenial::PolicyVersionMismatch { .. }
    ));

    // 4. Exact matching canonical payload summary, audience, binding, grants, and invocation publishes to room!
    let mut req_approved = default_request(now, mandate);
    req_approved.disclosure_id = Some(disclosure_id.to_string());
    let res_approved = orchestrator.convene(req_approved).await.unwrap();
    assert_eq!(
        res_approved.visibility,
        PublicationVisibility::RoomPublished
    );
    assert!(res_approved.room_published);
    let approval = res_approved
        .disclosure_approval
        .as_ref()
        .expect("verified approval attached");
    assert_eq!(approval.disclosure_id, disclosure_id);
    assert_eq!(approval.decider_principal_id, TEST_OWNER_ID);
    assert_eq!(approval.content_sha256, expected_sha);

    // 5. F11: Close and REOPEN the managed v6 SQLite store via `open_local(&db_path, false)` to
    //    prove SqliteDisclosureVerifier NEVER polluted the v6 schema, then replay the same
    //    single-use disclosure_id on a fresh verifier instance and confirm AlreadyConsumed!
    pool.close().await;
    let reopened_pool = open_local(&db_path, false)
        .await
        .expect("managed v6 terminalq-store must reopen cleanly without schema mismatch");
    let restarted_verifier = Arc::new(
        SqliteDisclosureVerifier::open_with_consumption_db(reopened_pool, &consumption_db_path)
            .await
            .expect("reopen separate consumption ledger DB"),
    );
    let restarted_barrier = Arc::new(DisclosureBarrier::new(
        Arc::clone(&runtime_bus),
        restarted_verifier,
    ));
    let restarted_orch = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&server.endpoint_url, TEST_MODEL_ID),
        restarted_barrier,
    )
    .unwrap();
    let mut req_replay = default_request(now, mandate);
    req_replay.disclosure_id = Some(disclosure_id.to_string());
    let res_replay = restarted_orch.convene(req_replay).await.unwrap();
    assert_eq!(res_replay.visibility, PublicationVisibility::OwnerOnly);
    assert!(!res_replay.room_published);
    assert!(matches!(
        res_replay
            .pending_disclosure
            .as_ref()
            .and_then(|p| p.denial_reason.as_ref()),
        Some(DisclosureDenial::AlreadyConsumed { .. })
    ));

    // 6. Tampering ONLY with lede.headline or VIGIL's private dispatch summary invalidates the canonical digest!
    let mut tampered_lede = res_approved.lede.clone();
    tampered_lede.headline = "Tampered headline exposing extra holdings".to_string();
    assert_ne!(
        compute_disclosure_content_sha256(&canonical_disclosure_payload_summary(
            &tampered_lede,
            &res_approved.dispatches,
        )),
        expected_sha
    );
    let mut tampered_dispatches = res_approved.dispatches.clone();
    tampered_dispatches[1].summary = "Tampered VIGIL summary".to_string();
    assert_ne!(
        compute_disclosure_content_sha256(&canonical_disclosure_payload_summary(
            &res_approved.lede,
            &tampered_dispatches,
        )),
        expected_sha
    );

    // 7. Direct summary tamper test against InMemoryDisclosureVerifier confirms summary mismatch fails closed.
    let mem_verifier = InMemoryDisclosureVerifier::new();
    mem_verifier.insert(InMemoryDisclosureRecord {
        disclosure_id: "dsc_mem_01".to_string(),
        owner_principal_id: PrincipalId::parse(TEST_OWNER_ID).unwrap(),
        requester_bot_id: BotId::parse("bot_nw_atlas").unwrap(),
        source_binding_id: TEST_BINDING_ID.to_string(),
        source_run_id: expected_run_id.clone(),
        destination_room_id: RoomId::parse(TEST_ROOM_ID).unwrap(),
        audience_scope: DisclosureAudienceScope::RoomMembers,
        proposed_summary: expected_summary,
        content_sha256: expected_sha,
        policy_version: 1,
        approved: true,
        non_recallable_acknowledged: true,
        decider_principal_id: Some(PrincipalId::parse(TEST_OWNER_ID).unwrap()),
        expires_at: utc("2026-12-22T22:00:00Z"),
        consumed: false,
    });
    let tampered = "AAPL at $200.00 sits at 22.0% (tampered summary).";
    let err = terminalq_live::disclosure::DisclosureVerifier::verify_and_consume_approval(
        &mem_verifier,
        &DisclosureCheckRequest {
            disclosure_id: "dsc_mem_01".to_string(),
            owner_principal_id: PrincipalId::parse(TEST_OWNER_ID).unwrap(),
            requester_bot_id: BotId::parse("bot_nw_atlas").unwrap(),
            source_binding_id: TEST_BINDING_ID.to_string(),
            source_run_id: expected_run_id,
            destination_room_id: RoomId::parse(TEST_ROOM_ID).unwrap(),
            audience_scope: DisclosureAudienceScope::RoomMembers,
            proposed_summary: tampered.to_string(),
            content_sha256: compute_disclosure_content_sha256(tampered),
            policy_version: 1,
            now,
        },
    )
    .await
    .expect_err("tampered summary must be rejected");
    assert!(matches!(
        err,
        DisclosureDenial::SummaryOrDigestMismatch { .. }
    ));
}

#[tokio::test]
async fn mid_run_service_binding_and_room_membership_revocations_block_calls_and_publication() {
    let now = utc("2026-12-22T21:05:00Z");

    // 1. Mid-run ServiceBinding revocation during VIGIL immediately stops ATLAS & publication.
    let runtime_bus = RuntimeRevocationBus::new();
    runtime_bus
        .register_service_binding(ServiceBindingRegistration {
            binding_id: TEST_BINDING_ID.to_string(),
            owner_principal_id: PrincipalId::parse(TEST_OWNER_ID).unwrap(),
            account_ref: AccountRef::parse("acct_local_book_01").unwrap(),
            policy_version: 1,
        })
        .unwrap();

    let bus_for_server = Arc::clone(&runtime_bus);
    let server = LoopbackAnvilReplayServer::start(Arc::new(move |agent, _attempt, _req| {
        if agent == "VIGIL" {
            // Revoke the ServiceBinding mid-run while VIGIL is executing!
            let _ = bus_for_server.revoke_service_binding(TEST_BINDING_ID, now);
        }
        chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, false))
    }))
    .await;

    let barrier = Arc::new(DisclosureBarrier::new(
        Arc::clone(&runtime_bus),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let orchestrator = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&server.endpoint_url, TEST_MODEL_ID),
        barrier,
    )
    .unwrap();

    let mandate = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);
    let err = orchestrator
        .convene(default_request(now, mandate))
        .await
        .expect_err("mid-run binding revocation must block immediately");
    assert!(matches!(err, OrchestrationError::Revoked { .. }));
    // ATLAS must NEVER be invoked after mid-run revocation.
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|r| r.agent == "ATLAS")
            .count(),
        0
    );

    // 2. Room membership removal blocks pre-execution with ZERO LLM calls.
    let bus2 = RuntimeRevocationBus::new();
    let _ = bus2.remove_room_member(
        &RoomId::parse(TEST_ROOM_ID).unwrap(),
        &PrincipalId::parse(TEST_OWNER_ID).unwrap(),
        now,
    );
    let zero_server = LoopbackAnvilReplayServer::start(Arc::new(|agent, _attempt, _req| {
        chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, false))
    }))
    .await;
    let barrier2 = Arc::new(DisclosureBarrier::new(
        Arc::clone(&bus2),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let orch2 = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&zero_server.endpoint_url, TEST_MODEL_ID),
        barrier2,
    )
    .unwrap();
    let err2 = orch2
        .convene(default_request(now, mandate))
        .await
        .expect_err("removed room member must fail pre-execution");
    assert!(matches!(err2, OrchestrationError::Revoked { .. }));
    assert!(zero_server.requests().is_empty());

    // 3. Revocation on attached live cache RevocationBus also blocks immediately with zero LLM calls.
    let bus3 = RuntimeRevocationBus::new();
    let live_cache_bus = LiveCacheRevocationBus::new();
    live_cache_bus.revoke_service_binding(TEST_BINDING_ID, now);
    let barrier3 = Arc::new(
        DisclosureBarrier::new(Arc::clone(&bus3), Arc::new(DenyAllDisclosureVerifier))
            .with_live_cache_bus(live_cache_bus),
    );
    let orch3 = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&zero_server.endpoint_url, TEST_MODEL_ID),
        barrier3,
    )
    .unwrap();
    let err3 = orch3
        .convene(default_request(now, mandate))
        .await
        .expect_err("live cache bus revocation must block immediately");
    assert!(matches!(err3, OrchestrationError::Revoked { .. }));
    assert!(zero_server.requests().is_empty());
}

#[tokio::test]
async fn live_versioned_mandate_rebriefing_reuses_fresh_cached_envelopes_and_preserves_prior_versions()
 {
    let now_v1 = utc("2026-12-22T21:05:00Z");
    let now_v2 = utc("2026-12-22T21:06:00Z");

    let server = LoopbackAnvilReplayServer::start(Arc::new(|agent, _attempt, req| {
        let user_content = req["messages"][1]["content"].as_str().unwrap_or("");
        let is_active = user_content.contains("risk_band=active");
        chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, is_active))
    }))
    .await;

    let runtime_bus = RuntimeRevocationBus::new();
    runtime_bus
        .register_service_binding(ServiceBindingRegistration {
            binding_id: TEST_BINDING_ID.to_string(),
            owner_principal_id: PrincipalId::parse(TEST_OWNER_ID).unwrap(),
            account_ref: AccountRef::parse("acct_local_book_01").unwrap(),
            policy_version: 1,
        })
        .unwrap();

    let barrier = Arc::new(DisclosureBarrier::new(
        Arc::clone(&runtime_bus),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let orchestrator = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&server.endpoint_url, TEST_MODEL_ID),
        barrier,
    )
    .unwrap();

    let room_id = RoomId::parse(TEST_ROOM_ID).unwrap();
    let mut history = LiveBriefingHistory::new(&room_id);

    // Version 1: Balanced (15% cap -> AAPL 22.0% breaches by 7.0 pts, trim $7,000).
    let balanced = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);
    let res_v1 = orchestrator
        .rebrief_for_mandate(&mut history, default_request(now_v1, balanced), balanced)
        .await
        .expect("v1 balanced convening succeeds");
    // F05: Initial v1 run with fresh LiveFetch envelopes preserves LiveFetch provenance
    // and must NOT falsely report them as CacheHit!
    assert!(
        res_v1.reused_cached_evidence_ids.is_empty(),
        "initial v1 LiveFetch run must not falsely promote envelopes to CacheHit"
    );
    assert_eq!(history.all_versions().len(), 1);
    assert_eq!(history.current().unwrap().version, 1);
    assert_eq!(
        history.current().unwrap().status,
        LiveBriefingStatus::Current
    );
    assert!(history.current().unwrap().supersedes.is_none());

    // Version 2: Active (22% cap -> AAPL 22.0% clears cap), reusing fresh cached envelopes
    // retrieved at `now_v1` (60s ago, within DEFAULT_QUOTE_CACHE_TTL = 60s)!
    let active = MandateConfig::new(RiskBand::Active, Horizon::TenYear, Coverage::Us);
    let mut req_v2 = default_request(now_v2, balanced);
    req_v2.observations = sample_observations(now_v1);
    req_v2.turn_id = TurnId::parse("turn_live_02").unwrap();
    let res_v2 = orchestrator
        .rebrief_for_mandate(&mut history, req_v2, active)
        .await
        .expect("v2 active mandate re-briefing succeeds");

    // Fresh cached envelopes reused (zero refetches needed).
    assert!(
        res_v2
            .reused_cached_evidence_ids
            .contains(&"ev_quote_aapl_primary".to_string())
    );
    assert!(
        res_v2
            .reused_cached_evidence_ids
            .contains(&"ev_fred_dgs10".to_string())
    );
    assert!(
        res_v2
            .reused_cached_evidence_ids
            .contains(&"ev_sec_aapl_10k".to_string())
    );

    // F05 cache-TTL check: a quote retrieved 120s ago exceeds DEFAULT_QUOTE_CACHE_TTL (60s)
    // even while still inside DEFAULT_QUOTE_FRESHNESS_WINDOW (900s), so it must NOT be
    // reported as a fresh CacheHit!
    let now_v2_ttl_expired = utc("2026-12-22T21:07:01Z");
    let mut req_v2_ttl = default_request(now_v2_ttl_expired, active);
    req_v2_ttl.observations = sample_observations(now_v1);
    req_v2_ttl.turn_id = TurnId::parse("turn_live_02_ttl").unwrap();
    let mut ttl_hist = LiveBriefingHistory::new(&room_id);
    let _ = orchestrator
        .rebrief_for_mandate(&mut ttl_hist, default_request(now_v1, balanced), balanced)
        .await
        .expect("seed ttl_hist v1");
    let res_ttl = orchestrator
        .rebrief_for_mandate(&mut ttl_hist, req_v2_ttl, active)
        .await
        .expect("v2 with expired quote cache TTL still convenes with downgraded quote");
    assert!(
        !res_ttl
            .reused_cached_evidence_ids
            .contains(&"ev_quote_aapl_primary".to_string()),
        "quote older than DEFAULT_QUOTE_CACHE_TTL (60s) must NOT be reported as CacheHit"
    );

    // F05 brand-new v2 LiveFetch check: when v2 carries a freshly re-fetched quote
    // (`retrieved_at == now_v2`, not matching v1's prior fetch), it MUST preserve
    // `LiveFetch` provenance and NOT be reported as `CacheHit`!
    let mut req_v2_fresh_fetch = default_request(now_v2, active);
    req_v2_fresh_fetch.observations = sample_observations(now_v1);
    req_v2_fresh_fetch.observations.quotes[0].retrieved_at = now_v2;
    req_v2_fresh_fetch.turn_id = TurnId::parse("turn_live_02_fresh_fetch").unwrap();
    let mut fresh_fetch_hist = LiveBriefingHistory::new(&room_id);
    let _ = orchestrator
        .rebrief_for_mandate(
            &mut fresh_fetch_hist,
            default_request(now_v1, balanced),
            balanced,
        )
        .await
        .expect("seed fresh_fetch_hist v1");
    let res_fresh_fetch = orchestrator
        .rebrief_for_mandate(&mut fresh_fetch_hist, req_v2_fresh_fetch, active)
        .await
        .expect("v2 with newly refetched quote succeeds");
    assert!(
        !res_fresh_fetch
            .reused_cached_evidence_ids
            .contains(&"ev_quote_aapl_primary".to_string()),
        "brand-new v2 LiveFetch quote must NOT be promoted to CacheHit"
    );
    assert!(
        res_fresh_fetch
            .reused_cached_evidence_ids
            .contains(&"ev_fred_dgs10".to_string()),
        "genuinely prior-fetched FRED envelope from v1 IS reused as CacheHit"
    );

    // F01 (Round 4): Cross-partition re-briefing (policy_version 1 -> 2 in the same room)
    // must NOT promote v1's LiveFetch envelopes to CacheHit, and serialized history JSON
    // must remain deterministic (`BTreeSet<ObservedFetchRecord>`).
    let mut req_v2_cross_partition = default_request(now_v2, active);
    req_v2_cross_partition.observations = sample_observations(now_v1);
    req_v2_cross_partition.policy_version = 2;
    req_v2_cross_partition.turn_id = TurnId::parse("turn_live_02_cross_part").unwrap();
    let res_cross_part = orchestrator
        .rebrief_for_mandate(&mut fresh_fetch_hist, req_v2_cross_partition, active)
        .await
        .expect("cross-partition v2 re-briefing succeeds with LiveFetch preserved");
    assert!(
        res_cross_part.reused_cached_evidence_ids.is_empty(),
        "cross-partition policy_version bump must NOT promote prior partition LiveFetch to CacheHit"
    );
    assert!(serde_json::to_string(&fresh_fetch_hist).is_ok());

    // F01 (Round 4): StaleCache envelopes must NEVER be recorded into observed_fetches!
    let mut stale_cache_hist = LiveBriefingHistory::new(&room_id);
    let mut req_stale_cache = default_request(now_v1, balanced);
    req_stale_cache.observations.quotes[0].cache_status = EvidenceCacheStatus::StaleCache;
    let _ = orchestrator
        .rebrief_for_mandate(&mut stale_cache_hist, req_stale_cache, balanced)
        .await
        .expect("v1 with StaleCache quote succeeds");
    assert!(
        !stale_cache_hist
            .observed_fetches()
            .iter()
            .any(|rec| rec.evidence_id == "ev_quote_aapl_primary"),
        "StaleCache envelopes must not be recorded into observed_fetches"
    );

    // History preserves v1 verbatim (Superseded) and links v2 -> supersedes v1!
    assert_eq!(history.all_versions().len(), 2);
    let v1 = history.version(1).expect("v1 preserved");
    let v2 = history.version(2).expect("v2 current");
    assert_eq!(v1.status, LiveBriefingStatus::Superseded);
    assert_eq!(v1.mandate, balanced);
    assert_eq!(v1.briefing_id, res_v1.briefing_id);
    assert_eq!(v1.lede.verdict_code, "trim_to_cap");

    assert_eq!(v2.status, LiveBriefingStatus::Current);
    assert_eq!(v2.mandate, active);
    assert_eq!(v2.briefing_id, res_v2.briefing_id);
    assert_eq!(v2.supersedes.as_deref(), Some(v1.briefing_id.as_str()));
    assert_eq!(v2.lede.verdict_code, "hold_active");

    // Version 3 after ServiceBinding revocation is blocked immediately without corrupting history.
    let _ = runtime_bus.revoke_service_binding(TEST_BINDING_ID, now_v2);
    let mut req_v3 = default_request(now_v2, active);
    req_v3.turn_id = TurnId::parse("turn_live_03").unwrap();
    let err_v3 = orchestrator
        .rebrief_for_mandate(
            &mut history,
            req_v3,
            MandateConfig::new(RiskBand::Conservative, Horizon::FiveYear, Coverage::Us),
        )
        .await
        .expect_err("post-revocation re-briefing must fail immediately");
    assert!(matches!(err_v3, OrchestrationError::Revoked { .. }));
    assert_eq!(history.all_versions().len(), 2);
    assert_eq!(history.current().unwrap().version, 2);
}

#[test]
fn numeric_extractor_masks_dates_ids_and_forms_while_capturing_quantitative_claims() {
    let now = utc("2026-12-22T21:05:00Z");
    let obs = sample_observations(now);
    let ledger = terminalq_live::conflict_ledger::aggregate_conflict_ledger(
        &obs,
        &ConflictLedgerConfig::default(),
        now,
    )
    .unwrap();
    let mandate = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);
    let auth = terminalq_live::grounding::GroundingAuthority::from_live_context(
        &obs, &ledger, mandate, None, false,
    )
    .unwrap();

    let text = "Per ev_sec_aapl_10k (10-K filed 2026-11-01, CIK 0000320193, accession 0000320193-26-000010, Q4 FY2026), DGS10 is 4.32%, AAPL is $200.00 (+50 bps), and cap is 15%.";
    let tokens = extract_numeric_tokens(text, &auth);
    let summary: Vec<(NumericUnit, f64)> = tokens.iter().map(|t| (t.unit, t.value)).collect();
    assert_eq!(
        summary,
        vec![
            (NumericUnit::Percent, 4.32),
            (NumericUnit::Currency, 200.0),
            (NumericUnit::BasisPoints, 50.0),
            (NumericUnit::Percent, 15.0),
        ]
    );
}

#[tokio::test]
async fn non_portfolio_specialist_citing_private_portfolio_evidence_fails_grounding() {
    let now = utc("2026-12-22T21:05:00Z");
    let server = LoopbackAnvilReplayServer::start(Arc::new(|agent, _attempt, _req| {
        if agent == "MARA" {
            // MARA tries to cite the private portfolio evidence ID on both attempts.
            chat_completion_ok(
                TEST_MODEL_ID,
                json!({
                    "summary": "DGS10 is 4.32% and private book ev_live_portfolio_01 is exposed.",
                    "observations": ["FRED DGS10 latest yield is 4.32%."],
                    "interpretations": ["STANCE: neutral"],
                    "citations": ["ev_fred_dgs10", TEST_PORTFOLIO_EVIDENCE_ID]
                }),
            )
        } else {
            chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, false))
        }
    }))
    .await;

    let barrier = Arc::new(DisclosureBarrier::new(
        RuntimeRevocationBus::new(),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let orchestrator = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&server.endpoint_url, TEST_MODEL_ID)
            .with_per_agent_timeout(Duration::from_secs(10)),
        barrier,
    )
    .unwrap();
    let mandate = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);
    let err = orchestrator
        .convene(default_request(now, mandate))
        .await
        .expect_err("MARA referencing private portfolio evidence must fail grounding");

    match err {
        OrchestrationError::StrictCompletionFailed { failed_agents, .. } => {
            assert_eq!(failed_agents.len(), 1);
            assert_eq!(failed_agents[0].agent, NightWireAgent::Mara);
            assert!(failed_agents[0].discrepancies.iter().any(|d| matches!(
                d,
                GroundingDiscrepancy::PrivateEvidenceLeak {
                    agent: NightWireAgent::Mara,
                    citation
                } if citation == TEST_PORTFOLIO_EVIDENCE_ID
            )));
        }
        other => panic!("expected StrictCompletionFailed, got {other:?}"),
    }
}

#[tokio::test]
async fn malformed_json_repair_multibyte_utf8_directives_and_rebrief_room_guard() {
    let now = utc("2026-12-22T21:05:00Z");
    let server = LoopbackAnvilReplayServer::start(Arc::new(|agent, attempt, _req| {
        if agent == "MARA" && attempt == 1 {
            // Malformed non-JSON content on attempt 1 triggers MalformedSchemaOutput repair retry.
            (
                200,
                json!({
                    "id": "chatcmpl_malformed",
                    "object": "chat.completion",
                    "model": TEST_MODEL_ID,
                    "choices": [{
                        "index": 0,
                        "finish_reason": "stop",
                        "message": { "role": "assistant", "content": "not valid json {{" }
                    }]
                }),
            )
        } else if agent == "VIGIL" {
            // Exercise multi-byte UTF-8 leading chars ("—", "≈", "−") in interpretations & negative trim delta.
            chat_completion_ok(
                TEST_MODEL_ID,
                json!({
                    "summary": "AAPL at 22.0% breaches the 15% cap by 7.0 pts (trim ≈ −$7,000).",
                    "observations": [
                        "Live book total value is $100,000.00; AAPL is 22.0% ($22,000.00)."
                    ],
                    "interpretations": [
                        "— Multi-byte em-dash line shorter and longer than directive prefixes.",
                        "≈\u{00A0}−$7,000 cap trim required under Balanced 15% cap.",
                        "STANCE: challenges",
                        "DISSENT: true"
                    ],
                    "citations": [TEST_PORTFOLIO_EVIDENCE_ID, "ev_quote_aapl_primary"]
                }),
            )
        } else {
            chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, false))
        }
    }))
    .await;

    let barrier = Arc::new(DisclosureBarrier::new(
        RuntimeRevocationBus::new(),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let orchestrator = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&server.endpoint_url, TEST_MODEL_ID),
        barrier,
    )
    .unwrap();
    let mandate = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);

    let result = orchestrator
        .convene(default_request(now, mandate))
        .await
        .expect("MARA malformed JSON should recover on repair retry and UTF-8 VIGIL should ground");
    let mara_receipt = result
        .agent_receipts
        .iter()
        .find(|r| r.agent == NightWireAgent::Mara)
        .unwrap();
    assert_eq!(mara_receipt.attempts, 2);
    assert!(mara_receipt.repair_retry_used);

    // Re-briefing rejects mismatched room_id fail-closed.
    let other_room = RoomId::parse("rm_other_room_99").unwrap();
    let mut wrong_history = LiveBriefingHistory::new(&other_room);
    let err = orchestrator
        .rebrief_for_mandate(&mut wrong_history, default_request(now, mandate), mandate)
        .await
        .expect_err("mismatched room history must fail closed");
    assert!(matches!(err, OrchestrationError::InvalidRequest { .. }));
}

#[tokio::test]
async fn review_regressions_non_owner_room_removal_stale_rebrief_scalar_and_dissent_hardening() {
    let now = utc("2026-12-22T21:05:00Z");

    // 1. F04: Removing a non-owner room member mid-run blocks room publication WITHOUT burning approval.
    let runtime_bus = RuntimeRevocationBus::new();
    let mem_verifier = Arc::new(InMemoryDisclosureVerifier::new());
    let server = LoopbackAnvilReplayServer::start(Arc::new(|agent, _attempt, _req| {
        chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, false))
    }))
    .await;
    let barrier = Arc::new(DisclosureBarrier::new(
        Arc::clone(&runtime_bus),
        mem_verifier.clone(),
    ));
    let orch = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&server.endpoint_url, TEST_MODEL_ID),
        Arc::clone(&barrier),
    )
    .unwrap();
    let mandate = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);
    let preview = orch.convene(default_request(now, mandate)).await.unwrap();
    let req_info = preview.pending_disclosure.as_ref().unwrap();
    mem_verifier.insert(InMemoryDisclosureRecord {
        disclosure_id: "dsc_non_owner_01".to_string(),
        owner_principal_id: PrincipalId::parse(TEST_OWNER_ID).unwrap(),
        requester_bot_id: BotId::parse("bot_nw_atlas").unwrap(),
        source_binding_id: TEST_BINDING_ID.to_string(),
        source_run_id: req_info.source_run_id.clone(),
        destination_room_id: RoomId::parse(TEST_ROOM_ID).unwrap(),
        audience_scope: DisclosureAudienceScope::RoomMembers,
        proposed_summary: req_info.proposed_summary.clone(),
        content_sha256: req_info.content_sha256.clone(),
        policy_version: 1,
        approved: true,
        non_recallable_acknowledged: true,
        decider_principal_id: Some(PrincipalId::parse(TEST_OWNER_ID).unwrap()),
        expires_at: utc("2026-12-22T22:00:00Z"),
        consumed: false,
    });
    // Non-owner guest removed from room after enqueued_epoch=1 -> blocks publication!
    let _ = runtime_bus.remove_room_member(
        &RoomId::parse(TEST_ROOM_ID).unwrap(),
        &PrincipalId::parse("usr_guest_removed").unwrap(),
        now,
    );
    let mut req_after_guest_removal = default_request(now, mandate);
    req_after_guest_removal.disclosure_id = Some("dsc_non_owner_01".to_string());
    let err = orch
        .convene(req_after_guest_removal)
        .await
        .expect_err("non-owner room member removal must block room publication");
    assert!(matches!(err, OrchestrationError::Revoked { .. }));
    // Confirm the single-use approval was NOT burned when blocked by revocation!
    let still_unconsumed = terminalq_live::disclosure::DisclosureVerifier::verify_approval(
        mem_verifier.as_ref(),
        &DisclosureCheckRequest {
            disclosure_id: "dsc_non_owner_01".to_string(),
            owner_principal_id: PrincipalId::parse(TEST_OWNER_ID).unwrap(),
            requester_bot_id: BotId::parse("bot_nw_atlas").unwrap(),
            source_binding_id: TEST_BINDING_ID.to_string(),
            source_run_id: req_info.source_run_id.clone(),
            destination_room_id: RoomId::parse(TEST_ROOM_ID).unwrap(),
            audience_scope: DisclosureAudienceScope::RoomMembers,
            proposed_summary: req_info.proposed_summary.clone(),
            content_sha256: req_info.content_sha256.clone(),
            policy_version: 1,
            now,
        },
    )
    .await;
    assert!(still_unconsumed.is_ok());

    // 2. F05: rebrief_for_mandate downgrades expired quote envelopes to Stale instead of marking CacheHit.
    let later = utc("2026-12-23T05:00:00Z"); // 8 hours after 21:00 obs -> quote exceeds 15m window
    let mut stale_req = default_request(later, mandate);
    stale_req.turn_id = TurnId::parse("turn_stale_check").unwrap();
    let fresh_bus = RuntimeRevocationBus::new();
    let fresh_barrier = Arc::new(DisclosureBarrier::new(
        fresh_bus,
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let stale_orch = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&server.endpoint_url, TEST_MODEL_ID),
        fresh_barrier,
    )
    .unwrap();
    let mut stale_hist = LiveBriefingHistory::new(&RoomId::parse(TEST_ROOM_ID).unwrap());
    let stale_res = stale_orch
        .rebrief_for_mandate(&mut stale_hist, stale_req, mandate)
        .await
        .expect("rebrief succeeds with stale quote downgraded");
    assert!(
        !stale_res
            .reused_cached_evidence_ids
            .contains(&"ev_quote_aapl_primary".to_string()),
        "expired quote must NOT be reported as a fresh CacheHit"
    );

    // 3. F06/F07: Strict unit-aware Scalar, $-less demo total, FRED non-percent index, uppercase EV_,
    //    lowercase $95.4b, hyphenated cap-29.9%, and bare non-calendar 2025.
    let mut obs = sample_observations(now);
    obs.macro_series.push(EvidenceEnvelope {
        evidence_id: "ev_fred_dtwexbgs".to_string(),
        provider_id: "fred_macro".to_string(),
        provider_kind: LiveProviderKind::MacroFred,
        source_name: "FRED".to_string(),
        source_kind: EvidenceSourceKind::MarketData,
        locator: "https://fred.example.test/series/observations".to_string(),
        query: "series_id=DTWEXBGS".to_string(),
        observation_time: Some(utc("2026-12-22T21:00:00Z")),
        retrieved_at: now,
        freshness_status: EvidenceFreshnessStatus::Fresh,
        cache_status: EvidenceCacheStatus::LiveFetch,
        staleness_seconds: Some(300),
        diagnostic_code: None,
        diagnostic_summary: None,
        payload: Some(FredSeriesPayload {
            series_id: "DTWEXBGS".to_string(),
            units: Some("Index Jan 2006=100".to_string()),
            frequency: Some("Daily".to_string()),
            observation_time: utc("2026-12-22T21:00:00Z"),
            latest_value: 105.20,
            observations: vec![FredObservation {
                date: NaiveDate::from_ymd_opt(2026, 12, 22).unwrap(),
                value: 105.20,
                realtime_start: None,
                realtime_end: None,
            }],
        }),
    });
    let ledger = terminalq_live::conflict_ledger::aggregate_conflict_ledger(
        &obs,
        &ConflictLedgerConfig::default(),
        now,
    )
    .unwrap();
    let auth = terminalq_live::grounding::GroundingAuthority::from_live_context(
        &obs, &ledger, mandate, None, false,
    )
    .unwrap();

    // Unitless scalar 15.0 must NOT match 15% cap; non-percent FRED 105.20 must NOT authorize 105.20%.
    assert!(auth.find_matching_fact(15.0, NumericUnit::Scalar).is_none());
    assert!(
        auth.find_matching_fact(105.20, NumericUnit::Scalar)
            .is_some()
    );
    assert!(
        auth.find_matching_fact(105.20, NumericUnit::Percent)
            .is_none()
    );

    // Bare 121,890.05 (no $), uppercase EV_INVENTED_99, hyphenated cap-29.9%, and bare 2025 all caught!
    let bad_draft = terminalq_live::prompts::parse_dispatch_draft_from_contribution(
        NightWireAgent::Mara,
        &json!({
            "summary": "Book 121,890.05 violates cap-29.9% per EV_INVENTED_99 with 2025 shares and $95.4b rev.",
            "observations": ["DTWEXBGS is 105.20%."],
            "interpretations": ["STANCE: neutral"],
            "citations": ["ev_fred_dtwexbgs"]
        }),
        false,
        None,
    )
    .unwrap();
    let rep = validate_dispatch_draft(&bad_draft, &auth);
    assert!(!rep.passed);
    assert!(rep.discrepancies.iter().any(|d| matches!(
        d,
        GroundingDiscrepancy::SyntheticFallbackLeak { marker, .. } if marker == "121,890.05"
    )));
    assert!(rep.discrepancies.iter().any(|d| matches!(
        d,
        GroundingDiscrepancy::InventedCitation { citation } if citation == "EV_INVENTED_99"
    )));
    assert!(rep.discrepancies.iter().any(|d| matches!(
        d,
        GroundingDiscrepancy::UngroundedNumber { raw_token, .. } if raw_token == "29.9%"
    )));
    assert!(rep.discrepancies.iter().any(|d| matches!(
        d,
        GroundingDiscrepancy::UngroundedNumber { raw_token, .. } if raw_token == "2025"
    )));
    assert!(rep.discrepancies.iter().any(|d| matches!(
        d,
        GroundingDiscrepancy::UngroundedNumber { raw_token, .. } if raw_token == "105.20%"
    )));
    // Confirm lowercase "$95.4b" matched authorized revenue_estimate (95_400_000_000.0) cleanly!
    assert!(
        rep.verified_numbers
            .iter()
            .any(|v| v.raw_token == "$95.4b" && v.unit == NumericUnit::Currency)
    );

    // 4. F08: Contradictory STANCE/DISSENT, vlt_ in VERDICT_CODE, and "DISSENT: false" / "VIGIL concurs" rejected!
    let contra = terminalq_live::prompts::parse_dispatch_draft_from_contribution(
        NightWireAgent::Vigil,
        &json!({
            "summary": "Contradictory directives.",
            "observations": ["AAPL is $200.00."],
            "interpretations": ["STANCE: challenges", "DISSENT: false"],
            "citations": ["ev_quote_aapl_primary"]
        }),
        false,
        None,
    );
    assert!(contra.is_err());

    let vlt_code = terminalq_live::prompts::parse_lede_draft_from_contribution(
        &json!({
            "summary": "AAPL is $200.00.",
            "observations": ["AAPL is $200.00."],
            "interpretations": ["VERDICT_CODE: vlt_leaked_secret_01"],
            "citations": ["ev_quote_aapl_primary"]
        }),
        false,
        None,
    );
    assert!(vlt_code.is_err());

    let dissent_dispatch = terminalq_live::prompts::parse_dispatch_draft_from_contribution(
        NightWireAgent::Vigil,
        &json!({
            "summary": "AAPL is $200.00.",
            "observations": ["AAPL is $200.00."],
            "interpretations": ["STANCE: challenges", "DISSENT: true"],
            "citations": ["ev_quote_aapl_primary"]
        }),
        false,
        None,
    )
    .unwrap();
    let suppressed_lede = terminalq_live::prompts::parse_lede_draft_from_contribution(
        &json!({
            "summary": "VIGIL concurs with all specialists at $200.00; no dissent recorded.",
            "observations": ["AAPL is $200.00."],
            "interpretations": ["DISSENT: false"],
            "citations": ["ev_quote_aapl_primary"]
        }),
        false,
        None,
    )
    .unwrap();
    assert!(suppressed_lede.dissent_summary.is_none());
    let lede_rep = validate_lede_draft(&suppressed_lede, &auth, &[dissent_dispatch]);
    assert!(lede_rep.discrepancies.iter().any(|d| matches!(
        d,
        GroundingDiscrepancy::SuppressedDissent {
            dissenting_agent: NightWireAgent::Vigil,
            ..
        }
    )));
}

#[tokio::test]
async fn round2_regressions_summary_cap_recreated_barrier_lag_recovery_mid_consume_revocation_dissent_and_vault_redaction()
 {
    let now = utc("2026-12-22T21:05:00Z");
    let mandate = MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us);

    // 1. F12: Private canonical summary > 4000 chars fails closed cleanly (never exceeds v6 schema).
    let mut huge_obs_lines = Vec::new();
    for _ in 0..45 {
        huge_obs_lines.push("AAPL is $200.00 against Balanced 15% cap and $100,000.00 book value with 22.0% weight.".to_string());
    }
    let oversized_lede = terminalq_live::prompts::parse_lede_draft_from_contribution(
        &json!({
            "summary": "AAPL at $200.00 sits at 22.0%.",
            "observations": huge_obs_lines,
            "interpretations": ["HEADLINE: Oversized private summary test"],
            "citations": ["ev_quote_aapl_primary"]
        }),
        true,
        Some(TEST_BINDING_ID.to_string()),
    )
    .unwrap();
    let cap_err = checked_disclosure_payload_summary(&oversized_lede, &[])
        .expect_err("canonical summary > 4000 chars must fail closed");
    match cap_err {
        DisclosureDenial::PayloadExceedsSummaryLimit {
            actual_chars,
            max_chars,
        } => {
            assert!(actual_chars > MAX_DISCLOSURE_PROPOSED_SUMMARY_LEN);
            assert_eq!(max_chars, MAX_DISCLOSURE_PROPOSED_SUMMARY_LEN);
        }
        other => panic!("expected PayloadExceedsSummaryLimit, got {other:?}"),
    }

    // 2. F04: Non-owner room member removed BEFORE DisclosureBarrier is constructed still blocks
    //    stale-epoch requests (`enqueued_epoch < observed_since_epoch`).
    let server = LoopbackAnvilReplayServer::start(Arc::new(|agent, _attempt, _req| {
        chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, false))
    }))
    .await;
    let pre_removed_bus = RuntimeRevocationBus::new();
    let _ = pre_removed_bus.remove_room_member(
        &RoomId::parse(TEST_ROOM_ID).unwrap(),
        &PrincipalId::parse("usr_guest_removed_before_init").unwrap(),
        now,
    );
    let recreated_barrier = Arc::new(DisclosureBarrier::new(
        Arc::clone(&pre_removed_bus),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let recreated_orch = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&server.endpoint_url, TEST_MODEL_ID),
        recreated_barrier,
    )
    .unwrap();
    let mut stale_epoch_req = default_request(now, mandate);
    stale_epoch_req.enqueued_epoch = 1; // older than bus epoch after removal
    let err_recreated = recreated_orch
        .convene(stale_epoch_req)
        .await
        .expect_err("recreated barrier must block requests enqueued before non-owner removal");
    assert!(matches!(err_recreated, OrchestrationError::Revoked { .. }));

    // 3. F13: Broadcast lag (> 256 events) denies stale requests AND recovers for fresh requests!
    let lag_bus = RuntimeRevocationBus::new();
    let lag_barrier = Arc::new(DisclosureBarrier::new(
        Arc::clone(&lag_bus),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    for idx in 0..270 {
        let _ = lag_bus.revoke_service_binding(format!("bnd_unrelated_{idx}"), now);
    }
    let lag_orch = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&server.endpoint_url, TEST_MODEL_ID),
        lag_barrier,
    )
    .unwrap();
    let mut pre_lag_req = default_request(now, mandate);
    pre_lag_req.enqueued_epoch = 1;
    let err_pre_lag = lag_orch
        .convene(pre_lag_req)
        .await
        .expect_err("stale pre-lag request must fail closed");
    assert!(matches!(err_pre_lag, OrchestrationError::Revoked { .. }));

    let mut post_lag_req = default_request(now, mandate);
    post_lag_req.enqueued_epoch = lag_bus.epoch();
    let res_post_lag = lag_orch
        .convene(post_lag_req)
        .await
        .expect("fresh post-lag request must recover cleanly instead of permanent denial");
    assert_eq!(res_post_lag.visibility, PublicationVisibility::OwnerOnly);

    // 4. F14: Revocation occurring DURING async `verify_and_consume_approval` await blocks publication!
    struct PausingVerifier {
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        inner: Arc<InMemoryDisclosureVerifier>,
    }
    impl DisclosureVerifier for PausingVerifier {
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
            let entered = Arc::clone(&self.entered);
            let release = Arc::clone(&self.release);
            let inner = Arc::clone(&self.inner);
            let req = request.clone();
            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
                inner.verify_and_consume_approval(&req).await
            })
        }
    }

    let race_bus = RuntimeRevocationBus::new();
    let inner_mem = Arc::new(InMemoryDisclosureVerifier::new());
    let summary_text = "Bounded private summary for race check.".to_string();
    let summary_sha = compute_disclosure_content_sha256(&summary_text);
    inner_mem.insert(InMemoryDisclosureRecord {
        disclosure_id: "dsc_race_01".to_string(),
        owner_principal_id: PrincipalId::parse(TEST_OWNER_ID).unwrap(),
        requester_bot_id: BotId::parse("bot_nw_atlas").unwrap(),
        source_binding_id: TEST_BINDING_ID.to_string(),
        source_run_id: "turn_race_01:g1".to_string(),
        destination_room_id: RoomId::parse(TEST_ROOM_ID).unwrap(),
        audience_scope: DisclosureAudienceScope::RoomMembers,
        proposed_summary: summary_text.clone(),
        content_sha256: summary_sha.clone(),
        policy_version: 1,
        approved: true,
        non_recallable_acknowledged: true,
        decider_principal_id: Some(PrincipalId::parse(TEST_OWNER_ID).unwrap()),
        expires_at: utc("2026-12-22T22:00:00Z"),
        consumed: false,
    });
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let pausing = Arc::new(PausingVerifier {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        inner: Arc::clone(&inner_mem),
    });
    let race_barrier = Arc::new(DisclosureBarrier::new(Arc::clone(&race_bus), pausing));
    let race_ctx = LiveAccessContext {
        operation_id: "op_race_01".to_string(),
        owner_principal_id: PrincipalId::parse(TEST_OWNER_ID).unwrap(),
        acting_bot_id: BotId::parse("bot_nw_atlas").unwrap(),
        room_id: RoomId::parse(TEST_ROOM_ID).unwrap(),
        service_binding_id: Some(TEST_BINDING_ID.to_string()),
        account_ref: Some(AccountRef::parse("acct_local_book_01").unwrap()),
        grant_id: None,
        required_scopes: BTreeSet::from([ServiceScope::parse("portfolio.read").unwrap()]),
        policy_version: 1,
        enqueued_epoch: race_bus.epoch(),
        now,
    };
    let race_barrier_task = Arc::clone(&race_barrier);
    let eval_handle = tokio::spawn(async move {
        race_barrier_task
            .evaluate_publication(
                &race_ctx,
                true,
                "turn_race_01:g1",
                &summary_text,
                DisclosureAudienceScope::RoomMembers,
                Some("dsc_race_01"),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("evaluate_publication must enter verify_and_consume_approval");
    // Revoke binding while `verify_and_consume_approval` is in flight!
    let _ = race_bus.revoke_service_binding(TEST_BINDING_ID, now);
    release.notify_one();
    let outcome = tokio::time::timeout(Duration::from_secs(5), eval_handle)
        .await
        .expect("evaluate_publication must complete")
        .expect("join evaluate_publication task");
    assert!(
        matches!(outcome, DisclosureGateOutcome::BlockedByRevocation { .. }),
        "revocation during async consume must block publication, got {outcome:?}"
    );

    // 5. F16: Conflicting repeated STANCE / DISSENT directives are rejected fail-closed.
    let dup_dissent = terminalq_live::prompts::parse_dispatch_draft_from_contribution(
        NightWireAgent::Vigil,
        &json!({
            "summary": "AAPL is $200.00.",
            "observations": ["AAPL is $200.00."],
            "interpretations": ["DISSENT: true", "DISSENT: false"],
            "citations": ["ev_quote_aapl_primary"]
        }),
        false,
        None,
    );
    assert!(dup_dissent.is_err());
    let dup_stance = terminalq_live::prompts::parse_dispatch_draft_from_contribution(
        NightWireAgent::Vigil,
        &json!({
            "summary": "AAPL is $200.00.",
            "observations": ["AAPL is $200.00."],
            "interpretations": ["STANCE: challenges", "STANCE: supports"],
            "citations": ["ev_quote_aapl_primary"]
        }),
        false,
        None,
    );
    assert!(dup_stance.is_err());

    // 6. F08: Clause-level dissent verification:
    //    - bare `DISSENT: true` on ATLAS fails SuppressedDissent
    //    - mixed prose ("VIGIL dissents on concentration while MARA concurs on rates") PASSES
    //    - two dissenters (VIGIL + MARA) where ATLAS only names VIGIL fails for MARA
    let obs = sample_observations(now);
    let ledger = terminalq_live::conflict_ledger::aggregate_conflict_ledger(
        &obs,
        &ConflictLedgerConfig::default(),
        now,
    )
    .unwrap();
    let auth = terminalq_live::grounding::GroundingAuthority::from_live_context(
        &obs, &ledger, mandate, None, false,
    )
    .unwrap();
    let vigil_dissent = terminalq_live::prompts::parse_dispatch_draft_from_contribution(
        NightWireAgent::Vigil,
        &json!({
            "summary": "AAPL is $200.00.",
            "observations": ["AAPL is $200.00."],
            "interpretations": ["STANCE: challenges", "DISSENT: true"],
            "citations": ["ev_quote_aapl_primary"]
        }),
        false,
        None,
    )
    .unwrap();
    let mara_dissent = terminalq_live::prompts::parse_dispatch_draft_from_contribution(
        NightWireAgent::Mara,
        &json!({
            "summary": "DGS10 is 4.32%.",
            "observations": ["DGS10 is 4.32%."],
            "interpretations": ["STANCE: challenges", "DISSENT: true"],
            "citations": ["ev_fred_dgs10"]
        }),
        false,
        None,
    )
    .unwrap();

    let bare_true_lede = terminalq_live::prompts::parse_lede_draft_from_contribution(
        &json!({
            "summary": "AAPL is $200.00.",
            "observations": ["AAPL is $200.00."],
            "interpretations": ["DISSENT: true"],
            "citations": ["ev_quote_aapl_primary"]
        }),
        false,
        None,
    )
    .unwrap();
    assert!(bare_true_lede.dissent_summary.is_none());
    let bare_true_rep =
        validate_lede_draft(&bare_true_lede, &auth, std::slice::from_ref(&vigil_dissent));
    assert!(bare_true_rep.discrepancies.iter().any(|d| matches!(
        d,
        GroundingDiscrepancy::SuppressedDissent {
            dissenting_agent: NightWireAgent::Vigil,
            ..
        }
    )));

    let mixed_prose_lede = terminalq_live::prompts::parse_lede_draft_from_contribution(
        &json!({
            "summary": "AAPL is $200.00 and DGS10 is 4.32%.",
            "observations": ["VIGIL dissents on concentration while MARA concurs on rates."],
            "interpretations": ["DISSENT: VIGIL dissents on concentration while MARA concurs on rates."],
            "citations": ["ev_quote_aapl_primary", "ev_fred_dgs10"]
        }),
        false,
        None,
    )
    .unwrap();
    let mixed_rep = validate_lede_draft(
        &mixed_prose_lede,
        &auth,
        std::slice::from_ref(&vigil_dissent),
    );
    assert!(
        mixed_rep.passed,
        "mixed prose acknowledging VIGIL while MARA concurs must pass: {:?}",
        mixed_rep.discrepancies
    );

    let partial_multi_rep = validate_lede_draft(
        &mixed_prose_lede,
        &auth,
        &[vigil_dissent.clone(), mara_dissent.clone()],
    );
    assert!(partial_multi_rep.discrepancies.iter().any(|d| matches!(
        d,
        GroundingDiscrepancy::SuppressedDissent {
            dissenting_agent: NightWireAgent::Mara,
            ..
        }
    )));

    // F08 Round 3 regressions:
    // - Capitalized conjunction ("WHILE") splits cleanly so mixed prose passes.
    // - Negated phrasing ("VIGIL does not dissent" / "no risk") fails SuppressedDissent.
    // - Single-dissenter `dissent_summary` naming a DIFFERENT specialist ("MARA raised a risk note.")
    //   fails SuppressedDissent for VIGIL.
    // - F19: multiple `DISSENT:` lines on LedeDraft are joined instead of overwriting earlier ones.
    let cap_while_lede = terminalq_live::prompts::parse_lede_draft_from_contribution(
        &json!({
            "summary": "AAPL is $200.00 and DGS10 is 4.32%.",
            "observations": ["VIGIL dissents on concentration WHILE MARA concurs on rates."],
            "interpretations": ["DISSENT: VIGIL dissents on concentration WHILE MARA concurs on rates."],
            "citations": ["ev_quote_aapl_primary", "ev_fred_dgs10"]
        }),
        false,
        None,
    )
    .unwrap();
    assert!(
        validate_lede_draft(&cap_while_lede, &auth, std::slice::from_ref(&vigil_dissent)).passed
    );

    let negated_dissent_lede = terminalq_live::prompts::parse_lede_draft_from_contribution(
        &json!({
            "summary": "AAPL is $200.00.",
            "observations": ["VIGIL does not dissent and sees no risk at $200.00."],
            "interpretations": ["DISSENT: VIGIL does not dissent; zero objection noted."],
            "citations": ["ev_quote_aapl_primary"]
        }),
        false,
        None,
    )
    .unwrap();
    let negated_rep = validate_lede_draft(
        &negated_dissent_lede,
        &auth,
        std::slice::from_ref(&vigil_dissent),
    );
    assert!(negated_rep.discrepancies.iter().any(|d| matches!(
        d,
        GroundingDiscrepancy::SuppressedDissent {
            dissenting_agent: NightWireAgent::Vigil,
            ..
        }
    )));

    let wrong_agent_dissent_lede = terminalq_live::prompts::parse_lede_draft_from_contribution(
        &json!({
            "summary": "AAPL is $200.00.",
            "observations": ["AAPL is $200.00."],
            "interpretations": ["DISSENT: MARA raised a risk note on rates."],
            "citations": ["ev_quote_aapl_primary"]
        }),
        false,
        None,
    )
    .unwrap();
    let wrong_agent_rep = validate_lede_draft(
        &wrong_agent_dissent_lede,
        &auth,
        std::slice::from_ref(&vigil_dissent),
    );
    assert!(wrong_agent_rep.discrepancies.iter().any(|d| matches!(
        d,
        GroundingDiscrepancy::SuppressedDissent {
            dissenting_agent: NightWireAgent::Vigil,
            ..
        }
    )));

    let multi_dissent_lines_lede = terminalq_live::prompts::parse_lede_draft_from_contribution(
        &json!({
            "summary": "AAPL is $200.00 and DGS10 is 4.32%.",
            "observations": ["AAPL is $200.00 and DGS10 is 4.32%."],
            "interpretations": [
                "DISSENT: VIGIL challenges single-name concentration.",
                "DISSENT: MARA challenges rate duration risk."
            ],
            "citations": ["ev_quote_aapl_primary", "ev_fred_dgs10"]
        }),
        false,
        None,
    )
    .unwrap();
    assert!(
        validate_lede_draft(
            &multi_dissent_lines_lede,
            &auth,
            &[vigil_dissent.clone(), mara_dissent]
        )
        .passed,
        "multiple DISSENT: lines must be preserved so both VIGIL and MARA are acknowledged"
    );

    // F02 (Round 4 & Round 5): Symmetric negation across ALL 8 markers (including be/have
    // contractions), same-clause retractions ("and abandoned it", "and VIGIL later concurred",
    // "and dropped it"), split retraction clauses ("..., but retracted it.", "no longer objects"),
    // and room-wide consensus even when naming another specialist must fail SuppressedDissent!
    for bypass_text in [
        "DISSENT: VIGIL does not challenge the cap.",
        "DISSENT: VIGIL isn't challenging the cap.",
        "DISSENT: VIGIL does not disagree.",
        "DISSENT: VIGIL recommends no trim.",
        "DISSENT: VIGIL noted zero breach risk.",
        "DISSENT: VIGIL raised a risk note, but retracted it.",
        "DISSENT: VIGIL raised a risk note; however VIGIL later concurred.",
        "DISSENT: VIGIL raised a risk note and abandoned it.",
        "DISSENT: VIGIL raised a risk note and VIGIL later concurred.",
        "DISSENT: VIGIL raised a risk note and dropped it.",
        "DISSENT: VIGIL flagged breach risk, but no longer objects.",
        "DISSENT: VIGIL raised a risk note; unlike MARA, all specialists agree.",
        // Round 6 F01 & F04 regressions:
        "DISSENT: VIGIL raised a risk note, and without hesitation retracted it.",
        "DISSENT: VIGIL did not agree and retracted it.",
        "DISSENT: VIGIL raised a risk note; VIGIL and MARA agree.",
        "DISSENT: VIGIL raised a risk note; MARA and VIGIL agree.",
        // Round 7 F01, F05, F07 regressions:
        "DISSENT: VIGIL raised a risk note, but retracted it immediately.",
        "DISSENT: VIGIL raised a risk note and dropped it today.",
        "DISSENT: VIGIL flagged breach risk, but no longer flags it.",
        "DISSENT: VIGIL raised a risk note; every specialist agrees.",
    ] {
        let bypass_lede = terminalq_live::prompts::parse_lede_draft_from_contribution(
            &json!({
                "summary": "AAPL is $200.00.",
                "observations": ["AAPL is $200.00."],
                "interpretations": [bypass_text],
                "citations": ["ev_quote_aapl_primary"]
            }),
            false,
            None,
        )
        .unwrap();
        let bypass_rep =
            validate_lede_draft(&bypass_lede, &auth, std::slice::from_ref(&vigil_dissent));
        assert!(
            bypass_rep.discrepancies.iter().any(|d| matches!(
                d,
                GroundingDiscrepancy::SuppressedDissent {
                    dissenting_agent: NightWireAgent::Vigil,
                    ..
                }
            )),
            "expected SuppressedDissent for `{bypass_text}`, got {:?}",
            bypass_rep.discrepancies
        );
    }

    // F01 (Round 5) & F02/F04 (Round 6) & F02/F03/F04/F06 (Round 7): Valid multi-sentence
    // financial dissent prose, negated agreement/unanimity, and separate-party statements must PASS!
    for valid_financial_dissent in [
        "DISSENT: VIGIL warned of AAPL concentration risk. AAPL shares dropped at open.",
        "DISSENT: VIGIL raised a risk warning. VIGIL does not agree with the cap.",
        "DISSENT: VIGIL flagged a breach. The client agreement caps AAPL.",
        "DISSENT: VIGIL raised a risk note, but did not retract it.",
        "DISSENT: VIGIL flagged breach risk, while inflation is no longer rising.",
        "DISSENT: VIGIL raised a risk note; not all specialists agree.",
        // Round 6 F02 & F04 regressions:
        "DISSENT: VIGIL warned of AAPL concentration risk. Investors abandoned the stock.",
        "DISSENT: VIGIL warned of AAPL concentration risk. Management withdrew guidance.",
        "DISSENT: VIGIL flagged breach risk, while the Fed is no longer trimming rates.",
        "DISSENT: VIGIL raised a risk note and MARA later agreed.",
        // Round 7 F02, F03, F04, F06 regressions:
        "DISSENT: VIGIL warned of AAPL concentration risk. Investors abandoned the stock due to risk.",
        "DISSENT: VIGIL raised a risk note; VIGIL did not agree or concur.",
        "DISSENT: VIGIL raised a risk note without retracting it.",
        "DISSENT: VIGIL warned of AAPL concentration risk, noting management agreed on margin pressure.",
        "DISSENT: VIGIL raised a risk note; there is no unanimous view.",
        "DISSENT: VIGIL raised a risk note without unanimous support.",
        "DISSENT: VIGIL raised a risk note; not every specialist agrees.",
        "DISSENT: VIGIL dissents on concentration; all other specialists agree.",
    ] {
        let valid_lede = terminalq_live::prompts::parse_lede_draft_from_contribution(
            &json!({
                "summary": "AAPL is $200.00.",
                "observations": ["AAPL is $200.00."],
                "interpretations": [valid_financial_dissent],
                "citations": ["ev_quote_aapl_primary"]
            }),
            false,
            None,
        )
        .unwrap();
        let valid_rep =
            validate_lede_draft(&valid_lede, &auth, std::slice::from_ref(&vigil_dissent));
        assert!(
            valid_rep.passed,
            "valid financial dissent `{valid_financial_dissent}` must pass, got {:?}",
            valid_rep.discrepancies
        );
    }

    // 7. F17: Mixed-case vault marker `VLT_Example_01` is redacted from repair prompts and recovers!
    let vault_server = LoopbackAnvilReplayServer::start(Arc::new(|agent, attempt, _req| {
        if agent == "MARA" && attempt == 1 {
            chat_completion_ok(
                TEST_MODEL_ID,
                json!({
                    "summary": "DGS10 is 4.32% and vault VLT_Example_01 was echoed.",
                    "observations": ["DGS10 is 4.32%."],
                    "interpretations": ["STANCE: neutral"],
                    "citations": ["ev_fred_dgs10"]
                }),
            )
        } else {
            chat_completion_ok(TEST_MODEL_ID, grounded_specialist_payload(agent, false))
        }
    }))
    .await;
    let vault_barrier = Arc::new(DisclosureBarrier::new(
        RuntimeRevocationBus::new(),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let vault_orch = LiveNightWireOrchestrator::new(
        LiveOrchestratorConfig::loopback(&vault_server.endpoint_url, TEST_MODEL_ID),
        vault_barrier,
    )
    .unwrap();
    let vault_res = vault_orch
        .convene(default_request(now, mandate))
        .await
        .expect("MARA should recover on attempt 2 after mixed-case VLT_ rejection");
    let mara_rec = vault_res
        .agent_receipts
        .iter()
        .find(|r| r.agent == NightWireAgent::Mara)
        .unwrap();
    assert_eq!(mara_rec.attempts, 2);
    let mara_reqs: Vec<_> = vault_server
        .requests()
        .into_iter()
        .filter(|r| r.agent == "MARA")
        .collect();
    assert_eq!(mara_reqs.len(), 2);
    assert!(
        !mara_reqs[1].user_content.contains("VLT_Example_01"),
        "repair prompt must redact mixed-case VLT_ marker"
    );
    assert!(
        mara_reqs[1]
            .user_content
            .contains("[REDACTED_FOR_SENSITIVE_CONTENT]")
    );
}
