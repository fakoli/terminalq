//! Offline TDD verification for the opt-in live Night Wire smoke gate,
//! runner, CLI binary (`terminalq-live-nightwire-smoke`), and SHA-256-bound
//! redacted promotion evidence receipt (PRD R014 / D008).

use std::collections::HashMap;
use std::ffi::OsString;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use terminalq_live::live_smoke::{
    DEFAULT_UNVERIFIED_LIVE_CAPABILITIES, LIVE_OPT_IN_ENV_VAR, LIVE_SMOKE_CAPABILITY,
    LIVE_SMOKE_COST_LABEL, LIVE_SMOKE_DATA_SCOPE, LIVE_SMOKE_DESTINATION_NAME,
    LIVE_SMOKE_RECEIPT_KIND, LIVE_SMOKE_RECEIPT_SCHEMA_VERSION, LiveSmokeAuthorization,
    LiveSmokeAuthorizationField, LiveSmokeCostAuthorization, LiveSmokeError,
    LiveSmokeEvidenceReceipt, LiveSmokeGate, LiveSmokeRunConfig, run_live_night_wire_smoke,
    verify_receipt_redaction, write_receipt_atomic,
};
use terminalq_live::portfolio_ingest::{PortfolioIngestOptions, ingest_portfolio_file};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const TEST_REQUESTED_MODEL: &str = "anvil/llm.primary";
const TEST_ACTUAL_MODEL: &str = "anvil/llm.primary";
const TEST_PORTFOLIO_EVIDENCE_ID: &str = "ev_live_smoke_test_book";

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

fn utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .expect("valid RFC3339 timestamp")
        .with_timezone(&Utc)
}

fn fixture_book_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("local_test_book.json")
}

fn repo_openapi_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root")
        .join("contracts")
        .join("openapi.yaml")
}

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir()
            .canonicalize()
            .expect("canonical temp dir");
        let n = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!(
            "terminalq_live_smoke_tdd_{label}_{}_{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn valid_authorization(addr: SocketAddr) -> LiveSmokeAuthorization {
    LiveSmokeAuthorization::default()
        .authorize_capability(LIVE_SMOKE_CAPABILITY)
        .authorize_destination(LIVE_SMOKE_DESTINATION_NAME, addr)
        .authorize_data_scope(LIVE_SMOKE_DATA_SCOPE)
        .authorize_cost(LiveSmokeCostAuthorization::NoPaidSpend)
}

/// Passive counting listener verifying that fail-closed refusals open ZERO sockets.
struct CountingListener {
    addr: SocketAddr,
    connections: Arc<AtomicUsize>,
    _task: tokio::task::JoinHandle<()>,
}

impl CountingListener {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind counting listener");
        let addr = listener.local_addr().expect("listener addr");
        let connections = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&connections);
        let task = tokio::spawn(async move {
            while let Ok((_stream, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
        Self {
            addr,
            connections,
            _task: task,
        }
    }

    fn connection_count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone)]
struct RecordedRequest {
    agent: String,
    headers_raw: String,
    body: Value,
}

type ServerHandler = Arc<dyn Fn(&str, usize, &Value) -> (u16, Value) + Send + Sync + 'static>;

struct ControlledLoopbackRouter {
    addr: SocketAddr,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    _task: tokio::task::JoinHandle<()>,
}

impl ControlledLoopbackRouter {
    async fn start(handler: ServerHandler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind controlled loopback router");
        let addr = listener.local_addr().expect("router local addr");
        let recorded: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded_clone = Arc::clone(&recorded);
        let attempts: Arc<Mutex<HashMap<String, usize>>> = Arc::new(Mutex::new(HashMap::new()));

        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                let recorded = Arc::clone(&recorded_clone);
                let attempts = Arc::clone(&attempts);
                tokio::spawn(async move {
                    let Some((headers_raw, body_bytes)) = read_http_request(&mut stream).await
                    else {
                        return;
                    };
                    let req_json: Value =
                        serde_json::from_slice(&body_bytes).unwrap_or_else(|_| json!({}));
                    let user_content = req_json["messages"]
                        .as_array()
                        .and_then(|arr| arr.get(1))
                        .and_then(|m| m.get("content"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let agent = detect_agent(user_content);
                    let attempt = {
                        let mut map = attempts.lock().unwrap();
                        let entry = map.entry(agent.clone()).or_insert(0);
                        *entry += 1;
                        *entry
                    };
                    recorded.lock().unwrap().push(RecordedRequest {
                        agent: agent.clone(),
                        headers_raw,
                        body: req_json.clone(),
                    });

                    let (status, resp_json) = handler(&agent, attempt, &req_json);
                    let payload = serde_json::to_vec(&resp_json).expect("serialize response");
                    let status_text = if status == 200 { "OK" } else { "ERROR" };
                    let response = format!(
                        "HTTP/1.1 {status} {status_text}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.write_all(&payload).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        Self {
            addr,
            recorded,
            _task: task,
        }
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.recorded.lock().unwrap().clone()
    }
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<(String, Vec<u8>)> {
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
    let headers_raw = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let content_length = headers_raw
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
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
    Some((
        headers_raw,
        buf[header_end..header_end + content_length].to_vec(),
    ))
}

fn detect_agent(user_content: &str) -> String {
    for line in user_content.lines() {
        if let Some(rest) = line.strip_prefix("AGENT:") {
            if let Some(word) = rest.split_whitespace().next() {
                return word.to_string();
            }
        }
    }
    "UNKNOWN".to_string()
}

fn chat_completion(model: &str, content_json: Value) -> (u16, Value) {
    (
        200,
        json!({
            "id": "chatcmpl_live_smoke",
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
                "prompt_tokens": 110,
                "completion_tokens": 58,
                "total_tokens": 168
            }
        }),
    )
}

fn grounded_smoke_payload(agent: &str, is_active: bool) -> Value {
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
                "Higher long-end yields keep duration sensitivity elevated."
            ],
            "citations": ["ev_smoke_fred_dgs10", "ev_smoke_quote_aapl"]
        }),
        "VIGIL" if !is_active => json!({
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
            "citations": [TEST_PORTFOLIO_EVIDENCE_ID, "ev_smoke_quote_aapl"]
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
            "citations": [TEST_PORTFOLIO_EVIDENCE_ID, "ev_smoke_quote_aapl"]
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
            "citations": [
                "ev_smoke_sec_aapl_10k",
                "ev_smoke_consensus_aapl_a",
                "ev_smoke_consensus_aapl_b"
            ]
        }),
        "LEDGER" => json!({
            "summary": "Conflict ledger flags a $0.03 EPS spread across consensus feeds.",
            "observations": [
                "Two consensus providers disagree on AAPL EPS ($2.15 vs $2.18, spread $0.03).",
                "All live smoke reference observations are fresh."
            ],
            "interpretations": [
                "TITLE: Provenance & Conflict Audit",
                "STANCE: neutral",
                "EPS conflict is pinned to top ledger rows."
            ],
            "citations": ["ev_smoke_consensus_aapl_a", "ev_smoke_consensus_aapl_b"]
        }),
        "ATLAS" if !is_active => json!({
            "summary": "Balanced 15% mandate flags AAPL at 22.0% ($7,000 trim) while VIGIL dissents on concentration and consensus EPS diverges by $0.03.",
            "observations": [
                "VIGIL dissents on single-name concentration: AAPL 22.0% breaches the 15% cap by 7.0 pts ($7,000 trim) and MSFT 18.0% breaches by 3.0 pts ($3,000 trim).",
                "QUILL and LEDGER flag a $0.03 EPS spread ($2.15 vs $2.18); MARA notes DGS10 at 4.32%."
            ],
            "interpretations": [
                "HEADLINE: Balanced Mandate Flags AAPL Cap Breach",
                "VERDICT: Trim AAPL by $7,000 and MSFT by $3,000",
                "VERDICT_CODE: trim_to_cap",
                "CONFIDENCE: Grounded live",
                "DISSENT: VIGIL challenges holding 22.0% AAPL above the 15% cap."
            ],
            "citations": [
                TEST_PORTFOLIO_EVIDENCE_ID,
                "ev_smoke_quote_aapl",
                "ev_smoke_fred_dgs10",
                "ev_smoke_consensus_aapl_a",
                "ev_smoke_consensus_aapl_b"
            ]
        }),
        "ATLAS" => json!({
            "summary": "Active 22% mandate clears AAPL at 22.0% and MSFT at 18.0% with no forced trim while EPS spread remains $0.03.",
            "observations": [
                "VIGIL confirms AAPL 22.0% and MSFT 18.0% sit within the Active 22% cap.",
                "QUILL and LEDGER retain the $0.03 EPS spread ($2.15 vs $2.18); DGS10 stands at 4.32% and AAPL trades at $200.00."
            ],
            "interpretations": [
                "HEADLINE: Active Mandate Clears Single-Name Cap Breaches",
                "VERDICT: Hold current weights under Active 22% cap",
                "VERDICT_CODE: hold_active",
                "CONFIDENCE: Grounded live"
            ],
            "citations": [
                TEST_PORTFOLIO_EVIDENCE_ID,
                "ev_smoke_quote_aapl",
                "ev_smoke_fred_dgs10",
                "ev_smoke_consensus_aapl_a",
                "ev_smoke_consensus_aapl_b"
            ]
        }),
        _ => json!({
            "summary": "Unexpected agent.",
            "observations": [],
            "interpretations": [],
            "citations": []
        }),
    }
}

fn healthy_smoke_handler(model_id: &'static str) -> ServerHandler {
    Arc::new(move |agent, _attempt, body| {
        let prompt = body["messages"][1]["content"].as_str().unwrap_or("");
        let is_active = prompt.contains("Active") || prompt.contains("22%");
        chat_completion(model_id, grounded_smoke_payload(agent, is_active))
    })
}

fn sha256_file_hex(path: &Path) -> String {
    let bytes = std::fs::read(path).expect("read file for sha256");
    let digest = Sha256::digest(&bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[tokio::test]
async fn default_deny_and_invalid_opt_in_refuse_with_zero_sockets() {
    let listener = CountingListener::start().await;
    let config = LiveSmokeRunConfig::new(
        valid_authorization(listener.addr),
        fixture_book_path(),
        TEST_REQUESTED_MODEL,
    )
    .with_reference_now(utc("2026-12-26T09:00:00Z"));

    for gate in [
        LiveSmokeGate::default(),
        LiveSmokeGate::from_env_value(None),
        LiveSmokeGate::from_env_value(Some("")),
        LiveSmokeGate::from_env_value(Some("0")),
        LiveSmokeGate::from_env_value(Some("true")),
        LiveSmokeGate::from_env_value(Some("yes")),
        LiveSmokeGate::from_env_value(Some(" 1 ")),
        LiveSmokeGate::from_env_value(Some("local-anvil-smoke")),
    ] {
        let err = run_live_night_wire_smoke(&gate, &config)
            .await
            .expect_err("non-1 opt-in must refuse fail-closed");
        assert_eq!(err, LiveSmokeError::NotOptedIn);
    }

    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(
        listener.connection_count(),
        0,
        "refused opt-in must open zero sockets"
    );
}

#[tokio::test]
async fn missing_and_invalid_authorization_dimensions_refuse_before_socket() {
    let listener = CountingListener::start().await;
    let gate = LiveSmokeGate::from_env_value(Some("1"));

    // 1. Missing each of the four required dimensions.
    let missing_cases: Vec<(LiveSmokeAuthorization, LiveSmokeAuthorizationField)> = vec![
        (
            LiveSmokeAuthorization::default()
                .authorize_destination(LIVE_SMOKE_DESTINATION_NAME, listener.addr)
                .authorize_data_scope(LIVE_SMOKE_DATA_SCOPE)
                .authorize_cost(LiveSmokeCostAuthorization::NoPaidSpend),
            LiveSmokeAuthorizationField::Capability,
        ),
        (
            LiveSmokeAuthorization::default()
                .authorize_capability(LIVE_SMOKE_CAPABILITY)
                .authorize_data_scope(LIVE_SMOKE_DATA_SCOPE)
                .authorize_cost(LiveSmokeCostAuthorization::NoPaidSpend),
            LiveSmokeAuthorizationField::Destination,
        ),
        (
            LiveSmokeAuthorization::default()
                .authorize_capability(LIVE_SMOKE_CAPABILITY)
                .authorize_destination(LIVE_SMOKE_DESTINATION_NAME, listener.addr)
                .authorize_cost(LiveSmokeCostAuthorization::NoPaidSpend),
            LiveSmokeAuthorizationField::DataScope,
        ),
        (
            LiveSmokeAuthorization::default()
                .authorize_capability(LIVE_SMOKE_CAPABILITY)
                .authorize_destination(LIVE_SMOKE_DESTINATION_NAME, listener.addr)
                .authorize_data_scope(LIVE_SMOKE_DATA_SCOPE),
            LiveSmokeAuthorizationField::Cost,
        ),
    ];

    for (auth, expected_field) in missing_cases {
        let cfg = LiveSmokeRunConfig::new(auth, fixture_book_path(), TEST_REQUESTED_MODEL);
        let err = run_live_night_wire_smoke(&gate, &cfg)
            .await
            .expect_err("missing authorization dimension must fail closed");
        assert_eq!(err, LiveSmokeError::MissingAuthorization(expected_field));
    }

    // 2. Policy violations on every dimension.
    let invalid_cases: Vec<LiveSmokeAuthorization> = vec![
        // Wrong capability
        valid_authorization(listener.addr).authorize_capability("hosted-model"),
        valid_authorization(listener.addr).authorize_capability("local-anvil-adapter"),
        // Wrong destination name
        valid_authorization(listener.addr).authorize_destination("remote-anvil", listener.addr),
        // Non-loopback IPv4 destination
        valid_authorization(listener.addr).authorize_destination(
            LIVE_SMOKE_DESTINATION_NAME,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)), 9411),
        ),
        // Unspecified 0.0.0.0 destination
        valid_authorization(listener.addr).authorize_destination(
            LIVE_SMOKE_DESTINATION_NAME,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 9411),
        ),
        // Port 0 loopback destination
        valid_authorization(listener.addr).authorize_destination(
            LIVE_SMOKE_DESTINATION_NAME,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        ),
        // IPv6 loopback (policy requires canonical IPv4 127.0.0.1)
        valid_authorization(listener.addr).authorize_destination(
            LIVE_SMOKE_DESTINATION_NAME,
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 9411),
        ),
        // Wrong data scope
        valid_authorization(listener.addr).authorize_data_scope("personal-portfolio"),
        // Paid spend budget
        valid_authorization(listener.addr).authorize_cost(LiveSmokeCostAuthorization::PaidSpend {
            maximum_microunits: 1,
        }),
    ];

    for auth in invalid_cases {
        let cfg = LiveSmokeRunConfig::new(auth, fixture_book_path(), TEST_REQUESTED_MODEL);
        let err = run_live_night_wire_smoke(&gate, &cfg)
            .await
            .expect_err("policy violation must refuse fail-closed");
        assert!(
            matches!(err, LiveSmokeError::PolicyViolation { .. }),
            "expected PolicyViolation, got {err:?}"
        );
    }

    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(
        listener.connection_count(),
        0,
        "invalid authorizations must open zero sockets"
    );
}

#[tokio::test]
async fn local_test_book_fixture_ingests_and_synthetic_demo_total_refuses_before_socket() {
    let now = utc("2026-12-26T09:00:00Z");
    let opts = PortfolioIngestOptions {
        reference_now: now,
        ..PortfolioIngestOptions::default()
    };
    let book = ingest_portfolio_file(&fixture_book_path(), &opts)
        .expect("local_test_book.json must ingest cleanly");
    assert_eq!(book.valued_portfolio.holdings.len(), 4);
    assert_eq!(book.valued_portfolio.total_value_cents, 10_000_000);
    assert!(book.target_mix.is_some());
    assert!(book.drift.is_some());

    // Book matching synthetic demo total ($121,890.05) must be refused before any socket open.
    let tmp = TempTestDir::new("demo_total");
    let demo_path = tmp.path().join("demo_total.json");
    std::fs::write(
        &demo_path,
        r#"{
          "as_of": "2026-01-15",
          "currency": "USD",
          "holdings": [
            {
              "symbol": "TEST",
              "name": "Synthetic Total Book",
              "asset_class": "broad_market_etf",
              "market_value": 121890.05
            }
          ]
        }"#,
    )
    .expect("write demo total fixture");

    let listener = CountingListener::start().await;
    let gate = LiveSmokeGate::from_env_value(Some("1"));
    let cfg = LiveSmokeRunConfig::new(
        valid_authorization(listener.addr),
        &demo_path,
        TEST_REQUESTED_MODEL,
    )
    .with_reference_now(now);
    let err = run_live_night_wire_smoke(&gate, &cfg)
        .await
        .expect_err("synthetic demo total book must fail closed");
    assert!(matches!(err, LiveSmokeError::BookIngestionFailed { .. }));
    assert_eq!(listener.connection_count(), 0);
}

#[tokio::test]
async fn opt_in_live_smoke_runs_two_turn_synthesis_rebrief_and_emits_redacted_sha256_receipt() {
    let router = ControlledLoopbackRouter::start(healthy_smoke_handler(TEST_ACTUAL_MODEL)).await;
    let gate = LiveSmokeGate::from_env_value(Some("1"));
    let tmp = TempTestDir::new("e2e");
    let receipt_path = tmp.path().join("live-smoke-receipt.json");
    let now = utc("2026-12-26T09:00:00Z");

    let cfg = LiveSmokeRunConfig::new(
        valid_authorization(router.addr),
        fixture_book_path(),
        TEST_REQUESTED_MODEL,
    )
    .with_build_id("rc-2026-12-26.1")
    .with_contract_path(repo_openapi_path())
    .with_reference_now(now)
    .with_extra_unverified_capabilities(vec!["brokerage-oauth".to_string()])
    .with_ambient_env_names_override(vec![
        "OPENAI_API_KEY".to_string(),
        "ANTHROPIC_API_KEY".to_string(),
        "OPENROUTER_API_KEY".to_string(),
        "GEMINI_API_KEY".to_string(),
        "PATH".to_string(),
    ])
    .with_receipt_output_path(&receipt_path);

    let receipt = run_live_night_wire_smoke(&gate, &cfg)
        .await
        .expect("authorized two-turn live smoke must succeed");

    // 1. Verify exact 10 loopback requests (5 Turn 1 + 5 Turn 2) with zero leaked auth headers.
    let requests = router.requests();
    assert_eq!(
        requests.len(),
        10,
        "expected 5 agents for initial synthesis + 5 agents for mandate re-briefing"
    );
    for req in &requests {
        assert!(
            !req.headers_raw
                .to_ascii_lowercase()
                .contains("authorization:"),
            "smoke must not send Authorization header from ambient API keys"
        );
        assert_eq!(
            req.body["tools"],
            json!([]),
            "native tool execution must remain disabled"
        );
        assert_eq!(req.body["tool_choice"], json!("none"));
        assert_eq!(req.body["parallel_tool_calls"], json!(false));
    }
    for expected_agent in ["MARA", "VIGIL", "QUILL", "LEDGER", "ATLAS"] {
        let count = requests
            .iter()
            .filter(|r| r.agent == expected_agent)
            .count();
        assert_eq!(
            count, 2,
            "expected agent {expected_agent} to run once per turn (initial + re-brief)"
        );
    }

    // 2. Verify receipt schema, digests, model identity, grounding, zero spend, and capabilities.
    receipt
        .verify_integrity()
        .expect("receipt SHA-256 integrity must verify");
    assert_eq!(receipt.schema_version, LIVE_SMOKE_RECEIPT_SCHEMA_VERSION);
    assert_eq!(receipt.receipt_kind, LIVE_SMOKE_RECEIPT_KIND);
    assert_eq!(receipt.status, "verified");
    assert_eq!(receipt.build_id, "rc-2026-12-26.1");
    assert_eq!(receipt.book_sha256, sha256_file_hex(&fixture_book_path()));
    assert_eq!(receipt.book_holdings_count, 4);
    assert_eq!(receipt.paid_spend_microunits, 0);
    assert_eq!(receipt.authorization.opt_in_env, LIVE_OPT_IN_ENV_VAR);
    assert_eq!(receipt.authorization.capability, LIVE_SMOKE_CAPABILITY);
    assert_eq!(
        receipt.authorization.destination_name,
        LIVE_SMOKE_DESTINATION_NAME
    );
    assert_eq!(
        receipt.authorization.destination_addr,
        router.addr.to_string()
    );
    assert_eq!(receipt.authorization.data_scope, LIVE_SMOKE_DATA_SCOPE);
    assert_eq!(receipt.authorization.cost_boundary, LIVE_SMOKE_COST_LABEL);

    assert_eq!(receipt.model_identity.requested_model, TEST_REQUESTED_MODEL);
    assert_eq!(
        receipt.model_identity.observed_actual_models,
        vec![TEST_ACTUAL_MODEL.to_string()]
    );

    assert_eq!(receipt.execution.initial_mandate_risk_band, "balanced");
    assert_eq!(receipt.execution.rebrief_mandate_risk_band, "active");
    assert_eq!(receipt.execution.briefing_versions_recorded, 2);
    assert!(receipt.execution.prior_version_preserved);
    assert!(
        receipt.execution.reused_cached_evidence_count >= 5,
        "Turn 2 mandate re-briefing must reuse fresh cached envelopes"
    );
    assert_eq!(receipt.execution.initial_visibility, "owner_only");
    assert_eq!(receipt.execution.rebrief_visibility, "owner_only");
    assert!(!receipt.execution.room_published);
    assert_eq!(receipt.execution.agents_executed, 10);
    assert_eq!(receipt.execution.repair_retries_used, 0);
    assert_eq!(receipt.execution.total_tokens_used, 1680);

    assert!(receipt.grounding.all_agents_grounded);
    assert_eq!(receipt.grounding.grounded_agents_count, 10);
    assert_eq!(receipt.grounding.expected_agents_count, 10);
    assert!((receipt.grounding.grounding_coverage_pct - 100.0).abs() < f64::EPSILON);
    assert!(receipt.grounding.verified_citations_count >= 20);
    assert!(receipt.grounding.verified_numeric_claims_count > 0);
    assert_eq!(receipt.grounding.discrepancies_count, 0);

    assert_eq!(receipt.stripped_paid_api_env_var_count, 4);
    assert_eq!(
        receipt.verified_capabilities,
        vec![LIVE_SMOKE_CAPABILITY.to_string()]
    );
    for required in DEFAULT_UNVERIFIED_LIVE_CAPABILITIES {
        assert!(
            receipt
                .unverified_capabilities
                .iter()
                .any(|c| c == required),
            "missing required unverified capability {required}"
        );
    }
    assert!(
        receipt
            .unverified_capabilities
            .iter()
            .any(|c| c == "brokerage-oauth")
    );

    // 3. Verify atomic receipt file matches and contains zero raw holdings, prompts, paths, or secrets.
    let disk_json = std::fs::read_to_string(&receipt_path).expect("read written receipt");
    let parsed_disk: LiveSmokeEvidenceReceipt =
        serde_json::from_str(&disk_json).expect("parse written receipt");
    assert_eq!(parsed_disk, receipt);
    parsed_disk
        .verify_integrity()
        .expect("disk receipt integrity must verify");
    verify_receipt_redaction(&parsed_disk, None, &[])
        .expect("disk receipt must pass full value-level redaction audit");

    let lower = disk_json.to_ascii_lowercase();
    for forbidden in [
        "aapl",
        "msft",
        "bnd",
        "sgov",
        "apple inc",
        "microsoft corp",
        "total bond etf",
        "treasury etf",
        "22000",
        "22,000",
        "100000",
        "100,000",
        "run initial night wire live smoke",
        "re-brief night wire",
        "balanced mandate flags",
        "active mandate clears",
        "/home/",
        "/users/",
        ".ts.net",
        "100.64.",
        "bearer ",
        "sk-proj-",
        "vault_ref",
    ] {
        assert!(
            !lower.contains(forbidden),
            "redacted receipt leaked forbidden term {forbidden:?}"
        );
    }

    // 4. Verify contract_sha256 binds external contract file when provided vs omitted.
    let mut cfg_no_contract = cfg.clone();
    cfg_no_contract.contract_path = None;
    cfg_no_contract.receipt_output_path = None;
    let receipt_no_contract = run_live_night_wire_smoke(&gate, &cfg_no_contract)
        .await
        .expect("smoke without external contract file succeeds");
    assert_ne!(
        receipt.contract_sha256, receipt_no_contract.contract_sha256,
        "contract_sha256 must bind external contract file bytes"
    );

    // 5. Verify tamper detection on receipt_sha256 and invariants.
    let mut tampered_build = receipt.clone();
    tampered_build.build_id = "rc-tampered".to_string();
    assert!(matches!(
        tampered_build.verify_integrity(),
        Err(LiveSmokeError::IntegrityViolation { .. })
    ));

    let mut tampered_spend = receipt.clone();
    tampered_spend.paid_spend_microunits = 1;
    assert!(matches!(
        tampered_spend.verify_integrity(),
        Err(LiveSmokeError::PaidSpendObserved { microunits: 1 })
    ));

    let mut tampered_unverified = receipt.clone();
    tampered_unverified.unverified_capabilities.clear();
    assert!(matches!(
        tampered_unverified.verify_integrity(),
        Err(LiveSmokeError::IntegrityViolation { .. })
    ));
}

#[tokio::test]
async fn tainted_model_identity_and_redaction_violations_fail_closed() {
    let tmp = TempTestDir::new("tainted");
    let receipt_path = tmp.path().join("should-not-exist.json");
    let now = utc("2026-12-26T09:00:00Z");

    // Hostile local server substituting a credential-shaped model identifier
    // fails closed at LocalAnvilAdapter (zero silent substitution) and writes no receipt.
    let router =
        ControlledLoopbackRouter::start(healthy_smoke_handler("sk-proj-leakedcredential123456"))
            .await;
    let gate = LiveSmokeGate::from_env_value(Some("1"));
    let cfg = LiveSmokeRunConfig::new(
        valid_authorization(router.addr),
        fixture_book_path(),
        TEST_REQUESTED_MODEL,
    )
    .with_reference_now(now)
    .with_receipt_output_path(&receipt_path);

    let err = run_live_night_wire_smoke(&gate, &cfg)
        .await
        .expect_err("substituted credential-shaped actual_model must fail closed");
    assert!(
        matches!(
            err,
            LiveSmokeError::OrchestrationFailed { .. } | LiveSmokeError::RedactionViolation { .. }
        ),
        "expected fail-closed orchestration or redaction error, got {err:?}"
    );
    assert!(
        !err.to_string().contains("sk-proj-leakedcredential123456"),
        "error diagnostic must never echo leaked credential markers"
    );
    assert!(
        !receipt_path.exists(),
        "no receipt may be written when model verification fails"
    );

    // Credential-shaped requested model_id must also refuse BEFORE opening any socket.
    let listener = CountingListener::start().await;
    let bad_model_cfg = LiveSmokeRunConfig::new(
        valid_authorization(listener.addr),
        fixture_book_path(),
        "sk-proj-badmodel1234567890",
    )
    .with_reference_now(now);
    assert!(matches!(
        run_live_night_wire_smoke(&gate, &bad_model_cfg).await,
        Err(LiveSmokeError::InvalidConfig { .. })
    ));
    assert_eq!(listener.connection_count(), 0);

    // Also test verify_receipt_redaction catches leaked holding symbols, prompt bodies, and paths.
    let good_router =
        ControlledLoopbackRouter::start(healthy_smoke_handler(TEST_ACTUAL_MODEL)).await;
    let good_cfg = LiveSmokeRunConfig::new(
        valid_authorization(good_router.addr),
        fixture_book_path(),
        TEST_REQUESTED_MODEL,
    )
    .with_reference_now(now);
    let good_receipt = run_live_night_wire_smoke(&gate, &good_cfg)
        .await
        .expect("baseline receipt");
    let book = ingest_portfolio_file(
        &fixture_book_path(),
        &PortfolioIngestOptions {
            reference_now: now,
            ..PortfolioIngestOptions::default()
        },
    )
    .expect("ingest book");

    let mut leaked_holding = good_receipt.clone();
    leaked_holding.build_id = "build-aapl-leak".to_string();
    assert!(matches!(
        verify_receipt_redaction(&leaked_holding, Some(&book), &[]),
        Err(LiveSmokeError::RedactionViolation { .. })
    ));

    let mut leaked_prompt = good_receipt.clone();
    leaked_prompt.build_id = "secret prompt fragment leak".to_string();
    assert!(matches!(
        verify_receipt_redaction(
            &leaked_prompt,
            Some(&book),
            &["secret prompt fragment leak"]
        ),
        Err(LiveSmokeError::RedactionViolation { .. })
    ));

    let mut leaked_path = good_receipt.clone();
    leaked_path.build_id = "/home/operator/portfolio.json".to_string();
    assert!(matches!(
        verify_receipt_redaction(&leaked_path, Some(&book), &[]),
        Err(LiveSmokeError::RedactionViolation { .. })
    ));

    let mut leaked_secret = good_receipt;
    leaked_secret.build_id = "Bearer supersecrettoken".to_string();
    assert!(matches!(
        verify_receipt_redaction(&leaked_secret, Some(&book), &[]),
        Err(LiveSmokeError::RedactionViolation { .. })
    ));
}

#[tokio::test]
async fn ungrounded_model_draft_fails_strict_completion_without_writing_receipt() {
    let handler: ServerHandler = Arc::new(|agent, _attempt, body| {
        if agent == "MARA" {
            return chat_completion(
                TEST_ACTUAL_MODEL,
                json!({
                    "summary": "Hallucinated yield is 99.99% and AAPL trades at $999,999.00.",
                    "observations": ["Invented observation $999,999.00."],
                    "interpretations": ["TITLE: Bad", "STANCE: neutral"],
                    "citations": ["ev_smoke_fred_dgs10"]
                }),
            );
        }
        let prompt = body["messages"][1]["content"].as_str().unwrap_or("");
        let is_active = prompt.contains("Active") || prompt.contains("22%");
        chat_completion(TEST_ACTUAL_MODEL, grounded_smoke_payload(agent, is_active))
    });

    let router = ControlledLoopbackRouter::start(handler).await;
    let gate = LiveSmokeGate::from_env_value(Some("1"));
    let tmp = TempTestDir::new("ungrounded");
    let receipt_path = tmp.path().join("ungrounded-receipt.json");
    let cfg = LiveSmokeRunConfig::new(
        valid_authorization(router.addr),
        fixture_book_path(),
        TEST_REQUESTED_MODEL,
    )
    .with_reference_now(utc("2026-12-26T09:00:00Z"))
    .with_receipt_output_path(&receipt_path);

    let err = run_live_night_wire_smoke(&gate, &cfg)
        .await
        .expect_err("ungrounded draft must fail strict completion");
    assert!(
        matches!(err, LiveSmokeError::OrchestrationFailed { .. }),
        "expected OrchestrationFailed, got {err:?}"
    );
    assert!(
        !receipt_path.exists(),
        "no promotion receipt may be written after grounding failure"
    );
}

#[tokio::test]
async fn write_receipt_atomic_rejects_parent_traversal_and_symlinks() {
    let router = ControlledLoopbackRouter::start(healthy_smoke_handler(TEST_ACTUAL_MODEL)).await;
    let gate = LiveSmokeGate::from_env_value(Some("1"));
    let cfg = LiveSmokeRunConfig::new(
        valid_authorization(router.addr),
        fixture_book_path(),
        TEST_REQUESTED_MODEL,
    )
    .with_reference_now(utc("2026-12-26T09:00:00Z"));
    let receipt = run_live_night_wire_smoke(&gate, &cfg)
        .await
        .expect("baseline receipt");

    let tmp = TempTestDir::new("atomic_io");
    let traversal = tmp.path().join("..").join("escape.json");
    assert!(matches!(
        write_receipt_atomic(&traversal, &receipt),
        Err(LiveSmokeError::ReceiptIo { .. })
    ));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let real_target = tmp.path().join("real.json");
        std::fs::write(&real_target, "original").expect("seed real file");
        let link_target = tmp.path().join("link.json");
        symlink(&real_target, &link_target).expect("create target symlink");
        assert!(matches!(
            write_receipt_atomic(&link_target, &receipt),
            Err(LiveSmokeError::ReceiptIo { .. })
        ));
        assert_eq!(
            std::fs::read_to_string(&real_target).unwrap(),
            "original",
            "symlink target must remain untouched"
        );

        let real_dir = tmp.path().join("real_dir");
        std::fs::create_dir(&real_dir).expect("create real dir");
        let link_dir = tmp.path().join("link_dir");
        symlink(&real_dir, &link_dir).expect("create dir symlink");
        assert!(matches!(
            write_receipt_atomic(&link_dir.join("receipt.json"), &receipt),
            Err(LiveSmokeError::ReceiptIo { .. })
        ));
    }
}

fn live_smoke_binary() -> OsString {
    if let Some(path) = option_env!("CARGO_BIN_EXE_terminalq-live-nightwire-smoke") {
        return OsString::from(path);
    }
    std::env::var_os("CARGO_BIN_EXE_terminalq-live-nightwire-smoke")
        .expect("Cargo did not expose the terminalq-live-nightwire-smoke test binary")
}

#[tokio::test]
async fn cli_binary_default_deny_and_ambient_api_keys_open_zero_sockets() {
    let listener = CountingListener::start().await;
    let bin = live_smoke_binary();

    let fake_openai = "sk-proj-ambienttestkey1234567890";
    let fake_anthropic = "sk-ant-ambienttestkey1234567890";

    let output = Command::new(bin)
        .env_remove(LIVE_OPT_IN_ENV_VAR)
        .env("OPENAI_API_KEY", fake_openai)
        .env("ANTHROPIC_API_KEY", fake_anthropic)
        .args([
            "--capability",
            LIVE_SMOKE_CAPABILITY,
            "--destination",
            &listener.addr.to_string(),
            "--data-scope",
            LIVE_SMOKE_DATA_SCOPE,
            "--cost",
            LIVE_SMOKE_COST_LABEL,
            "--book",
            fixture_book_path().to_str().unwrap(),
            "--model",
            TEST_REQUESTED_MODEL,
        ])
        .output()
        .expect("spawn terminalq-live-nightwire-smoke");

    assert_eq!(
        output.status.code(),
        Some(2),
        "missing TERMINALQ_LIVE_OPT_IN=1 must exit 2"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("TERMINALQ_LIVE_OPT_IN=1"));
    assert!(!stdout.contains(fake_openai) && !stderr.contains(fake_openai));
    assert!(!stdout.contains(fake_anthropic) && !stderr.contains(fake_anthropic));

    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(
        listener.connection_count(),
        0,
        "CLI refusal must open zero sockets even when ambient API keys are set"
    );
}

#[tokio::test]
async fn cli_binary_opt_in_runs_end_to_end_and_writes_redacted_receipt() {
    let router = ControlledLoopbackRouter::start(healthy_smoke_handler(TEST_ACTUAL_MODEL)).await;
    let tmp = TempTestDir::new("cli_e2e");
    let receipt_path = tmp.path().join("cli-receipt.json");
    let bin = live_smoke_binary();
    let fake_openai = "sk-proj-ambientignored9876543210";

    let book_arg = fixture_book_path().to_string_lossy().to_string();
    let contract_arg = repo_openapi_path().to_string_lossy().to_string();
    let receipt_arg = receipt_path.to_string_lossy().to_string();
    let dest_arg = router.addr.to_string();

    let output = tokio::task::spawn_blocking(move || {
        Command::new(bin)
            .env(LIVE_OPT_IN_ENV_VAR, "1")
            .env("OPENAI_API_KEY", fake_openai)
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("OPENROUTER_API_KEY")
            .env_remove("GEMINI_API_KEY")
            .args([
                "--capability",
                LIVE_SMOKE_CAPABILITY,
                "--destination",
                &dest_arg,
                "--data-scope",
                LIVE_SMOKE_DATA_SCOPE,
                "--cost",
                LIVE_SMOKE_COST_LABEL,
                "--book",
                &book_arg,
                "--model",
                TEST_REQUESTED_MODEL,
                "--build-id",
                "rc-cli-smoke.1",
                "--contract-file",
                &contract_arg,
                "--receipt-out",
                &receipt_arg,
            ])
            .output()
            .expect("run terminalq-live-nightwire-smoke binary")
    })
    .await
    .expect("join blocking CLI run");

    assert!(
        output.status.success(),
        "CLI smoke failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("UTF-8 stdout");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout_receipt: LiveSmokeEvidenceReceipt =
        serde_json::from_str(&stdout).expect("stdout must be valid receipt JSON");
    let disk_json = std::fs::read_to_string(&receipt_path).expect("read CLI receipt file");
    let disk_receipt: LiveSmokeEvidenceReceipt =
        serde_json::from_str(&disk_json).expect("disk receipt must be valid JSON");

    assert_eq!(stdout_receipt, disk_receipt);
    stdout_receipt
        .verify_integrity()
        .expect("CLI receipt SHA-256 integrity must verify");
    assert_eq!(stdout_receipt.paid_spend_microunits, 0);
    assert_eq!(stdout_receipt.build_id, "rc-cli-smoke.1");
    assert_eq!(
        stdout_receipt.model_identity.observed_actual_models,
        vec![TEST_ACTUAL_MODEL.to_string()]
    );
    assert!(
        stdout_receipt.stripped_paid_api_env_var_count >= 1,
        "ambient OPENAI_API_KEY must be counted as stripped"
    );
    assert_eq!(router.requests().len(), 10);
    for req in router.requests() {
        assert!(
            !req.headers_raw
                .to_ascii_lowercase()
                .contains("authorization:"),
            "ambient OPENAI_API_KEY must never be sent to loopback router"
        );
    }

    // Confirm zero secret, holding, prompt, or host-path leakage across stdout, stderr, and file.
    for surface in [stdout.as_str(), stderr.as_ref(), disk_json.as_str()] {
        let lower = surface.to_ascii_lowercase();
        for forbidden in [
            fake_openai,
            "aapl",
            "msft",
            "apple inc",
            "microsoft corp",
            "22000",
            "100000",
            "/home/",
            "/users/",
            ".ts.net",
            "100.64.",
        ] {
            assert!(
                !lower.contains(forbidden),
                "CLI output leaked forbidden text {forbidden:?}"
            );
        }
    }
}
