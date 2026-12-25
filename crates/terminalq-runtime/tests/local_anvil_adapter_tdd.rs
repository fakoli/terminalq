//! TDD suite for `LocalAnvilAdapter` (loopback `127.0.0.1` OpenAI-compatible
//! HTTP/1.1 over `tokio::net::TcpStream`) and `DestinationGuard`.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use terminalq_domain::bot::{
    BotCapability, BotDefinition, BotDefinitionSpec, BotId, BotOutputType, BotVersion,
    DEFAULT_LOCAL_ENDPOINT_ID, DisclosureAuthorization, HarnessId, ModelSelection,
    ProcessingDestination, ProcessingPolicy, SpendingPolicy,
};
use terminalq_domain::bot_run::{BotRunId, ExecutionGeneration, TurnBudget, TurnId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_runtime::harness::{
    AuthorizationDenialReason, DestinationGuard, DestinationGuardError, ExecutionRestrictions,
    HarnessAdapter, HarnessEventKind, HarnessExecutionRequest, HarnessHealthStatus,
    HarnessRegistry, HarnessStartError, LocalAnvilAdapter, LocalAnvilConfig, LocalAnvilConfigError,
    PrivilegedContextEligibility, TerminalOutcomeDetail, TerminalOutcomeKind,
    structured_output_schema,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Notify};
use tokio::time::timeout;

fn human_operator(id: &str) -> Principal {
    Principal::new(
        PrincipalId::parse(id).expect("valid principal id"),
        PrincipalKind::Human,
        format!("Operator {id}"),
    )
    .expect("valid human principal")
}

fn local_anvil_bot(model_id: &str, policy: ProcessingPolicy) -> BotDefinition {
    let operator = human_operator("user_operator");
    BotDefinition::new(
        BotId::parse("bot_local_anvil").expect("valid bot id"),
        BotVersion::initial(),
        &operator,
        BotDefinitionSpec {
            role: "Local Macro Specialist".to_owned(),
            instructions: "Analyze filings using strictly grounded facts.".to_owned(),
            harness: HarnessId::parse("local_anvil").expect("valid harness id"),
            model_selection: ModelSelection::new(DEFAULT_LOCAL_ENDPOINT_ID, model_id)
                .expect("valid model selection"),
            declared_capabilities: BTreeSet::from([
                BotCapability::ReadRoomContext,
                BotCapability::PublishContribution,
            ]),
            required_tools: BTreeSet::new(),
            supported_output_types: BTreeSet::from([
                BotOutputType::Contribution,
                BotOutputType::EvidenceSummary,
                BotOutputType::Dissent,
                BotOutputType::CalculationReport,
                BotOutputType::HandoffRequest,
            ]),
            processing_policy: policy,
        },
    )
    .expect("valid bot definition")
}

fn local_request(
    run_id: &str,
    bot_definition: BotDefinition,
    output_type: BotOutputType,
    budget_ms: u64,
) -> HarnessExecutionRequest {
    HarnessExecutionRequest {
        run_id: BotRunId::parse(run_id).expect("valid run id"),
        turn_id: TurnId::parse("turn_local_001").expect("valid turn id"),
        execution_generation: ExecutionGeneration::initial(),
        bot_definition,
        requested_destination: None,
        disclosure_authorization: None,
        disclosure_data_scope: None,
        active_policy_revision: Revision::new(1).expect("valid revision"),
        approval_bindings: Vec::new(),
        restrictions: ExecutionRestrictions::privileged_default(),
        budget: TurnBudget::new(budget_ms, 4_096, 2, 1).expect("valid budget"),
        prompt_payload: "Summarize observed CPI trajectory.".to_owned(),
        expected_output_type: output_type,
    }
}

#[derive(Debug, Clone)]
struct CapturedHttpRequest {
    request_line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn read_http_request(stream: &mut TcpStream) -> CapturedHttpRequest {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut tmp).await.expect("read request headers");
        assert!(n > 0, "unexpected EOF reading request");
        buf.extend_from_slice(&tmp[..n]);
    };

    let header_text = std::str::from_utf8(&buf[..header_end]).expect("utf8 headers");
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().expect("request line").to_owned();
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            if key == "content-length" {
                content_length = val.parse().expect("valid content-length");
            }
            headers.push((key, val));
        }
    }

    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp).await.expect("read request body");
        assert!(n > 0, "unexpected EOF reading request body");
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);

    CapturedHttpRequest {
        request_line,
        headers,
        body,
    }
}

fn http_json_response(status: &str, body: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(body).expect("serialize json");
    let mut resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    )
    .into_bytes();
    resp.extend_from_slice(&bytes);
    resp
}

fn http_chunked_json_response(status: &str, body: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(body).expect("serialize json");
    let mid = bytes.len() / 2;
    let part1 = &bytes[..mid];
    let part2 = &bytes[mid..];
    let mut resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    resp.extend_from_slice(format!("{:x}\r\n", part1.len()).as_bytes());
    resp.extend_from_slice(part1);
    resp.extend_from_slice(b"\r\n");
    resp.extend_from_slice(format!("{:x}\r\n", part2.len()).as_bytes());
    resp.extend_from_slice(part2);
    resp.extend_from_slice(b"\r\n0\r\n\r\n");
    resp
}

async fn spawn_loopback_server<F, Fut>(handler: F) -> (String, tokio::task::JoinHandle<()>)
where
    F: Fn(TcpStream, usize) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("local addr");
    let url = format!("http://127.0.0.1:{}", addr.port());
    let handler = Arc::new(handler);
    let task = tokio::spawn(async move {
        let mut count = 0usize;
        while let Ok((stream, _peer)) = listener.accept().await {
            let idx = count;
            count += 1;
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                h(stream, idx).await;
            });
        }
    });
    (url, task)
}

#[tokio::test]
async fn local_anvil_adapter_completes_structured_output_with_disabled_native_tools_and_actual_model()
 {
    let captured_posts: Arc<Mutex<Vec<CapturedHttpRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_for_server = Arc::clone(&captured_posts);

    let (url, server_task) = spawn_loopback_server(move |mut stream, _idx| {
        let captured = Arc::clone(&captured_for_server);
        async move {
            let req = read_http_request(&mut stream).await;
            if req.request_line.starts_with("GET /v1/models ") {
                let resp = http_json_response(
                    "200 OK",
                    &json!({
                        "object": "list",
                        "data": [
                            { "id": "anvil-local-32b", "object": "model" },
                            { "id": "anvil-local-8b", "object": "model" }
                        ]
                    }),
                );
                let _ = stream.write_all(&resp).await;
            } else if req.request_line.starts_with("POST /v1/chat/completions ") {
                captured.lock().await.push(req);
                let payload = json!({
                    "id": "chatcmpl-local-001",
                    "object": "chat.completion",
                    "model": "anvil-local-32b",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "{\"summary\":\"Core CPI cooled to 2.7% YoY.\",\"observations\":[\"Shelter moderated\"],\"interpretations\":null,\"citations\":[\"ev_cpi_01\"]}"
                        },
                        "finish_reason": "stop"
                    }],
                    "usage": {
                        "prompt_tokens": 112,
                        "completion_tokens": 44,
                        "total_tokens": 156
                    }
                });
                // Use chunked transfer encoding on POST to exercise chunked decoder too.
                let resp = http_chunked_json_response("200 OK", &payload);
                let _ = stream.write_all(&resp).await;
            } else {
                let resp = http_json_response("404 Not Found", &json!({"error": {"message": "not found"}}));
                let _ = stream.write_all(&resp).await;
            }
        }
    })
    .await;

    let adapter = Arc::new(
        LocalAnvilAdapter::new(LocalAnvilConfig::loopback(&url)).expect("valid loopback adapter"),
    );

    let operator = human_operator("user_ops");
    let mut registry = HarnessRegistry::new();
    let record = registry
        .register(&operator, Arc::clone(&adapter) as Arc<dyn HarnessAdapter>)
        .expect("register local_anvil");
    assert_eq!(
        record.privileged_eligibility,
        PrivilegedContextEligibility::Eligible
    );

    // Conformance suite passes all 5 checks against live loopback server.
    let bot = local_anvil_bot("anvil-local-32b", ProcessingPolicy::local_default());
    let conformance = registry
        .run_conformance(
            &HarnessId::parse("local_anvil").unwrap(),
            local_request(
                "run_conf_local_01",
                bot.clone(),
                BotOutputType::Contribution,
                10_000,
            ),
        )
        .await
        .expect("conformance");
    assert!(
        conformance.passed(),
        "local_anvil conformance failed: {:?}",
        conformance.failed_checks()
    );

    // Full registry dispatch + wire inspection.
    let mut handle = registry
        .dispatch(local_request(
            "run_live_local_01",
            bot,
            BotOutputType::Contribution,
            10_000,
        ))
        .await
        .expect("dispatch local_anvil");

    let mut events = Vec::new();
    while let Some(ev) = handle.events.recv().await {
        events.push(ev);
    }
    let outcome = handle.outcome.wait().await;
    outcome
        .validate_no_silent_substitution()
        .expect("no silent substitution");
    registry
        .record_terminal_outcome(&outcome)
        .expect("record terminal outcome");

    assert_eq!(outcome.kind(), TerminalOutcomeKind::Completed);
    assert_eq!(
        outcome
            .versions
            .actual_model
            .as_ref()
            .map(ModelSelection::model_id),
        Some("anvil-local-32b")
    );
    assert_eq!(outcome.usage.tokens_used, 156);
    assert_eq!(outcome.usage.tool_calls_used, 0);
    match &outcome.detail {
        TerminalOutcomeDetail::Completed {
            output_type,
            payload,
        } => {
            assert_eq!(*output_type, BotOutputType::Contribution);
            assert_eq!(payload["summary"], "Core CPI cooled to 2.7% YoY.");
            assert_eq!(payload["citations"][0], "ev_cpi_01");
        }
        other => panic!("expected Completed outcome, got {other:?}"),
    }
    assert!(matches!(
        events.first().map(|e| &e.kind),
        Some(HarnessEventKind::Started { actual_model, .. }) if actual_model.model_id() == "anvil-local-32b"
    ));

    // Verify exact wire HTTP request disables native tools and sends strict json_schema.
    let posts = captured_posts.lock().await;
    let last_post = posts.last().expect("captured POST request");
    assert_eq!(last_post.request_line, "POST /v1/chat/completions HTTP/1.1");
    assert!(
        last_post
            .headers
            .iter()
            .any(|(k, v)| k == "host" && v.starts_with("127.0.0.1:"))
    );
    assert!(
        last_post
            .headers
            .iter()
            .any(|(k, v)| k == "connection" && v.eq_ignore_ascii_case("close"))
    );

    let req_json: Value = serde_json::from_slice(&last_post.body).expect("valid JSON body");
    assert_eq!(req_json["model"], "anvil-local-32b");
    assert_eq!(req_json["stream"], false);
    assert_eq!(req_json["tools"], json!([]));
    assert_eq!(req_json["tool_choice"], "none");
    assert_eq!(req_json["parallel_tool_calls"], false);
    assert_eq!(req_json["response_format"]["type"], "json_schema");
    assert_eq!(req_json["response_format"]["json_schema"]["strict"], true);
    assert_eq!(
        req_json["response_format"]["json_schema"]["schema"],
        structured_output_schema(BotOutputType::Contribution)
    );

    server_task.abort();
}

#[tokio::test]
async fn local_anvil_adapter_propagates_cancellation_promptly_and_closes_socket() {
    let request_received = Arc::new(Notify::new());
    let client_closed = Arc::new(Notify::new());
    let req_notify = Arc::clone(&request_received);
    let closed_notify = Arc::clone(&client_closed);

    let (url, server_task) = spawn_loopback_server(move |mut stream, _idx| {
        let req_notify = Arc::clone(&req_notify);
        let closed_notify = Arc::clone(&closed_notify);
        async move {
            let _req = read_http_request(&mut stream).await;
            req_notify.notify_waiters();
            // Stall until client cancels and closes TCP socket.
            let mut sink = [0u8; 64];
            let _ = stream.read(&mut sink).await;
            closed_notify.notify_waiters();
        }
    })
    .await;

    let adapter = LocalAnvilAdapter::new(LocalAnvilConfig::loopback(&url)).expect("valid adapter");
    let bot = local_anvil_bot("anvil-local-32b", ProcessingPolicy::local_default());
    let mut handle = adapter
        .start(local_request(
            "run_cancel_live_01",
            bot,
            BotOutputType::Contribution,
            30_000,
        ))
        .await
        .expect("start request");

    timeout(Duration::from_secs(2), request_received.notified())
        .await
        .expect("server received POST");

    let cancel_start = Instant::now();
    assert!(handle.cancel.cancel("user_cancelled_run"));

    let mut events = Vec::new();
    while let Some(ev) = timeout(Duration::from_secs(2), handle.events.recv())
        .await
        .expect("events closed promptly")
    {
        events.push(ev);
    }
    let outcome = timeout(Duration::from_secs(2), handle.outcome.wait())
        .await
        .expect("outcome settled promptly");

    assert!(
        cancel_start.elapsed() < Duration::from_secs(1),
        "cancellation took too long: {:?}",
        cancel_start.elapsed()
    );
    assert_eq!(
        outcome.detail,
        TerminalOutcomeDetail::Cancelled {
            reason: "user_cancelled_run".to_owned()
        }
    );
    assert!(events.iter().any(|ev| matches!(
        &ev.kind,
        HarnessEventKind::CancellationAcknowledged { reason } if reason == "user_cancelled_run"
    )));
    assert!(matches!(
        events.last().map(|ev| &ev.kind),
        Some(HarnessEventKind::Terminal {
            outcome_kind: TerminalOutcomeKind::Cancelled
        })
    ));

    // Confirm underlying TCP stream was dropped so the server observed EOF.
    timeout(Duration::from_secs(2), client_closed.notified())
        .await
        .expect("server must observe closed socket upon cancellation");

    server_task.abort();
}

#[tokio::test]
async fn local_anvil_adapter_rejects_silent_model_substitution_and_missing_model_identity() {
    let (url, server_task) = spawn_loopback_server(|mut stream, idx| async move {
        let _req = read_http_request(&mut stream).await;
        let payload = if idx == 0 {
            // Upstream tries to silently substitute a different model.
            json!({
                "id": "chatcmpl-sub",
                "model": "different-fallback-model",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "{\"summary\":\"Substituted\"}" },
                    "finish_reason": "stop"
                }]
            })
        } else {
            // Upstream omits model identity completely.
            json!({
                "id": "chatcmpl-nomodel",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "{\"summary\":\"Missing model\"}" },
                    "finish_reason": "stop"
                }]
            })
        };
        let _ = stream
            .write_all(&http_json_response("200 OK", &payload))
            .await;
    })
    .await;

    let adapter = LocalAnvilAdapter::new(LocalAnvilConfig::loopback(&url)).expect("valid adapter");
    let bot = local_anvil_bot("anvil-local-32b", ProcessingPolicy::local_default());

    // Case 1: Silent model substitution rejected with UnavailableSelection and actual_model=None.
    let handle1 = adapter
        .start(local_request(
            "run_sub_01",
            bot.clone(),
            BotOutputType::Contribution,
            5_000,
        ))
        .await
        .expect("start");
    let outcome1 = handle1.outcome.wait().await;
    assert_eq!(outcome1.kind(), TerminalOutcomeKind::UnavailableSelection);
    assert!(outcome1.versions.actual_model.is_none());
    outcome1
        .validate_no_silent_substitution()
        .expect("rejected substitution does not claim substituted model");
    match outcome1.detail {
        TerminalOutcomeDetail::UnavailableSelection { reason, .. } => {
            assert!(
                reason.contains("different-fallback-model"),
                "expected substituted model in audit reason, got {reason}"
            );
        }
        other => panic!("expected UnavailableSelection, got {other:?}"),
    }

    // Case 2: Missing model identity rejected with InvalidOutput.
    let handle2 = adapter
        .start(local_request(
            "run_nomodel_02",
            bot,
            BotOutputType::Contribution,
            5_000,
        ))
        .await
        .expect("start");
    let outcome2 = handle2.outcome.wait().await;
    assert_eq!(outcome2.kind(), TerminalOutcomeKind::InvalidOutput);
    assert!(outcome2.versions.actual_model.is_none());

    server_task.abort();
}

#[tokio::test]
async fn local_anvil_adapter_rejects_native_tool_calls_and_invalid_structured_output() {
    let (url, server_task) = spawn_loopback_server(|mut stream, idx| async move {
        let _req = read_http_request(&mut stream).await;
        let payload = match idx {
            0 => json!({
                "model": "anvil-local-32b",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "{\"summary\":\"Calling shell\"}",
                        "tool_calls": [{ "id": "tc_1", "type": "function", "function": { "name": "shell", "arguments": "{}" } }]
                    },
                    "finish_reason": "tool_calls"
                }]
            }),
            1 => json!({
                "model": "anvil-local-32b",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "plain prose instead of JSON" },
                    "finish_reason": "stop"
                }]
            }),
            _ => json!({
                "model": "anvil-local-32b",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "{\"summary\":\"Valid\",\"unexpected_field\":123}"
                    },
                    "finish_reason": "stop"
                }]
            }),
        };
        let _ = stream
            .write_all(&http_json_response("200 OK", &payload))
            .await;
    })
    .await;

    let adapter = LocalAnvilAdapter::new(LocalAnvilConfig::loopback(&url)).expect("valid adapter");
    let bot = local_anvil_bot("anvil-local-32b", ProcessingPolicy::local_default());

    for (idx, run_id) in ["run_tools_01", "run_prose_02", "run_extra_03"]
        .iter()
        .enumerate()
    {
        let handle = adapter
            .start(local_request(
                run_id,
                bot.clone(),
                BotOutputType::Contribution,
                5_000,
            ))
            .await
            .expect("start");
        let outcome = handle.outcome.wait().await;
        assert_eq!(
            outcome.kind(),
            TerminalOutcomeKind::InvalidOutput,
            "case {idx} must fail closed as InvalidOutput"
        );
    }

    server_task.abort();
}

#[tokio::test]
async fn local_anvil_adapter_handles_unavailable_http_errors_timeouts_and_oversized_bodies() {
    // 1. 404 unknown model and 503 unavailable tier -> UnavailableSelection
    let (url, server_task) = spawn_loopback_server(|mut stream, idx| async move {
        let _req = read_http_request(&mut stream).await;
        match idx {
            0 => {
                let resp = http_json_response(
                    "404 Not Found",
                    &json!({"error": {"message": "model alias not found", "code": "model_not_found"}}),
                );
                let _ = stream.write_all(&resp).await;
            }
            1 => {
                let resp = http_json_response(
                    "503 Service Unavailable",
                    &json!({"error": {"message": "tier overloaded"}}),
                );
                let _ = stream.write_all(&resp).await;
            }
            2 => {
                // Oversized body exceeding 128-byte cap configured below.
                let huge = "x".repeat(512);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    huge.len(),
                    huge
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
            _ => {
                // Slow response exceeding budget_ms.
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    })
    .await;

    let adapter =
        LocalAnvilAdapter::new(LocalAnvilConfig::loopback(&url).with_max_response_body_bytes(128))
            .expect("valid adapter");
    let bot = local_anvil_bot("anvil-local-32b", ProcessingPolicy::local_default());

    let out_404 = adapter
        .start(local_request(
            "run_404",
            bot.clone(),
            BotOutputType::Contribution,
            5_000,
        ))
        .await
        .unwrap()
        .outcome
        .wait()
        .await;
    assert_eq!(out_404.kind(), TerminalOutcomeKind::UnavailableSelection);

    let out_503 = adapter
        .start(local_request(
            "run_503",
            bot.clone(),
            BotOutputType::Contribution,
            5_000,
        ))
        .await
        .unwrap()
        .outcome
        .wait()
        .await;
    assert_eq!(out_503.kind(), TerminalOutcomeKind::UnavailableSelection);

    let out_huge = adapter
        .start(local_request(
            "run_huge",
            bot.clone(),
            BotOutputType::Contribution,
            5_000,
        ))
        .await
        .unwrap()
        .outcome
        .wait()
        .await;
    assert!(matches!(
        out_huge.detail,
        TerminalOutcomeDetail::ProviderFailure { ref code, .. } if code == "response_body_too_large"
    ));

    let out_timeout = adapter
        .start(local_request(
            "run_timeout",
            bot.clone(),
            BotOutputType::Contribution,
            80,
        ))
        .await
        .unwrap()
        .outcome
        .wait()
        .await;
    assert_eq!(
        out_timeout.detail,
        TerminalOutcomeDetail::TimedOut { budget_ms: 80 }
    );

    server_task.abort();

    // 2. Closed loopback port -> health Unavailable & start returns UnavailableSelection (no synthetic fallback)
    let dead_listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .unwrap();
    let dead_port = dead_listener.local_addr().unwrap().port();
    drop(dead_listener);

    let dead_adapter = LocalAnvilAdapter::new(LocalAnvilConfig::loopback(format!(
        "http://127.0.0.1:{dead_port}"
    )))
    .unwrap();
    let health = dead_adapter.health().await;
    assert_eq!(health.status, HarnessHealthStatus::Unavailable);
    assert!(health.available_models.is_empty());

    let dead_outcome = dead_adapter
        .start(local_request(
            "run_dead_port",
            bot,
            BotOutputType::Contribution,
            2_000,
        ))
        .await
        .unwrap()
        .outcome
        .wait()
        .await;
    assert_eq!(
        dead_outcome.kind(),
        TerminalOutcomeKind::UnavailableSelection
    );
}

#[tokio::test]
async fn destination_guard_blocks_non_loopback_urls_redirects_external_and_paid_destinations() {
    // 1. Non-loopback, localhost, IPv6, HTTPS, userinfo, traversal, query and port-0 URLs rejected.
    let forbidden_urls = [
        "",
        "http://localhost:30000",
        "http://[::1]:30000",
        "http://127.0.0.2:30000",
        "http://0.0.0.0:30000",
        "http://169.254.169.254:80",
        "https://api.openai.com:443",
        "https://127.0.0.1:30000",
        "http://127.0.0.1@evil.example.test:30000",
        "http://127.0.0.1:30000/v1/../admin",
        "http://127.0.0.1:30000/?key=val",
        "http://127.0.0.1:30000/#frag",
        "http://127.0.0.1:0",
        "http://127.0.0.1:00080",
        "http://127.0.0.1:30000///",
        "http://127.0.0.1",
        "http://127.0.0.1:30000\r\nX-Injected: true",
    ];
    for url in forbidden_urls {
        assert!(
            DestinationGuard::validate_loopback_url(url).is_err(),
            "expected DestinationGuard to reject URL {url:?}"
        );
        assert!(
            matches!(
                LocalAnvilAdapter::new(LocalAnvilConfig::loopback(url)),
                Err(LocalAnvilConfigError::DestinationGuard(_))
            ),
            "expected LocalAnvilAdapter::new to reject URL {url:?}"
        );
    }

    // Valid canonical IPv4 loopback URL succeeds.
    let valid_ep = DestinationGuard::validate_loopback_url("http://127.0.0.1:30000/router/")
        .expect("canonical 127.0.0.1 URL must succeed");
    assert_eq!(valid_ep.port(), 30000);
    assert_eq!(valid_ep.base_path(), "/router");
    assert_eq!(
        valid_ep.request_target("/v1/chat/completions"),
        "/router/v1/chat/completions"
    );

    // 2. HTTP 302 redirect is blocked fail-closed (never followed).
    let (redirect_url, redirect_task) = spawn_loopback_server(|mut stream, _idx| async move {
        let _req = read_http_request(&mut stream).await;
        let resp = "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(resp.as_bytes()).await;
    })
    .await;

    let redirect_adapter =
        LocalAnvilAdapter::new(LocalAnvilConfig::loopback(&redirect_url)).unwrap();
    let health = redirect_adapter.health().await;
    assert_eq!(health.status, HarnessHealthStatus::Unavailable);
    assert!(
        health
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("redirect")),
        "expected redirect error detail, got {:?}",
        health.detail
    );

    let bot_default = local_anvil_bot("anvil-local-32b", ProcessingPolicy::local_default());
    let redirect_outcome = redirect_adapter
        .start(local_request(
            "run_redirect_01",
            bot_default.clone(),
            BotOutputType::Contribution,
            5_000,
        ))
        .await
        .unwrap()
        .outcome
        .wait()
        .await;
    assert!(matches!(
        redirect_outcome.detail,
        TerminalOutcomeDetail::AuthorizationDenied {
            reason: AuthorizationDenialReason::ProcessingPolicyDenied,
            ..
        }
    ));
    redirect_task.abort();

    // 3. External & paid destinations are refused BEFORE opening any TCP socket (0 connections).
    let connections = Arc::new(AtomicUsize::new(0));
    let conn_counter = Arc::clone(&connections);
    let (guard_url, guard_task) = spawn_loopback_server(move |_stream, _idx| {
        let counter = Arc::clone(&conn_counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    })
    .await;

    let guard_adapter = LocalAnvilAdapter::new(
        LocalAnvilConfig::loopback(&guard_url)
            .with_local_router_auth_header("Bearer local-loopback-only-fixture"),
    )
    .unwrap();

    // Verify Debug redacts local_router_auth_header.
    let debug_text = format!("{guard_adapter:?}");
    assert!(!debug_text.contains("local-loopback-only-fixture"));
    assert!(debug_text.contains("[REDACTED]"));

    // External without consent
    let mut ext_req = local_request(
        "run_guard_ext_01",
        bot_default,
        BotOutputType::Contribution,
        5_000,
    );
    ext_req.requested_destination =
        Some(ProcessingDestination::external("external.example.test").unwrap());
    let err = guard_adapter
        .start(ext_req)
        .await
        .expect_err("external destination must fail before network I/O");
    assert!(matches!(
        err,
        HarnessStartError::AuthorizationDenied {
            reason: AuthorizationDenialReason::ProcessingPolicyDenied,
            ..
        }
    ));

    // External WITH human consent still blocked in v1 local-only mode
    let human = human_operator("user_approver");
    let ext_policy = ProcessingPolicy::local_default()
        .with_selected_external_destinations(["ext_partner"])
        .unwrap();
    let bot_ext = local_anvil_bot("anvil-local-32b", ext_policy);
    let mut ext_consented = local_request(
        "run_guard_ext_02",
        bot_ext,
        BotOutputType::Contribution,
        5_000,
    );
    ext_consented.requested_destination =
        Some(ProcessingDestination::external("ext_partner").unwrap());
    ext_consented.disclosure_data_scope = Some("room:summary".to_owned());
    ext_consented.disclosure_authorization = Some(
        DisclosureAuthorization::grant(
            &human,
            "ext_partner",
            "room:summary",
            Revision::new(1).unwrap(),
        )
        .unwrap(),
    );
    let err = guard_adapter
        .start(ext_consented)
        .await
        .expect_err("v1 external destination must be blocked");
    assert!(matches!(
        err,
        HarnessStartError::AuthorizationDenied {
            reason: AuthorizationDenialReason::ProcessingPolicyDenied,
            ..
        }
    ));

    // Paid API with opt-in & spending cap still blocked in v1
    let paid_policy = ProcessingPolicy::local_default()
        .with_paid_api_opt_in(SpendingPolicy::new(1_000_000, "USD").unwrap());
    let bot_paid = local_anvil_bot("anvil-local-32b", paid_policy);
    let mut paid_req = local_request(
        "run_guard_paid_01",
        bot_paid,
        BotOutputType::Contribution,
        5_000,
    );
    paid_req.requested_destination =
        Some(ProcessingDestination::paid_api("openai", "api.openai.com").unwrap());
    let err = guard_adapter
        .start(paid_req)
        .await
        .expect_err("paid API must be blocked in v1");
    assert!(matches!(
        err,
        HarnessStartError::AuthorizationDenied {
            reason: AuthorizationDenialReason::ProcessingPolicyDenied,
            ..
        }
    ));

    assert_eq!(
        connections.load(Ordering::SeqCst),
        0,
        "DestinationGuard must block unauthorized destinations before any TCP connect"
    );

    // 4. Paid API env var guard check, redirect sanitization (F005) and redirect helper check
    assert!(DestinationGuard::is_forbidden_paid_env_var(
        "OPENAI_API_KEY"
    ));
    assert!(DestinationGuard::is_forbidden_paid_env_var(
        "ANTHROPIC_API_KEY"
    ));
    assert!(DestinationGuard::is_forbidden_paid_env_var(
        "OPENROUTER_API_KEY"
    ));
    assert!(DestinationGuard::is_forbidden_paid_env_var(
        "GEMINI_API_KEY"
    ));
    assert!(!DestinationGuard::is_forbidden_paid_env_var("PATH"));
    let redirect_err = DestinationGuard::reject_redirect(
        307,
        Some("http://user:secret_pass@evil.example.test/cb?access_token=topsecret#frag"),
    )
    .expect_err("redirect must be rejected");
    let rendered = redirect_err.to_string();
    assert!(!rendered.contains("secret_pass"));
    assert!(!rendered.contains("topsecret"));
    assert!(!rendered.contains("access_token"));
    assert!(!rendered.contains("frag"));
    assert!(rendered.contains("evil.example.test/cb"));
    assert!(matches!(
        redirect_err,
        DestinationGuardError::RedirectForbidden {
            status_code: 307,
            ..
        }
    ));

    guard_task.abort();
}

#[tokio::test]
async fn local_anvil_hardening_rejects_foreign_alias_bad_headers_bad_auth_and_validates_all_output_schemas()
 {
    // F004: Reject non-CRLF control bytes in local_router_auth_header.
    for bad_auth in ["Bearer abc\x01def", "Bearer abc\x7f", "Bearer a\rb", "   "] {
        assert!(
            matches!(
                LocalAnvilAdapter::new(
                    LocalAnvilConfig::loopback("http://127.0.0.1:30000")
                        .with_local_router_auth_header(bad_auth)
                ),
                Err(LocalAnvilConfigError::InvalidAuthorizationHeader)
            ),
            "expected InvalidAuthorizationHeader for {bad_auth:?}"
        );
    }

    // F001: Direct LocalAnvilAdapter::start rejects foreign provider alias even with allowed_models=None.
    let connections = Arc::new(AtomicUsize::new(0));
    let conn_counter = Arc::clone(&connections);
    let (guard_url, guard_task) = spawn_loopback_server(move |_stream, _idx| {
        let counter = Arc::clone(&conn_counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    })
    .await;
    let adapter_no_allowlist = LocalAnvilAdapter::new(LocalAnvilConfig::loopback(&guard_url))
        .expect("valid loopback adapter");
    let operator = human_operator("user_operator");
    let foreign_bot = BotDefinition::new(
        BotId::parse("bot_foreign_alias").unwrap(),
        BotVersion::initial(),
        &operator,
        BotDefinitionSpec {
            role: "Foreign Alias Bot".to_owned(),
            instructions: "Test".to_owned(),
            harness: HarnessId::parse("local_anvil").unwrap(),
            model_selection: ModelSelection::new("openai", "anvil-local-32b").unwrap(),
            declared_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
            required_tools: BTreeSet::new(),
            supported_output_types: BTreeSet::from([BotOutputType::Contribution]),
            processing_policy: ProcessingPolicy::local_default(),
        },
    )
    .unwrap();
    let err = adapter_no_allowlist
        .start(local_request(
            "run_foreign_alias_01",
            foreign_bot,
            BotOutputType::Contribution,
            5_000,
        ))
        .await
        .expect_err("foreign provider_alias must fail closed before network I/O");
    assert!(matches!(
        err,
        HarnessStartError::UnavailableSelection { .. }
    ));
    assert_eq!(connections.load(Ordering::SeqCst), 0);
    guard_task.abort();

    // F006: Malformed HTTP framing (out-of-range status 999, whitespace before ':', bare LF) fails closed.
    let (malformed_url, malformed_task) = spawn_loopback_server(|mut stream, idx| async move {
        let _req = read_http_request(&mut stream).await;
        let raw = match idx {
            0 => "HTTP/1.1 999 Weird\r\nContent-Length: 2\r\n\r\n{}",
            1 => "HTTP/1.1 200 OK\r\nContent-Length : 2\r\n\r\n{}",
            _ => "HTTP/1.1 200 OK\r\nX-Test: a\nb\r\nContent-Length: 2\r\n\r\n{}",
        };
        let _ = stream.write_all(raw.as_bytes()).await;
    })
    .await;
    let malformed_adapter =
        LocalAnvilAdapter::new(LocalAnvilConfig::loopback(&malformed_url)).unwrap();
    let bot = local_anvil_bot("anvil-local-32b", ProcessingPolicy::local_default());
    for run_id in ["run_http_999", "run_http_obs_ws", "run_http_bare_lf"] {
        let out = malformed_adapter
            .start(local_request(
                run_id,
                bot.clone(),
                BotOutputType::Contribution,
                5_000,
            ))
            .await
            .unwrap()
            .outcome
            .wait()
            .await;
        assert!(
            matches!(
                out.detail,
                TerminalOutcomeDetail::ProviderFailure { ref code, .. } if code == "http_protocol_error"
            ),
            "expected http_protocol_error for {run_id}, got {:?}",
            out.detail
        );
    }
    malformed_task.abort();

    // F002: All 5 BotOutputType schemas follow OpenAI strict: true rules (closed objects, all properties required)
    // and validate end-to-end including CalculationReport nested item objects.
    let all_cases: Vec<(BotOutputType, Value)> = vec![
        (
            BotOutputType::Contribution,
            json!({
                "summary": "Core inflation eased.",
                "observations": ["Rent slowed"],
                "interpretations": null,
                "citations": ["ev_1"]
            }),
        ),
        (
            BotOutputType::EvidenceSummary,
            json!({
                "summary": "Evidence collected.",
                "citations": ["ev_1"],
                "gaps": null
            }),
        ),
        (
            BotOutputType::Dissent,
            json!({
                "summary": "Alternative view on wage growth.",
                "counter_evidence": ["ev_2"],
                "target_ref": "contrib_1"
            }),
        ),
        (
            BotOutputType::CalculationReport,
            json!({
                "summary": "Computed duration sensitivity.",
                "calculations": [
                    { "label": "DV01", "value": "1420.50", "unit": "USD" },
                    { "label": "Ratio", "value": "1.25", "unit": null }
                ],
                "citations": ["ev_3"]
            }),
        ),
        (
            BotOutputType::HandoffRequest,
            json!({
                "summary": "Request credit desk review.",
                "target_role": "credit_analyst",
                "question": "Check IG spread move.",
                "citations": null
            }),
        ),
    ];

    for (output_type, _) in &all_cases {
        let schema = structured_output_schema(*output_type);
        assert_eq!(schema["additionalProperties"], false);
        let props = schema["properties"].as_object().expect("properties object");
        let reqs: BTreeSet<&str> = schema["required"]
            .as_array()
            .expect("required array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let prop_keys: BTreeSet<&str> = props.keys().map(String::as_str).collect();
        assert_eq!(
            reqs, prop_keys,
            "OpenAI strict schema for {output_type} must require every declared property"
        );
    }

    // Live round-trip across all 5 output types plus invalid CalculationReport item check.
    let responses: Arc<Vec<Value>> = Arc::new(
        all_cases
            .iter()
            .map(|(_, payload)| payload.clone())
            .chain(std::iter::once(json!({
                "summary": "Invalid calc item",
                "calculations": [{ "label": "DV01", "value": "10", "unit": null, "extra": true }],
                "citations": null
            })))
            .collect(),
    );
    let responses_for_server = Arc::clone(&responses);
    let (schema_url, schema_task) = spawn_loopback_server(move |mut stream, idx| {
        let responses = Arc::clone(&responses_for_server);
        async move {
            let _req = read_http_request(&mut stream).await;
            let content = serde_json::to_string(&responses[idx]).unwrap();
            let payload = json!({
                "model": "anvil-local-32b",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": content },
                    "finish_reason": "stop"
                }]
            });
            let _ = stream
                .write_all(&http_json_response("200 OK", &payload))
                .await;
        }
    })
    .await;

    let schema_adapter = LocalAnvilAdapter::new(LocalAnvilConfig::loopback(&schema_url)).unwrap();
    for (idx, (output_type, expected_payload)) in all_cases.into_iter().enumerate() {
        let out = schema_adapter
            .start(local_request(
                &format!("run_schema_{idx}"),
                bot.clone(),
                output_type,
                5_000,
            ))
            .await
            .unwrap()
            .outcome
            .wait()
            .await;
        match out.detail {
            TerminalOutcomeDetail::Completed {
                output_type: actual_ty,
                payload,
            } => {
                assert_eq!(actual_ty, output_type);
                assert_eq!(payload, expected_payload);
            }
            other => panic!("expected Completed for {output_type}, got {other:?}"),
        }
    }

    // Extra field inside CalculationReport.calculations[0] must fail closed as InvalidOutput.
    let bad_calc_out = schema_adapter
        .start(local_request(
            "run_schema_bad_calc",
            bot,
            BotOutputType::CalculationReport,
            5_000,
        ))
        .await
        .unwrap()
        .outcome
        .wait()
        .await;
    assert_eq!(bad_calc_out.kind(), TerminalOutcomeKind::InvalidOutput);

    schema_task.abort();
}
