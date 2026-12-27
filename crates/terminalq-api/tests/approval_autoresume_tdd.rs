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
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use terminalq_api::auth::{AuthState, LOCAL_OWNER_PRINCIPAL_ID};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::rooms_lifecycle::{RoomsLifecycleState, router_with_state as rooms_router};
use terminalq_api::rooms_messages::{RoomsMessagesState, router_with_state as messages_router};
use terminalq_api::runtime_approval_routes::{
    RuntimeApprovalRoutesState, router as runtime_approval_router,
};
use terminalq_api::server::{initialize_services, router_with_auth_and_services};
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
    ApprovalAutoResumer, ApprovalContinuationExecutor, ApprovalFollowupContent,
    ApprovalResumeContext, ApprovalResumeError, BoxedApprovalContinuationFuture,
    BoxedDisclosureContinuationFuture, DEFAULT_APPROVAL_RESUME_WAIT,
    DefaultSyntheticApprovalExecutor, DisclosureContinuationHook,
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
    seed_room_turn_and_pending_approval_with_expiry(
        pool,
        app,
        cookie,
        suffix,
        target_resource_id,
        FIXED_EXPIRES,
    )
    .await
}

async fn seed_room_turn_and_pending_approval_with_expiry(
    pool: &SqlitePool,
    app: &Router,
    cookie: &str,
    suffix: &str,
    target_resource_id: &str,
    expires_at: &str,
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
            expires_at: expires_at.to_owned(),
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

struct FlakyExecutor {
    attempts: Arc<AtomicUsize>,
    fail_first: usize,
}

impl ApprovalContinuationExecutor for FlakyExecutor {
    fn execute(&self, ctx: ApprovalResumeContext) -> BoxedApprovalContinuationFuture {
        let attempts = Arc::clone(&self.attempts);
        let fail_first = self.fail_first;
        Box::pin(async move {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt <= fail_first {
                return Err(ApprovalResumeError::Executor(
                    "simulated transient continuation error".to_owned(),
                ));
            }
            Ok(ApprovalFollowupContent {
                contribution_kind: "dispatch".to_owned(),
                title: "Recovered follow-up".to_owned(),
                summary: "Recovered cleanly on idempotent retry.".to_owned(),
                body: format!(
                    "Recovered run {} on attempt {attempt}.",
                    ctx.approval.run_id
                ),
                stance: Some("supports".to_owned()),
            })
        })
    }
}

struct DelayedFailingExecutor {
    delay: Duration,
}

impl ApprovalContinuationExecutor for DelayedFailingExecutor {
    fn execute(&self, _ctx: ApprovalResumeContext) -> BoxedApprovalContinuationFuture {
        let delay = self.delay;
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            Err(ApprovalResumeError::Executor(
                "simulated background continuation failure".to_owned(),
            ))
        })
    }
}

struct CountingExecutor {
    invocations: Arc<AtomicUsize>,
}

impl ApprovalContinuationExecutor for CountingExecutor {
    fn execute(&self, ctx: ApprovalResumeContext) -> BoxedApprovalContinuationFuture {
        let invocations = Arc::clone(&self.invocations);
        Box::pin(async move {
            invocations.fetch_add(1, Ordering::SeqCst);
            Ok(ApprovalFollowupContent {
                contribution_kind: "dispatch".to_owned(),
                title: "Counted follow-up".to_owned(),
                summary: "Should only run when preflight allows.".to_owned(),
                body: format!("Run {} executed.", ctx.approval.run_id),
                stance: Some("neutral".to_owned()),
            })
        })
    }
}

struct FailingDisclosureHook;

impl DisclosureContinuationHook for FailingDisclosureHook {
    fn on_approved(
        &self,
        _room_id: RoomId,
        _source_run_id: String,
        _published_contribution_id: Option<String>,
    ) -> BoxedDisclosureContinuationFuture {
        Box::pin(async move {
            Err(ApprovalResumeError::Executor(
                "simulated disclosure hook error".to_owned(),
            ))
        })
    }
}

/// F-001 + F-007: Production `server::router_with_auth_and_services` wires
/// `SseService` and `wake_event_dispatcher_on_mutation` onto approval routes,
/// delivering live `contribution.created`, `toolcall.status`, `botrun.status`,
/// and `approval.resolved` frames end to end.
#[tokio::test]
async fn server_router_wires_approval_sse_and_delivers_live_events() {
    let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!(
        "terminalq-server-approval-sse-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&home);
    let cfg = AppConfig::new(&home, Mode::Synthetic);
    std::fs::create_dir_all(cfg.active_root().join("data")).expect("active data");
    std::fs::create_dir_all(cfg.live_root.join("data")).expect("live data");

    let prepared = initialize_services(&cfg)
        .await
        .expect("initialize_services");
    let services = prepared.start_dispatcher();
    let sse = services.sse().clone();
    let pool = services.mutations().pool().clone();
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let app = router_with_auth_and_services(cfg, LiveDependencies::default(), auth, services);

    let cookie = bootstrap_owner_cookie(&app).await;
    let future_exp = (DateTime::<Utc>::from(std::time::SystemTime::now())
        + chrono::Duration::hours(2))
    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let ctx = seed_room_turn_and_pending_approval_with_expiry(
        &pool,
        &app,
        &cookie,
        "srv",
        "res_aapl_srv",
        &future_exp,
    )
    .await;

    let watermark = ApprovalStore::new(pool.clone())
        .latest_room_event_sequence(&ctx.room_id)
        .await
        .unwrap()
        .to_string();
    let mut sse_stream = sse
        .subscribe(&ctx.owner_id, &ctx.room_id, Some(&watermark))
        .await
        .expect("subscribe production server SSE");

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
            "idempotency_key": "idem_server_live_sse_01"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "server decide body={body}");
    let published_id = body["published_contribution_id"]
        .as_str()
        .expect("server router must settle inline and return published_contribution_id")
        .to_owned();

    let mut saw_contribution = false;
    let mut saw_toolcall = false;
    let mut saw_botrun = false;
    let mut saw_resolved = false;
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
        match frame.event() {
            "contribution.created"
                if frame.data()["payload"]["contribution_id"] == json!(&published_id) =>
            {
                saw_contribution = true;
            }
            "toolcall.status" if frame.data()["payload"]["status"] == json!("completed") => {
                saw_toolcall = true;
            }
            "botrun.status"
                if frame.data()["payload"]["status"] == json!("completed")
                    && frame.data()["payload"]["contribution_id"] == json!(&published_id) =>
            {
                saw_botrun = true;
            }
            "approval.resolved"
                if frame.data()["payload"]["status"] == json!("consumed")
                    && frame.data()["payload"]["published_contribution_id"]
                        == json!(&published_id) =>
            {
                saw_resolved = true;
            }
            _ => {}
        }
        if saw_contribution && saw_toolcall && saw_botrun && saw_resolved {
            break;
        }
    }
    assert!(
        saw_contribution,
        "production server SSE must emit contribution.created"
    );
    assert!(
        saw_toolcall,
        "production server SSE must emit toolcall.status(completed)"
    );
    assert!(
        saw_botrun,
        "production server SSE must emit botrun.status(completed)"
    );
    assert!(
        saw_resolved,
        "production server SSE must emit approval.resolved(consumed)"
    );

    let _ = std::fs::remove_dir_all(&home);
}

/// F-002 + F-005 + F-009:
/// - Inline continuation failure stays retryable via idempotent replay (never stranded),
///   while `find_published_followup_contribution` stays scoped strictly to `approval_id`.
/// - Background failure after inline timeout atomically cancels the unconsumed approval,
///   fails the run/tool-call, and emits durable failure events over SSE.
#[tokio::test]
async fn inline_failure_recovers_on_idempotent_retry_and_background_failure_settles_cleanly() {
    // Part A: Inline failure -> idempotent retry recovers cleanly (and F-009 forwards clock).
    let db_a = TempDb::new("inline-recover").await;
    let auth_a = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let attempts = Arc::new(AtomicUsize::new(0));
    let resumer_a = ApprovalAutoResumer::new(
        ApprovalStore::new(db_a.pool.clone()),
        EventStore::new(db_a.pool.clone()),
    )
    .with_executor(Arc::new(FlakyExecutor {
        attempts: Arc::clone(&attempts),
        fail_first: 1,
    }));
    let app_a = terminalq_api::routes::router(auth_a.clone())
        .merge(rooms_router(RoomsLifecycleState::new(
            auth_a.clone(),
            RoomLifecycleStore::new(db_a.pool.clone()),
        )))
        .merge(runtime_approval_router(
            RuntimeApprovalRoutesState::new(auth_a, Some(db_a.pool.clone()))
                .with_clock(fixed_clock(default_clock_dt()))
                .with_auto_resumer(resumer_a),
        ));

    let cookie_a = bootstrap_owner_cookie(&app_a).await;
    let ctx_a = seed_room_turn_and_pending_approval(
        &db_a.pool,
        &app_a,
        &cookie_a,
        "flaky",
        "res_aapl_flaky",
    )
    .await;

    // Seed an unrelated earlier bot dispatch on the SAME `(turn_id, run_id)` to prove
    // F-005 never misattributes an earlier contribution to this unconsumed approval!
    sqlx::query(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, revision,
             author_principal_id, contribution_kind, title, body, summary, status,
             stance, root_contribution_id, parent_contribution_id, addressing_mode,
             audience_json, addressed_principal_ids_json, turn_id, bot_run_id,
             handoff_id, starter_id, created_at
         ) VALUES ('ctb_unrelated_prev', ?, 2, 2, 1, ?, 'dispatch', 'Earlier note',
                   'Earlier progress update before approval.', 'Earlier note', 'filed',
                   'neutral', ?, ?, 'default_policy', '[]', '[]', ?, ?, NULL, NULL, ?)",
    )
    .bind(ctx_a.room_id.as_str())
    .bind(ctx_a.bot_principal_id.as_str())
    .bind(&ctx_a.trigger_contribution_id)
    .bind(&ctx_a.trigger_contribution_id)
    .bind(ctx_a.turn_id.as_str())
    .bind(ctx_a.run_id.as_str())
    .bind(FIXED_NOW)
    .execute(&db_a.pool)
    .await
    .expect("seed earlier dispatch on same turn/run");

    let decision_path_a = format!("/api/v1/me/approvals/{}/decision", ctx_a.approval_id);
    let payload_a = json!({
        "decision": "approve",
        "expected_policy_revision": 1,
        "expected_canonical_args_digest": DIGEST_A,
        "idempotency_key": "idem_flaky_retry_01"
    });
    let (st1, _, _) = send_json(
        &app_a,
        Method::POST,
        &decision_path_a,
        Some(&cookie_a),
        Some(payload_a.clone()),
    )
    .await;
    assert_eq!(
        st1,
        StatusCode::INTERNAL_SERVER_ERROR,
        "attempt 1 must fail inline"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    // F-005: approval-scoped lookup must return None (NOT `ctb_unrelated_prev`).
    let looked_up = ApprovalStore::new(db_a.pool.clone())
        .find_published_followup_contribution(&ctx_a.room_id, ctx_a.approval_id.as_str())
        .await
        .unwrap();
    assert_eq!(looked_up, None);

    // Retry with the SAME idempotency_key recovers cleanly!
    let (st2, _, body2) = send_json(
        &app_a,
        Method::POST,
        &decision_path_a,
        Some(&cookie_a),
        Some(payload_a),
    )
    .await;
    assert_eq!(
        st2,
        StatusCode::OK,
        "idempotent retry must recover: {body2}"
    );
    assert_eq!(body2["idempotent_replay"], json!(true));
    assert_eq!(body2["approval"]["status"], json!("consumed"));
    assert_eq!(body2["approval"]["uses_consumed"], json!(1));
    let recovered_ctb = body2["published_contribution_id"]
        .as_str()
        .expect("recovered published_contribution_id");
    assert_ne!(recovered_ctb, "ctb_unrelated_prev");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);

    // Part B: Background failure after inline timeout settles approval/run/tool-call atomically.
    let db_b = TempDb::new("bg-fail").await;
    let auth_b = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let sse_b = SseService::new(EventStore::new(db_b.pool.clone()));
    let app_b = terminalq_api::routes::router(auth_b.clone())
        .merge(rooms_router(RoomsLifecycleState::new(
            auth_b.clone(),
            RoomLifecycleStore::new(db_b.pool.clone()),
        )))
        .merge(runtime_approval_router(
            RuntimeApprovalRoutesState::new(auth_b, Some(db_b.pool.clone()))
                .with_clock(fixed_clock(default_clock_dt()))
                .with_inline_resume_wait(Duration::from_millis(25))
                .with_continuation_executor(Arc::new(DelayedFailingExecutor {
                    delay: Duration::from_millis(100),
                }))
                .with_sse_sink(sse_b.clone()),
        ));

    let cookie_b = bootstrap_owner_cookie(&app_b).await;
    let ctx_b = seed_room_turn_and_pending_approval(
        &db_b.pool,
        &app_b,
        &cookie_b,
        "bgfail",
        "res_aapl_bgfail",
    )
    .await;

    let watermark_b = ApprovalStore::new(db_b.pool.clone())
        .latest_room_event_sequence(&ctx_b.room_id)
        .await
        .unwrap()
        .to_string();
    let mut sse_stream_b = sse_b
        .subscribe(&ctx_b.owner_id, &ctx_b.room_id, Some(&watermark_b))
        .await
        .expect("subscribe bg fail SSE");

    let decision_path_b = format!("/api/v1/me/approvals/{}/decision", ctx_b.approval_id);
    let (st_b, _, body_b) = send_json(
        &app_b,
        Method::POST,
        &decision_path_b,
        Some(&cookie_b),
        Some(json!({
            "decision": "approve",
            "expected_policy_revision": 1,
            "expected_canonical_args_digest": DIGEST_A,
            "idempotency_key": "idem_bg_fail_01"
        })),
    )
    .await;
    assert_eq!(
        st_b,
        StatusCode::OK,
        "slow path returns 200 in-progress: {body_b}"
    );
    assert_eq!(body_b["published_contribution_id"], Value::Null);

    let mut saw_cancelled_resolved = false;
    let mut saw_failed_botrun = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let maybe_frame = tokio::time::timeout(remaining, sse_stream_b.next_frame())
            .await
            .ok()
            .flatten();
        let Some(frame) = maybe_frame else {
            break;
        };
        if frame.event() == "approval.resolved"
            && frame.data()["payload"]["status"] == json!("cancelled")
        {
            assert_eq!(frame.data()["payload"]["uses_consumed"], json!(0));
            saw_cancelled_resolved = true;
        }
        if frame.event() == "botrun.status" && frame.data()["payload"]["status"] == json!("failed")
        {
            assert_eq!(
                frame.data()["payload"]["failure_code"],
                json!("approval_resume_failed")
            );
            saw_failed_botrun = true;
        }
        if saw_cancelled_resolved && saw_failed_botrun {
            break;
        }
    }
    assert!(
        saw_cancelled_resolved,
        "background failure must emit approval.resolved(cancelled)"
    );
    assert!(
        saw_failed_botrun,
        "background failure must emit botrun.status(failed)"
    );

    let stored_b = ApprovalStore::new(db_b.pool.clone())
        .get_approval(&ctx_b.approval_id)
        .await
        .unwrap();
    assert_eq!(stored_b.status, "cancelled");
    assert_eq!(stored_b.uses_consumed, 0);
}

/// F-003: A custom continuation executor is NEVER invoked when the owning run
/// is not `awaiting_approval` or when the backing `ServiceBinding` is revoked.
#[tokio::test]
async fn custom_executor_not_invoked_when_run_not_awaiting_or_binding_revoked() {
    let db = TempDb::new("preflight-guard").await;
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let invocations = Arc::new(AtomicUsize::new(0));
    let app = terminalq_api::routes::router(auth.clone())
        .merge(rooms_router(RoomsLifecycleState::new(
            auth.clone(),
            RoomLifecycleStore::new(db.pool.clone()),
        )))
        .merge(runtime_approval_router(
            RuntimeApprovalRoutesState::new(auth, Some(db.pool.clone()))
                .with_clock(fixed_clock(default_clock_dt()))
                .with_continuation_executor(Arc::new(CountingExecutor {
                    invocations: Arc::clone(&invocations),
                })),
        ));

    let cookie = bootstrap_owner_cookie(&app).await;
    let ctx =
        seed_room_turn_and_pending_approval(&db.pool, &app, &cookie, "noawait", "res_aapl_noawait")
            .await;

    // Move bot_runs and room_bot_runs out of `awaiting_approval` -> `running`.
    BotRunStore::new(db.pool.clone())
        .transition_run(TransitionBotRunCommand {
            run_id: ctx.run_id.clone(),
            target_state: BotRunState::Running,
            expected_generation: ExecutionGeneration::initial(),
            expected_revision: Some(Revision::new(3).unwrap()),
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
            actor_principal_id: Some(ctx.owner_id.clone()),
            cause_kind: EventCauseKind::System,
            occurred_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("awaiting_approval -> running");
    sqlx::query(
        "UPDATE room_bot_runs SET status = 'running', revision = revision + 1 WHERE run_id = ?",
    )
    .bind(ctx.run_id.as_str())
    .execute(&db.pool)
    .await
    .unwrap();

    let decision_path = format!("/api/v1/me/approvals/{}/decision", ctx.approval_id);
    let (st, _, body) = send_json(
        &app,
        Method::POST,
        &decision_path,
        Some(&cookie),
        Some(json!({
            "decision": "approve",
            "expected_policy_revision": 1,
            "expected_canonical_args_digest": DIGEST_A,
            "idempotency_key": "idem_not_awaiting_01"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body={body}");
    assert_eq!(body["resumed_run_id"], Value::Null);
    assert_eq!(body["published_contribution_id"], Value::Null);
    assert_eq!(
        invocations.load(Ordering::SeqCst),
        0,
        "custom executor must NOT be invoked when run is not awaiting_approval"
    );

    // Case B: Revoke ServiceBinding after approval and verify trigger_approval_resume
    // fails closed before calling executor.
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
                binding_id: "bnd_preflight_rev".to_owned(),
                provider: ServiceProviderKind::Portfolio,
                account_ref: "acct_pf_01".to_owned(),
                account_label: "Preflight Brokerage".to_owned(),
                granted_scopes: vec!["portfolio:positions:read".to_owned()],
                vault_ref: "vlt_pf_01".to_owned(),
                vault_status: VaultStatus::Available,
                processing_policy: None,
                expires_at: None,
                now: FIXED_NOW.to_owned(),
                timestamp_epoch_ms: 1_780_315_200_000,
            },
        )
        .await
        .expect("connect binding");
    let ctx_rev = seed_room_turn_and_pending_approval(
        &db.pool,
        &app,
        &cookie,
        "pfrev",
        &connected.binding_id,
    )
    .await;
    let decided = ApprovalStore::new(db.pool.clone())
        .decide_approval(terminalq_store::approvals::DecideApprovalCommand {
            approval_id: ctx_rev.approval_id.clone(),
            authorizer_principal_id: ctx_rev.owner_id.clone(),
            decision: terminalq_domain::approval::ApprovalDecisionKind::Approve,
            expected_policy_revision: Revision::new(1).unwrap(),
            expected_canonical_args_digest: CanonicalArgsDigest::parse(DIGEST_A).unwrap(),
            note: None,
            idempotency_key: None,
            decided_at: FIXED_NOW.to_owned(),
        })
        .await
        .expect("approve before revocation");

    service_store
        .revoke(
            &owner_caller,
            &connected.binding_id,
            RevokeServiceBindingRequest {
                expected_revision: Revision::new(connected.revision).unwrap(),
                reason: Some("Revoked before execution".to_owned()),
                now: "2026-06-01T12:00:02Z".to_owned(),
                timestamp_epoch_ms: 1_780_315_202_000,
            },
        )
        .await
        .expect("revoke binding");

    let resumer = ApprovalAutoResumer::new(
        ApprovalStore::new(db.pool.clone()),
        EventStore::new(db.pool.clone()),
    )
    .with_clock(Arc::new(fixed_clock(default_clock_dt())))
    .with_executor(Arc::new(CountingExecutor {
        invocations: Arc::clone(&invocations),
    }));
    let err = resumer
        .trigger_approval_resume(&decided.approval, &ctx_rev.owner_id)
        .await
        .expect_err("revoked service binding must fail closed before executor");
    assert!(
        matches!(err, ApprovalResumeError::ApprovalStore(_)),
        "expected ApprovalStore conflict error, got {err:?}"
    );
    assert_eq!(
        invocations.load(Ordering::SeqCst),
        0,
        "custom executor must NOT be invoked when backing service binding is revoked"
    );
}

/// F-004: Disclosure `approve_once` without a blocked run emits `resumed_run_id: null`,
/// and a failing disclosure continuation hook surfaces an HTTP 500 error cleanly.
#[tokio::test]
async fn disclosure_without_blocked_run_emits_null_resumed_run_id_and_failing_hook_surfaces_error()
{
    // Case A: No blocked run -> `resumed_run_id` on `disclosure.resolved` is null.
    let db_a = TempDb::new("dsc-no-run").await;
    let auth_a = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let state_a = ServicesDisclosureState::new(
        auth_a.clone(),
        ServiceBindingStore::new(db_a.pool.clone(), PolicyMode::Synthetic),
        DisclosureStore::new(db_a.pool.clone(), PolicyMode::Synthetic),
        RevocationBus::new(),
    )
    .with_clock(fixed_clock(default_clock_dt()));
    let app_a = terminalq_api::routes::router(auth_a.clone())
        .merge(rooms_router(RoomsLifecycleState::new(
            auth_a,
            RoomLifecycleStore::new(db_a.pool.clone()),
        )))
        .merge(services_disclosure_router(state_a.clone()));
    let cookie_a = bootstrap_owner_cookie(&app_a).await;

    let (st, _, created_room) = send_json(
        &app_a,
        Method::POST,
        "/api/v1/rooms",
        Some(&cookie_a),
        Some(json!({
            "title": "Standalone Disclosure Room",
            "profile": "general",
            "room_kind": "persistent",
            "idempotency_key": "idem-room-dsc-norun-01"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let room_id = RoomId::parse(created_room["room"]["room_id"].as_str().unwrap()).unwrap();
    let owner_id = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).unwrap();

    let summary = "Standalone approved disclosure without a blocked BotRun.";
    let sha = compute_content_sha256(summary);
    let caller_a = vigil_bot_caller("bot_vigil", "bot_vigil", room_id.as_str(), "run_absent_01");
    let prop_a = state_a
        .disclosure_store()
        .create_proposal(
            &caller_a,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_norun_01".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "Vigil".to_owned(),
                source_binding_id: None,
                source_run_id: "run_absent_01".to_owned(),
                destination_room_id: room_id.clone(),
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
        .expect("create standalone proposal");

    let wm_a = prop_a.event.room_sequence().to_string();
    let mut sse_a = state_a
        .sse()
        .subscribe(&owner_id, &room_id, Some(&wm_a), FIXED_NOW)
        .await
        .expect("subscribe sse");

    let (st, _, decided_a) = send_json(
        &app_a,
        Method::POST,
        "/api/v1/me/disclosures/dsc_norun_01/decide",
        Some(&cookie_a),
        Some(json!({
            "decision": "approve_once",
            "expected_revision": 1,
            "expected_content_sha256": sha,
            "expected_destination_room_id": room_id.as_str(),
            "expected_audience_scope": "room_members",
            "expected_policy_version": prop_a.proposal.policy_version,
            "acknowledge_non_recallable": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "decided_a={decided_a}");
    let f1 = sse_a.next_frame().await.expect("contribution.created");
    let f2 = sse_a.next_frame().await.expect("disclosure.resolved");
    assert_eq!(f1.event, "contribution.created");
    assert_eq!(f2.event, "disclosure.resolved");
    assert_eq!(
        f2.data["payload"]["resumed_run_id"],
        Value::Null,
        "resumed_run_id must be null when no blocked BotRun exists"
    );

    // Case B: Failing DisclosureContinuationHook must NOT be silently swallowed.
    let db_b = TempDb::new("dsc-hook-fail").await;
    let auth_b = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let state_b = ServicesDisclosureState::new(
        auth_b.clone(),
        ServiceBindingStore::new(db_b.pool.clone(), PolicyMode::Synthetic),
        DisclosureStore::new(db_b.pool.clone(), PolicyMode::Synthetic),
        RevocationBus::new(),
    )
    .with_clock(fixed_clock(default_clock_dt()))
    .with_disclosure_continuation_hook(Arc::new(FailingDisclosureHook));
    let app_b = terminalq_api::routes::router(auth_b.clone())
        .merge(rooms_router(RoomsLifecycleState::new(
            auth_b,
            RoomLifecycleStore::new(db_b.pool.clone()),
        )))
        .merge(services_disclosure_router(state_b.clone()));
    let cookie_b = bootstrap_owner_cookie(&app_b).await;

    let (st, _, created_room_b) = send_json(
        &app_b,
        Method::POST,
        "/api/v1/rooms",
        Some(&cookie_b),
        Some(json!({
            "title": "Hook Fail Room",
            "profile": "general",
            "room_kind": "persistent",
            "idempotency_key": "idem-room-dsc-hookfail-01"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let room_id_b = RoomId::parse(created_room_b["room"]["room_id"].as_str().unwrap()).unwrap();

    let caller_b = vigil_bot_caller("bot_vigil", "bot_vigil", room_id_b.as_str(), "run_hook_01");
    let prop_b = state_b
        .disclosure_store()
        .create_proposal(
            &caller_b,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_hookfail_01".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "Vigil".to_owned(),
                source_binding_id: None,
                source_run_id: "run_hook_01".to_owned(),
                destination_room_id: room_id_b.clone(),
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
        .expect("create hook fail proposal");

    let (st_fail, _, body_fail) = send_json(
        &app_b,
        Method::POST,
        "/api/v1/me/disclosures/dsc_hookfail_01/decide",
        Some(&cookie_b),
        Some(json!({
            "decision": "approve_once",
            "expected_revision": 1,
            "expected_content_sha256": sha,
            "expected_destination_room_id": room_id_b.as_str(),
            "expected_audience_scope": "room_members",
            "expected_policy_version": prop_b.proposal.policy_version,
            "acknowledge_non_recallable": true
        })),
    )
    .await;
    assert_eq!(
        st_fail,
        StatusCode::INTERNAL_SERVER_ERROR,
        "failing disclosure continuation hook must surface error, got {body_fail}"
    );
}

/// F-006: Explicit `deny` succeeds even after the backing `ServiceBinding` is revoked,
/// while `approve` still fails closed with HTTP 409 (`approval_revoked`).
#[tokio::test]
async fn explicit_deny_succeeds_after_service_binding_revocation() {
    let db = TempDb::new("deny-after-revoke").await;
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let resumer = ApprovalAutoResumer::new(
        ApprovalStore::new(db.pool.clone()),
        EventStore::new(db.pool.clone()),
    )
    .with_executor(Arc::new(DefaultSyntheticApprovalExecutor));
    let app = terminalq_api::routes::router(auth.clone())
        .merge(rooms_router(RoomsLifecycleState::new(
            auth.clone(),
            RoomLifecycleStore::new(db.pool.clone()),
        )))
        .merge(runtime_approval_router(
            RuntimeApprovalRoutesState::new(auth, Some(db.pool.clone()))
                .with_clock(fixed_clock(default_clock_dt()))
                .with_auto_resumer(resumer),
        ));
    let cookie = bootstrap_owner_cookie(&app).await;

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
                binding_id: "bnd_deny_after_rev".to_owned(),
                provider: ServiceProviderKind::Portfolio,
                account_ref: "acct_deny_01".to_owned(),
                account_label: "Deny Test Brokerage".to_owned(),
                granted_scopes: vec!["portfolio:positions:read".to_owned()],
                vault_ref: "vlt_deny_01".to_owned(),
                vault_status: VaultStatus::Available,
                processing_policy: None,
                expires_at: None,
                now: FIXED_NOW.to_owned(),
                timestamp_epoch_ms: 1_780_315_200_000,
            },
        )
        .await
        .expect("connect binding");

    let ctx = seed_room_turn_and_pending_approval(
        &db.pool,
        &app,
        &cookie,
        "denyrev",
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
        .expect("revoke binding");

    let path = format!("/api/v1/me/approvals/{}/decision", ctx.approval_id);
    // Approve fails closed with 409 approval_revoked.
    let (st_appr, _, appr_body) = send_json(
        &app,
        Method::POST,
        &path,
        Some(&cookie),
        Some(json!({
            "decision": "approve",
            "expected_policy_revision": 1,
            "expected_canonical_args_digest": DIGEST_A,
            "idempotency_key": "idem_approve_revoked_01"
        })),
    )
    .await;
    assert_eq!(st_appr, StatusCode::CONFLICT, "appr_body={appr_body}");
    assert_eq!(appr_body["code"], json!("approval_revoked"));

    // Explicit deny succeeds with 200 and publishes zero follow-up contributions.
    let (st_deny, _, deny_body) = send_json(
        &app,
        Method::POST,
        &path,
        Some(&cookie),
        Some(json!({
            "decision": "deny",
            "expected_policy_revision": 1,
            "expected_canonical_args_digest": DIGEST_A,
            "note": "Closing pending request after disconnect.",
            "idempotency_key": "idem_deny_revoked_01"
        })),
    )
    .await;
    assert_eq!(st_deny, StatusCode::OK, "deny_body={deny_body}");
    assert_eq!(deny_body["approval"]["status"], json!("denied"));
    assert_eq!(deny_body["published_contribution_id"], Value::Null);
    assert_eq!(deny_body["resumed_run_id"], Value::Null);
}

struct DelayedDisclosureHook {
    delay: Duration,
    fail: bool,
}

impl DisclosureContinuationHook for DelayedDisclosureHook {
    fn on_approved(
        &self,
        _room_id: RoomId,
        _source_run_id: String,
        _published_contribution_id: Option<String>,
    ) -> BoxedDisclosureContinuationFuture {
        let delay = self.delay;
        let fail = self.fail;
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            if fail {
                return Err(ApprovalResumeError::Executor(
                    "simulated slow disclosure continuation error".to_owned(),
                ));
            }
            Ok(())
        })
    }
}

struct FlakyDisclosureHook {
    attempts: Arc<AtomicUsize>,
    fail_first: usize,
}

impl DisclosureContinuationHook for FlakyDisclosureHook {
    fn on_approved(
        &self,
        _room_id: RoomId,
        _source_run_id: String,
        _published_contribution_id: Option<String>,
    ) -> BoxedDisclosureContinuationFuture {
        let attempts = Arc::clone(&self.attempts);
        let fail_first = self.fail_first;
        Box::pin(async move {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt <= fail_first {
                return Err(ApprovalResumeError::Executor(
                    "simulated transient disclosure continuation error".to_owned(),
                ));
            }
            Ok(())
        })
    }
}

/// F-010 (1/3): Slow-path disclosure completion delivers `botrun.status(completed)`
/// over live SSE after the bounded inline wait expires.
#[tokio::test]
async fn disclosure_slow_path_delivers_botrun_completed_over_sse() {
    let db = TempDb::new("dsc-slow-ok").await;
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let room_sse = SseService::new(EventStore::new(db.pool.clone()));
    let disclosure_state = ServicesDisclosureState::new(
        auth.clone(),
        ServiceBindingStore::new(db.pool.clone(), PolicyMode::Synthetic),
        DisclosureStore::new(db.pool.clone(), PolicyMode::Synthetic),
        RevocationBus::new(),
    )
    .with_clock(fixed_clock(default_clock_dt()))
    .with_sse_sink(room_sse.clone())
    .with_inline_resume_wait(Duration::from_millis(25))
    .with_disclosure_continuation_hook(Arc::new(DelayedDisclosureHook {
        delay: Duration::from_millis(120),
        fail: false,
    }));

    let app = terminalq_api::routes::router(auth.clone())
        .merge(rooms_router(RoomsLifecycleState::new(
            auth.clone(),
            RoomLifecycleStore::new(db.pool.clone()),
        )))
        .merge(services_disclosure_router(disclosure_state.clone()));
    let cookie = bootstrap_owner_cookie(&app).await;

    let ctx =
        seed_room_turn_and_pending_approval(&db.pool, &app, &cookie, "dscslow", "res_aapl_dscslow")
            .await;

    let summary = "Slow-path approved AAPL disclosure summary.";
    let sha = compute_content_sha256(summary);
    let bot_caller = vigil_bot_caller(
        "bot_vigil",
        "bot_vigil",
        ctx.room_id.as_str(),
        ctx.run_id.as_str(),
    );
    let created = disclosure_state
        .disclosure_store()
        .create_proposal(
            &bot_caller,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_slow_ok_01".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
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
    let mut privacy_sse = disclosure_state
        .sse()
        .subscribe(&ctx.owner_id, &ctx.room_id, Some(&watermark), FIXED_NOW)
        .await
        .expect("subscribe privacy SSE");
    let mut room_sse_stream = room_sse
        .subscribe(&ctx.owner_id, &ctx.room_id, Some(&watermark))
        .await
        .expect("subscribe bridged room SSE");

    let (status, _, decided) = send_json(
        &app,
        Method::POST,
        "/api/v1/me/disclosures/dsc_slow_ok_01/decide",
        Some(&cookie),
        Some(json!({
            "decision": "approve_once",
            "expected_revision": created.proposal.revision,
            "expected_content_sha256": sha,
            "expected_destination_room_id": ctx.room_id.as_str(),
            "expected_audience_scope": "room_members",
            "expected_policy_version": created.proposal.policy_version,
            "acknowledge_non_recallable": true,
            "idempotency_key": "idem_dsc_slow_ok_01"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "slow disclosure body={decided}");
    let published_id = decided["published_contribution_id"]
        .as_str()
        .expect("published_contribution_id")
        .to_owned();

    // Wait on live privacy SSE for `contribution.created`, `disclosure.resolved`,
    // AND the background `botrun.status(completed)` delivered after the 25ms wait.
    let mut saw_contribution = false;
    let mut saw_resolved = false;
    let mut saw_botrun_completed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let maybe_frame = tokio::time::timeout(remaining, privacy_sse.next_frame())
            .await
            .ok()
            .flatten();
        let Some(frame) = maybe_frame else {
            break;
        };
        match frame.event.as_str() {
            "contribution.created"
                if frame.data["payload"]["contribution_id"] == json!(&published_id) =>
            {
                saw_contribution = true;
            }
            "disclosure.resolved"
                if frame.data["payload"]["status"] == json!("approved")
                    && frame.data["payload"]["resumed_run_id"] == json!(ctx.run_id.as_str()) =>
            {
                saw_resolved = true;
            }
            "botrun.status"
                if frame.data["payload"]["run_id"] == json!(ctx.run_id.as_str())
                    && frame.data["payload"]["status"] == json!("completed")
                    && frame.data["payload"]["contribution_id"] == json!(&published_id) =>
            {
                saw_botrun_completed = true;
            }
            _ => {}
        }
        if saw_contribution && saw_resolved && saw_botrun_completed {
            break;
        }
    }
    assert!(saw_contribution, "must emit contribution.created");
    assert!(saw_resolved, "must emit disclosure.resolved");
    assert!(
        saw_botrun_completed,
        "slow-path disclosure completion must emit botrun.status(completed) over privacy SSE"
    );

    // Confirm bridged room SSE also received `botrun.status(completed)`.
    let mut saw_room_botrun = false;
    let deadline_room = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline_room {
        let remaining = deadline_room.saturating_duration_since(tokio::time::Instant::now());
        let maybe_frame = tokio::time::timeout(remaining, room_sse_stream.next_frame())
            .await
            .ok()
            .flatten();
        let Some(frame) = maybe_frame else {
            break;
        };
        if frame.event() == "botrun.status"
            && frame.data()["payload"]["run_id"] == json!(ctx.run_id.as_str())
            && frame.data()["payload"]["status"] == json!("completed")
            && frame.data()["payload"]["contribution_id"] == json!(&published_id)
        {
            saw_room_botrun = true;
            break;
        }
    }
    assert!(
        saw_room_botrun,
        "slow-path disclosure completion must also reach bridged room SSE"
    );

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
}

/// F-010 (2/3): Slow-path disclosure hook failure settles the blocked `BotRun`
/// to `failed` and emits `botrun.status(failed)` over live SSE.
#[tokio::test]
async fn disclosure_slow_path_hook_failure_fails_run_and_emits_botrun_failed_sse() {
    let db = TempDb::new("dsc-slow-fail").await;
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let disclosure_state = ServicesDisclosureState::new(
        auth.clone(),
        ServiceBindingStore::new(db.pool.clone(), PolicyMode::Synthetic),
        DisclosureStore::new(db.pool.clone(), PolicyMode::Synthetic),
        RevocationBus::new(),
    )
    .with_clock(fixed_clock(default_clock_dt()))
    .with_inline_resume_wait(Duration::from_millis(25))
    .with_disclosure_continuation_hook(Arc::new(DelayedDisclosureHook {
        delay: Duration::from_millis(120),
        fail: true,
    }));

    let app = terminalq_api::routes::router(auth.clone())
        .merge(rooms_router(RoomsLifecycleState::new(
            auth.clone(),
            RoomLifecycleStore::new(db.pool.clone()),
        )))
        .merge(services_disclosure_router(disclosure_state.clone()));
    let cookie = bootstrap_owner_cookie(&app).await;

    let ctx =
        seed_room_turn_and_pending_approval(&db.pool, &app, &cookie, "dscfail", "res_aapl_dscfail")
            .await;

    let summary = "Slow-path failing disclosure summary.";
    let sha = compute_content_sha256(summary);
    let bot_caller = vigil_bot_caller(
        "bot_vigil",
        "bot_vigil",
        ctx.room_id.as_str(),
        ctx.run_id.as_str(),
    );
    let created = disclosure_state
        .disclosure_store()
        .create_proposal(
            &bot_caller,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_slow_fail_01".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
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
    let mut privacy_sse = disclosure_state
        .sse()
        .subscribe(&ctx.owner_id, &ctx.room_id, Some(&watermark), FIXED_NOW)
        .await
        .expect("subscribe privacy SSE");

    let (status, _, decided) = send_json(
        &app,
        Method::POST,
        "/api/v1/me/disclosures/dsc_slow_fail_01/decide",
        Some(&cookie),
        Some(json!({
            "decision": "approve_once",
            "expected_revision": created.proposal.revision,
            "expected_content_sha256": sha,
            "expected_destination_room_id": ctx.room_id.as_str(),
            "expected_audience_scope": "room_members",
            "expected_policy_version": created.proposal.policy_version,
            "acknowledge_non_recallable": true,
            "idempotency_key": "idem_dsc_slow_fail_01"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "slow-fail disclosure body={decided}"
    );

    let mut saw_botrun_failed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let maybe_frame = tokio::time::timeout(remaining, privacy_sse.next_frame())
            .await
            .ok()
            .flatten();
        let Some(frame) = maybe_frame else {
            break;
        };
        if frame.event == "botrun.status"
            && frame.data["payload"]["run_id"] == json!(ctx.run_id.as_str())
            && frame.data["payload"]["status"] == json!("failed")
        {
            assert_eq!(
                frame.data["payload"]["failure_code"],
                json!("disclosure_resume_failed")
            );
            saw_botrun_failed = true;
            break;
        }
    }
    assert!(
        saw_botrun_failed,
        "slow-path disclosure hook failure must emit botrun.status(failed) over SSE"
    );

    let (runtime_status, failure_code): (String, Option<String>) =
        sqlx::query_as("SELECT status, failure_code FROM bot_runs WHERE run_id = ?")
            .bind(ctx.run_id.as_str())
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(runtime_status, "failed");
    assert_eq!(failure_code.as_deref(), Some("disclosure_resume_failed"));

    let room_run_status: String =
        sqlx::query_scalar("SELECT status FROM room_bot_runs WHERE run_id = ?")
            .bind(ctx.run_id.as_str())
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(room_run_status, "failed");
}

/// F-010 (3/3): Inline disclosure hook failure recovers cleanly on idempotent retry
/// with the same `idempotency_key` and completes the blocked `BotRun` without
/// publishing duplicate contributions.
#[tokio::test]
async fn disclosure_inline_hook_failure_recovers_on_idempotent_retry() {
    let db = TempDb::new("dsc-flaky-retry").await;
    let auth = AuthState::from_bootstrap_secret(TEST_OWNER_SECRET, Mode::Synthetic);
    let attempts = Arc::new(AtomicUsize::new(0));
    let disclosure_state = ServicesDisclosureState::new(
        auth.clone(),
        ServiceBindingStore::new(db.pool.clone(), PolicyMode::Synthetic),
        DisclosureStore::new(db.pool.clone(), PolicyMode::Synthetic),
        RevocationBus::new(),
    )
    .with_clock(fixed_clock(default_clock_dt()))
    .with_disclosure_continuation_hook(Arc::new(FlakyDisclosureHook {
        attempts: Arc::clone(&attempts),
        fail_first: 1,
    }));

    let app = terminalq_api::routes::router(auth.clone())
        .merge(rooms_router(RoomsLifecycleState::new(
            auth.clone(),
            RoomLifecycleStore::new(db.pool.clone()),
        )))
        .merge(services_disclosure_router(disclosure_state.clone()));
    let cookie = bootstrap_owner_cookie(&app).await;

    let ctx = seed_room_turn_and_pending_approval(
        &db.pool,
        &app,
        &cookie,
        "dscflaky",
        "res_aapl_dscflaky",
    )
    .await;

    let summary = "Flaky inline disclosure summary that recovers on idempotent retry.";
    let sha = compute_content_sha256(summary);
    let bot_caller = vigil_bot_caller(
        "bot_vigil",
        "bot_vigil",
        ctx.room_id.as_str(),
        ctx.run_id.as_str(),
    );
    let created = disclosure_state
        .disclosure_store()
        .create_proposal(
            &bot_caller,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_flaky_01".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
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
    let mut privacy_sse = disclosure_state
        .sse()
        .subscribe(&ctx.owner_id, &ctx.room_id, Some(&watermark), FIXED_NOW)
        .await
        .expect("subscribe privacy SSE");

    let decide_payload = json!({
        "decision": "approve_once",
        "expected_revision": created.proposal.revision,
        "expected_content_sha256": sha,
        "expected_destination_room_id": ctx.room_id.as_str(),
        "expected_audience_scope": "room_members",
        "expected_policy_version": created.proposal.policy_version,
        "acknowledge_non_recallable": true,
        "idempotency_key": "idem_dsc_flaky_recover_01"
    });

    // Attempt 1 fails inline inside the continuation hook; blocked BotRun stays awaiting_approval.
    let (st1, _, body1) = send_json(
        &app,
        Method::POST,
        "/api/v1/me/disclosures/dsc_flaky_01/decide",
        Some(&cookie),
        Some(decide_payload.clone()),
    )
    .await;
    assert_eq!(
        st1,
        StatusCode::INTERNAL_SERVER_ERROR,
        "attempt 1 must surface inline hook error: {body1}"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    let status_after_attempt1: String =
        sqlx::query_scalar("SELECT status FROM bot_runs WHERE run_id = ?")
            .bind(ctx.run_id.as_str())
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(
        status_after_attempt1, "awaiting_approval",
        "blocked run must remain awaiting_approval for idempotent recovery"
    );

    // Attempt 2 with the SAME idempotency_key replays the disclosure decision AND
    // re-triggers disclosure resumption, completing the blocked BotRun cleanly!
    let (st2, _, body2) = send_json(
        &app,
        Method::POST,
        "/api/v1/me/disclosures/dsc_flaky_01/decide",
        Some(&cookie),
        Some(decide_payload),
    )
    .await;
    assert_eq!(
        st2,
        StatusCode::OK,
        "idempotent retry must recover cleanly: {body2}"
    );
    assert_eq!(body2["disclosure"]["status"], json!("approved"));
    let published_id = body2["published_contribution_id"]
        .as_str()
        .expect("published_contribution_id")
        .to_owned();
    assert_eq!(attempts.load(Ordering::SeqCst), 2);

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

    // Verify `botrun.status(completed)` was delivered over live SSE.
    let mut saw_botrun_completed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let maybe_frame = tokio::time::timeout(remaining, privacy_sse.next_frame())
            .await
            .ok()
            .flatten();
        let Some(frame) = maybe_frame else {
            break;
        };
        if frame.event == "botrun.status"
            && frame.data["payload"]["run_id"] == json!(ctx.run_id.as_str())
            && frame.data["payload"]["status"] == json!("completed")
            && frame.data["payload"]["contribution_id"] == json!(&published_id)
        {
            saw_botrun_completed = true;
            break;
        }
    }
    assert!(
        saw_botrun_completed,
        "recovered idempotent retry must emit botrun.status(completed) over SSE"
    );

    // Verify no duplicate contributions were published on retry.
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
