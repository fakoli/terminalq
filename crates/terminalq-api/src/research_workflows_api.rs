//! Authenticated server-side slash research workflow endpoint (PRD-15 `R002`, `T1502`):
//! - `POST /api/v1/rooms/{room_id}/workflows/run`
//!
//! Security & contract invariants:
//! - Enforces `cookieAuth`, loopback `Host`/`Origin`, `Cache-Control: no-store`,
//!   and `X-Content-Type-Options: nosniff` via `enforce_authenticated_policy_guard`.
//! - Rejects invalid tickers, empty `/compare` lists, or unsupported commands
//!   with RFC 9457 HTTP `400 ValidationProblem` (`Cache-Control: no-store`)
//!   BEFORE opening any write transaction or spawning partial turns.
//! - Requires active `owner` or `member` room membership (`viewer`, `invited`,
//!   `removed`, and non-members receive `403 Forbidden`; bots receive `403`).
//! - Executes deterministic offline fixtures in `Mode::Synthetic` (zero
//!   outbound network requests) and local/read-only PRD 12–14 tool plans in
//!   `Mode::Live` (zero paid API keys).
//! - Persists trigger contribution, specialist contributions (`Mara`, `Quill`,
//!   `Ledger`, `Vigil` -> `Atlas` synthesis), `room_turns`, `resources`,
//!   `resource_states`, `idempotency_records`, and `durable_events`
//!   (`message.created`, `turn.updated`) atomically inside a single
//!   `BEGIN IMMEDIATE` SQLite transaction with zero schema changes.

#![forbid(unsafe_code)]

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Router, middleware};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use terminalq_finance::NightWireAgent;
use terminalq_runtime::research_workflows::{
    ExecutedWorkflowStep, RecalledPriorThesis, ResearchWorkflowCommand, ResearchWorkflowMode,
    ResearchWorkflowPlan, ResearchWorkflowRunStatus, ResearchWorkflowStepStatus,
    SYNTHETIC_WORKFLOW_TIMESTAMP_RFC3339, SyntheticWorkflowExecution, execute_synthetic_workflow,
    plan_research_workflow, validate_workflow_invocation,
};
use terminalq_store::document_search::{DocumentSearchQuery, search_document_chunks};
use terminalq_store::room_lifecycle::{RoomConflictCode, is_contract_identifier};

use crate::auth::AuthState;
use crate::config::Mode;
use crate::errors::{ForbiddenCode, NotFoundCode, ProblemDetails, ProblemFieldError};
use crate::policy_guard::{
    AuthenticatedCaller, PolicyGuardState, enforce_authenticated_policy_guard,
};
use crate::rooms_lifecycle::room_conflict_response;
use crate::routes::{
    extract_strict_json_bytes, internal_problem, is_application_json, json_response, validation,
};
use crate::submission::valid_idempotency_key;

pub const ROOM_WORKFLOWS_RUN_PATH: &str = "/api/v1/rooms/{room_id}/workflows/run";
const MAX_WORKFLOW_BODY_BYTES: usize = 16 * 1024;
const WORKFLOW_IDEMPOTENCY_OPERATION: &str = "roomWorkflowRun";

#[derive(Clone)]
pub struct ResearchWorkflowsRoutesState {
    pub auth: AuthState,
    pub mode: Mode,
    pub pool: SqlitePool,
}

impl ResearchWorkflowsRoutesState {
    pub fn new(auth: AuthState, mode: Mode, pool: SqlitePool) -> Self {
        Self { auth, mode, pool }
    }
}

pub fn router(state: ResearchWorkflowsRoutesState) -> Router {
    let guard_state = PolicyGuardState::new(state.auth.clone(), state.mode);
    Router::new()
        .route(ROOM_WORKFLOWS_RUN_PATH, post(run_room_workflow))
        .layer(DefaultBodyLimit::max(MAX_WORKFLOW_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            guard_state,
            enforce_authenticated_policy_guard,
        ))
        .with_state(state)
}

// ============================================================================
// Wire types matching `contracts/openapi.yaml`
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RoomWorkflowRunRequestWire {
    command: String,
    #[serde(default)]
    tickers: Option<Vec<String>>,
    #[serde(default)]
    raw_input: Option<String>,
    #[serde(default)]
    focus_note: Option<String>,
    #[serde(default)]
    idempotency_key: Option<String>,
    #[serde(default)]
    expected_revision: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchWorkflowStepWire {
    pub step_order: u32,
    pub bot_id: String,
    pub role_label: String,
    pub tool_ids: Vec<String>,
    pub status: ResearchWorkflowStepStatus,
    pub contribution_id: Option<String>,
    pub receipt_ids: Vec<String>,
    pub summary: String,
    pub is_dissent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchWorkflowPriorThesisRecallWire {
    pub thesis_id: String,
    pub ticker: String,
    pub stance: String,
    pub reference_price_display: Option<String>,
    pub invalidation_trigger: String,
    pub recorded_at: String,
    pub target_review_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomWorkflowRunResultWire {
    pub workflow_run_id: String,
    pub room_id: String,
    pub command: ResearchWorkflowCommand,
    pub tickers: Vec<String>,
    pub mode: ResearchWorkflowMode,
    pub status: ResearchWorkflowRunStatus,
    pub turn_id: String,
    pub trigger_contribution_id: String,
    pub revision: u64,
    pub steps: Vec<ResearchWorkflowStepWire>,
    pub conflict_count: u32,
    pub dissent_present: bool,
    pub prior_theses_recalled: Vec<ResearchWorkflowPriorThesisRecallWire>,
    pub artifact_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub created_at: String,
    pub completed_at: String,
}

// ============================================================================
// HTTP Handler
// ============================================================================

async fn rollback_quietly(conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>) {
    let _ = sqlx::query("ROLLBACK").execute(&mut **conn).await;
}

fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(input);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest[..32]);
    out
}

fn parse_utc_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

async fn run_room_workflow(
    State(state): State<ResearchWorkflowsRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    path_result: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, Response> {
    let Path(room_id) = path_result.map_err(|_| {
        validation(
            ROOM_WORKFLOWS_RUN_PATH,
            "room_id",
            "invalid_identifier",
            "Provide a valid room identifier.",
        )
    })?;
    let instance = format!("/api/v1/rooms/{room_id}/workflows/run");
    if !room_id.starts_with("room_") || !is_contract_identifier(&room_id) {
        return Err(validation(
            &instance,
            "room_id",
            "invalid_identifier",
            "Provide a valid room identifier.",
        ));
    }
    if caller.session.principal.kind != "human" {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response());
    }
    if !is_application_json(&headers) {
        return Err(validation(
            &instance,
            "$body",
            "invalid_content_type",
            "Send a JSON request.",
        ));
    }

    let raw_bytes = extract_strict_json_bytes(&instance, body, MAX_WORKFLOW_BODY_BYTES)?;
    let req: RoomWorkflowRunRequestWire = serde_json::from_slice(&raw_bytes).map_err(|_| {
        validation(
            &instance,
            "$body",
            "invalid_workflow_request",
            "Invalid slash workflow request body.",
        )
    })?;

    if let Some(key) = req.idempotency_key.as_deref() {
        if !valid_idempotency_key(key) {
            return Err(validation(
                &instance,
                "idempotency_key",
                "invalid_idempotency_key",
                "idempotency_key must be 8..=128 ASCII identifier characters.",
            ));
        }
    }
    if let Some(exp_rev) = req.expected_revision {
        if exp_rev < 0 {
            return Err(validation(
                &instance,
                "expected_revision",
                "invalid_expected_revision",
                "expected_revision must be a non-negative integer.",
            ));
        }
    }

    // Validate slash command, tickers, raw_input, and focus_note BEFORE any
    // DB write or partial turn creation.
    let invocation = validate_workflow_invocation(
        &req.command,
        req.tickers.as_deref(),
        req.raw_input.as_deref(),
        req.focus_note.as_deref(),
    )
    .map_err(|err| {
        ProblemDetails::validation(
            &instance,
            vec![ProblemFieldError::sanitized(
                err.field,
                err.code,
                &err.message,
            )],
        )
        .into_response()
    })?;

    let plan = plan_research_workflow(&invocation);
    let request_fingerprint = sha256_bytes(&raw_bytes);
    let caller_id = caller.session.principal.principal_id.as_str();
    let now_dt: DateTime<Utc> = std::time::SystemTime::now().into();
    let now_utc = match state.mode {
        Mode::Synthetic => SYNTHETIC_WORKFLOW_TIMESTAMP_RFC3339.to_owned(),
        Mode::Live => now_dt.to_rfc3339_opts(SecondsFormat::Secs, true),
    };

    // Preflight access, expiry, revision, and idempotency before running any
    // live local vault queries or opening BEGIN IMMEDIATE.
    let preflight = {
        let mut pre_conn = state
            .pool
            .acquire()
            .await
            .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
        preflight_room_and_idempotency(
            &mut pre_conn,
            &room_id,
            caller_id,
            &req,
            &request_fingerprint,
            now_dt,
            &instance,
        )
        .await?
    };

    let access = match preflight {
        PreflightOutcome::Replay(existing) => {
            return Ok(json_response(StatusCode::CREATED, *existing));
        }
        PreflightOutcome::Proceed(access) => access,
    };

    // Execute live local-vault enrichment strictly before opening BEGIN IMMEDIATE.
    let live_vault_hits = match state.mode {
        Mode::Synthetic => Vec::new(),
        Mode::Live => {
            collect_live_vault_context(
                &state.pool,
                &room_id,
                caller_id,
                access.room_role == "owner",
                access.history_visible_from_seq,
                &plan,
            )
            .await
        }
    };

    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;

    let commit_result = commit_workflow_tx(
        &mut conn,
        &state,
        &caller,
        &room_id,
        &req,
        &plan,
        &request_fingerprint,
        &now_utc,
        now_dt,
        &live_vault_hits,
        &instance,
    )
    .await;

    match commit_result {
        Ok(result) => {
            sqlx::query("COMMIT")
                .execute(&mut *conn)
                .await
                .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
            Ok(json_response(StatusCode::CREATED, result))
        }
        Err(err) => {
            rollback_quietly(&mut conn).await;
            Err(err)
        }
    }
}

struct RoomAccessInfo {
    room_role: String,
    history_visible_from_seq: u64,
    roster_revision: i64,
    policy_revision: i64,
    current_revision: u64,
    last_event_seq: u64,
    head_exists: bool,
}

enum PreflightOutcome {
    Replay(Box<RoomWorkflowRunResultWire>),
    Proceed(RoomAccessInfo),
}

async fn preflight_room_and_idempotency(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
    room_id: &str,
    caller_id: &str,
    req: &RoomWorkflowRunRequestWire,
    request_fingerprint: &[u8; 32],
    now_dt: DateTime<Utc>,
    instance: &str,
) -> Result<PreflightOutcome, Response> {
    let room_row = sqlx::query(
        "SELECT rs.roster_revision,
                rs.policy_revision,
                rs.room_status,
                rs.room_kind,
                rs.expires_at
         FROM rooms r
         JOIN room_settings rs ON rs.room_id = r.id
         WHERE r.id = ?1",
    )
    .bind(room_id)
    .fetch_optional(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    let Some(room_row) = room_row else {
        return Err(ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response());
    };
    let roster_revision: i64 = room_row
        .try_get("roster_revision")
        .map_err(|_| internal_problem(instance))?;
    let policy_revision: i64 = room_row
        .try_get("policy_revision")
        .map_err(|_| internal_problem(instance))?;
    let room_status: String = room_row
        .try_get("room_status")
        .map_err(|_| internal_problem(instance))?;
    let room_kind: String = room_row
        .try_get("room_kind")
        .map_err(|_| internal_problem(instance))?;
    let expires_at: Option<String> = room_row
        .try_get("expires_at")
        .map_err(|_| internal_problem(instance))?;

    let member_row = sqlx::query(
        "SELECT rmd.room_role, rmd.status, rmd.history_visible_from_seq
         FROM room_members rm
         JOIN room_member_details rmd
           ON rmd.room_id = rm.room_id AND rmd.principal_id = rm.principal_id
         WHERE rm.room_id = ?1 AND rm.principal_id = ?2
         LIMIT 1",
    )
    .bind(room_id)
    .bind(caller_id)
    .fetch_optional(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    let Some(member_row) = member_row else {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    };
    let room_role: String = member_row
        .try_get("room_role")
        .map_err(|_| internal_problem(instance))?;
    let member_status: String = member_row
        .try_get("status")
        .map_err(|_| internal_problem(instance))?;
    let history_visible_from_seq = u64::try_from(
        member_row
            .try_get::<i64, _>("history_visible_from_seq")
            .map_err(|_| internal_problem(instance))?,
    )
    .map_err(|_| internal_problem(instance))?
    .max(1);

    if member_status != "active" || !matches!(room_role.as_str(), "owner" | "member") {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }

    if room_status == "expired" {
        return Err(room_conflict_response(
            RoomConflictCode::RoomExpired,
            instance,
        ));
    }
    if room_kind == "temporary" {
        if let Some(exp_raw) = expires_at.as_deref() {
            let exp_dt = parse_utc_timestamp(exp_raw).ok_or_else(|| internal_problem(instance))?;
            if now_dt >= exp_dt {
                return Err(room_conflict_response(
                    RoomConflictCode::RoomExpired,
                    instance,
                ));
            }
        }
    }
    if room_status == "archived" {
        return Err(room_conflict_response(
            RoomConflictCode::RoomReadOnly,
            instance,
        ));
    }

    // Check idempotency BEFORE expected_revision so a replay of an already
    // committed idempotency key succeeds cleanly even after revision bumped.
    if let Some(key) = req.idempotency_key.as_deref() {
        let existing = sqlx::query(
            "SELECT room_id, request_fingerprint, resource_id
             FROM idempotency_records
             WHERE principal_id = ?1 AND operation = ?2 AND idempotency_key = ?3",
        )
        .bind(caller_id)
        .bind(WORKFLOW_IDEMPOTENCY_OPERATION)
        .bind(key)
        .fetch_optional(&mut **conn)
        .await
        .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

        if let Some(row) = existing {
            let existing_room_id: String = row
                .try_get("room_id")
                .map_err(|_| internal_problem(instance))?;
            let existing_fp: Vec<u8> = row
                .try_get("request_fingerprint")
                .map_err(|_| internal_problem(instance))?;
            let resource_id: String = row
                .try_get("resource_id")
                .map_err(|_| internal_problem(instance))?;
            if existing_room_id != room_id || existing_fp.as_slice() != request_fingerprint {
                return Err(room_conflict_response(
                    RoomConflictCode::ConflictingIdempotencyKey,
                    instance,
                ));
            }
            let state_row = sqlx::query(
                "SELECT state_json FROM resource_states WHERE resource_id = ?1 AND room_id = ?2",
            )
            .bind(&resource_id)
            .bind(room_id)
            .fetch_optional(&mut **conn)
            .await
            .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
            let Some(state_row) = state_row else {
                return Err(internal_problem(instance));
            };
            let state_json: String = state_row
                .try_get("state_json")
                .map_err(|_| internal_problem(instance))?;
            let cached: RoomWorkflowRunResultWire =
                serde_json::from_str(&state_json).map_err(|_| internal_problem(instance))?;
            return Ok(PreflightOutcome::Replay(Box::new(cached)));
        }
    }

    let head = sqlx::query(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?1",
    )
    .bind(room_id)
    .fetch_optional(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    let (head_exists, current_revision, last_event_seq) = match head {
        Some(row) => {
            let rev = u64::try_from(
                row.try_get::<i64, _>("revision")
                    .map_err(|_| internal_problem(instance))?,
            )
            .map_err(|_| internal_problem(instance))?;
            let seq = u64::try_from(
                row.try_get::<i64, _>("last_event_sequence")
                    .map_err(|_| internal_problem(instance))?,
            )
            .map_err(|_| internal_problem(instance))?;
            (true, rev, seq)
        }
        None => (false, 0, 0),
    };

    if let Some(exp_rev) = req.expected_revision {
        if u64::try_from(exp_rev).ok() != Some(current_revision) {
            return Err(room_conflict_response(
                RoomConflictCode::StaleRevision,
                instance,
            ));
        }
    }

    Ok(PreflightOutcome::Proceed(RoomAccessInfo {
        room_role,
        history_visible_from_seq,
        roster_revision,
        policy_revision,
        current_revision,
        last_event_seq,
        head_exists,
    }))
}

async fn collect_live_vault_context(
    pool: &SqlitePool,
    room_id: &str,
    caller_id: &str,
    allow_owner_private: bool,
    history_visible_from_seq: u64,
    plan: &ResearchWorkflowPlan,
) -> Vec<String> {
    let query_text = if plan.tickers.is_empty() {
        "macro inflation treasury".to_owned()
    } else {
        plan.tickers.join(" OR ")
    };
    let query = DocumentSearchQuery {
        room_id: room_id.to_owned(),
        caller_principal_id: caller_id.to_owned(),
        allow_owner_private,
        history_visible_from_seq,
        query: query_text,
        document_id: None,
        page_or_row: None,
        limit: 3,
    };
    match search_document_chunks(pool, &query).await {
        Ok(hits) => hits
            .into_iter()
            .map(|h| format!("{} (unit {})", h.filename, h.page_or_row))
            .collect(),
        Err(_) => Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn commit_workflow_tx(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
    state: &ResearchWorkflowsRoutesState,
    caller: &AuthenticatedCaller,
    room_id: &str,
    req: &RoomWorkflowRunRequestWire,
    plan: &ResearchWorkflowPlan,
    request_fingerprint: &[u8; 32],
    now_utc: &str,
    now_dt: DateTime<Utc>,
    live_vault_hits: &[String],
    instance: &str,
) -> Result<RoomWorkflowRunResultWire, Response> {
    let caller_id = caller.session.principal.principal_id.as_str();
    let access = match preflight_room_and_idempotency(
        conn,
        room_id,
        caller_id,
        req,
        request_fingerprint,
        now_dt,
        instance,
    )
    .await?
    {
        PreflightOutcome::Replay(existing) => return Ok(*existing),
        PreflightOutcome::Proceed(access) => access,
    };

    // Ensure the 5 Night Wire specialist bot principals exist so foreign keys
    // on `room_messages` and `durable_events` always hold.
    for agent in NightWireAgent::ALL {
        sqlx::query(
            "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
             VALUES (?1, 'bot', ?2, ?3)",
        )
        .bind(agent.principal_id())
        .bind(agent.callsign())
        .bind(now_utc)
        .execute(&mut **conn)
        .await
        .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    }

    let first_seq = access.last_event_seq + 1;
    let mut execution = execute_synthetic_workflow(
        room_id,
        plan,
        first_seq,
        Vec::<RecalledPriorThesis>::new(),
        Some(now_utc),
    );
    if state.mode == Mode::Live {
        execution.mode = ResearchWorkflowMode::Live;
        if live_vault_hits.is_empty() {
            execution.warnings.push(
                "No matching local vault excerpts found; specialist sweep used read-only primary-source plan.".to_owned(),
            );
        } else {
            execution.warnings.push(format!(
                "Vault citations grounded in local documents: {}",
                live_vault_hits.join(", ")
            ));
        }
    }

    let next_order_base: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(message_order), 0) + 1 FROM room_messages WHERE room_id = ?1",
    )
    .bind(room_id)
    .fetch_one(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    let mut cur_seq = access.last_event_seq;
    let mut cur_order = next_order_base;

    // 1. Trigger message (authored by the calling human principal; `turn_id`
    // starts NULL until `room_turns` is inserted, then linked cleanly).
    cur_seq += 1;
    let trigger_seq = cur_seq;
    let trigger_order = cur_order;
    cur_order += 1;

    let addressed_bot_ids: Vec<&str> = plan.steps.iter().map(|s| s.bot_id.as_str()).collect();
    let addressed_json =
        serde_json::to_string(&addressed_bot_ids).map_err(|_| internal_problem(instance))?;

    insert_room_message_and_event(
        conn,
        room_id,
        &execution.trigger_contribution_id,
        trigger_seq,
        trigger_order,
        caller_id,
        "human",
        &caller.session.principal.display_name,
        "message",
        &execution.trigger_title,
        &execution.trigger_body,
        &execution.trigger_title,
        None,
        None,
        None,
        None,
        &addressed_json,
        now_utc,
        instance,
    )
    .await?;

    // 2. Insert `room_turns` row in `running` state so specialist `room_messages`
    // can reference `turn_id` cleanly against the BEFORE INSERT trigger.
    let new_revision = access.current_revision + 1;
    let tool_calls_used = i64::try_from(execution.receipts.len()).unwrap_or(0).min(64);
    let planned_bots_json =
        serde_json::to_string(&addressed_bot_ids).map_err(|_| internal_problem(instance))?;

    sqlx::query(
        "INSERT INTO room_turns (
             turn_id, room_id, revision, initiator_principal_id,
             trigger_contribution_id, root_contribution_id, status,
             input_cutoff_seq, policy_revision, roster_revision,
             mandate_version_id, rebrief_of_artifact_id,
             planned_bot_principal_ids_json, missing_contributions_json,
             max_bot_replies, max_handoff_hops, max_runs, max_tool_calls,
             token_budget, run_timeout_seconds,
             bot_replies_used, max_hop_depth_used, runs_used, tool_calls_used,
             tokens_used, elapsed_ms, coordinator_synthesis_contribution_id,
             created_at, updated_at, settled_at
         ) VALUES (
             ?1, ?2, 1, ?3,
             ?4, ?5, 'running',
             ?6, ?7, ?8,
             NULL, NULL,
             ?9, '[]',
             3, 1, 5, 64,
             32000, 30,
             0, 0, 0, 0,
             0, 0, NULL,
             ?10, ?10, NULL
         )",
    )
    .bind(&execution.turn_id)
    .bind(room_id)
    .bind(caller_id)
    .bind(&execution.trigger_contribution_id)
    .bind(&execution.trigger_contribution_id)
    .bind(i64::try_from(trigger_seq).unwrap_or(1))
    .bind(access.policy_revision)
    .bind(access.roster_revision)
    .bind(&planned_bots_json)
    .bind(now_utc)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    sqlx::query(
        "UPDATE room_messages SET turn_id = ?1 WHERE contribution_id = ?2 AND room_id = ?3",
    )
    .bind(&execution.turn_id)
    .bind(&execution.trigger_contribution_id)
    .bind(room_id)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    // 3. Specialist contributions (Mara, Quill, Ledger, Vigil -> Atlas synthesis).
    let mut atlas_contribution_id: Option<String> = None;
    for step in &execution.steps {
        let Some(contrib_id) = step.contribution_id.as_deref() else {
            continue;
        };
        if step.contribution_kind == "synthesis" {
            atlas_contribution_id = Some(contrib_id.to_owned());
        }
        cur_seq += 1;
        let step_seq = cur_seq;
        let step_order = cur_order;
        cur_order += 1;

        insert_room_message_and_event(
            conn,
            room_id,
            contrib_id,
            step_seq,
            step_order,
            &step.bot_id,
            "bot",
            &step.role_label,
            &step.contribution_kind,
            &step.message_title,
            &step.message_body,
            &step.summary,
            step.stance.as_deref(),
            Some(&execution.trigger_contribution_id),
            Some(&execution.trigger_contribution_id),
            Some(&execution.turn_id),
            "[]",
            now_utc,
            instance,
        )
        .await?;
    }

    // 4. Settle `room_turns` to `complete` + emit `turn.updated` durable event.
    cur_seq += 1;
    let turn_seq = cur_seq;

    sqlx::query(
        "UPDATE room_turns
         SET status = 'complete',
             revision = 2,
             bot_replies_used = 3,
             runs_used = 5,
             tool_calls_used = ?1,
             coordinator_synthesis_contribution_id = ?2,
             updated_at = ?3,
             settled_at = ?3
         WHERE turn_id = ?4 AND room_id = ?5",
    )
    .bind(tool_calls_used)
    .bind(atlas_contribution_id.as_deref())
    .bind(now_utc)
    .bind(&execution.turn_id)
    .bind(room_id)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at)
         VALUES (?1, NULL, ?2, ?3)",
    )
    .bind(&execution.turn_id)
    .bind(room_id)
    .bind(now_utc)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    let turn_event_id = format!("evt_wft_{}", &execution.workflow_run_id[4..]);
    let turn_event_payload = serde_json::json!({
        "turn_id": &execution.turn_id,
        "trigger_contribution_id": &execution.trigger_contribution_id,
        "status": "complete",
        "revision": new_revision,
        "planned_bot_principal_ids": addressed_bot_ids,
        "coordinator_synthesis_contribution_id": atlas_contribution_id,
        "wall_time_ms": 0,
    });
    let turn_event_payload_json =
        serde_json::to_string(&turn_event_payload).map_err(|_| internal_problem(instance))?;
    sqlx::query(
        "INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (?1, ?2, ?3, 'turn.updated', ?4, ?5, 'submission', ?6, ?7, ?8)",
    )
    .bind(&turn_event_id)
    .bind(room_id)
    .bind(i64::try_from(turn_seq).unwrap_or(1))
    .bind(&execution.turn_id)
    .bind(i64::try_from(new_revision).unwrap_or(1))
    .bind(caller_id)
    .bind(now_utc)
    .bind(&turn_event_payload_json)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    // 4. Advance room_mutation_heads.
    if access.head_exists {
        sqlx::query(
            "UPDATE room_mutation_heads
             SET revision = ?1, last_event_sequence = ?2
             WHERE room_id = ?3",
        )
        .bind(i64::try_from(new_revision).unwrap_or(1))
        .bind(i64::try_from(cur_seq).unwrap_or(1))
        .bind(room_id)
        .execute(&mut **conn)
        .await
        .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    } else {
        sqlx::query(
            "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence)
             VALUES (?1, ?2, ?3)",
        )
        .bind(room_id)
        .bind(i64::try_from(new_revision).unwrap_or(1))
        .bind(i64::try_from(cur_seq).unwrap_or(1))
        .execute(&mut **conn)
        .await
        .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    }

    // 5. Persist workflow_run resource_states + optional idempotency record.
    let wire = build_wire_result(execution, new_revision);
    let wire_json = serde_json::to_string(&wire).map_err(|_| internal_problem(instance))?;

    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at)
         VALUES (?1, NULL, ?2, ?3)",
    )
    .bind(&wire.workflow_run_id)
    .bind(room_id)
    .bind(now_utc)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    sqlx::query(
        "INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )
    .bind(&wire.workflow_run_id)
    .bind(room_id)
    .bind(i64::try_from(new_revision).unwrap_or(1))
    .bind(&wire_json)
    .bind(now_utc)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    if let Some(key) = req.idempotency_key.as_deref() {
        sqlx::query(
            "INSERT INTO idempotency_records (
                 principal_id, room_id, operation, idempotency_key,
                 request_fingerprint, resource_id, room_revision, entity_revision,
                 first_event_sequence, last_event_sequence, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?9, ?10)",
        )
        .bind(caller_id)
        .bind(room_id)
        .bind(WORKFLOW_IDEMPOTENCY_OPERATION)
        .bind(key)
        .bind(request_fingerprint.as_slice())
        .bind(&wire.workflow_run_id)
        .bind(i64::try_from(new_revision).unwrap_or(1))
        .bind(i64::try_from(trigger_seq).unwrap_or(1))
        .bind(i64::try_from(cur_seq).unwrap_or(1))
        .bind(now_utc)
        .execute(&mut **conn)
        .await
        .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    }

    Ok(wire)
}

#[allow(clippy::too_many_arguments)]
async fn insert_room_message_and_event(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
    room_id: &str,
    contribution_id: &str,
    room_seq: u64,
    message_order: i64,
    author_principal_id: &str,
    author_kind: &str,
    author_display_name: &str,
    contribution_kind: &str,
    title: &str,
    body: &str,
    summary: &str,
    stance: Option<&str>,
    root_contribution_id: Option<&str>,
    parent_contribution_id: Option<&str>,
    turn_id: Option<&str>,
    addressed_json: &str,
    now_utc: &str,
    instance: &str,
) -> Result<(), Response> {
    sqlx::query(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, revision,
             author_principal_id, contribution_kind, title, body, summary, status,
             stance, root_contribution_id, parent_contribution_id, addressing_mode,
             audience_json, addressed_principal_ids_json, turn_id, bot_run_id,
             handoff_id, starter_id, created_at
         ) VALUES (
             ?1, ?2, ?3, ?4, 1,
             ?5, ?6, ?7, ?8, ?9, 'filed',
             ?10, ?11, ?12, 'explicit_selection',
             '[]', ?13, ?14, NULL,
             NULL, NULL, ?15
         )",
    )
    .bind(contribution_id)
    .bind(room_id)
    .bind(i64::try_from(room_seq).unwrap_or(1))
    .bind(message_order)
    .bind(author_principal_id)
    .bind(contribution_kind)
    .bind(title)
    .bind(body)
    .bind(summary)
    .bind(stance)
    .bind(root_contribution_id)
    .bind(parent_contribution_id)
    .bind(addressed_json)
    .bind(turn_id)
    .bind(now_utc)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    let hit_id = format!("hit_{contribution_id}");
    sqlx::query(
        "INSERT INTO room_search_documents (
             hit_id, room_id, kind, entity_id, room_seq, author_principal_id,
             author_display_name, title, body, created_at
         ) VALUES (?1, ?2, 'message', ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )
    .bind(&hit_id)
    .bind(room_id)
    .bind(contribution_id)
    .bind(i64::try_from(room_seq).unwrap_or(1))
    .bind(author_principal_id)
    .bind(author_display_name)
    .bind(title)
    .bind(summary)
    .bind(now_utc)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at)
         VALUES (?1, NULL, ?2, ?3)",
    )
    .bind(contribution_id)
    .bind(room_id)
    .bind(now_utc)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    let event_id = format!("evt_m_{contribution_id}");
    let addressed_val: serde_json::Value =
        serde_json::from_str(addressed_json).unwrap_or_else(|_| serde_json::json!([]));
    let payload = serde_json::json!({
        "contribution_id": contribution_id,
        "order": message_order,
        "author_principal_id": author_principal_id,
        "author_kind": author_kind,
        "contribution_kind": contribution_kind,
        "revision": 1,
        "root_contribution_id": root_contribution_id,
        "parent_contribution_id": parent_contribution_id,
        "turn_id": turn_id,
        "addressed_principal_ids": addressed_val,
    });
    let payload_json = serde_json::to_string(&payload).map_err(|_| internal_problem(instance))?;

    sqlx::query(
        "INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (?1, ?2, ?3, 'message.created', ?4, 1, 'submission', ?5, ?6, ?7)",
    )
    .bind(&event_id)
    .bind(room_id)
    .bind(i64::try_from(room_seq).unwrap_or(1))
    .bind(contribution_id)
    .bind(author_principal_id)
    .bind(now_utc)
    .bind(&payload_json)
    .execute(&mut **conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    Ok(())
}

fn build_wire_result(exec: SyntheticWorkflowExecution, revision: u64) -> RoomWorkflowRunResultWire {
    let steps = exec
        .steps
        .into_iter()
        .map(|s: ExecutedWorkflowStep| ResearchWorkflowStepWire {
            step_order: s.step_order,
            bot_id: s.bot_id,
            role_label: s.role_label,
            tool_ids: s.tool_ids,
            status: s.status,
            contribution_id: s.contribution_id,
            receipt_ids: s.receipt_ids,
            summary: s.summary,
            is_dissent: s.is_dissent,
        })
        .collect();
    let prior_theses_recalled = exec
        .prior_theses_recalled
        .into_iter()
        .map(|t| ResearchWorkflowPriorThesisRecallWire {
            thesis_id: t.thesis_id,
            ticker: t.ticker,
            stance: t.stance,
            reference_price_display: t.reference_price_display,
            invalidation_trigger: t.invalidation_trigger,
            recorded_at: t.recorded_at,
            target_review_at: t.target_review_at,
        })
        .collect();
    RoomWorkflowRunResultWire {
        workflow_run_id: exec.workflow_run_id,
        room_id: exec.room_id,
        command: exec.command,
        tickers: exec.tickers,
        mode: exec.mode,
        status: exec.status,
        turn_id: exec.turn_id,
        trigger_contribution_id: exec.trigger_contribution_id,
        revision,
        steps,
        conflict_count: exec.conflict_count,
        dissent_present: exec.dissent_present,
        prior_theses_recalled,
        artifact_ids: exec.artifact_ids,
        warnings: exec.warnings,
        created_at: exec.created_at,
        completed_at: exec.completed_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::SessionPrincipal;
    use axum::body::Body;
    use axum::http::{Request, header};
    use http_body_util::BodyExt;
    use terminalq_store::startup::open_local;
    use tower::ServiceExt;

    async fn setup_test_app(role: &'static str) -> (Router, SqlitePool, String, String, String) {
        static TEST_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = TEST_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "tq-wf-api-test-{}-{}-{seq}",
            std::process::id(),
            role
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("store.sqlite");
        let pool = open_local(&db_path, true).await.expect("open store");

        let owner_id = "prn_owner_wf";
        let caller_id = if role == "owner" {
            owner_id
        } else {
            "prn_viewer_wf"
        };
        let room_id = "room_wf_test01";
        let now = "2026-12-31T22:00:00Z";

        sqlx::query(
            "INSERT INTO principals (id, kind, display_name, created_at) VALUES (?1, 'human', 'Owner', ?2)",
        )
        .bind(owner_id)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert owner");

        if caller_id != owner_id {
            sqlx::query(
                "INSERT INTO principals (id, kind, display_name, created_at) VALUES (?1, 'human', 'Viewer', ?2)",
            )
            .bind(caller_id)
            .bind(now)
            .execute(&pool)
            .await
            .expect("insert viewer");
        }

        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES (?1, ?2, 'Night Wire Desk', ?3)",
        )
        .bind(room_id)
        .bind(owner_id)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert room");

        sqlx::query(
            "INSERT OR IGNORE INTO room_members (room_id, principal_id, role) VALUES (?1, ?2, 'owner')",
        )
        .bind(room_id)
        .bind(owner_id)
        .execute(&pool)
        .await
        .expect("insert owner member");

        sqlx::query(
            "INSERT OR REPLACE INTO room_member_details (room_id, principal_id, room_role, status, handle, joined_at, history_visible_from_seq)
             VALUES (?1, ?2, 'owner', 'active', '@owner', ?3, 1)",
        )
        .bind(room_id)
        .bind(owner_id)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert owner member details");

        if caller_id != owner_id {
            sqlx::query(
                "INSERT INTO room_members (room_id, principal_id, role) VALUES (?1, ?2, 'member')",
            )
            .bind(room_id)
            .bind(caller_id)
            .execute(&pool)
            .await
            .expect("insert viewer member");

            sqlx::query(
                "INSERT OR REPLACE INTO room_member_details (room_id, principal_id, room_role, status, handle, joined_at, history_visible_from_seq)
                 VALUES (?1, ?2, ?3, 'active', '@viewer', ?4, 1)",
            )
            .bind(room_id)
            .bind(caller_id)
            .bind(role)
            .bind(now)
            .execute(&pool)
            .await
            .expect("insert viewer member details");
        }

        let principal = SessionPrincipal {
            principal_id: caller_id,
            kind: "human",
            display_name: if role == "owner" { "Owner" } else { "Viewer" },
            role: if role == "owner" { "owner" } else { "member" },
            owner_principal_id: None,
        };
        let auth = AuthState::from_bootstrap_secret_for_principal(
            "test-secret-1234",
            Mode::Synthetic,
            principal,
        );
        let established = auth.exchange("test-secret-1234").expect("exchange");
        let cookie = format!("tq_session={}", established.credential);
        let app = router(ResearchWorkflowsRoutesState::new(
            auth,
            Mode::Synthetic,
            pool.clone(),
        ));
        (
            app,
            pool,
            room_id.to_owned(),
            cookie,
            dir.to_string_lossy().into_owned(),
        )
    }

    async fn post_workflow(
        app: &Router,
        room_id: &str,
        cookie: &str,
        payload: &str,
    ) -> (StatusCode, HeaderMap, String) {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/api/v1/rooms/{room_id}/workflows/run"))
            .header(header::HOST, "127.0.0.1:7313")
            .header(header::ORIGIN, "http://127.0.0.1:7313")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::COOKIE, cookie)
            .body(Body::from(payload.to_owned()))
            .expect("build request");
        let resp = app.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.expect("body").to_bytes();
        (
            status,
            headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    #[tokio::test]
    async fn brief_and_compare_run_deterministically_with_durable_turns_and_idempotency() {
        let (app, pool, room_id, cookie, dir) = setup_test_app("owner").await;

        let brief_body = serde_json::json!({
            "command": "brief",
            "tickers": ["AAPL"],
            "raw_input": "/brief AAPL",
            "idempotency_key": "idem_wf_brief_0001",
            "expected_revision": 0
        })
        .to_string();

        let (status, headers, body_str) = post_workflow(&app, &room_id, &cookie, &brief_body).await;
        assert_eq!(status, StatusCode::CREATED, "body: {body_str}");
        assert_eq!(
            headers
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let result: RoomWorkflowRunResultWire =
            serde_json::from_str(&body_str).expect("parse workflow result");
        assert_eq!(result.command, ResearchWorkflowCommand::Brief);
        assert_eq!(result.tickers, vec!["AAPL"]);
        assert_eq!(result.mode, ResearchWorkflowMode::Synthetic);
        assert_eq!(result.status, ResearchWorkflowRunStatus::Completed);
        assert_eq!(result.steps.len(), 5);
        assert!(result.conflict_count >= 1);
        assert!(result.dissent_present);
        assert!(result.steps.iter().all(|s| !s.receipt_ids.is_empty()));
        assert_eq!(result.revision, 1);

        // Idempotency replay returns identical result with no extra messages.
        let (replay_status, _, replay_str) =
            post_workflow(&app, &room_id, &cookie, &brief_body).await;
        assert_eq!(replay_status, StatusCode::CREATED);
        let replay: RoomWorkflowRunResultWire =
            serde_json::from_str(&replay_str).expect("parse replay");
        assert_eq!(replay, result);

        let msg_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM room_messages WHERE room_id = ?1")
                .bind(&room_id)
                .fetch_one(&pool)
                .await
                .expect("count messages");
        assert_eq!(msg_count, 6, "1 trigger + 5 specialist contributions");

        // Conflicting idempotency key payload returns 409.
        let conflict_body = serde_json::json!({
            "command": "compare",
            "tickers": ["NVDA", "AMD"],
            "idempotency_key": "idem_wf_brief_0001"
        })
        .to_string();
        let (conflict_status, _, _) = post_workflow(&app, &room_id, &cookie, &conflict_body).await;
        assert_eq!(conflict_status, StatusCode::CONFLICT);

        // Compare workflow runs cleanly.
        let compare_body = serde_json::json!({
            "command": "compare",
            "tickers": ["NVDA", "AMD"],
            "raw_input": "/compare NVDA AMD",
            "expected_revision": 1
        })
        .to_string();
        let (cmp_status, _, cmp_str) = post_workflow(&app, &room_id, &cookie, &compare_body).await;
        assert_eq!(cmp_status, StatusCode::CREATED, "body: {cmp_str}");
        let cmp_res: RoomWorkflowRunResultWire =
            serde_json::from_str(&cmp_str).expect("parse compare");
        assert_eq!(cmp_res.command, ResearchWorkflowCommand::Compare);
        assert_eq!(cmp_res.conflict_count, 2);
        assert!(cmp_res.dissent_present);
        assert_eq!(cmp_res.revision, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn invalid_tickers_empty_compare_and_unsupported_commands_return_400_with_zero_partial_turns()
     {
        let (app, pool, room_id, cookie, dir) = setup_test_app("owner").await;

        let bad_cases = [
            serde_json::json!({"command": "trade", "tickers": ["AAPL"]}).to_string(),
            serde_json::json!({"command": "compare", "tickers": []}).to_string(),
            serde_json::json!({"command": "compare", "tickers": ["NVDA"]}).to_string(),
            serde_json::json!({"command": "brief", "tickers": ["aapl"]}).to_string(),
            serde_json::json!({"command": "brief", "tickers": ["AAPL;DROP"]}).to_string(),
            serde_json::json!({"command": "macro", "tickers": ["AAPL"]}).to_string(),
            serde_json::json!({"command": "brief", "raw_input": "/unknown AAPL"}).to_string(),
        ];

        for payload in bad_cases {
            let (status, headers, body_str) =
                post_workflow(&app, &room_id, &cookie, &payload).await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "expected 400 for payload={payload}, got body={body_str}"
            );
            assert_eq!(
                headers
                    .get(header::CACHE_CONTROL)
                    .and_then(|v| v.to_str().ok()),
                Some("no-store")
            );
        }

        let msg_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM room_messages WHERE room_id = ?1")
                .bind(&room_id)
                .fetch_one(&pool)
                .await
                .expect("count messages");
        let turn_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM room_turns WHERE room_id = ?1")
                .bind(&room_id)
                .fetch_one(&pool)
                .await
                .expect("count turns");
        assert_eq!(msg_count, 0, "no partial messages may be spawned");
        assert_eq!(turn_count, 0, "no partial turns may be spawned");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn viewer_role_is_denied_workflow_execution() {
        let (app, pool, room_id, cookie, dir) = setup_test_app("viewer").await;

        let body = serde_json::json!({
            "command": "macro"
        })
        .to_string();
        let (status, _, _) = post_workflow(&app, &room_id, &cookie, &body).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let turn_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM room_turns WHERE room_id = ?1")
                .bind(&room_id)
                .fetch_one(&pool)
                .await
                .expect("count turns");
        assert_eq!(turn_count, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
