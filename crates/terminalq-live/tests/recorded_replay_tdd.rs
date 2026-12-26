//! Offline recorded-HTTP replay TDD suite for staleness, cross-provider EPS
//! conflicts, malformed/ungrounded LLM JSON drafts, single bounded repair
//! retry, strict completion failure, and zero synthetic demo substitution
//! (PRD R013 / D003 / D007 / T709).

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use terminalq_domain::bot_run::{ExecutionGeneration, TurnId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::room::RoomId;
use terminalq_finance::{
    Coverage, Horizon, MandateConfig, NightWireAgent, ProvenanceStatus, RiskBand,
    TOP_LEDGER_VISIBLE_ROWS,
};
use terminalq_live::RevocationBus;
use terminalq_live::adapters::fred::{FredMacroAdapter, FredProviderConfig};
use terminalq_live::adapters::sec_edgar::{SecEdgarAdapter, SecEdgarProviderConfig, SecFormType};
use terminalq_live::adapters::{
    AdapterRequestContext, DEFAULT_MARKET_QUOTES_PROVIDER_ID, EvidenceFreshnessStatus,
    LiveProviderKind, MarketQuotesAdapter, MarketQuotesProviderConfig,
};
use terminalq_live::conflict_ledger::{
    ConflictKind, ConflictLedgerConfig, LedgerArtifactStatus, LiveObservationBatch,
    aggregate_conflict_ledger,
};
use terminalq_live::disclosure::{
    DenyAllDisclosureVerifier, DisclosureBarrier, PublicationVisibility,
};
use terminalq_live::grounding::GroundingDiscrepancy;
use terminalq_live::http_client::{BoundedHttpClient, HttpClientConfig};
use terminalq_live::orchestrator::{
    LiveNightWireOrchestrator, LiveNightWireRequest, LiveOrchestratorConfig, LivePortfolioContext,
    OrchestrationError,
};
use terminalq_live::portfolio_ingest::{
    PortfolioIngestOptions, ValidatedPortfolioBook, parse_portfolio_csv,
};
use terminalq_runtime::revocation_bus::{
    DisclosureAudienceScope, RevocationBus as RuntimeRevocationBus,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const STALE_CONFLICT_FIXTURE_RAW: &str = include_str!("fixtures/stale_and_conflict.json");
const MALFORMED_MODEL_FIXTURE_RAW: &str = include_str!("fixtures/malformed_model_output.json");

const TEST_MODEL_ID: &str = "anvil/llm.primary";
const TEST_OWNER_ID: &str = "usr_owner_replay";
const TEST_ROOM_ID: &str = "rm_night_wire_replay";
const TEST_BINDING_ID: &str = "bnd_replay_portfolio_01";
const TEST_PORTFOLIO_EVIDENCE_ID: &str = "ev_live_portfolio_replay_01";

const SYNTHETIC_DEMO_MARKERS: &[&str] = &[
    "121,890.05",
    "121890.05",
    "22.1%",
    "ev_demo_",
    "ev_synth_",
    "ev_nw_synth_",
];

fn stale_conflict_fixture() -> Value {
    serde_json::from_str(STALE_CONFLICT_FIXTURE_RAW).expect("valid stale_and_conflict.json fixture")
}

fn malformed_model_fixture() -> Value {
    serde_json::from_str(MALFORMED_MODEL_FIXTURE_RAW)
        .expect("valid malformed_model_output.json fixture")
}

fn utc(ts: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(ts)
        .expect("valid RFC3339 timestamp")
        .with_timezone(&Utc)
}

fn owner_principal() -> Principal {
    Principal::new(
        PrincipalId::parse(TEST_OWNER_ID).expect("valid owner principal id"),
        PrincipalKind::Human,
        "Replay Owner",
    )
    .expect("valid human principal")
}

fn loopback_http_client() -> BoundedHttpClient {
    BoundedHttpClient::new(HttpClientConfig {
        connect_timeout: Duration::from_millis(500),
        total_deadline: Duration::from_secs(2),
        max_response_bytes: 128 * 1024,
        max_retries: 0,
        initial_backoff: Duration::from_millis(5),
        max_backoff: Duration::from_millis(15),
        allow_loopback_http: true,
        retry_rate_limit_429: false,
        user_agent: "terminalq-live-replay-suite/0.1".to_string(),
    })
    .expect("build loopback http client")
}

/// Simple route-dispatching loopback HTTP server for recorded provider fixtures.
struct RecordedProviderServer {
    base_url: String,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for RecordedProviderServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn normalize_target(target: &str) -> String {
    let Some((path, query)) = target.split_once('?') else {
        return target.to_string();
    };
    let mut pairs: Vec<&str> = query.split('&').filter(|p| !p.is_empty()).collect();
    pairs.sort_unstable();
    format!("{path}?{}", pairs.join("&"))
}

async fn spawn_recorded_provider_server(routes: HashMap<String, String>) -> RecordedProviderServer {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback provider server");
    let addr = listener.local_addr().expect("provider server addr");
    let normalized_routes: HashMap<String, String> = routes
        .into_iter()
        .map(|(k, v)| (normalize_target(&k), v))
        .collect();
    let routes = Arc::new(normalized_routes);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let routes = Arc::clone(&routes);
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(1024);
                let mut tmp = [0u8; 1024];
                loop {
                    let Ok(n) = stream.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= 16 * 1024 {
                        break;
                    }
                }
                let req_str = String::from_utf8_lossy(&buf);
                let target = req_str
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("");
                let normalized = normalize_target(target);

                let (status_line, body) = match routes.get(&normalized) {
                    Some(payload) => ("200 OK", payload.as_bytes().to_vec()),
                    None => (
                        "404 Not Found",
                        format!("{{\"error\":\"unmapped route\",\"target\":\"{normalized}\"}}")
                            .into_bytes(),
                    ),
                };

                let head = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    RecordedProviderServer {
        base_url: format!("http://127.0.0.1:{}", addr.port()),
        handle,
    }
}

/// Evidence IDs produced by replaying `stale_and_conflict.json` through real adapters.
struct ReplayedEvidence {
    batch: LiveObservationBatch,
    book: ValidatedPortfolioBook,
    quote_aapl_id: String,
    fred_dgs10_id: String,
    sec_filings_aapl_id: String,
    consensus_aapl_a_id: String,
    consensus_aapl_b_id: String,
    consensus_msft_stale_id: String,
}

async fn replay_recorded_provider_batch(now: DateTime<Utc>) -> ReplayedEvidence {
    let fixture = stale_conflict_fixture();
    let book = parse_portfolio_csv(
        fixture["live_portfolio_csv"].as_str().unwrap(),
        &PortfolioIngestOptions {
            reference_now: now,
            risk_band: RiskBand::Balanced,
            ..PortfolioIngestOptions::default()
        },
    )
    .expect("parse recorded local portfolio csv");

    let mut primary_routes = HashMap::new();
    primary_routes.insert(
        "/v1/quote?symbol=AAPL".to_string(),
        fixture["quote_aapl"].to_string(),
    );
    primary_routes.insert(
        "/v1/quote?symbol=MSFT".to_string(),
        fixture["quote_msft"].to_string(),
    );
    primary_routes.insert(
        "/v1/ohlcv?interval=1d&range=1y&split_adjusted=true&symbol=AAPL".to_string(),
        fixture["ohlcv_aapl"].to_string(),
    );
    primary_routes.insert(
        "/fred/series/observations?file_type=json&series_id=DGS10".to_string(),
        fixture["fred_dgs10"].to_string(),
    );
    primary_routes.insert(
        "/v1/sec/filings?forms=10-K%2C10-Q%2C8-K&symbol=AAPL".to_string(),
        fixture["sec_filings_aapl"].to_string(),
    );
    primary_routes.insert(
        "/v1/sec/consensus?fiscal_period=2026Q4&symbol=AAPL".to_string(),
        fixture["consensus_aapl_primary"].to_string(),
    );
    primary_routes.insert(
        "/v1/sec/consensus?fiscal_period=2026Q4&symbol=MSFT".to_string(),
        fixture["consensus_msft_stale"].to_string(),
    );

    let mut secondary_routes = HashMap::new();
    secondary_routes.insert(
        "/v1/sec/consensus?fiscal_period=2026Q4&symbol=AAPL".to_string(),
        fixture["consensus_aapl_secondary"].to_string(),
    );

    let primary_server = spawn_recorded_provider_server(primary_routes).await;
    let secondary_server = spawn_recorded_provider_server(secondary_routes).await;

    let quotes_adapter = MarketQuotesAdapter::new(
        loopback_http_client(),
        MarketQuotesProviderConfig::new(
            DEFAULT_MARKET_QUOTES_PROVIDER_ID,
            "Quotes Primary",
            &primary_server.base_url,
        ),
        RevocationBus::new(),
    )
    .unwrap();
    let fred_adapter = FredMacroAdapter::new(
        loopback_http_client(),
        FredProviderConfig::new("FRED Macro", &primary_server.base_url),
        RevocationBus::new(),
    )
    .unwrap();
    let sec_primary = SecEdgarAdapter::new(
        loopback_http_client(),
        SecEdgarProviderConfig::new("SEC EDGAR Primary", &primary_server.base_url),
        RevocationBus::new(),
    )
    .unwrap();

    let mut sec_alt_cfg =
        SecEdgarProviderConfig::new("Consensus Alt Feed", &secondary_server.base_url);
    sec_alt_cfg.provider_id = "consensus_alt".to_string();
    let sec_secondary =
        SecEdgarAdapter::new(loopback_http_client(), sec_alt_cfg, RevocationBus::new()).unwrap();

    let ctx = AdapterRequestContext::for_binding(
        PrincipalId::parse(TEST_OWNER_ID).unwrap(),
        TEST_BINDING_ID,
        1,
        now,
    );

    let quote_aapl = quotes_adapter.fetch_quote(&ctx, "AAPL").await.unwrap();
    let quote_msft = quotes_adapter.fetch_quote(&ctx, "MSFT").await.unwrap();
    let ohlcv_aapl = quotes_adapter.fetch_ohlcv_1y(&ctx, "AAPL").await.unwrap();
    let fred_dgs10 = fred_adapter.fetch_series(&ctx, "DGS10").await.unwrap();
    let sec_filings_aapl = sec_primary
        .fetch_filings(&ctx, "AAPL", &SecFormType::ALL)
        .await
        .unwrap();
    let consensus_aapl_a = sec_primary
        .fetch_consensus_estimate(&ctx, "AAPL", Some("2026Q4"))
        .await
        .unwrap();
    let consensus_aapl_b = sec_secondary
        .fetch_consensus_estimate(&ctx, "AAPL", Some("2026Q4"))
        .await
        .unwrap();
    let consensus_msft_stale = sec_primary
        .fetch_consensus_estimate(&ctx, "MSFT", Some("2026Q4"))
        .await
        .unwrap();

    // Verify all recorded fresh envelopes parsed cleanly and >30-day consensus is Stale.
    assert_eq!(quote_aapl.freshness_status, EvidenceFreshnessStatus::Fresh);
    assert_eq!(quote_msft.freshness_status, EvidenceFreshnessStatus::Fresh);
    assert_eq!(ohlcv_aapl.freshness_status, EvidenceFreshnessStatus::Fresh);
    assert_eq!(fred_dgs10.freshness_status, EvidenceFreshnessStatus::Fresh);
    assert_eq!(
        sec_filings_aapl.freshness_status,
        EvidenceFreshnessStatus::Fresh
    );
    assert_eq!(
        consensus_aapl_a.freshness_status,
        EvidenceFreshnessStatus::Fresh
    );
    assert_eq!(
        consensus_aapl_b.freshness_status,
        EvidenceFreshnessStatus::Fresh
    );
    assert_eq!(
        consensus_msft_stale.freshness_status,
        EvidenceFreshnessStatus::Stale
    );
    assert_eq!(
        consensus_msft_stale.diagnostic_code.as_deref(),
        Some("consensus_stale")
    );

    let quote_aapl_id = quote_aapl.evidence_id.clone();
    let fred_dgs10_id = fred_dgs10.evidence_id.clone();
    let sec_filings_aapl_id = sec_filings_aapl.evidence_id.clone();
    let consensus_aapl_a_id = consensus_aapl_a.evidence_id.clone();
    let consensus_aapl_b_id = consensus_aapl_b.evidence_id.clone();
    let consensus_msft_stale_id = consensus_msft_stale.evidence_id.clone();

    let mut batch = LiveObservationBatch::new();
    batch.quotes.push(quote_aapl);
    batch.quotes.push(quote_msft);
    batch.ohlcv.push(ohlcv_aapl);
    batch.macro_series.push(fred_dgs10);
    batch.sec_filings.push(sec_filings_aapl);
    batch.consensus_estimates.push(consensus_aapl_a);
    batch.consensus_estimates.push(consensus_aapl_b);
    batch.consensus_estimates.push(consensus_msft_stale);

    ReplayedEvidence {
        batch,
        book,
        quote_aapl_id,
        fred_dgs10_id,
        sec_filings_aapl_id,
        consensus_aapl_a_id,
        consensus_aapl_b_id,
        consensus_msft_stale_id,
    }
}

fn resolve_template_citations(template: &Value, evidence: &ReplayedEvidence) -> Value {
    let raw = serde_json::to_string(template).unwrap();
    let replaced = raw
        .replace("__PORTFOLIO_EVIDENCE_ID__", TEST_PORTFOLIO_EVIDENCE_ID)
        .replace("__QUOTE_AAPL_ID__", &evidence.quote_aapl_id)
        .replace("__FRED_DGS10_ID__", &evidence.fred_dgs10_id)
        .replace("__SEC_FILINGS_AAPL_ID__", &evidence.sec_filings_aapl_id)
        .replace("__CONSENSUS_AAPL_A_ID__", &evidence.consensus_aapl_a_id)
        .replace("__CONSENSUS_AAPL_B_ID__", &evidence.consensus_aapl_b_id)
        .replace(
            "__CONSENSUS_MSFT_STALE_ID__",
            &evidence.consensus_msft_stale_id,
        );
    serde_json::from_str(&replaced).expect("valid resolved template json")
}

// ---------------------------------------------------------------------------
// Loopback OpenAI-Compatible Anvil Replay Router
// ---------------------------------------------------------------------------

type RouterHandler = Arc<dyn Fn(&str, usize, &str) -> (u16, Value) + Send + Sync + 'static>;

struct LoopbackAnvilReplayServer {
    endpoint_url: String,
    attempts_by_agent: Arc<Mutex<HashMap<String, usize>>>,
    prompts_by_agent: Arc<Mutex<HashMap<String, Vec<String>>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for LoopbackAnvilReplayServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl LoopbackAnvilReplayServer {
    async fn start(handler: RouterHandler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback anvil replay server");
        let addr = listener.local_addr().expect("anvil server addr");
        let endpoint_url = format!("http://127.0.0.1:{}", addr.port());
        let attempts_by_agent: Arc<Mutex<HashMap<String, usize>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let prompts_by_agent: Arc<Mutex<HashMap<String, Vec<String>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let attempts_clone = Arc::clone(&attempts_by_agent);
        let prompts_clone = Arc::clone(&prompts_by_agent);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                let attempts_map = Arc::clone(&attempts_clone);
                let prompts_map = Arc::clone(&prompts_clone);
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
                        let mut guard = attempts_map.lock().unwrap();
                        let entry = guard.entry(agent.clone()).or_insert(0);
                        *entry += 1;
                        *entry
                    };
                    prompts_map
                        .lock()
                        .unwrap()
                        .entry(agent.clone())
                        .or_default()
                        .push(user_content.clone());

                    let (status, resp_json) = handler(&agent, attempt, &user_content);
                    let body_bytes = serde_json::to_vec(&resp_json).unwrap();
                    let status_text = if status == 200 { "OK" } else { "ERROR" };
                    let head = format!(
                        "HTTP/1.1 {status} {status_text}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body_bytes.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&body_bytes).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        Self {
            endpoint_url,
            attempts_by_agent,
            prompts_by_agent,
            handle,
        }
    }

    fn attempt_count(&self, agent: &str) -> usize {
        self.attempts_by_agent
            .lock()
            .unwrap()
            .get(agent)
            .copied()
            .unwrap_or(0)
    }

    fn prompts_for(&self, agent: &str) -> Vec<String> {
        self.prompts_by_agent
            .lock()
            .unwrap()
            .get(agent)
            .cloned()
            .unwrap_or_default()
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
    let body_end = header_end.checked_add(content_length)?;
    while buf.len() < body_end {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    Some(buf[header_end..body_end].to_vec())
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

fn chat_completion_raw(content: &str) -> (u16, Value) {
    (
        200,
        json!({
            "id": "chatcmpl_recorded_replay",
            "object": "chat.completion",
            "model": TEST_MODEL_ID,
            "choices": [{
                "index": 0,
                "finish_reason": "stop",
                "message": {
                    "role": "assistant",
                    "content": content
                }
            }],
            "usage": {
                "prompt_tokens": 140,
                "completion_tokens": 72,
                "total_tokens": 212
            }
        }),
    )
}

fn chat_completion_json(payload: &Value) -> (u16, Value) {
    chat_completion_raw(&serde_json::to_string(payload).unwrap())
}

fn build_live_request(now: DateTime<Utc>, evidence: &ReplayedEvidence) -> LiveNightWireRequest {
    LiveNightWireRequest {
        room_id: RoomId::parse(TEST_ROOM_ID).unwrap(),
        owner_principal: owner_principal(),
        turn_id: TurnId::parse("turn_replay_01").unwrap(),
        execution_generation: ExecutionGeneration::new(1).unwrap(),
        user_prompt: "Convene live Night Wire on AAPL concentration and Q4 EPS risk.".to_string(),
        mandate: MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us),
        policy_version: 1,
        enqueued_epoch: 1,
        now,
        observations: evidence.batch.clone(),
        conflict_ledger_config: ConflictLedgerConfig::default(),
        portfolio_context: Some(LivePortfolioContext {
            book: evidence.book.clone(),
            service_binding_id: TEST_BINDING_ID.to_string(),
            account_ref: None,
            grant_id: None,
            portfolio_evidence_id: TEST_PORTFOLIO_EVIDENCE_ID.to_string(),
        }),
        target_audience: DisclosureAudienceScope::RoomMembers,
        disclosure_id: None,
        required_provider_kinds: vec![
            LiveProviderKind::MarketQuotes,
            LiveProviderKind::MacroFred,
            LiveProviderKind::SecEdgar,
        ],
    }
}

fn build_orchestrator(endpoint_url: &str) -> LiveNightWireOrchestrator {
    let barrier = Arc::new(DisclosureBarrier::new(
        RuntimeRevocationBus::new(),
        Arc::new(DenyAllDisclosureVerifier),
    ));
    let cfg = LiveOrchestratorConfig::loopback(endpoint_url, TEST_MODEL_ID)
        .with_per_agent_timeout(Duration::from_secs(5));
    LiveNightWireOrchestrator::new(cfg, barrier).expect("build loopback orchestrator")
}

fn assert_no_synthetic_demo_figures(serialized: &str, context: &str) {
    for marker in SYNTHETIC_DEMO_MARKERS {
        assert!(
            !serialized.contains(marker),
            "{context} leaked synthetic demo figure {marker:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 1. Stale (>30-day) Consensus + Cross-Provider $0.04 EPS Conflict in Top 3
// ---------------------------------------------------------------------------

#[tokio::test]
async fn recorded_replay_surfaces_004_eps_conflict_in_top_3_and_flags_stale_consensus() {
    let fixture = stale_conflict_fixture();
    let now = utc(fixture["reference_now"].as_str().unwrap());
    let evidence = replay_recorded_provider_batch(now).await;

    let report = aggregate_conflict_ledger(&evidence.batch, &ConflictLedgerConfig::default(), now)
        .expect("aggregate recorded replay conflict ledger");
    let artifact = report
        .to_ledger_artifact(
            "art_replay_conflict_01",
            TEST_ROOM_ID,
            1,
            now,
            LedgerArtifactStatus::Current,
        )
        .expect("build live ledger artifact");

    assert!(artifact.invariants_hold());
    assert!(artifact.entries.is_empty());
    assert_eq!(report.ledger.conflict_count, 1);
    assert_eq!(artifact.conflict_count, 1);
    assert_eq!(report.conflicts.len(), 1);

    let eps_conflict = &report.conflicts[0];
    assert_eq!(eps_conflict.kind, ConflictKind::EpsConsensusSpread);
    assert!(
        (eps_conflict.spread.expect("eps spread") - 0.04).abs() < 1e-6,
        "expected $0.04 EPS spread, got {:?}",
        eps_conflict.spread
    );
    assert!(
        eps_conflict
            .evidence_ids
            .contains(&evidence.consensus_aapl_a_id)
    );
    assert!(
        eps_conflict
            .evidence_ids
            .contains(&evidence.consensus_aapl_b_id)
    );

    // Conflict row MUST appear in the top 3 visible Ledger rows.
    let top_rows = &artifact.provenance_entries
        [..TOP_LEDGER_VISIBLE_ROWS.min(artifact.provenance_entries.len())];
    assert!(
        top_rows.iter().any(|row| {
            row.status == ProvenanceStatus::Flag
                && row.evidence_ids.contains(&evidence.consensus_aapl_a_id)
                && row.evidence_ids.contains(&evidence.consensus_aapl_b_id)
        }),
        "expected $0.04 EPS conflict flag row in top 3 Ledger rows: {top_rows:#?}"
    );

    // Stale >30-day MSFT consensus estimate must emit an explicit `warn` row.
    assert!(
        artifact.provenance_entries.iter().any(|row| {
            row.status == ProvenanceStatus::Warn
                && row.evidence_ids.contains(&evidence.consensus_msft_stale_id)
        }),
        "expected stale >30-day MSFT consensus to emit status=warn"
    );

    let artifact_json = serde_json::to_string(&artifact).unwrap();
    assert_no_synthetic_demo_figures(&artifact_json, "recorded replay ledger artifact");
}

// ---------------------------------------------------------------------------
// 2. Malformed JSON Draft Repaired in Exactly One Bounded Retry
// ---------------------------------------------------------------------------

#[tokio::test]
async fn malformed_json_draft_repairs_in_single_retry_and_preserves_live_snapshot_integrity() {
    let stale_fixture = stale_conflict_fixture();
    let model_fixture = malformed_model_fixture();
    let now = utc(stale_fixture["reference_now"].as_str().unwrap());
    let evidence = replay_recorded_provider_batch(now).await;

    let malformed_raw = model_fixture["malformed_json_raw"]
        .as_str()
        .unwrap()
        .to_string();
    let grounded_map: HashMap<String, Value> = ["MARA", "VIGIL", "QUILL", "LEDGER", "ATLAS"]
        .into_iter()
        .map(|agent| {
            let resolved = resolve_template_citations(
                &model_fixture["grounded_specialist_templates"][agent],
                &evidence,
            );
            (agent.to_string(), resolved)
        })
        .collect();
    let grounded_map = Arc::new(grounded_map);

    let router = LoopbackAnvilReplayServer::start(Arc::new(move |agent, attempt, _prompt| {
        if agent == "QUILL" && attempt == 1 {
            chat_completion_raw(&malformed_raw)
        } else {
            chat_completion_json(&grounded_map[agent])
        }
    }))
    .await;

    let orchestrator = build_orchestrator(&router.endpoint_url);
    let result = orchestrator
        .convene(build_live_request(now, &evidence))
        .await
        .expect("single bounded repair retry should recover malformed QUILL JSON");

    assert_eq!(result.paid_spend_microunits, 0);
    assert_eq!(result.visibility, PublicationVisibility::OwnerOnly);
    assert!(!result.room_published);
    assert_eq!(result.conflict_ledger.conflicts.len(), 1);
    let expected_flags = result
        .conflict_ledger
        .ledger
        .provenance_entries
        .iter()
        .filter(|e| e.status == ProvenanceStatus::Flag)
        .count() as u32;
    assert_eq!(result.conflict_ledger.ledger.conflict_count, expected_flags);
    assert!(result.conflict_ledger.ledger.conflict_count >= 1);
    assert!(
        result.conflict_ledger.ledger.provenance_entries[..TOP_LEDGER_VISIBLE_ROWS]
            .iter()
            .any(|row| {
                row.status == ProvenanceStatus::Flag
                    && row.evidence_ids.contains(&evidence.consensus_aapl_a_id)
                    && row.evidence_ids.contains(&evidence.consensus_aapl_b_id)
            }),
        "expected $0.04 EPS conflict row in top 3 Ledger rows"
    );

    // QUILL used exactly 1 repair retry (2 total attempts); all others used 1 attempt.
    assert_eq!(router.attempt_count("QUILL"), 2);
    for agent in ["MARA", "VIGIL", "LEDGER", "ATLAS"] {
        assert_eq!(router.attempt_count(agent), 1, "{agent} should run once");
    }
    let quill_receipt = result
        .agent_receipts
        .iter()
        .find(|r| r.agent == NightWireAgent::Quill)
        .expect("QUILL receipt");
    assert_eq!(quill_receipt.attempts, 2);
    assert!(quill_receipt.repair_retry_used);

    // Repair prompt sent on attempt 2 must reference malformed output discrepancy.
    let quill_prompts = router.prompts_for("QUILL");
    assert_eq!(quill_prompts.len(), 2);
    assert!(
        quill_prompts[1].contains("REPAIR") || quill_prompts[1].contains("malformed"),
        "expected repair prompt context on attempt 2"
    );

    // Zero synthetic demo figures anywhere in the live snapshot.
    let snapshot_json = serde_json::to_string(&result).unwrap();
    assert_no_synthetic_demo_figures(&snapshot_json, "repaired live Night Wire snapshot");
    assert!(snapshot_json.contains("100,000.00") || snapshot_json.contains("22,000.00"));
}

// ---------------------------------------------------------------------------
// 3. Ungrounded Synthetic Demo Draft Rejected & Repaired Without Leaking Demo Figures
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ungrounded_synthetic_demo_draft_is_rejected_and_repaired_in_one_retry() {
    let stale_fixture = stale_conflict_fixture();
    let model_fixture = malformed_model_fixture();
    let now = utc(stale_fixture["reference_now"].as_str().unwrap());
    let evidence = replay_recorded_provider_batch(now).await;

    let bad_vigil = resolve_template_citations(
        &model_fixture["ungrounded_synthetic_numeric_draft"],
        &evidence,
    );
    let grounded_map: HashMap<String, Value> = ["MARA", "VIGIL", "QUILL", "LEDGER", "ATLAS"]
        .into_iter()
        .map(|agent| {
            let resolved = resolve_template_citations(
                &model_fixture["grounded_specialist_templates"][agent],
                &evidence,
            );
            (agent.to_string(), resolved)
        })
        .collect();
    let grounded_map = Arc::new(grounded_map);

    let router = LoopbackAnvilReplayServer::start(Arc::new(move |agent, attempt, _prompt| {
        if agent == "VIGIL" && attempt == 1 {
            chat_completion_json(&bad_vigil)
        } else {
            chat_completion_json(&grounded_map[agent])
        }
    }))
    .await;

    let orchestrator = build_orchestrator(&router.endpoint_url);
    let result = orchestrator
        .convene(build_live_request(now, &evidence))
        .await
        .expect("repaired VIGIL draft should succeed after rejecting synthetic demo draft");

    assert_eq!(router.attempt_count("VIGIL"), 2);
    let vigil_receipt = result
        .agent_receipts
        .iter()
        .find(|r| r.agent == NightWireAgent::Vigil)
        .expect("VIGIL receipt");
    assert_eq!(vigil_receipt.attempts, 2);
    assert!(vigil_receipt.repair_retry_used);

    let snapshot_json = serde_json::to_string(&result).unwrap();
    assert_no_synthetic_demo_figures(&snapshot_json, "repaired VIGIL live snapshot");
    assert!(
        !snapshot_json.contains("999.99"),
        "fabricated $999.99 figure must not appear in live snapshot"
    );
}

// ---------------------------------------------------------------------------
// 4. Persistent Malformed / Ungrounded Drafts Trigger Honest Strict-Completion Failure
// ---------------------------------------------------------------------------

#[tokio::test]
async fn persistent_malformed_json_runs_at_most_one_repair_retry_and_fails_strict_completion() {
    let stale_fixture = stale_conflict_fixture();
    let model_fixture = malformed_model_fixture();
    let now = utc(stale_fixture["reference_now"].as_str().unwrap());
    let evidence = replay_recorded_provider_batch(now).await;

    let malformed_raw = model_fixture["malformed_json_raw"]
        .as_str()
        .unwrap()
        .to_string();
    let grounded_map: HashMap<String, Value> = ["MARA", "VIGIL", "QUILL", "LEDGER", "ATLAS"]
        .into_iter()
        .map(|agent| {
            let resolved = resolve_template_citations(
                &model_fixture["grounded_specialist_templates"][agent],
                &evidence,
            );
            (agent.to_string(), resolved)
        })
        .collect();
    let grounded_map = Arc::new(grounded_map);

    let router = LoopbackAnvilReplayServer::start(Arc::new(move |agent, _attempt, _prompt| {
        if agent == "MARA" {
            chat_completion_raw(&malformed_raw)
        } else {
            chat_completion_json(&grounded_map[agent])
        }
    }))
    .await;

    let orchestrator = build_orchestrator(&router.endpoint_url);
    let err = orchestrator
        .convene(build_live_request(now, &evidence))
        .await
        .expect_err("persistent malformed JSON must trigger honest strict completion failure");

    // Repair retry runs AT MOST ONCE (initial + 1 repair = 2 total attempts); ATLAS never runs.
    assert_eq!(router.attempt_count("MARA"), 2);
    assert_eq!(router.attempt_count("ATLAS"), 0);

    match err {
        OrchestrationError::StrictCompletionFailed {
            failed_agents,
            summary,
            ..
        } => {
            assert!(
                failed_agents
                    .iter()
                    .any(|f| f.agent == NightWireAgent::Mara && f.attempts == 2),
                "expected MARA failure diagnostic with attempts == 2: {failed_agents:#?}"
            );
            assert!(
                summary.contains("MARA"),
                "strict completion summary should name MARA: {summary}"
            );
        }
        other => panic!("expected StrictCompletionFailed, got {other:?}"),
    }
}

#[tokio::test]
async fn persistent_ungrounded_citations_and_numbers_fail_strict_completion_for_specialist_and_chief()
 {
    let stale_fixture = stale_conflict_fixture();
    let model_fixture = malformed_model_fixture();
    let now = utc(stale_fixture["reference_now"].as_str().unwrap());
    let evidence = replay_recorded_provider_batch(now).await;

    let bad_citation = model_fixture["ungrounded_citation_draft"].clone();
    let bad_atlas = model_fixture["ungrounded_atlas_lede"].clone();
    let grounded_map: HashMap<String, Value> = ["MARA", "VIGIL", "QUILL", "LEDGER", "ATLAS"]
        .into_iter()
        .map(|agent| {
            let resolved = resolve_template_citations(
                &model_fixture["grounded_specialist_templates"][agent],
                &evidence,
            );
            (agent.to_string(), resolved)
        })
        .collect();

    // Case A: Persistent ungrounded specialist (QUILL invents citation on both attempts).
    let grounded_a = Arc::new(grounded_map.clone());
    let bad_citation_a = bad_citation.clone();
    let router_a = LoopbackAnvilReplayServer::start(Arc::new(move |agent, _attempt, _prompt| {
        if agent == "QUILL" {
            chat_completion_json(&bad_citation_a)
        } else {
            chat_completion_json(&grounded_a[agent])
        }
    }))
    .await;

    let err_a = build_orchestrator(&router_a.endpoint_url)
        .convene(build_live_request(now, &evidence))
        .await
        .expect_err("persistent invented citation must fail strict completion");

    assert_eq!(router_a.attempt_count("QUILL"), 2);
    assert_eq!(router_a.attempt_count("ATLAS"), 0);
    match err_a {
        OrchestrationError::StrictCompletionFailed { failed_agents, .. } => {
            let quill = failed_agents
                .iter()
                .find(|f| f.agent == NightWireAgent::Quill)
                .expect("QUILL failure diagnostic");
            assert_eq!(quill.attempts, 2);
            assert!(
                quill.discrepancies.iter().any(|d| matches!(
                    d,
                    GroundingDiscrepancy::InventedCitation { citation }
                        if citation == "ev_fabricated_filing_999"
                )),
                "expected InventedCitation discrepancy: {:#?}",
                quill.discrepancies
            );
        }
        other => panic!("expected StrictCompletionFailed, got {other:?}"),
    }

    // Case B: All 4 specialists pass grounded, but ATLAS persistently fabricates numbers/citations.
    let grounded_b = Arc::new(grounded_map);
    let router_b = LoopbackAnvilReplayServer::start(Arc::new(move |agent, _attempt, _prompt| {
        if agent == "ATLAS" {
            chat_completion_json(&bad_atlas)
        } else {
            chat_completion_json(&grounded_b[agent])
        }
    }))
    .await;

    let err_b = build_orchestrator(&router_b.endpoint_url)
        .convene(build_live_request(now, &evidence))
        .await
        .expect_err("persistent ungrounded ATLAS lede must fail strict completion");

    assert_eq!(router_b.attempt_count("ATLAS"), 2);
    match err_b {
        OrchestrationError::StrictCompletionFailed { failed_agents, .. } => {
            let atlas = failed_agents
                .iter()
                .find(|f| f.agent == NightWireAgent::Atlas)
                .expect("ATLAS failure diagnostic");
            assert_eq!(atlas.attempts, 2);
            assert!(
                atlas.discrepancies.iter().any(|d| matches!(
                    d,
                    GroundingDiscrepancy::InventedCitation { .. }
                        | GroundingDiscrepancy::UngroundedNumber { .. }
                        | GroundingDiscrepancy::SyntheticFallbackLeak { .. }
                )),
                "expected ATLAS grounding discrepancies: {:#?}",
                atlas.discrepancies
            );
        }
        other => panic!("expected StrictCompletionFailed, got {other:?}"),
    }
}
