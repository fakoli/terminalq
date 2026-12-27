//! End-to-end TDD suite for atomic `APPROVE ONCE` auto-resumption and main-chat
//! follow-up publishing (`terminalq-09-runtime-live-wiring:T907`, `R007`, `D-C3`, `D001`).
//!
//! Verifies:
//! 1. Fast-path `APPROVE ONCE` settling within `1500ms`: single-use grant consumed
//!    atomically (`uses_consumed = 1`, `status = "consumed"`), HTTP `200` returns
//!    `resumed_turn_id`, `resumed_run_id`, and inline `published_contribution_id`,
//!    follow-up contribution persisted in main chat reply-linked to the approval
//!    turn, durable SSE emits `contribution.created` and `approval.resolved`,
//!    idempotent replay returns the same `published_contribution_id` with zero
//!    duplicate publications, and re-decision with a new key fails with HTTP `409`.
//! 2. Slow-path exceeding the bounded inline wait: HTTP `200` returns
//!    `resumed_turn_id`, `resumed_run_id`, and `published_contribution_id: null`,
//!    while background completion commits single-use consumption + main-chat
//!    follow-up and delivers `contribution.created` and `approval.resolved` over
//!    durable SSE.
//! 3. Disclosure `approve_once` auto-resume (`POST /api/v1/me/disclosures/{id}/decide`):
//!    publishes reply-linked main-chat contribution, resumes the blocked `BotRun`
//!    to `completed`, emits `contribution.created` + `disclosure.resolved` carrying
//!    `resumed_run_id` and `published_contribution_id`, and rejects duplicate
//!    re-decisions with HTTP `409`.
//! 4. Duplicate / re-decision on already-approved, denied, expired, revoked, or
//!    revoked-service-binding approvals fails closed with HTTP `409` and publishes
//!    NO follow-up contribution.

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use chrono::{DateTime, TimeZone, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use terminalq_api::auth::{AuthState, LOCAL_OWNER_PRINCIPAL_ID};
use terminalq_api::config::Mode;
use terminalq_api::rooms_lifecycle::{RoomsLifecycleState, router_with_state as rooms_router};
use terminalq_api::rooms_messages::{RoomsMessagesState, router_with_state as messages_router};
use terminalq_api::runtime_approval_routes::{
    RuntimeApprovalRoutesState, router as runtime_approval_router,
};
use terminalq_api::services_disclosure_routes::{
    ServicesDisclosureState, router as services_disclosure_router,
};
use terminalq_api::sse::SseService;
use terminalq_domain::approval::{ApprovalId, CanonicalArgsDigest, DisclosureAudience};
use terminalq_domain::bot::{
    BotCapability, BotId, BotOutputType, BotVersion, HarnessId, ModelSelection, ToolId, ToolVersion,
};
use terminalq_domain::bot_run::{
    BotRunId, BotRunState, BudgetUsage, ExecutionGeneration, TurnBudget, TurnId,
};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyMode,
    PolicyService, PrincipalRole, ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_runtime::approval_resume::{
    ApprovalContinuationExecutor, ApprovalFollowupContent, ApprovalResumeContext,
    BoxedApprovalContinuationFuture, DEFAULT_APPROVAL_RESUME_WAIT,
};
use terminalq_runtime::revocation_bus::RevocationBus;
use terminalq_store::approvals::{ApprovalStore, RequestApprovalCommand, RevokeApprovalCommand};
use terminalq_store::bot_runs::{
    BotRunStore, CreateRootRunCommand, EventCauseKind, ExecutionMode, TransitionBotRunCommand,
};
use terminalq_store::disclosures::{
    CreateDisclosureProposalRequest, DisclosureAudienceScope, DisclosureStore,
    compute_content_sha256,
};
use terminalq_store::events::EventStore;
use terminalq_store::messages::MessageStore;
use terminalq_store::room_lifecycle::RoomLifecycleStore;
use terminalq_store::runtime_bots::{
    ProcessingDestinationRecord, ProcessingPolicyRecord, RegisterBotCommand, RuntimeBotStore,
    UpsertBotRoomGrantCommand,
};
use terminalq_store::service_bindings::{
    ConnectServiceBindingRequest, RevokeServiceBindingRequest, ServiceBindingStore,
    ServiceProviderKind, VaultStatus,
};
use terminalq_store::startup;
use terminalq_store::tool_calls::{
    CreateToolCallCommand, ToolCallCostSummaryRecord, ToolCallStatus, ToolCallStore,
    WorkerIsolationReceiptRecord,
};
use tower::ServiceExt;

const TEST_OWNER_SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const DIGEST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIGEST_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const FIXED_NOW: &str = "2026-06-01T12:00:00Z";
const FIXED_EXPIRES: &str = "2026-06-01T12:30:00Z";

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

fn fixed_clock(dt: DateTime<Utc>) -> impl Fn() -> DateTime<Utc> + Send + Sync + 'static {
    move || dt
}

fn default_clock_dt() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 5).unwrap()
}

struct TempDb {
    dir: PathBuf,
    pool: SqlitePool,
}

impl TempDb {
    async fn new(label: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "terminalq-approval-autoresume-{label}-{}-{seq}",
            std::process::id(),
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let pool = startup::open_local(&dir.join("terminalq.sqlite3"), false)
            .await
            .expect("open store");
        Self { dir, pool }
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn send_json(
    app: &Router,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, "127.0.0.1:43111")
        .header(ORIGIN, "http://127.0.0.1:43111");
    if let Some(c) = cookie {
        builder = builder.header(COOKIE, c);
    }
    let req = if let Some(payload) = body {
        builder
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let parsed = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes).to_string() }))
    };
    (status, headers, parsed)
}

async fn bootstrap_owner_cookie(app: &Router) -> String {
    let (status, headers, body) = send_json(
        app,
        Method::POST,
        "/api/v1/session/bootstrap",
        None,
        Some(json!({ "secret": TEST_OWNER_SECRET })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "bootstrap failed: {body}");
    headers
        .get(SET_COOKIE)
        .expect("Set-Cookie header")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

struct SeededApprovalContext {
    room_id: RoomId,
    owner_id: PrincipalId,
    bot_id: BotId,
    bot_principal_id: PrincipalId,
    trigger_contribution_id: String,
    turn_id: TurnId,
    run_id: BotRunId,
    approval_id: ApprovalId,
}

async fn seed_room_turn_and_pending_approval(
    pool: &SqlitePool,
    app: &Router,
    cookie: &str,
    suffix: &str,
    target_resource_id: &str,
) -> SeededApprovalContext {
    let owner_id = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).unwrap();

    // Create a room via the rooms API so room_settings / room_members / room_member_details are canonical.
    let (st, _, created_room) = send_json(
        app,
        Method::POST,
        "/api/v1/rooms",
        Some(cookie),
        Some(json!({
            "title": format!("Approval Desk {suffix}"),
            "profile": "general",
            "room_kind": "persistent",
            "idempotency_key": format!("idem-room-{suffix}-001")
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CREATED,
        "create room failed: {created_room}"
    );
    let room_id_str = created_room["room"]["room_id"].as_str().unwrap().to_owned();
    let room_id = RoomId::parse(&room_id_str).unwrap();

    // Register bot + room grant + tool manifest.
    let bot_id = BotId::parse(format!("bot_vigil_{suffix}")).unwrap();
    let tool_id = ToolId::parse("portfolio_inspect").unwrap();
    let bot_store = RuntimeBotStore::new(pool.clone());
    let bot_detail = bot_store
        .register_bot(RegisterBotCommand {
            bot_id: bot_id.clone(),
            principal_id: None,
            operator_principal_id: owner_id.clone(),
            display_name: "Vigil".to_owned(),
            role: "Tax-lot and risk specialist".to_owned(),
            instructions: "Inspect authorized tax lots read-only.".to_owned(),
            instructions_summary: "Read-only tax-lot specialist.".to_owned(),
            harness_id: HarnessId::parse("synthetic").unwrap(),
            model_selection: ModelSelection::new("local_anvil", "synthetic-v1").unwrap(),
            declared_capabilities: BTreeSet::from([
                BotCapability::ReadRoomContext,
                BotCapability::InspectPortfolio,
                BotCapability::PublishContribution,
            ]),
            required_tools: BTreeSet::from([tool_id.clone()]),
            supported_output_types: BTreeSet::from([
                BotOutputType::Contribution,
                BotOutputType::EvidenceSummary,
            ]),
            processing_policy: ProcessingPolicyRecord::local_default(),
            occurred_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("register bot");
    let bot_principal_id = PrincipalId::parse(bot_detail.bot.principal_id).unwrap();

    // Add bot as active member of the room.
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES (?, ?, 'member')",
    )
    .bind(room_id.as_str())
    .bind(bot_principal_id.as_str())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT OR IGNORE INTO room_member_details (
             room_id, principal_id, handle, status, history_visible_from_seq, joined_at
         ) VALUES (?, ?, '@vigil', 'active', 1, ?)",
    )
    .bind(room_id.as_str())
    .bind(bot_principal_id.as_str())
    .bind(FIXED_NOW)
    .execute(pool)
    .await
    .unwrap();

    bot_store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            granted_by_principal_id: owner_id.clone(),
            policy_revision: Revision::new(1).unwrap(),
            expected_policy_revision: None,
            allowed_capabilities: BTreeSet::from([
                BotCapability::ReadRoomContext,
                BotCapability::InspectPortfolio,
                BotCapability::PublishContribution,
            ]),
            allowed_tool_ids: BTreeSet::from([tool_id.clone()]),
            room_processing_policy: ProcessingPolicyRecord::local_default(),
            personal_resource_access_granted: true,
            private_publish_permission_granted: false,
            updated_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("upsert room grant");

    let manifest_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tool_manifests WHERE tool_id = 'portfolio_inspect' AND version = '1.0.0')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    if !manifest_exists {
        sqlx::query(
            "INSERT INTO tool_manifests (
                tool_id, version, revision, status, display_name, description, effect_class,
                required_scopes_json, service_dependencies_json, allowed_destinations_json,
                approval_required, input_schema_digest, output_schema_digest,
                input_schema_summary, output_schema_summary, resource_limits_json,
                container_isolation_required, approved_by_principal_id,
                created_at, updated_at, disabled_at
             ) VALUES (
                'portfolio_inspect', '1.0.0', 1, 'enabled', 'Portfolio Inspect', 'Read-only tax-lot table', 'read_only',
                '[\"portfolio:positions:read\"]', '[\"portfolio\"]', '[\"local_anvil\"]',
                1, ?, ?,
                'symbol string', 'lot summary',
                '{\"max_cpu_millis\":500,\"max_memory_mib\":256,\"max_pids\":32,\"timeout_ms\":5000,\"max_output_bytes\":65536,\"network_egress\":\"none\",\"read_only_root_fs\":true}',
                1, ?,
                ?, ?, NULL
             )",
        )
        .bind(DIGEST_A)
        .bind(DIGEST_B)
        .bind(owner_id.as_str())
        .bind(FIXED_NOW)
        .bind(FIXED_NOW)
        .execute(pool)
        .await
        .expect("seed tool manifest");
    }

    // Seed an originating main-chat message + room_turns + room_bot_runs row so
    // the auto-resumed follow-up contribution reply-links to the approval turn.
    let trigger_contribution_id = format!("ctb_trigger_{suffix}");
    let turn_id = TurnId::parse(format!("trn_nw_{suffix}")).unwrap();
    let run_id = BotRunId::parse(format!("run_vigil_{suffix}")).unwrap();

    sqlx::query(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, revision,
             author_principal_id, contribution_kind, title, body, summary, status,
             stance, root_contribution_id, parent_contribution_id, addressing_mode,
             audience_json, addressed_principal_ids_json, turn_id, bot_run_id,
             handoff_id, starter_id, created_at
         ) VALUES (?, ?, 1, 1, 1, ?, 'message', '', 'Compare AAPL tax lots @vigil', '', 'filed',
                   NULL, NULL, NULL, 'explicit_selection', '[]', '[]', NULL, NULL, NULL, NULL, ?)",
    )
    .bind(&trigger_contribution_id)
    .bind(room_id.as_str())
    .bind(owner_id.as_str())
    .bind(FIXED_NOW)
    .execute(pool)
    .await
    .expect("seed trigger message");

    sqlx::query(
        "INSERT INTO room_turns (
             turn_id, room_id, revision, initiator_principal_id,
             trigger_contribution_id, root_contribution_id, status,
             input_cutoff_seq, policy_revision, roster_revision,
             mandate_version_id, rebrief_of_artifact_id,
             planned_bot_principal_ids_json, missing_contributions_json,
             max_bot_replies, max_handoff_hops, max_runs, max_tool_calls,
             token_budget, run_timeout_seconds, bot_replies_used,
             max_hop_depth_used, runs_used, tool_calls_used, tokens_used,
             elapsed_ms, coordinator_synthesis_contribution_id,
             created_at, updated_at, settled_at
         ) VALUES (?, ?, 1, ?, ?, ?, 'running', 1, 1, 1, NULL, NULL, ?, '[]',
                   3, 2, 4, 10, 10000, 60, 1, 0, 1, 0, 0, 0, NULL, ?, ?, NULL)",
    )
    .bind(turn_id.as_str())
    .bind(room_id.as_str())
    .bind(owner_id.as_str())
    .bind(&trigger_contribution_id)
    .bind(&trigger_contribution_id)
    .bind(json!([bot_principal_id.as_str()]).to_string())
    .bind(FIXED_NOW)
    .bind(FIXED_NOW)
    .execute(pool)
    .await
    .expect("seed room_turns");

    sqlx::query(
        "INSERT INTO room_bot_runs (
             run_id, turn_id, room_id, bot_principal_id, status, revision,
             execution_generation, queue_position, parent_run_id, hop_depth,
             input_cutoff_seq, contribution_id, failure_reason,
             tool_calls_used, tokens_used, started_at, completed_at, created_at
         ) VALUES (?, ?, ?, ?, 'awaiting_approval', 1, 1, NULL, NULL, 0, 1, NULL, NULL, 0, 0, ?, NULL, ?)",
    )
    .bind(run_id.as_str())
    .bind(turn_id.as_str())
    .bind(room_id.as_str())
    .bind(bot_principal_id.as_str())
    .bind(FIXED_NOW)
    .bind(FIXED_NOW)
    .execute(pool)
    .await
    .expect("seed room_bot_runs");

    // Seed matching runtime `bot_runs` row transitioned to `awaiting_approval`.
    let run_store = BotRunStore::new(pool.clone());
    run_store
        .create_root_run(CreateRootRunCommand {
            run_id: run_id.clone(),
            turn_id: turn_id.clone(),
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            bot_version: None,
            initiating_principal_id: owner_id.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::new(1).unwrap(),
            budget: TurnBudget::new(60_000, 10_000, 10, 4).unwrap(),
            cause_kind: EventCauseKind::Mutation,
            occurred_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("create runtime bot_run");
    run_store
        .transition_run(TransitionBotRunCommand {
            run_id: run_id.clone(),
            target_state: BotRunState::Running,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: Some(Revision::new(1).unwrap()),
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: Some(owner_id.clone()),
            cause_kind: EventCauseKind::System,
            occurred_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("queued -> running");
    run_store
        .transition_run(TransitionBotRunCommand {
            run_id: run_id.clone(),
            target_state: BotRunState::AwaitingApproval,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: Some(Revision::new(2).unwrap()),
            lease_owner: None,
            budget_usage: BudgetUsage::default(),
            actual_harness_id: None,
            actual_model_id: None,
            context_receipt_json: None,
            contribution_id: None,
            completion_outcome: None,
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: Some(owner_id.clone()),
            cause_kind: EventCauseKind::System,
            occurred_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("running -> awaiting_approval");

    let tool_call_id = ResourceId::parse(format!("tc_lots_{suffix}")).unwrap();
    ToolCallStore::new(pool.clone())
        .create_tool_call(CreateToolCallCommand {
            tool_call_id: tool_call_id.clone(),
            run_id: run_id.clone(),
            turn_id: turn_id.clone(),
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            bot_version: BotVersion::initial(),
            tool_id: tool_id.clone(),
            tool_version: ToolVersion::parse("1.0.0").unwrap(),
            initial_status: ToolCallStatus::AwaitingApproval,
            execution_generation: ExecutionGeneration::initial(),
            execution_mode: ExecutionMode::Synthetic,
            canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            safe_input_summary: "symbol=AAPL; fields=[lot_date, cost_basis]".to_owned(),
            outcome_summary: None,
            isolation: WorkerIsolationReceiptRecord::synthetic_default(),
            cost: ToolCallCostSummaryRecord::default(),
            warnings: Vec::new(),
            actor_principal_id: Some(owner_id.clone()),
            requested_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("create tool call");

    let approval_id = ApprovalId::parse(format!("apr_lots_{suffix}")).unwrap();
    ApprovalStore::new(pool.clone())
        .request_approval(RequestApprovalCommand {
            approval_id: approval_id.clone(),
            binding_ref: format!("bind_lots_{suffix}"),
            room_id: room_id.clone(),
            turn_id: turn_id.clone(),
            run_id: run_id.clone(),
            tool_call_id: tool_call_id.clone(),
            requester_bot_id: bot_id.clone(),
            requester_bot_version: BotVersion::initial(),
            requester_display_name: "Vigil".to_owned(),
            owner_principal_id: owner_id.clone(),
            acting_principal_id: owner_id.clone(),
            tool_id,
            tool_version: ToolVersion::parse("1.0.0").unwrap(),
            canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            target_resource_id: ResourceId::parse(target_resource_id).unwrap(),
            disclosure_audience: DisclosureAudience::Room(room_id.clone()),
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::new(1).unwrap(),
            max_uses: 1,
            purpose: "Rank AAPL tax lots by short-term vs long-term gain.".to_owned(),
            action_summary: "Read AAPL tax-lot dates and cost basis once.".to_owned(),
            affected_resource_summary: "Local tax-lot table (AAPL only)".to_owned(),
            safe_input_summary: "symbol=AAPL; fields=[lot_date, cost_basis]".to_owned(),
            expires_at: FIXED_EXPIRES.to_owned(),
            created_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("request approval");

    SeededApprovalContext {
        room_id,
        owner_id,
        bot_id,
        bot_principal_id,
        trigger_contribution_id,
        turn_id,
        run_id,
        approval_id,
    }
}

struct SlowContinuationExecutor {
    delay: Duration,
}

impl ApprovalContinuationExecutor for SlowContinuationExecutor {
    fn execute(&self, ctx: ApprovalResumeContext) -> BoxedApprovalContinuationFuture {
        let delay = self.delay;
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            Ok(ApprovalFollowupContent {
                contribution_kind: "dispatch".to_owned(),
                title: "AAPL tax-lot ranking".to_owned(),
                summary: "Completed AAPL lot ranking after single-use approval.".to_owned(),
                body: format!(
                    "Vigil finished run {} for approval {}: long-term lot 2023-04 has lower gain.",
                    ctx.approval.run_id, ctx.approval.approval_id
                ),
                stance: Some("supports".to_owned()),
            })
        })
    }
}

fn vigil_bot_caller(
    bot_principal_id: &str,
    bot_id: &str,
    room_id: &str,
    run_id: &str,
) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let bot = Principal::new(
        PrincipalId::parse(bot_principal_id).unwrap(),
        PrincipalKind::Bot,
        "Vigil",
    )
    .unwrap();
    let owner = Principal::new(
        PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).unwrap(),
        PrincipalKind::Human,
        "Demo Owner",
    )
    .unwrap();
    let attr = BotActionAttribution::new(
        bot,
        BotId::parse(bot_id).unwrap(),
        owner,
        "ses_bot_dsc",
        PrincipalRole::Owner,
        RoomId::parse(room_id).unwrap(),
        BotRunId::parse(run_id).unwrap(),
    )
    .unwrap();
    policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(CallerIdentity::Bot(attr)),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Write,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: 1_780_315_200_000,
        })
        .unwrap()
        .0
}

#[tokio::test]
async fn fast_path_approve_once_consumes_atomically_links_main_chat_and_emits_sse() {
    assert_eq!(DEFAULT_APPROVAL_RESUME_WAIT, Duration::from_millis(1_500));

    let db = TempDb::new("fast-path").await;
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let sse = SseService::new(EventStore::new(db.pool.clone()));

    let app = terminalq_api::routes::router(auth.clone())
        .merge(rooms_router(RoomsLifecycleState::new(
            auth.clone(),
            RoomLifecycleStore::new(db.pool.clone()),
        )))
        .merge(messages_router(RoomsMessagesState::new(
            auth.clone(),
            MessageStore::new(db.pool.clone()),
        )))
        .merge(runtime_approval_router(
            RuntimeApprovalRoutesState::new(auth, Some(db.pool.clone()))
                .with_clock(fixed_clock(default_clock_dt()))
                .with_sse_sink(sse.clone()),
        ));

    let cookie = bootstrap_owner_cookie(&app).await;
    let ctx =
        seed_room_turn_and_pending_approval(&db.pool, &app, &cookie, "fast", "res_aapl_lots").await;

    // Subscribe to live room SSE right at the current sequence watermark.
    let watermark = ApprovalStore::new(db.pool.clone())
        .latest_room_event_sequence(&ctx.room_id)
        .await
        .unwrap()
        .to_string();
    let mut sse_stream = sse
        .subscribe(&ctx.owner_id, &ctx.room_id, Some(&watermark))
        .await
        .expect("subscribe live SSE");

    // Approve once — settles inline well within 1500ms.
    let approve_payload = json!({
        "decision": "approve",
        "expected_policy_revision": 1,
        "expected_canonical_args_digest": DIGEST_A,
        "note": "Approved once for AAPL lot comparison.",
        "idempotency_key": "idem_fast_approve_01"
    });
    let decision_path = format!("/api/v1/me/approvals/{}/decision", ctx.approval_id);
    let (status, headers, body) = send_json(
        &app,
        Method::POST,
        &decision_path,
        Some(&cookie),
        Some(approve_payload.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "unexpected response: {body}");
    assert_eq!(
        headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // Strictly verify ApprovalDecisionResult contract shape (no extra keys).
    let keys: BTreeSet<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "approval",
            "idempotent_replay",
            "published_contribution_id",
            "resumed_run_id",
            "resumed_turn_id",
        ])
    );
    assert_eq!(body["idempotent_replay"], json!(false));
    assert_eq!(body["approval"]["status"], json!("consumed"));
    assert_eq!(body["approval"]["uses_consumed"], json!(1));
    assert_eq!(body["approval"]["revision"], json!(3));
    assert_eq!(body["resumed_turn_id"], json!(ctx.turn_id.as_str()));
    assert_eq!(body["resumed_run_id"], json!(ctx.run_id.as_str()));
    let published_id = body["published_contribution_id"]
        .as_str()
        .expect("inline published_contribution_id must be present on fast path")
        .to_owned();
    assert!(published_id.starts_with("ctb_"));

    // Verify follow-up contribution is persisted in main chat reply-linked to the approval turn.
    let messages_path = format!("/api/v1/rooms/{}/messages", ctx.room_id);
    let (msg_st, _, msg_list) =
        send_json(&app, Method::GET, &messages_path, Some(&cookie), None).await;
    assert_eq!(msg_st, StatusCode::OK, "list messages failed: {msg_list}");
    let items = msg_list["items"].as_array().unwrap();
    let followup = items
        .iter()
        .find(|m| m["contribution_id"] == json!(&published_id))
        .expect("follow-up contribution persisted in main chat");
    assert_eq!(
        followup["parent_contribution_id"],
        json!(ctx.trigger_contribution_id)
    );
    assert_eq!(
        followup["root_contribution_id"],
        json!(ctx.trigger_contribution_id)
    );
    assert_eq!(followup["turn_id"], json!(ctx.turn_id.as_str()));
    assert_eq!(followup["bot_run_id"], json!(ctx.run_id.as_str()));
    assert_eq!(
        followup["author"]["principal_id"],
        json!(ctx.bot_principal_id.as_str())
    );

    // Verify durable SSE delivered `contribution.created` and `approval.resolved` (`consumed`).
    let mut saw_contribution_created = false;
    let mut saw_consumed_resolved = false;
    for _ in 0..8 {
        let maybe_frame = tokio::time::timeout(Duration::from_millis(200), sse_stream.next_frame())
            .await
            .ok()
            .flatten();
        let Some(frame) = maybe_frame else {
            break;
        };
        if frame.event() == "contribution.created"
            && frame.data()["payload"]["contribution_id"] == json!(&published_id)
        {
            saw_contribution_created = true;
        }
        if frame.event() == "approval.resolved"
            && frame.data()["payload"]["status"] == json!("consumed")
        {
            assert_eq!(frame.data()["payload"]["uses_consumed"], json!(1));
            assert_eq!(
                frame.data()["payload"]["resumed_run_id"],
                json!(ctx.run_id.as_str())
            );
            assert_eq!(
                frame.data()["payload"]["published_contribution_id"],
                json!(&published_id)
            );
            saw_consumed_resolved = true;
        }
        if saw_contribution_created && saw_consumed_resolved {
            break;
        }
    }
    assert!(
        saw_contribution_created,
        "expected contribution.created SSE frame"
    );
    assert!(
        saw_consumed_resolved,
        "expected approval.resolved(consumed) SSE frame"
    );

    // Idempotent retry with the SAME key returns 200 with same published_contribution_id and zero new messages.
    let (replay_st, _, replay_body) = send_json(
        &app,
        Method::POST,
        &decision_path,
        Some(&cookie),
        Some(approve_payload),
    )
    .await;
    assert_eq!(replay_st, StatusCode::OK);
    assert_eq!(replay_body["idempotent_replay"], json!(true));
    assert_eq!(
        replay_body["published_contribution_id"],
        json!(&published_id)
    );

    // Re-deciding an already-consumed approval with a NEW key returns HTTP 409 and publishes NO new contribution.
    let (dup_st, _, dup_body) = send_json(
        &app,
        Method::POST,
        &decision_path,
        Some(&cookie),
        Some(json!({
            "decision": "approve",
            "expected_policy_revision": 1,
            "expected_canonical_args_digest": DIGEST_A,
            "idempotency_key": "idem_fast_duplicate_02"
        })),
    )
    .await;
    assert_eq!(dup_st, StatusCode::CONFLICT, "duplicate body={dup_body}");
    assert_eq!(dup_body["code"], json!("allowance_exhausted"));

    let bot_msg_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_messages
         WHERE room_id = ? AND contribution_kind IN ('dispatch', 'synthesis')",
    )
    .bind(ctx.room_id.as_str())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        bot_msg_count, 1,
        "single-use approval must publish at most one follow-up"
    );
}

#[tokio::test]
async fn slow_path_returns_null_contribution_inline_and_delivers_followup_over_sse() {
    let db = TempDb::new("slow-path").await;
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let sse = SseService::new(EventStore::new(db.pool.clone()));

    let app = terminalq_api::routes::router(auth.clone())
        .merge(rooms_router(RoomsLifecycleState::new(
            auth.clone(),
            RoomLifecycleStore::new(db.pool.clone()),
        )))
        .merge(messages_router(RoomsMessagesState::new(
            auth.clone(),
            MessageStore::new(db.pool.clone()),
        )))
        .merge(runtime_approval_router(
            RuntimeApprovalRoutesState::new(auth, Some(db.pool.clone()))
                .with_clock(fixed_clock(default_clock_dt()))
                .with_inline_resume_wait(Duration::from_millis(30))
                .with_continuation_executor(Arc::new(SlowContinuationExecutor {
                    delay: Duration::from_millis(140),
                }))
                .with_sse_sink(sse.clone()),
        ));

    let cookie = bootstrap_owner_cookie(&app).await;
    let ctx =
        seed_room_turn_and_pending_approval(&db.pool, &app, &cookie, "slow", "res_aapl_lots_slow")
            .await;

    let watermark = ApprovalStore::new(db.pool.clone())
        .latest_room_event_sequence(&ctx.room_id)
        .await
        .unwrap()
        .to_string();
    let mut sse_stream = sse
        .subscribe(&ctx.owner_id, &ctx.room_id, Some(&watermark))
        .await
        .expect("subscribe live SSE");

    let decision_path = format!("/api/v1/me/approvals/{}/decision", ctx.approval_id);
    let (status, _, body) = send_json(
        &app,
        Method::POST,
        &decision_path,
        Some(&cookie),
        Some(json!({
            "decision": "approve",
            "expected_policy_revision": 1,
            "expected_canonical_args_digest": DIGEST_A,
            "idempotency_key": "idem_slow_approve_01"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "slow path body={body}");
    assert_eq!(body["idempotent_replay"], json!(false));
    assert_eq!(body["resumed_turn_id"], json!(ctx.turn_id.as_str()));
    assert_eq!(body["resumed_run_id"], json!(ctx.run_id.as_str()));
    assert_eq!(
        body["published_contribution_id"],
        Value::Null,
        "slow continuation exceeding inline wait must return published_contribution_id: null"
    );

    // Concurrent re-decision while background continuation is in flight must fail closed with 409.
    let (race_st, _, race_body) = send_json(
        &app,
        Method::POST,
        &decision_path,
        Some(&cookie),
        Some(json!({
            "decision": "approve",
            "expected_policy_revision": 1,
            "expected_canonical_args_digest": DIGEST_A,
            "idempotency_key": "idem_slow_duplicate_02"
        })),
    )
    .await;
    assert_eq!(race_st, StatusCode::CONFLICT, "race body={race_body}");

    // Wait for background continuation to deliver `contribution.created` and `approval.resolved (consumed)` via SSE.
    let mut published_id_from_sse: Option<String> = None;
    let mut saw_resolved_consumed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let maybe_frame = tokio::time::timeout(remaining, sse_stream.next_frame())
            .await
            .ok()
            .flatten();
        let Some(frame) = maybe_frame else {
            break;
        };
        if frame.event() == "contribution.created" {
            published_id_from_sse = frame.data()["payload"]["contribution_id"]
                .as_str()
                .map(str::to_owned);
        }
        if frame.event() == "approval.resolved"
            && frame.data()["payload"]["status"] == json!("consumed")
        {
            assert_eq!(frame.data()["payload"]["uses_consumed"], json!(1));
            assert_eq!(
                frame.data()["payload"]["resumed_run_id"],
                json!(ctx.run_id.as_str())
            );
            let resolved_ctb = frame.data()["payload"]["published_contribution_id"]
                .as_str()
                .expect("approval.resolved must carry published_contribution_id")
                .to_owned();
            if let Some(ref ctb) = published_id_from_sse {
                assert_eq!(ctb, &resolved_ctb);
            } else {
                published_id_from_sse = Some(resolved_ctb);
            }
            saw_resolved_consumed = true;
            break;
        }
    }
    assert!(
        saw_resolved_consumed,
        "background continuation must emit approval.resolved(consumed)"
    );
    let ctb_id =
        published_id_from_sse.expect("background continuation must emit contribution.created");

    // Verify persisted follow-up contribution and consumed approval state.
    let stored = ApprovalStore::new(db.pool.clone())
        .get_approval(&ctx.approval_id)
        .await
        .unwrap();
    assert_eq!(stored.status, "consumed");
    assert_eq!(stored.uses_consumed, 1);

    let (parent_id, root_id): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT parent_contribution_id, root_contribution_id
         FROM room_messages
         WHERE room_id = ? AND contribution_id = ?",
    )
    .bind(ctx.room_id.as_str())
    .bind(&ctb_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        parent_id.as_deref(),
        Some(ctx.trigger_contribution_id.as_str())
    );
    assert_eq!(
        root_id.as_deref(),
        Some(ctx.trigger_contribution_id.as_str())
    );
}

#[tokio::test]
async fn disclosure_approve_once_resumes_blocked_run_links_main_chat_and_emits_sse() {
    let db = TempDb::new("disclosure-resume").await;
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let revocation_bus = RevocationBus::new();
    let disclosure_state = ServicesDisclosureState::new(
        auth.clone(),
        ServiceBindingStore::new(db.pool.clone(), PolicyMode::Synthetic),
        DisclosureStore::new(db.pool.clone(), PolicyMode::Synthetic),
        revocation_bus,
    )
    .with_clock(fixed_clock(default_clock_dt()));

    let app = terminalq_api::routes::router(auth.clone())
        .merge(rooms_router(RoomsLifecycleState::new(
            auth.clone(),
            RoomLifecycleStore::new(db.pool.clone()),
        )))
        .merge(messages_router(RoomsMessagesState::new(
            auth.clone(),
            MessageStore::new(db.pool.clone()),
        )))
        .merge(services_disclosure_router(disclosure_state.clone()));

    let cookie = bootstrap_owner_cookie(&app).await;
    let ctx =
        seed_room_turn_and_pending_approval(&db.pool, &app, &cookie, "dsc", "res_aapl_dsc").await;

    // Create a pending disclosure proposal tied to the blocked `ctx.run_id`.
    let summary =
        "AAPL long-term tax lots carry 42% lower estimated realized gain than short-term lots.";
    let sha = compute_content_sha256(summary);
    let bot_caller = vigil_bot_caller(
        ctx.bot_principal_id.as_str(),
        ctx.bot_id.as_str(),
        ctx.room_id.as_str(),
        ctx.run_id.as_str(),
    );
    let created = disclosure_state
        .disclosure_store()
        .create_proposal(
            &bot_caller,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_autoresume_01".to_owned(),
                requester_bot_id: ctx.bot_id.as_str().to_owned(),
                requester_display_name: "Vigil".to_owned(),
                source_binding_id: None,
                source_run_id: ctx.run_id.as_str().to_owned(),
                destination_room_id: ctx.room_id.clone(),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                proposed_summary: summary.to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: FIXED_EXPIRES.to_owned(),
                now: FIXED_NOW.to_owned(),
                timestamp_epoch_ms: 1_780_315_200_000,
            },
        )
        .await
        .expect("create disclosure proposal");

    let watermark = created.event.room_sequence().to_string();
    let mut owner_sse = disclosure_state
        .sse()
        .subscribe(&ctx.owner_id, &ctx.room_id, Some(&watermark), FIXED_NOW)
        .await
        .expect("subscribe privacy SSE");

    let decide_path = "/api/v1/me/disclosures/dsc_autoresume_01/decide";
    let (status, _, decided) = send_json(
        &app,
        Method::POST,
        decide_path,
        Some(&cookie),
        Some(json!({
            "decision": "approve_once",
            "expected_revision": created.proposal.revision,
            "expected_content_sha256": sha,
            "expected_destination_room_id": ctx.room_id.as_str(),
            "expected_audience_scope": "room_members",
            "expected_policy_version": created.proposal.policy_version,
            "acknowledge_non_recallable": true,
            "note": "Share AAPL tax-lot finding with room once.",
            "idempotency_key": "idem_dsc_approve_01"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "disclosure decide body={decided}");
    assert_eq!(decided["disclosure"]["status"], json!("approved"));
    let published_id = decided["published_contribution_id"]
        .as_str()
        .expect("disclosure approve_once must return published_contribution_id")
        .to_owned();
    assert!(published_id.starts_with("ctb_"));

    // Verify SSE frames: `contribution.created` followed by `disclosure.resolved` carrying `resumed_run_id` + `published_contribution_id`.
    let frame1 = owner_sse
        .next_frame()
        .await
        .expect("contribution.created frame");
    let frame2 = owner_sse
        .next_frame()
        .await
        .expect("disclosure.resolved frame");
    assert_eq!(frame1.event, "contribution.created");
    assert_eq!(
        frame1.data["payload"]["contribution_id"],
        json!(&published_id)
    );
    assert_eq!(frame2.event, "disclosure.resolved");
    assert_eq!(frame2.data["payload"]["status"], json!("approved"));
    assert_eq!(
        frame2.data["payload"]["resumed_run_id"],
        json!(ctx.run_id.as_str())
    );
    assert_eq!(
        frame2.data["payload"]["published_contribution_id"],
        json!(&published_id)
    );

    // Verify published contribution is reply-linked to the disclosure turn in `room_messages`.
    let (parent_id, root_id, msg_turn_id, msg_run_id): (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT parent_contribution_id, root_contribution_id, turn_id, bot_run_id
         FROM room_messages
         WHERE room_id = ? AND contribution_id = ?",
    )
    .bind(ctx.room_id.as_str())
    .bind(&published_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        parent_id.as_deref(),
        Some(ctx.trigger_contribution_id.as_str())
    );
    assert_eq!(
        root_id.as_deref(),
        Some(ctx.trigger_contribution_id.as_str())
    );
    assert_eq!(msg_turn_id.as_deref(), Some(ctx.turn_id.as_str()));
    assert_eq!(msg_run_id.as_deref(), Some(ctx.run_id.as_str()));

    // Verify blocked BotRun transitioned to `completed`.
    let runtime_status: String = sqlx::query_scalar("SELECT status FROM bot_runs WHERE run_id = ?")
        .bind(ctx.run_id.as_str())
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(runtime_status, "completed");
    let room_run_status: String =
        sqlx::query_scalar("SELECT status FROM room_bot_runs WHERE run_id = ?")
            .bind(ctx.run_id.as_str())
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(room_run_status, "completed");

    // Duplicate decision on already-approved disclosure fails closed with HTTP 409 and publishes zero extra messages.
    let (dup_st, _, dup_body) = send_json(
        &app,
        Method::POST,
        decide_path,
        Some(&cookie),
        Some(json!({
            "decision": "approve_once",
            "expected_revision": created.proposal.revision,
            "expected_content_sha256": sha,
            "expected_destination_room_id": ctx.room_id.as_str(),
            "expected_audience_scope": "room_members",
            "expected_policy_version": created.proposal.policy_version,
            "acknowledge_non_recallable": true,
            "idempotency_key": "idem_dsc_duplicate_02"
        })),
    )
    .await;
    assert_eq!(
        dup_st,
        StatusCode::CONFLICT,
        "duplicate disclosure body={dup_body}"
    );
    let bot_msg_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_messages
         WHERE room_id = ? AND contribution_kind IN ('dispatch', 'synthesis')",
    )
    .bind(ctx.room_id.as_str())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(bot_msg_count, 1);
}

#[tokio::test]
async fn denied_expired_revoked_and_revoked_service_approvals_return_409_and_publish_nothing() {
    let db = TempDb::new("conflicts").await;
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);

    // 1. Denied approval re-decision -> 409, zero follow-up contributions.
    let app = terminalq_api::routes::router(auth.clone())
        .merge(rooms_router(RoomsLifecycleState::new(
            auth.clone(),
            RoomLifecycleStore::new(db.pool.clone()),
        )))
        .merge(runtime_approval_router(
            RuntimeApprovalRoutesState::new(auth.clone(), Some(db.pool.clone()))
                .with_clock(fixed_clock(default_clock_dt())),
        ));
    let cookie = bootstrap_owner_cookie(&app).await;

    let denied_ctx =
        seed_room_turn_and_pending_approval(&db.pool, &app, &cookie, "denied", "res_aapl_denied")
            .await;
    let denied_path = format!("/api/v1/me/approvals/{}/decision", denied_ctx.approval_id);
    let (st, _, deny_res) = send_json(
        &app,
        Method::POST,
        &denied_path,
        Some(&cookie),
        Some(json!({
            "decision": "deny",
            "expected_policy_revision": 1,
            "expected_canonical_args_digest": DIGEST_A,
            "idempotency_key": "idem_deny_01"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "deny body={deny_res}");
    assert_eq!(deny_res["approval"]["status"], json!("denied"));
    assert_eq!(deny_res["published_contribution_id"], Value::Null);
    assert_eq!(deny_res["resumed_run_id"], Value::Null);

    let (st, _, retry_denied) = send_json(
        &app,
        Method::POST,
        &denied_path,
        Some(&cookie),
        Some(json!({
            "decision": "approve",
            "expected_policy_revision": 1,
            "expected_canonical_args_digest": DIGEST_A,
            "idempotency_key": "idem_deny_retry_02"
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "re-deciding denied approval: {retry_denied}"
    );
    let denied_msgs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_messages
         WHERE room_id = ? AND contribution_kind IN ('dispatch', 'synthesis')",
    )
    .bind(denied_ctx.room_id.as_str())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(denied_msgs, 0);

    // 2. Expired approval -> 409 (`approval_expired`), zero follow-up contributions.
    let expired_ctx =
        seed_room_turn_and_pending_approval(&db.pool, &app, &cookie, "expired", "res_aapl_expired")
            .await;
    let expired_app = terminalq_api::routes::router(auth.clone()).merge(runtime_approval_router(
        RuntimeApprovalRoutesState::new(auth.clone(), Some(db.pool.clone())).with_clock(
            fixed_clock(Utc.with_ymd_and_hms(2026, 6, 1, 13, 0, 0).unwrap()),
        ),
    ));
    let expired_path = format!("/api/v1/me/approvals/{}/decision", expired_ctx.approval_id);
    let (st, _, exp_body) = send_json(
        &expired_app,
        Method::POST,
        &expired_path,
        Some(&cookie),
        Some(json!({
            "decision": "approve",
            "expected_policy_revision": 1,
            "expected_canonical_args_digest": DIGEST_A,
            "idempotency_key": "idem_expired_01"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "expired body={exp_body}");
    assert_eq!(exp_body["code"], json!("approval_expired"));
    let exp_msgs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_messages
         WHERE room_id = ? AND contribution_kind IN ('dispatch', 'synthesis')",
    )
    .bind(expired_ctx.room_id.as_str())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(exp_msgs, 0);

    // 3. Revoked approval -> 409 (`approval_cancelled`), zero follow-up contributions.
    let revoked_ctx =
        seed_room_turn_and_pending_approval(&db.pool, &app, &cookie, "revoked", "res_aapl_revoked")
            .await;
    ApprovalStore::new(db.pool.clone())
        .revoke_approval(RevokeApprovalCommand {
            approval_id: revoked_ctx.approval_id.clone(),
            actor_principal_id: revoked_ctx.owner_id.clone(),
            reason: "Owner revoked pending approval".to_owned(),
            occurred_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("revoke approval");
    let revoked_path = format!("/api/v1/me/approvals/{}/decision", revoked_ctx.approval_id);
    let (st, _, rev_body) = send_json(
        &app,
        Method::POST,
        &revoked_path,
        Some(&cookie),
        Some(json!({
            "decision": "approve",
            "expected_policy_revision": 1,
            "expected_canonical_args_digest": DIGEST_A,
            "idempotency_key": "idem_revoked_01"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "revoked body={rev_body}");
    assert_eq!(rev_body["code"], json!("approval_cancelled"));
    let rev_msgs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_messages
         WHERE room_id = ? AND contribution_kind IN ('dispatch', 'synthesis')",
    )
    .bind(revoked_ctx.room_id.as_str())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(rev_msgs, 0);

    // 4. Revoked ServiceBinding while approval is pending -> fails closed with HTTP 409
    //    (`approval_revoked`), never resumes the blocked run, publishes NO follow-up.
    let service_store = ServiceBindingStore::new(db.pool.clone(), PolicyMode::Synthetic);
    let owner_caller = {
        let p = PolicyService::new(PolicyMode::Synthetic);
        let pr = Principal::new(
            PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).unwrap(),
            PrincipalKind::Human,
            "Demo Owner",
        )
        .unwrap();
        p.resolve_caller(CallerResolutionInput {
            authenticated_session: Some(
                CallerIdentity::authenticated_human(pr, "ses_owner", PrincipalRole::Owner).unwrap(),
            ),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Write,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: 1_780_315_200_000,
        })
        .unwrap()
        .0
    };
    let connected = service_store
        .connect(
            &owner_caller,
            ConnectServiceBindingRequest {
                binding_id: "bnd_portfolio_rev".to_owned(),
                provider: ServiceProviderKind::Portfolio,
                account_ref: "acct_aapl_01".to_owned(),
                account_label: "Synthetic Brokerage".to_owned(),
                granted_scopes: vec!["portfolio:positions:read".to_owned()],
                vault_ref: "vlt_synth_01".to_owned(),
                vault_status: VaultStatus::Available,
                processing_policy: None,
                expires_at: None,
                now: FIXED_NOW.to_owned(),
                timestamp_epoch_ms: 1_780_315_200_000,
            },
        )
        .await
        .expect("connect service binding");
    let sb_ctx = seed_room_turn_and_pending_approval(
        &db.pool,
        &app,
        &cookie,
        "sbrev",
        &connected.binding_id,
    )
    .await;

    service_store
        .revoke(
            &owner_caller,
            &connected.binding_id,
            RevokeServiceBindingRequest {
                expected_revision: Revision::new(connected.revision).unwrap(),
                reason: Some("Owner disconnected brokerage".to_owned()),
                now: "2026-06-01T12:00:02Z".to_owned(),
                timestamp_epoch_ms: 1_780_315_202_000,
            },
        )
        .await
        .expect("revoke service binding");

    let sb_path = format!("/api/v1/me/approvals/{}/decision", sb_ctx.approval_id);
    let (st, _, sb_body) = send_json(
        &app,
        Method::POST,
        &sb_path,
        Some(&cookie),
        Some(json!({
            "decision": "approve",
            "expected_policy_revision": 1,
            "expected_canonical_args_digest": DIGEST_A,
            "idempotency_key": "idem_sb_revoked_01"
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "revoked service binding body={sb_body}"
    );
    assert_eq!(sb_body["code"], json!("approval_revoked"));

    let sb_msgs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_messages
         WHERE room_id = ? AND contribution_kind IN ('dispatch', 'synthesis')",
    )
    .bind(sb_ctx.room_id.as_str())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(sb_msgs, 0);

    let sb_run_status: String = sqlx::query_scalar("SELECT status FROM bot_runs WHERE run_id = ?")
        .bind(sb_ctx.run_id.as_str())
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        sb_run_status, "awaiting_approval",
        "blocked run must never resume after backing service binding was revoked"
    );
}
