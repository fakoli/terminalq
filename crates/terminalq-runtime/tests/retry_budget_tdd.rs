//! TDD suite for retry token budget accuracy, prompt token reservation, and
//! failed-request token accounting (`TQ-121`, R005).
//!
//! Covers:
//! 1. Loopback mock router returning `usage.total_tokens = 800` with invalid
//!    JSON (plus schema mismatch, silent model substitution, and HTTP 500 JSON
//!    error with `usage`) records `tokens_used == 800` (not `0`).
//! 2. `LocalAnvilAdapter` reserves estimated prompt tokens (`system_prompt` +
//!    `prompt_payload`) when computing `max_tokens` and fails closed before
//!    dispatch when prompt tokens consume `>= remaining_tokens`.
//! 3. `RunExecutor` + `LocalAnvilAdapter` on `RetryRequired` subtracts
//!    `cumulative_usage` from `effective_budget` before every attempt so the
//!    second upstream HTTP body sets `max_tokens <= 800 - estimated_prompt_tokens`,
//!    records exact failed-request token usage, preserves underlying non-`Completed`
//!    failure categories when error paths report usage, and refuses retries whose
//!    remaining budget cannot cover system + user prompt tokens.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use serde_json::{Value, json};
use terminalq_domain::approval::DisclosureAudience;
use terminalq_domain::bot::{
    BotCapability, BotDefinition, BotDefinitionSpec, BotId, BotOutputType, BotVersion,
    DEFAULT_LOCAL_ENDPOINT_ID, HarnessId, ModelSelection, ProcessingDestination, ProcessingPolicy,
    RoomBotGrants, ToolId, ToolVersion,
};
use terminalq_domain::bot_run::{BotRunId, BotRunState, ExecutionGeneration, TurnBudget, TurnId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::membership::{
    BotCapabilityDisclosure, HistoryBoundary, RoomMember, RoomMemberStatus, RoomMembershipRole,
};
use terminalq_domain::policy::{ObjectVisibility, PrincipalRole, RoomPolicyContext};
use terminalq_domain::room::{ResourceId, Room, RoomId};
use terminalq_domain::room_policy::RoomStatus;
use terminalq_runtime::context::{ContextAssembler, RoomMessageInput};
use terminalq_runtime::execution::{
    AuthorizedEvidence, CompletionPolicy, ExecutionPlan, OutputValidator, RoomCompletionProfile,
    RunExecutionRequest, RunExecutionStores, RunExecutor, ValidationPolicy,
};
use terminalq_runtime::harness::{
    ExecutionRestrictions, HarnessAdapter, HarnessExecutionRequest, HarnessStartError,
    LocalAnvilAdapter, LocalAnvilConfig, TerminalOutcomeDetail, estimate_chat_prompt_tokens,
};
use terminalq_runtime::revocation_bus::RevocationBus;
use terminalq_runtime::tools::{
    ApprovalVerifier, CacheStatus, DocumentRecord, EvidenceEnvelope, EvidenceId,
    EvidenceSourceKind, EvidenceVisibility, ExecutionMode, INITIAL_READONLY_TOOL_VERSION,
    InMemoryApprovalVerifier, InMemoryDocumentProvider, ReadOnlySuiteWorker, ReadOnlyToolSuite,
    SourceReference, StaticPortfolioProvider, TOOL_ID_DOCUMENT_RETRIEVE, ToolBroker, ToolCallId,
    ToolEffectClass, ToolManifestRegistry, ToolWorkerDispatcher,
    register_initial_readonly_manifests,
};
use terminalq_store::approvals::ApprovalStore;
use terminalq_store::bot_runs::{
    BotRunStore, CreateRootRunCommand, EventCauseKind, ExecutionMode as StoreExecutionMode,
};
use terminalq_store::runtime_audit::RuntimeAuditStore;
use terminalq_store::runtime_bots::{
    ProcessingDestinationKind as StoreDestinationKind, ProcessingDestinationRecord,
    ProcessingPolicyRecord, RegisterBotCommand, RuntimeBotStore, UpsertBotRoomGrantCommand,
};
use terminalq_store::startup;
use terminalq_store::tool_calls::ToolCallStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

const T0_RFC3339: &str = "2026-01-10T09:00:00Z";
const T1_RFC3339: &str = "2026-01-10T09:00:02Z";
const T3_RFC3339: &str = "2026-01-10T09:00:06Z";
const T_EXPIRES_RFC3339: &str = "2026-01-10T09:10:00Z";

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct TestDb {
    dir: PathBuf,
    pool: sqlx::SqlitePool,
}

impl TestDb {
    async fn new(label: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "tq-retry-budget-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let db_path = dir.join("store.sqlite");
        let pool = startup::open_local(&db_path, false)
            .await
            .expect("open local test store");
        Self { dir, pool }
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[derive(Debug, Clone)]
struct CapturedHttpRequest {
    request_line: String,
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
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().expect("valid content-length");
            }
        }
    }

    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp).await.expect("read request body");
        assert!(n > 0, "unexpected EOF reading request body");
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);

    CapturedHttpRequest { request_line, body }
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

fn human(id: &str, name: &str) -> Principal {
    Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Human, name).unwrap()
}

fn bot_principal(id: &str, name: &str) -> Principal {
    Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Bot, name).unwrap()
}

fn local_anvil_bot(model_id: &str) -> BotDefinition {
    let operator = human("usr_operator", "Workspace Operator");
    BotDefinition::new(
        BotId::parse("bot_local_anvil").unwrap(),
        BotVersion::initial(),
        &operator,
        BotDefinitionSpec {
            role: "Local Macro Specialist".to_owned(),
            instructions: "Cite authorized evidence only.".to_owned(),
            harness: HarnessId::parse("local_anvil").unwrap(),
            model_selection: ModelSelection::new(DEFAULT_LOCAL_ENDPOINT_ID, model_id).unwrap(),
            declared_capabilities: BTreeSet::from([
                BotCapability::ReadRoomContext,
                BotCapability::PublishContribution,
            ]),
            required_tools: BTreeSet::new(),
            supported_output_types: BTreeSet::from([BotOutputType::Contribution]),
            processing_policy: ProcessingPolicy::local_only(DEFAULT_LOCAL_ENDPOINT_ID).unwrap(),
        },
    )
    .unwrap()
}

fn local_request(
    run_id: &str,
    bot_definition: BotDefinition,
    remaining_tokens: u64,
    prompt_payload: &str,
) -> HarnessExecutionRequest {
    HarnessExecutionRequest {
        run_id: BotRunId::parse(run_id).unwrap(),
        turn_id: TurnId::parse("turn_budget_001").unwrap(),
        execution_generation: ExecutionGeneration::initial(),
        bot_definition,
        requested_destination: Some(
            ProcessingDestination::local(DEFAULT_LOCAL_ENDPOINT_ID).unwrap(),
        ),
        disclosure_authorization: None,
        disclosure_data_scope: None,
        active_policy_revision: Revision::new(1).unwrap(),
        approval_bindings: Vec::new(),
        restrictions: ExecutionRestrictions::privileged_default(),
        budget: TurnBudget::new(15_000, remaining_tokens, 2, 1).unwrap(),
        prompt_payload: prompt_payload.to_owned(),
        expected_output_type: BotOutputType::Contribution,
    }
}

#[tokio::test]
async fn local_anvil_error_paths_record_upstream_usage_tokens() {
    let (url, server_task) = spawn_loopback_server(|mut stream, _idx| async move {
        let req = read_http_request(&mut stream).await;
        if req.request_line.starts_with("POST /v1/chat/completions ") {
            let body_json: Value = serde_json::from_slice(&req.body).expect("valid request json");
            let user_prompt = body_json["messages"][1]["content"].as_str().unwrap_or("");
            let resp = if user_prompt.contains("CASE_INVALID_JSON") {
                http_json_response(
                    "200 OK",
                    &json!({
                        "id": "chatcmpl-err-1",
                        "object": "chat.completion",
                        "model": "anvil-local-32b",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "{not valid json" },
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": 250,
                            "completion_tokens": 550,
                            "total_tokens": 800
                        }
                    }),
                )
            } else if user_prompt.contains("CASE_SCHEMA_MISMATCH") {
                http_json_response(
                    "200 OK",
                    &json!({
                        "id": "chatcmpl-err-2",
                        "object": "chat.completion",
                        "model": "anvil-local-32b",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "{\"observations\":[\"ok\"]}" },
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": 240,
                            "completion_tokens": 400,
                            "total_tokens": 640
                        }
                    }),
                )
            } else if user_prompt.contains("CASE_SUBSTITUTION") {
                http_json_response(
                    "200 OK",
                    &json!({
                        "id": "chatcmpl-err-3",
                        "object": "chat.completion",
                        "model": "unexpected-other-model",
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": "{\"summary\":\"ok\",\"observations\":[\"ok\"],\"interpretations\":null,\"citations\":[]}"
                            },
                            "finish_reason": "stop"
                        }],
                        "usage": { "total_tokens": 410 }
                    }),
                )
            } else {
                http_json_response(
                    "500 Internal Server Error",
                    &json!({
                        "error": { "message": "upstream overloaded" },
                        "usage": { "total_tokens": 125 }
                    }),
                )
            };
            let _ = stream.write_all(&resp).await;
        }
    })
    .await;

    let adapter = LocalAnvilAdapter::new(LocalAnvilConfig::loopback(&url)).unwrap();
    let bot = local_anvil_bot("anvil-local-32b");

    // 1. Invalid JSON content with usage.total_tokens = 800 on remaining_tokens = 1_000.
    let mut handle = adapter
        .start(local_request(
            "run_err_json",
            bot.clone(),
            1_000,
            "CASE_INVALID_JSON",
        ))
        .await
        .expect("start invalid json case");
    while handle.events.recv().await.is_some() {}
    let outcome = handle.outcome.wait().await;
    assert!(matches!(
        outcome.detail,
        TerminalOutcomeDetail::InvalidOutput { .. }
    ));
    assert_eq!(
        outcome.usage.tokens_used, 800,
        "invalid JSON error path must preserve upstream usage.total_tokens == 800"
    );

    // 2. Schema mismatch with usage.total_tokens = 640.
    let mut handle = adapter
        .start(local_request(
            "run_err_schema",
            bot.clone(),
            1_000,
            "CASE_SCHEMA_MISMATCH",
        ))
        .await
        .expect("start schema mismatch case");
    while handle.events.recv().await.is_some() {}
    let outcome = handle.outcome.wait().await;
    assert!(matches!(
        outcome.detail,
        TerminalOutcomeDetail::InvalidOutput { .. }
    ));
    assert_eq!(outcome.usage.tokens_used, 640);

    // 3. Silent model substitution with usage.total_tokens = 410.
    let mut handle = adapter
        .start(local_request(
            "run_err_sub",
            bot.clone(),
            1_000,
            "CASE_SUBSTITUTION",
        ))
        .await
        .expect("start substitution case");
    while handle.events.recv().await.is_some() {}
    let outcome = handle.outcome.wait().await;
    assert!(matches!(
        outcome.detail,
        TerminalOutcomeDetail::UnavailableSelection { .. }
    ));
    assert_eq!(outcome.usage.tokens_used, 410);

    // 4. Non-200 HTTP error carrying usage.total_tokens = 125.
    let mut handle = adapter
        .start(local_request("run_err_http", bot, 1_000, "CASE_HTTP_500"))
        .await
        .expect("start http 500 case");
    while handle.events.recv().await.is_some() {}
    let outcome = handle.outcome.wait().await;
    assert!(matches!(
        outcome.detail,
        TerminalOutcomeDetail::ProviderFailure { .. }
    ));
    assert_eq!(outcome.usage.tokens_used, 125);

    server_task.abort();
}

#[tokio::test]
async fn local_anvil_reserves_prompt_tokens_and_fails_closed_when_budget_cannot_fit_prompt() {
    let captured_posts: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_for_server = Arc::clone(&captured_posts);

    let (url, server_task) = spawn_loopback_server(move |mut stream, _idx| {
        let captured = Arc::clone(&captured_for_server);
        async move {
            let req = read_http_request(&mut stream).await;
            if req.request_line.starts_with("POST /v1/chat/completions ") {
                let body: Value = serde_json::from_slice(&req.body).expect("json body");
                captured.lock().await.push(body);
                let resp = http_json_response(
                    "200 OK",
                    &json!({
                        "id": "chatcmpl-prompt-cap",
                        "object": "chat.completion",
                        "model": "anvil-local-32b",
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": "{\"summary\":\"Grounded\",\"observations\":[\"ok\"],\"interpretations\":null,\"citations\":[]}"
                            },
                            "finish_reason": "stop"
                        }],
                        "usage": { "total_tokens": 90 }
                    }),
                );
                let _ = stream.write_all(&resp).await;
            }
        }
    })
    .await;

    let adapter = LocalAnvilAdapter::new(LocalAnvilConfig::loopback(&url)).unwrap();
    let bot = local_anvil_bot("anvil-local-32b");
    let prompt_payload = "Summarize observed CPI trajectory for Q4.";
    let prompt_tokens = estimate_chat_prompt_tokens(
        bot.instructions(),
        prompt_payload,
        BotOutputType::Contribution,
    );
    assert!(prompt_tokens > 0);

    // 1. Failing closed when prompt_tokens == remaining_tokens (zero requests sent).
    let start_err = adapter
        .start(local_request(
            "run_tight_prompt",
            bot.clone(),
            prompt_tokens,
            prompt_payload,
        ))
        .await
        .expect_err("must fail closed when prompt consumes entire remaining token budget");
    assert!(matches!(
        start_err,
        HarnessStartError::InvalidRequest { .. }
    ));
    assert!(
        captured_posts.lock().await.is_empty(),
        "no upstream HTTP call may occur when prompt tokens exhaust remaining budget"
    );

    // 2. When remaining_tokens = prompt_tokens + 75, max_tokens MUST equal 75.
    let mut handle = adapter
        .start(local_request(
            "run_exact_reserve",
            bot,
            prompt_tokens + 75,
            prompt_payload,
        ))
        .await
        .expect("start within budget");
    while handle.events.recv().await.is_some() {}
    let outcome = handle.outcome.wait().await;
    assert!(matches!(
        outcome.detail,
        TerminalOutcomeDetail::Completed { .. }
    ));

    let posts = captured_posts.lock().await;
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["max_tokens"].as_u64(), Some(75));

    server_task.abort();
}

struct LocalRunEnv {
    owner: Principal,
    bot_p: Principal,
    bot_id: BotId,
    room_id: RoomId,
    bot_definition: BotDefinition,
    room_bot_grants: RoomBotGrants,
    room_context: RoomPolicyContext,
    initiating_member: RoomMember,
    bot_member: RoomMember,
    stores: RunExecutionStores,
    tool_registry: Arc<RwLock<ToolManifestRegistry>>,
}

async fn seed_local_anvil_env(pool: &sqlx::SqlitePool) -> LocalRunEnv {
    let operator = human("usr_operator", "Workspace Operator");
    let owner = human("usr_alice", "Alice");
    let bot_p = bot_principal("prn_bot_local", "Local Desk");
    let bot_id = BotId::parse("bot_local_anvil").unwrap();
    let room_id = RoomId::parse("rm_budget_room").unwrap();
    let policy_rev = Revision::new(1).unwrap();

    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at) VALUES
            ('usr_operator', 'human', 'Workspace Operator', '2026-01-10T08:00:00Z'),
            ('usr_alice', 'human', 'Alice', '2026-01-10T08:00:00Z'),
            ('prn_bot_local', 'bot', 'Local Desk', '2026-01-10T08:00:00Z')",
    )
    .execute(pool)
    .await
    .expect("seed principals");

    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES
            ('rm_budget_room', 'usr_alice', 'Budget Room', '2026-01-10T08:00:00Z')",
    )
    .execute(pool)
    .await
    .expect("seed room");

    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role) VALUES
            ('rm_budget_room', 'usr_alice', 'owner'),
            ('rm_budget_room', 'prn_bot_local', 'member')",
    )
    .execute(pool)
    .await
    .expect("seed room_members");

    let caps = BTreeSet::from([
        BotCapability::ReadRoomContext,
        BotCapability::PublishContribution,
    ]);
    let bot_store = RuntimeBotStore::new(pool.clone());
    let mut proc_policy_rec = ProcessingPolicyRecord::local_default();
    proc_policy_rec.default_destination = ProcessingDestinationRecord {
        kind: StoreDestinationKind::Local,
        endpoint_id: Some(DEFAULT_LOCAL_ENDPOINT_ID.to_owned()),
        destination_id: None,
        provider_id: None,
    };
    proc_policy_rec.allowed_local_endpoints = vec![DEFAULT_LOCAL_ENDPOINT_ID.to_owned()];

    bot_store
        .register_bot(RegisterBotCommand {
            bot_id: bot_id.clone(),
            principal_id: Some(bot_p.id().clone()),
            operator_principal_id: operator.id().clone(),
            display_name: "Local Desk".to_owned(),
            role: "Local Desk Specialist".to_owned(),
            instructions: "Cite authorized evidence only.".to_owned(),
            instructions_summary: "Grounded local desk specialist".to_owned(),
            harness_id: HarnessId::parse("local_anvil").unwrap(),
            model_selection: ModelSelection::new(DEFAULT_LOCAL_ENDPOINT_ID, "anvil-local-32b")
                .unwrap(),
            declared_capabilities: caps.clone(),
            required_tools: BTreeSet::new(),
            supported_output_types: BTreeSet::from([BotOutputType::Contribution]),
            processing_policy: proc_policy_rec.clone(),
            occurred_at: "2026-01-10T08:00:00Z".to_owned(),
        })
        .await
        .expect("register bot");

    bot_store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            granted_by_principal_id: owner.id().clone(),
            policy_revision: policy_rev,
            expected_policy_revision: None,
            allowed_capabilities: caps.clone(),
            allowed_tool_ids: BTreeSet::new(),
            room_processing_policy: proc_policy_rec,
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: "2026-01-10T08:00:00Z".to_owned(),
        })
        .await
        .expect("grant bot in room");

    let local_policy = ProcessingPolicy::local_only(DEFAULT_LOCAL_ENDPOINT_ID).unwrap();
    let bot_definition = BotDefinition::new(
        bot_id.clone(),
        BotVersion::initial(),
        &operator,
        BotDefinitionSpec {
            role: "Local Desk Specialist".to_owned(),
            instructions: "Cite authorized evidence only.".to_owned(),
            harness: HarnessId::parse("local_anvil").unwrap(),
            model_selection: ModelSelection::new(DEFAULT_LOCAL_ENDPOINT_ID, "anvil-local-32b")
                .unwrap(),
            declared_capabilities: caps.clone(),
            required_tools: BTreeSet::new(),
            supported_output_types: BTreeSet::from([BotOutputType::Contribution]),
            processing_policy: local_policy.clone(),
        },
    )
    .unwrap();
    let room_bot_grants = RoomBotGrants::new(
        room_id.clone(),
        policy_rev,
        caps,
        BTreeSet::new(),
        BTreeSet::from([BotOutputType::Contribution]),
        local_policy,
    );
    let room = Room::new(
        room_id.clone(),
        &owner,
        vec![owner.id().clone(), bot_p.id().clone()],
    )
    .unwrap();
    let room_context = RoomPolicyContext::new(room, policy_rev).with_allowed_bot(bot_id.clone());

    let initiating_member = RoomMember::new(
        &owner,
        "alice",
        RoomMembershipRole::Owner,
        RoomMemberStatus::Active,
        HistoryBoundary::explicit_range(0, None, "full room history").unwrap(),
        None,
    )
    .unwrap();
    let bot_disclosure = BotCapabilityDisclosure::new(
        "Workspace Operator",
        "local:local_anvil",
        vec!["read_room_context".to_owned()],
        vec!["read_room_context".to_owned()],
        false,
        false,
    )
    .unwrap();
    let bot_member = RoomMember::new(
        &bot_p,
        "local_desk",
        RoomMembershipRole::Member,
        RoomMemberStatus::Active,
        HistoryBoundary::explicit_range(0, None, "full room history").unwrap(),
        Some(bot_disclosure),
    )
    .unwrap();

    let mut reg = ToolManifestRegistry::new();
    register_initial_readonly_manifests(&mut reg, &operator, T0_RFC3339).unwrap();

    LocalRunEnv {
        owner,
        bot_p,
        bot_id,
        room_id,
        bot_definition,
        room_bot_grants,
        room_context,
        initiating_member,
        bot_member,
        stores: RunExecutionStores::new(
            BotRunStore::new(pool.clone()),
            ToolCallStore::new(pool.clone()),
            ApprovalStore::new(pool.clone()),
            RuntimeAuditStore::new(pool.clone()),
        ),
        tool_registry: Arc::new(RwLock::new(reg)),
    }
}

async fn create_local_run(
    env: &LocalRunEnv,
    run_id_str: &str,
    turn_id_str: &str,
    budget: TurnBudget,
) -> (BotRunId, TurnId) {
    let run_id = BotRunId::parse(run_id_str).unwrap();
    let turn_id = TurnId::parse(turn_id_str).unwrap();
    env.stores
        .bot_runs
        .create_root_run(CreateRootRunCommand {
            run_id: run_id.clone(),
            turn_id: turn_id.clone(),
            room_id: env.room_id.clone(),
            bot_id: env.bot_id.clone(),
            bot_version: Some(BotVersion::initial()),
            initiating_principal_id: env.owner.id().clone(),
            execution_mode: StoreExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord {
                kind: StoreDestinationKind::Local,
                endpoint_id: Some(DEFAULT_LOCAL_ENDPOINT_ID.to_owned()),
                destination_id: None,
                provider_id: None,
            },
            policy_revision: Revision::new(1).unwrap(),
            budget,
            cause_kind: EventCauseKind::Submission,
            occurred_at: T0_RFC3339.to_owned(),
        })
        .await
        .expect("create root run");
    (run_id, turn_id)
}

fn build_local_run_request(
    env: &LocalRunEnv,
    run_id: BotRunId,
    turn_id: TurnId,
    budget: TurnBudget,
) -> RunExecutionRequest {
    let ev = EvidenceEnvelope {
        call_id: ToolCallId::parse("tc_retry_01").unwrap(),
        evidence_id: EvidenceId::parse("ev_retry_01").unwrap(),
        run_id: run_id.clone(),
        tool_id: ToolId::parse(TOOL_ID_DOCUMENT_RETRIEVE).unwrap(),
        tool_version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION).unwrap(),
        effect_class: ToolEffectClass::ReadOnly,
        source_refs: vec![
            SourceReference::new(
                "synthetic://docs/cpi_q4",
                "Q4 CPI Release",
                EvidenceSourceKind::Document,
                None,
            )
            .unwrap(),
        ],
        observation_time: T0_RFC3339.to_owned(),
        retrieved_at: T1_RFC3339.to_owned(),
        execution_mode: ExecutionMode::Synthetic,
        cache_status: CacheStatus::CacheHit,
        warnings: Vec::new(),
        visibility: EvidenceVisibility::Room,
        confidence: None,
        revoked: false,
        redacted_reason: None,
        calculation_lineage: None,
        output: json!({ "excerpt": "Core CPI cooled to 2.7% YoY." }),
    };

    let plan = ExecutionPlan::new(
        "plan_retry_budget",
        RoomCompletionProfile::ResearchDesk,
        ExecutionMode::Synthetic,
    )
    .with_requires_synthesis(false);

    RunExecutionRequest {
        run_id: run_id.clone(),
        turn_id,
        root_run_id: run_id,
        execution_generation: ExecutionGeneration::initial(),
        lease_owner: "worker_budget_1".to_owned(),
        lease_acquired_at: T0_RFC3339.to_owned(),
        lease_expires_at: T_EXPIRES_RFC3339.to_owned(),
        completed_at: T3_RFC3339.to_owned(),
        room_id: env.room_id.clone(),
        room_status: RoomStatus::Active,
        input_cutoff_seq: 10,
        policy_revision: Revision::new(1).unwrap(),
        enqueued_revocation_epoch: 0,
        initiating_user: env.owner.clone(),
        initiating_session_id: "sess_alice_budget".to_owned(),
        initiating_role: PrincipalRole::Owner,
        initiating_member: env.initiating_member.clone(),
        acting_bot_principal: env.bot_p.clone(),
        bot_member: env.bot_member.clone(),
        bot_definition: env.bot_definition.clone(),
        room_bot_grants: env.room_bot_grants.clone(),
        room_context: env.room_context.clone(),
        room_capture_policy: None,
        requested_destination: Some(
            ProcessingDestination::local(DEFAULT_LOCAL_ENDPOINT_ID).unwrap(),
        ),
        disclosure_authorization: None,
        disclosure_data_scope: None,
        target_audience: DisclosureAudience::Room(env.room_id.clone()),
        restrictions: ExecutionRestrictions::privileged_default(),
        expected_output_type: BotOutputType::Contribution,
        budget,
        byte_budget_override: None,
        allow_partial_truncation: true,
        max_memory_items: 4,
        delegation: None,
        messages: vec![RoomMessageInput {
            message_id: "msg_cpi".to_owned(),
            room_id: env.room_id.clone(),
            room_seq: 1,
            author_principal_id: env.owner.id().clone(),
            author_display_name: "Alice".to_owned(),
            body: "Check CPI.".to_owned(),
            visibility: ObjectVisibility::Room {
                room_id: env.room_id.clone(),
                owner: env.owner.id().clone(),
            },
            is_triggering_message: true,
            mandatory_marker: None,
            revoked: false,
        }],
        artifacts: Vec::new(),
        preloaded_tool_evidence: Vec::new(),
        supplemental_evidence: Vec::new(),
        planned_tools: Vec::new(),
        pre_observed_sources: BTreeMap::new(),
        pre_authorized_evidence: vec![AuthorizedEvidence {
            envelope: ev,
            authorized_for_audience: true,
            origin_room_id: Some(env.room_id.clone()),
            owner_principal_id: None,
        }],
        known_contributions: Vec::new(),
        required_conflicts: Vec::new(),
        required_dissent_contribution_ids: BTreeSet::new(),
        execution_plan: plan,
        synthesis_completed: true,
        contribution_id: ResourceId::parse("contrib_retry_budget_1").unwrap(),
        worker_cancel_token: None,
    }
}

fn build_tool_broker(tool_registry: &Arc<RwLock<ToolManifestRegistry>>) -> Arc<ToolBroker> {
    let suite = Arc::new(ReadOnlyToolSuite::with_initial_tools(
        Arc::new(InMemoryDocumentProvider::new(
            Vec::<DocumentRecord>::new(),
            CacheStatus::CacheHit,
            EvidenceVisibility::Room,
        )),
        Arc::new(StaticPortfolioProvider::demo("pf_demo", T0_RFC3339)),
    ));
    Arc::new(ToolBroker::new(
        Arc::clone(tool_registry),
        Arc::new(InMemoryApprovalVerifier::new()) as Arc<dyn ApprovalVerifier>,
        Arc::new(ReadOnlySuiteWorker::new(suite, Arc::clone(tool_registry)))
            as Arc<dyn ToolWorkerDispatcher>,
    ))
}

#[tokio::test]
async fn run_executor_retry_subtracts_cumulative_usage_and_caps_second_attempt_max_tokens() {
    let db = TestDb::new("retry_cap").await;
    let env = seed_local_anvil_env(&db.pool).await;
    let captured_posts: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_for_server = Arc::clone(&captured_posts);

    let (url, server_task) = spawn_loopback_server(move |mut stream, _idx| {
        let captured = Arc::clone(&captured_for_server);
        async move {
            let req = read_http_request(&mut stream).await;
            if req.request_line.starts_with("POST /v1/chat/completions ") {
                let body: Value = serde_json::from_slice(&req.body).expect("json body");
                let attempt_idx = {
                    let mut guard = captured.lock().await;
                    let idx = guard.len();
                    guard.push(body);
                    idx
                };
                let resp = if attempt_idx == 0 {
                    // Attempt 1: schema-valid JSON, but cites nonexistent evidence -> triggers RetryRequired!
                    // Consumes 1_200 tokens out of 2_000, leaving 800 remaining.
                    http_json_response(
                        "200 OK",
                        &json!({
                            "id": "chatcmpl-retry-1",
                            "object": "chat.completion",
                            "model": "anvil-local-32b",
                            "choices": [{
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "content": "{\"summary\":\"Core CPI cooled to 2.7%.\",\"observations\":[\"Core CPI cooled to 2.7%.\"],\"interpretations\":null,\"citations\":[\"ev_missing_00\"]}"
                                },
                                "finish_reason": "stop"
                            }],
                            "usage": {
                                "prompt_tokens": 350,
                                "completion_tokens": 850,
                                "total_tokens": 1200
                            }
                        }),
                    )
                } else {
                    // Attempt 2: grounded with authorized `ev_retry_01`, consuming 150 tokens.
                    http_json_response(
                        "200 OK",
                        &json!({
                            "id": "chatcmpl-retry-2",
                            "object": "chat.completion",
                            "model": "anvil-local-32b",
                            "choices": [{
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "content": "{\"summary\":\"Core CPI cooled to 2.7% YoY.\",\"observations\":[\"Core CPI cooled to 2.7% YoY.\"],\"interpretations\":null,\"citations\":[\"ev_retry_01\"]}"
                                },
                                "finish_reason": "stop"
                            }],
                            "usage": {
                                "prompt_tokens": 110,
                                "completion_tokens": 40,
                                "total_tokens": 150
                            }
                        }),
                    )
                };
                let _ = stream.write_all(&resp).await;
            }
        }
    })
    .await;

    let adapter = Arc::new(LocalAnvilAdapter::new(LocalAnvilConfig::loopback(&url)).unwrap());
    let executor = RunExecutor::new(
        Arc::new(ContextAssembler::synthetic(RevocationBus::new())),
        Arc::clone(&env.tool_registry),
        build_tool_broker(&env.tool_registry),
        adapter,
        OutputValidator::new(ValidationPolicy {
            max_correction_retries: 1,
            ..ValidationPolicy::default()
        }),
        CompletionPolicy::default(),
        env.stores.clone(),
    );

    let total_budget_tokens = 4_000u64;
    let attempt_1_tokens = 1_200u64;
    let remaining_after_attempt_1 = total_budget_tokens - attempt_1_tokens;
    let budget = TurnBudget::new(30_000, total_budget_tokens, 2, 0).unwrap();
    let (run_id, turn_id) =
        create_local_run(&env, "run_retry_cap_01", "trn_retry_01", budget).await;
    let req = build_local_run_request(&env, run_id.clone(), turn_id, budget);

    let result = executor
        .execute_run(req)
        .await
        .expect("retry run must settle cleanly");
    assert_eq!(
        result.run.status,
        BotRunState::Completed,
        "expected Completed, got {:?} (code={:?}, detail={:?}, posts={})",
        result.run.status,
        result.run.failure_code,
        result.run.failure_detail,
        captured_posts.lock().await.len()
    );
    assert_eq!(result.validation_attempts, 2);
    assert_eq!(result.run.budget.tokens_used, attempt_1_tokens + 150);
    assert_eq!(
        result.run.budget.remaining_tokens,
        total_budget_tokens - (attempt_1_tokens + 150)
    );

    let posts = captured_posts.lock().await;
    assert_eq!(
        posts.len(),
        2,
        "must have dispatched initial + retry attempt"
    );

    let first_system = posts[0]["messages"][0]["content"].as_str().unwrap();
    let first_user = posts[0]["messages"][1]["content"].as_str().unwrap();
    let first_estimated_prompt_tokens = terminalq_runtime::context::estimate_tokens(first_system)
        + terminalq_runtime::context::estimate_tokens(first_user);
    let first_max_tokens = posts[0]["max_tokens"]
        .as_u64()
        .expect("first attempt max_tokens");
    assert_eq!(
        first_max_tokens,
        total_budget_tokens - first_estimated_prompt_tokens
    );

    let second_system = posts[1]["messages"][0]["content"].as_str().unwrap();
    let second_user = posts[1]["messages"][1]["content"].as_str().unwrap();
    let second_estimated_prompt_tokens = terminalq_runtime::context::estimate_tokens(second_system)
        + terminalq_runtime::context::estimate_tokens(second_user);
    let second_max_tokens = posts[1]["max_tokens"]
        .as_u64()
        .expect("second attempt max_tokens");

    assert!(
        second_estimated_prompt_tokens < remaining_after_attempt_1,
        "second attempt prompt ({second_estimated_prompt_tokens}) must fit inside {remaining_after_attempt_1} remaining tokens"
    );
    assert!(
        second_max_tokens <= remaining_after_attempt_1 - second_estimated_prompt_tokens,
        "second attempt max_tokens ({second_max_tokens}) must not exceed remaining {remaining_after_attempt_1} minus estimated prompt tokens ({second_estimated_prompt_tokens})"
    );
    assert_eq!(
        second_max_tokens,
        remaining_after_attempt_1 - second_estimated_prompt_tokens
    );

    server_task.abort();
}

#[tokio::test]
async fn run_executor_persists_failed_request_tokens_and_blocks_retry_over_budget() {
    let db = TestDb::new("failed_tokens_and_block").await;
    let env = seed_local_anvil_env(&db.pool).await;
    let captured_posts: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_for_server = Arc::clone(&captured_posts);

    let (url, server_task) = spawn_loopback_server(move |mut stream, _idx| {
        let captured = Arc::clone(&captured_for_server);
        async move {
            let req = read_http_request(&mut stream).await;
            if req.request_line.starts_with("POST /v1/chat/completions ") {
                let body: Value = serde_json::from_slice(&req.body).expect("json body");
                let call_idx = {
                    let mut guard = captured.lock().await;
                    let idx = guard.len();
                    guard.push(body);
                    idx
                };
                let resp = if call_idx == 0 {
                    // Run 1: Invalid JSON response with usage.total_tokens = 800.
                    http_json_response(
                        "200 OK",
                        &json!({
                            "id": "chatcmpl-fail-800",
                            "object": "chat.completion",
                            "model": "anvil-local-32b",
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": "INVALID JSON" },
                                "finish_reason": "stop"
                            }],
                            "usage": { "total_tokens": 3200 }
                        }),
                    )
                } else {
                    // Run 2, Attempt 1: RetryRequired consuming 3_980 / 4_000 tokens -> only 20 left,
                    // which cannot fit the retry prompt so Attempt 2 must be blocked before HTTP dispatch.
                    http_json_response(
                        "200 OK",
                        &json!({
                            "id": "chatcmpl-exhaust-980",
                            "object": "chat.completion",
                            "model": "anvil-local-32b",
                            "choices": [{
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "content": "{\"summary\":\"Uncited claim.\",\"observations\":[\"Uncited claim.\"],\"interpretations\":null,\"citations\":[\"ev_missing_99\"]}"
                                },
                                "finish_reason": "stop"
                            }],
                            "usage": { "total_tokens": 3980 }
                        }),
                    )
                };
                let _ = stream.write_all(&resp).await;
            }
        }
    })
    .await;

    let adapter = Arc::new(LocalAnvilAdapter::new(LocalAnvilConfig::loopback(&url)).unwrap());
    let executor = RunExecutor::new(
        Arc::new(ContextAssembler::synthetic(RevocationBus::new())),
        Arc::clone(&env.tool_registry),
        build_tool_broker(&env.tool_registry),
        adapter,
        OutputValidator::new(ValidationPolicy {
            max_correction_retries: 1,
            ..ValidationPolicy::default()
        }),
        CompletionPolicy::default(),
        env.stores.clone(),
    );

    // Run 1: Invalid JSON fails run, but persists exact 3_200 tokens consumed (not 0).
    let budget = TurnBudget::new(30_000, 4_000, 2, 0).unwrap();
    let (run_id_1, turn_id_1) =
        create_local_run(&env, "run_fail_tokens_01", "trn_fail_01", budget).await;
    let res_1 = executor
        .execute_run(build_local_run_request(&env, run_id_1, turn_id_1, budget))
        .await
        .expect("run 1 settles as failed");
    assert_eq!(res_1.run.status, BotRunState::Failed);
    assert_eq!(res_1.run.failure_code.as_deref(), Some("invalid_output"));
    assert_eq!(
        res_1.run.budget.tokens_used, 3_200,
        "failed run must persist upstream tokens_used == 3200"
    );
    assert_eq!(res_1.run.budget.remaining_tokens, 800);

    // Run 2: RetryRequired after burning 3_980/4_000 tokens must refuse Attempt 2 before HTTP dispatch
    // with `budget_exceeded` (never falling through to `invalid_harness_request`).
    let (run_id_2, turn_id_2) =
        create_local_run(&env, "run_retry_block_02", "trn_fail_02", budget).await;
    let res_2 = executor
        .execute_run(build_local_run_request(&env, run_id_2, turn_id_2, budget))
        .await
        .expect("run 2 settles as failed");
    assert_eq!(res_2.run.status, BotRunState::Failed);
    assert_eq!(res_2.run.failure_code.as_deref(), Some("budget_exceeded"));
    assert_eq!(res_2.run.budget.tokens_used, 3_980);
    assert_eq!(res_2.run.budget.remaining_tokens, 20);
    assert_eq!(
        captured_posts.lock().await.len(),
        2,
        "run 2 attempt 2 must be blocked locally without making a third HTTP request"
    );

    server_task.abort();
}

#[tokio::test]
async fn run_executor_preserves_error_category_when_failed_usage_overruns_and_reserves_system_prompt_on_retry()
 {
    let db = TestDb::new("error_category_and_sys_reserve").await;
    let env = seed_local_anvil_env(&db.pool).await;
    let captured_posts: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_for_server = Arc::clone(&captured_posts);
    let system_prompt_tokens = estimate_chat_prompt_tokens(
        env.bot_definition.instructions(),
        "",
        BotOutputType::Contribution,
    );

    let (url, server_task) = spawn_loopback_server(move |mut stream, _idx| {
        let captured = Arc::clone(&captured_for_server);
        async move {
            let req = read_http_request(&mut stream).await;
            if req.request_line.starts_with("POST /v1/chat/completions ") {
                let body: Value = serde_json::from_slice(&req.body).expect("json body");
                let user_prompt = body["messages"][1]["content"].as_str().unwrap_or("").to_owned();
                let user_tokens = terminalq_runtime::context::estimate_tokens(&user_prompt);
                let call_idx = {
                    let mut guard = captured.lock().await;
                    let idx = guard.len();
                    guard.push(body);
                    idx
                };
                let resp = if call_idx == 0 {
                    // Run 1: Invalid JSON with usage (1_500) exceeding budget (1_000).
                    // Underlying `invalid_output` failure category must be preserved (F-005).
                    http_json_response(
                        "200 OK",
                        &json!({
                            "id": "chatcmpl-overrun-err",
                            "object": "chat.completion",
                            "model": "anvil-local-32b",
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": "NOT JSON" },
                                "finish_reason": "stop"
                            }],
                            "usage": { "total_tokens": 4500 }
                        }),
                    )
                } else {
                    // Run 2: Narrow boundary where remaining_tokens == user_tokens + system_prompt_tokens
                    // (fits user prompt alone, but leaves zero completion budget once system prompt is reserved).
                    // Must fail closed in retry budgeting with `budget_exceeded` (F-004), not `invalid_harness_request`.
                    let total_budget = 4_000u64;
                    let target_remaining = user_tokens + system_prompt_tokens;
                    let burned = total_budget.saturating_sub(target_remaining);
                    http_json_response(
                        "200 OK",
                        &json!({
                            "id": "chatcmpl-narrow-boundary",
                            "object": "chat.completion",
                            "model": "anvil-local-32b",
                            "choices": [{
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "content": "{\"summary\":\"Uncited claim.\",\"observations\":[\"Uncited claim.\"],\"interpretations\":null,\"citations\":[\"ev_missing_99\"]}"
                                },
                                "finish_reason": "stop"
                            }],
                            "usage": { "total_tokens": burned }
                        }),
                    )
                };
                let _ = stream.write_all(&resp).await;
            }
        }
    })
    .await;

    let adapter = Arc::new(LocalAnvilAdapter::new(LocalAnvilConfig::loopback(&url)).unwrap());
    let executor = RunExecutor::new(
        Arc::new(ContextAssembler::synthetic(RevocationBus::new())),
        Arc::clone(&env.tool_registry),
        build_tool_broker(&env.tool_registry),
        adapter,
        OutputValidator::new(ValidationPolicy {
            max_correction_retries: 1,
            ..ValidationPolicy::default()
        }),
        CompletionPolicy::default(),
        env.stores.clone(),
    );

    // Run 1: Error path with over-budget usage keeps `invalid_output` (not overwritten by `budget_exceeded`).
    let budget_1 = TurnBudget::new(30_000, 4_000, 2, 0).unwrap();
    let (run_id_1, turn_id_1) =
        create_local_run(&env, "run_overrun_err_01", "trn_overrun_01", budget_1).await;
    let res_1 = executor
        .execute_run(build_local_run_request(&env, run_id_1, turn_id_1, budget_1))
        .await
        .expect("run 1 settles as failed");
    assert_eq!(res_1.run.status, BotRunState::Failed);
    assert_eq!(
        res_1.run.failure_code.as_deref(),
        Some("invalid_output"),
        "post-attempt budget check must not overwrite underlying InvalidOutput category"
    );
    assert_eq!(res_1.run.budget.tokens_used, 4_000);
    assert_eq!(res_1.run.budget.remaining_tokens, 0);

    // Run 2: Narrow system-prompt boundary on retry fails closed with `budget_exceeded`, zero 2nd HTTP call.
    let budget_2 = TurnBudget::new(30_000, 4_000, 2, 0).unwrap();
    let (run_id_2, turn_id_2) =
        create_local_run(&env, "run_narrow_sys_02", "trn_narrow_02", budget_2).await;
    let res_2 = executor
        .execute_run(build_local_run_request(&env, run_id_2, turn_id_2, budget_2))
        .await
        .expect("run 2 settles as failed");
    assert_eq!(res_2.run.status, BotRunState::Failed);
    assert_eq!(
        res_2.run.failure_code.as_deref(),
        Some("budget_exceeded"),
        "system-prompt reservation must fail closed with budget_exceeded instead of invalid_harness_request"
    );
    assert_eq!(
        captured_posts.lock().await.len(),
        2,
        "run 2 attempt 2 must be refused before HTTP dispatch"
    );

    server_task.abort();
}
