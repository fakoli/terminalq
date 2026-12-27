//! Authenticated `/api/v1/rooms/{room_id}/turns*`,
//! `/api/v1/rooms/{room_id}/runs/{run_id}/cancel`,
//! `/api/v1/rooms/{room_id}/handoffs`,
//! `/api/v1/rooms/{room_id}/mandate/versions`, and
//! `/api/v1/rooms/{room_id}/briefings/{artifact_id}/rebrief` HTTP endpoints
//! (`terminalq-02-rooms:T211`, R011, R012, R013, R017, D007, D012).
//!
//! Enforces `cookieAuth`, loopback `Host`/`Origin`, `Cache-Control: no-store`,
//! strict duplicate-key JSON rejection (HTTP `400`, never `422`), closed RFC 9457
//! `409 RoomConflictProblem` codes (`conflicting_idempotency_key`,
//! `stale_revision`, `cycle_rejected`, `budget_exceeded`, `room_read_only`,
//! `room_expired`), runtime cancellation hook propagation, history-bounded turn
//! reads, durable event persistence for SSE replay, and non-destructive
//! versioned mandate re-briefing.

#![forbid(unsafe_code)]

use crate::auth::AuthState;
use crate::errors::{ForbiddenCode, NotFoundCode, ProblemDetails, ProblemFieldError};
use crate::policy_guard::{
    AllowedOrigin, apply_no_store_headers, extract_client_supplied_principals,
    validate_request_host_and_origin,
};
use crate::rooms_lifecycle::room_conflict_response;
use crate::routes;
use crate::runtime_routes::RuntimeCancellationHook;
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::sync::Arc;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::room::RoomId;
use terminalq_finance::RebriefComparisonSummary;
use terminalq_runtime::handoffs::{
    CancelBranchCommand, CancelTurnCommand, ExplicitHandoffRequest, HandoffCoordinator,
    HandoffError, MAX_HANDOFF_TASK_CHARS, MAX_REASON_CHARS, RoomHandoffPolicy, RoomHandoffResult,
};
use terminalq_runtime::rebrief::{
    MandateRebriefEngine, MandateVersionList, MandateVersionSummary, RebriefError,
    RequestRebriefCommand, RoomRebriefResult,
};
use terminalq_runtime::scheduler::SchedulerClock;
use terminalq_store::approvals::ApprovalStore;
use terminalq_store::bot_runs::{BotRunStore, BotRunStoreError};
use terminalq_store::dispatch::EventDispatchHandle;
use terminalq_store::messages::{BotRunRecord, HandoffSummaryRecord, RoomTurnRecord};
use terminalq_store::room_lifecycle::{
    RoomConflictCode, RoomDetailRecord, RoomLifecycleError, RoomLifecycleStore,
    is_contract_identifier,
};
use terminalq_store::tool_calls::ToolCallStore;
use terminalq_store::turns::{
    ListTurnsQuery, MAX_TURN_LIST_LIMIT, RoomTurnStatus, TurnStore, TurnStoreError,
};
use terminalq_store::tx::AtomicMutationStore;
use tokio::sync::Notify;

const ROOM_TURNS_PATH: &str = "/api/v1/rooms/{room_id}/turns";
const ROOM_TURN_ITEM_PATH: &str = "/api/v1/rooms/{room_id}/turns/{turn_id}";
const ROOM_TURN_CANCEL_PATH: &str = "/api/v1/rooms/{room_id}/turns/{turn_id}/cancel";
const ROOM_RUN_CANCEL_PATH: &str = "/api/v1/rooms/{room_id}/runs/{run_id}/cancel";
const ROOM_HANDOFFS_PATH: &str = "/api/v1/rooms/{room_id}/handoffs";
const ROOM_MANDATE_VERSIONS_PATH: &str = "/api/v1/rooms/{room_id}/mandate/versions";
const ROOM_BRIEFING_REBRIEF_PATH: &str = "/api/v1/rooms/{room_id}/briefings/{artifact_id}/rebrief";

const FALLBACK_TURNS_INSTANCE: &str = "/api/v1/rooms/_/turns";
const FALLBACK_RUNS_INSTANCE: &str = "/api/v1/rooms/_/runs";
const FALLBACK_HANDOFFS_INSTANCE: &str = "/api/v1/rooms/_/handoffs";
const FALLBACK_MANDATE_VERSIONS_INSTANCE: &str = "/api/v1/rooms/_/mandate/versions";
const FALLBACK_REBRIEF_INSTANCE: &str = "/api/v1/rooms/_/briefings";

const MAX_INSTANCE_BYTES: usize = 240;
const MAX_JSON_BODY_BYTES: usize = 64 * 1024;

const INVALID_EXPECTED_REVISION_MARKER: &str = "expected_revision must be a non-negative integer";

struct ClosureSchedulerClock {
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl fmt::Debug for ClosureSchedulerClock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ClosureSchedulerClock")
    }
}

impl SchedulerClock for ClosureSchedulerClock {
    fn now_utc(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    fn now_rfc3339(&self) -> String {
        (self.clock)().to_rfc3339_opts(SecondsFormat::Secs, true)
    }
}

/// Shared state for room turn, handoff, cancellation and mandate re-brief HTTP handlers.
#[derive(Clone)]
pub struct RoomsTurnsState {
    auth_states: Vec<AuthState>,
    pool: SqlitePool,
    lifecycle_store: RoomLifecycleStore,
    turn_store: TurnStore,
    handoffs: Arc<HandoffCoordinator>,
    rebrief: Arc<MandateRebriefEngine>,
    custom_handoffs: bool,
    custom_rebrief: bool,
    runtime_cancellation_hook: Option<RuntimeCancellationHook>,
    dispatcher: Option<EventDispatchHandle>,
    scheduler_wakeup: Option<Arc<Notify>>,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl RoomsTurnsState {
    pub fn new(auth: AuthState, pool: SqlitePool) -> Self {
        let lifecycle_store = RoomLifecycleStore::new(pool.clone());
        let turn_store = TurnStore::new(pool.clone());
        let handoffs = Arc::new(
            HandoffCoordinator::new()
                .with_turn_store(turn_store.clone())
                .with_bot_run_store(BotRunStore::new(pool.clone()))
                .with_approval_store(ApprovalStore::new(pool.clone()))
                .with_tool_call_store(ToolCallStore::new(pool.clone())),
        );
        let rebrief = Arc::new(
            MandateRebriefEngine::new(AtomicMutationStore::new(pool.clone()))
                .with_lifecycle_store(lifecycle_store.clone())
                .with_turn_store(turn_store.clone()),
        );
        Self {
            auth_states: vec![auth],
            pool,
            lifecycle_store,
            turn_store,
            handoffs,
            rebrief,
            custom_handoffs: false,
            custom_rebrief: false,
            runtime_cancellation_hook: None,
            dispatcher: None,
            scheduler_wakeup: None,
            clock: Arc::new(|| DateTime::<Utc>::from(std::time::SystemTime::now())),
        }
    }

    /// Attaches a scheduler wakeup handle notified after handoffs or cancellations.
    pub fn with_scheduler_wakeup(mut self, wakeup: Arc<Notify>) -> Self {
        self.scheduler_wakeup = Some(wakeup);
        self
    }

    fn wake_scheduler(&self) {
        if let Some(wakeup) = self.scheduler_wakeup.as_ref() {
            wakeup.notify_one();
        }
    }

    /// Registers an additional cookie-auth principal state for multi-principal tests.
    pub fn with_additional_auth(mut self, auth: AuthState) -> Self {
        self.auth_states.push(auth);
        self
    }

    /// Overrides the wall clock for deterministic expiry, budget and timestamp tests.
    ///
    /// Rebuilds the default `HandoffCoordinator` and `MandateRebriefEngine` with
    /// the injected clock unless custom instances were explicitly attached via
    /// [`Self::with_handoffs`] or [`Self::with_rebrief`]. Call `with_clock`
    /// before attaching custom coordinators if they should share the default
    /// coordinator wiring.
    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        let shared: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> = Arc::new(clock);
        let scheduler_clock: Arc<dyn SchedulerClock> = Arc::new(ClosureSchedulerClock {
            clock: Arc::clone(&shared),
        });
        if !self.custom_handoffs {
            self.handoffs = Arc::new(
                HandoffCoordinator::new()
                    .with_clock(Arc::clone(&scheduler_clock))
                    .with_turn_store(self.turn_store.clone())
                    .with_bot_run_store(BotRunStore::new(self.pool.clone()))
                    .with_approval_store(ApprovalStore::new(self.pool.clone()))
                    .with_tool_call_store(ToolCallStore::new(self.pool.clone())),
            );
        }
        if !self.custom_rebrief {
            self.rebrief = Arc::new(
                MandateRebriefEngine::new(AtomicMutationStore::new(self.pool.clone()))
                    .with_lifecycle_store(self.lifecycle_store.clone())
                    .with_turn_store(self.turn_store.clone())
                    .with_clock(scheduler_clock),
            );
        }
        self.clock = shared;
        self
    }

    /// Wires the server's [`RuntimeCancellationHook`] into branch and turn
    /// cancellation handlers so in-flight harness handles and isolated tool
    /// workers stop immediately.
    pub fn with_runtime_cancellation_hook(mut self, hook: RuntimeCancellationHook) -> Self {
        self.runtime_cancellation_hook = Some(hook);
        self
    }

    /// Wires the durable event dispatcher wake handle so committed room events
    /// reach active SSE subscribers immediately.
    pub fn with_dispatcher(mut self, dispatcher: EventDispatchHandle) -> Self {
        self.dispatcher = Some(dispatcher);
        self
    }

    /// Replaces the [`HandoffCoordinator`] instance (useful for tests sharing a
    /// pre-populated runtime coordinator).
    pub fn with_handoffs(mut self, handoffs: Arc<HandoffCoordinator>) -> Self {
        self.handoffs = handoffs;
        self.custom_handoffs = true;
        self
    }

    /// Replaces the [`MandateRebriefEngine`] instance (useful for tests sharing
    /// a seeded mandate coordinator).
    pub fn with_rebrief(mut self, rebrief: Arc<MandateRebriefEngine>) -> Self {
        self.rebrief = rebrief;
        self.custom_rebrief = true;
        self
    }

    pub fn turn_store(&self) -> &TurnStore {
        &self.turn_store
    }

    pub fn handoffs(&self) -> &Arc<HandoffCoordinator> {
        &self.handoffs
    }

    pub fn rebrief(&self) -> &Arc<MandateRebriefEngine> {
        &self.rebrief
    }

    pub fn now_utc_string(&self) -> String {
        (self.clock)().to_rfc3339_opts(SecondsFormat::Secs, true)
    }

    fn wake_dispatcher(&self) {
        if let Some(dispatcher) = self.dispatcher.as_ref() {
            dispatcher.wake();
        }
    }
}

/// Builds the authenticated, loopback-guarded room turns, handoffs, cancel and
/// mandate re-brief router.
pub fn router(auth: AuthState, pool: SqlitePool) -> Router {
    router_with_state(RoomsTurnsState::new(auth, pool))
}

/// Builds the room turns router from an explicit state handle.
pub fn router_with_state(state: RoomsTurnsState) -> Router {
    router_without_run_cancel(state.clone()).merge(run_cancel_router(state))
}

/// Builds all room turn, handoff, turn-cancel and mandate re-brief routes
/// except `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel`.
pub fn router_without_run_cancel(state: RoomsTurnsState) -> Router {
    Router::new()
        .route(ROOM_TURNS_PATH, get(list_turns))
        .route(ROOM_TURN_ITEM_PATH, get(get_turn))
        .route(ROOM_TURN_CANCEL_PATH, post(cancel_turn))
        .route(ROOM_HANDOFFS_PATH, post(create_handoff))
        .route(ROOM_MANDATE_VERSIONS_PATH, get(list_mandate_versions))
        .route(ROOM_BRIEFING_REBRIEF_PATH, post(rebrief_briefing))
        .layer(middleware::from_fn(enforce_turns_request_safety))
        .with_state(state)
}

/// Builds the `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel` sub-router.
pub fn run_cancel_router(state: RoomsTurnsState) -> Router {
    Router::new()
        .route(ROOM_RUN_CANCEL_PATH, post(cancel_run_branch))
        .layer(middleware::from_fn(enforce_turns_request_safety))
        .with_state(state)
}

// ============================================================================
// Wire request & response schemas (closed: `deny_unknown_fields`)
// ============================================================================

/// Wire request matching `components.schemas.RoomCancelRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomCancelRequest {
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_u64")]
    pub expected_revision: Option<u64>,
    pub idempotency_key: String,
}

/// Wire request matching `components.schemas.RoomHandoffCreateRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomHandoffCreateRequest {
    pub turn_id: String,
    pub parent_run_id: String,
    pub target_principal_id: String,
    pub task: String,
    pub originating_message_id: String,
    pub idempotency_key: String,
}

/// Wire request matching `components.schemas.RoomRebriefRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomRebriefRequest {
    #[serde(default)]
    pub mandate_artifact_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_u64")]
    pub expected_revision: Option<u64>,
    pub idempotency_key: String,
}

/// Exact OpenAPI wire response matching `components.schemas.BotRunCancelResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BotRunCancelResponse {
    pub turn: RoomTurnRecord,
    pub cancelled_run_ids: Vec<String>,
    pub unaffected_run_ids: Vec<String>,
    pub invalidated_generation: u64,
    pub room_revision: u64,
}

/// Exact OpenAPI wire response matching `components.schemas.RoomHandoffResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoomHandoffResponse {
    pub handoff: HandoffSummaryRecord,
    pub child_run: BotRunRecord,
    pub turn: RoomTurnRecord,
    pub room_revision: u64,
}

/// Exact OpenAPI wire response matching `components.schemas.RoomRebriefResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoomRebriefResponse {
    pub turn: RoomTurnRecord,
    pub source_briefing_artifact_id: String,
    pub mandate_artifact_id: String,
    pub changed_inputs: Vec<String>,
    pub room_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<RebriefComparisonSummary>,
}

// ============================================================================
// Middleware & handlers
// ============================================================================

async fn enforce_turns_request_safety(request: Request, next: Next) -> Response {
    let instance = safe_turns_request_instance(request.uri().path());
    let allowed_origin = request.extensions().get::<AllowedOrigin>();
    if let Err(code) =
        validate_request_host_and_origin(request.headers(), request.method(), allowed_origin)
    {
        let mut response = ProblemDetails::forbidden(code, &instance).into_response();
        apply_no_store_headers(&mut response);
        return response;
    }
    let mut response = next.run(request).await;
    apply_no_store_headers(&mut response);
    response
}

async fn list_turns(
    State(state): State<RoomsTurnsState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_TURNS_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, "turns", FALLBACK_TURNS_INSTANCE) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let (status_filter, limit) = match parse_list_turns_query(uri.query(), &instance) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let now = state.now_utc_string();
    match state
        .turn_store
        .list_turns(ListTurnsQuery {
            actor_principal_id: actor.clone(),
            room_id: room_id.clone(),
            status: status_filter,
            limit,
            now: now.clone(),
        })
        .await
    {
        Ok(mut record) => {
            let rebrief_turns = state.rebrief.list_rebrief_turns(&room_id);
            if !rebrief_turns.is_empty() {
                let visible_from = match load_caller_history_visible_from_seq(
                    &state.pool,
                    &room_id,
                    &actor,
                    &instance,
                )
                .await
                {
                    Ok(seq) => seq,
                    Err(response) => return response,
                };
                let max_items = usize::try_from(limit.unwrap_or(50)).unwrap_or(50);
                let existing_ids: HashSet<String> =
                    record.turns.iter().map(|t| t.turn_id.clone()).collect();
                for rebrief_turn in rebrief_turns {
                    if record.turns.len() >= max_items {
                        break;
                    }
                    if existing_ids.contains(&rebrief_turn.turn_id) {
                        continue;
                    }
                    if rebrief_turn.input_cutoff_seq < visible_from {
                        continue;
                    }
                    if let Some(filter) = status_filter {
                        if rebrief_turn.status != filter.as_str() {
                            continue;
                        }
                    }
                    record.turns.push(rebrief_turn);
                }
            }
            json_no_store(StatusCode::OK, record)
        }
        Err(error) => turn_store_error_response(&instance, error),
    }
}

async fn get_turn(
    State(state): State<RoomsTurnsState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_TURNS_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, turn_id, instance) =
        match parse_room_item_path(path, "turns", "turn_id", FALLBACK_TURNS_INSTANCE) {
            Ok(parsed) => parsed,
            Err(response) => return response,
        };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    let now = state.now_utc_string();
    match state
        .turn_store
        .get_turn(&actor, &room_id, &turn_id, &now)
        .await
    {
        Ok(turn) => json_no_store(StatusCode::OK, turn),
        Err(TurnStoreError::NotFound) => {
            // Check in-memory re-brief turns only after verifying room read access and history boundary.
            if let Err(err) = state
                .lifecycle_store
                .get_room_detail(&actor, &room_id, &now)
                .await
            {
                return lifecycle_error_response(&instance, err, false);
            }
            let visible_from = match load_caller_history_visible_from_seq(
                &state.pool,
                &room_id,
                &actor,
                &instance,
            )
            .await
            {
                Ok(seq) => seq,
                Err(response) => return response,
            };
            if let Some(turn) = state
                .rebrief
                .list_rebrief_turns(&room_id)
                .into_iter()
                .find(|t| t.turn_id == turn_id && t.input_cutoff_seq >= visible_from)
            {
                return json_no_store(StatusCode::OK, turn);
            }
            ProblemDetails::not_found(NotFoundCode::NotFound, &instance).into_response()
        }
        Err(error) => turn_store_error_response(&instance, error),
    }
}

async fn cancel_turn(
    State(state): State<RoomsTurnsState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_TURNS_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, turn_id, instance) =
        match parse_room_action_path(path, "turns", "cancel", "turn_id", FALLBACK_TURNS_INSTANCE) {
            Ok(parsed) => parsed,
            Err(response) => return response,
        };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            &instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let request: RoomCancelRequest = match parse_strict_json_body(&instance, body) {
        Ok(req) => req,
        Err(response) => return response,
    };
    let idempotency_key = match parse_idempotency_key(&request.idempotency_key, &instance) {
        Ok(key) => key,
        Err(response) => return response,
    };
    if let Err(response) = validate_optional_reason(request.reason.as_deref(), &instance) {
        return response;
    }

    let now = state.now_utc_string();
    let detail = match authorize_active_room_write(&state, &actor, &room_id, &now, &instance).await
    {
        Ok(detail) => detail,
        Err(response) => return response,
    };

    if let Err(response) =
        sync_turn_into_handoffs(&state, &detail, &actor, &room_id, &turn_id, &instance).await
    {
        return response;
    }

    match state
        .handoffs
        .cancel_turn(CancelTurnCommand {
            room_id: room_id.clone(),
            turn_id: turn_id.clone(),
            actor_principal_id: actor.clone(),
            reason: request.reason.clone(),
            expected_revision: request.expected_revision,
            idempotency_key,
        })
        .await
    {
        Ok(result) => {
            propagate_runtime_cancellation_hook(
                state.runtime_cancellation_hook.as_ref(),
                &room_id,
                &actor,
                &result.cancelled_run_ids,
                &result.cancelled_tool_call_ids,
                request.reason.as_deref(),
                &now,
            )
            .await;
            state.wake_scheduler();
            state.wake_dispatcher();
            json_no_store(StatusCode::OK, result.turn)
        }
        Err(error) => handoff_error_response(&instance, error),
    }
}

async fn cancel_run_branch(
    State(state): State<RoomsTurnsState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_RUNS_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, run_id, instance) =
        match parse_room_action_path(path, "runs", "cancel", "run_id", FALLBACK_RUNS_INSTANCE) {
            Ok(parsed) => parsed,
            Err(response) => return response,
        };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            &instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let request: RoomCancelRequest = match parse_strict_json_body(&instance, body) {
        Ok(req) => req,
        Err(response) => return response,
    };
    let idempotency_key = match parse_idempotency_key(&request.idempotency_key, &instance) {
        Ok(key) => key,
        Err(response) => return response,
    };
    if let Err(response) = validate_optional_reason(request.reason.as_deref(), &instance) {
        return response;
    }

    let now = state.now_utc_string();
    let detail = match authorize_active_room_write(&state, &actor, &room_id, &now, &instance).await
    {
        Ok(detail) => detail,
        Err(response) => return response,
    };

    if let Some(turn_id) = lookup_turn_id_for_run(&state.pool, &room_id, &run_id).await {
        if let Err(response) =
            sync_turn_into_handoffs(&state, &detail, &actor, &room_id, &turn_id, &instance).await
        {
            return response;
        }
    } else if let Ok(policy) = RoomHandoffPolicy::from_room_detail(&detail) {
        state.handoffs.register_room_policy(policy);
    }

    match state
        .handoffs
        .cancel_run_branch(CancelBranchCommand {
            room_id: room_id.clone(),
            run_id: run_id.clone(),
            actor_principal_id: actor.clone(),
            reason: request.reason.clone(),
            expected_revision: request.expected_revision,
            idempotency_key,
        })
        .await
    {
        Ok(result) => {
            propagate_runtime_cancellation_hook(
                state.runtime_cancellation_hook.as_ref(),
                &room_id,
                &actor,
                &result.cancelled_run_ids,
                &result.cancelled_tool_call_ids,
                request.reason.as_deref(),
                &now,
            )
            .await;
            state.wake_scheduler();
            state.wake_dispatcher();
            let room_revision = load_room_revision(&state.pool, &room_id)
                .await
                .unwrap_or(result.room_revision);
            json_no_store(
                StatusCode::OK,
                BotRunCancelResponse {
                    turn: result.turn,
                    cancelled_run_ids: result.cancelled_run_ids,
                    unaffected_run_ids: result.unaffected_run_ids,
                    invalidated_generation: result.invalidated_generation,
                    room_revision,
                },
            )
        }
        Err(error) => handoff_error_response(&instance, error),
    }
}

async fn create_handoff(
    State(state): State<RoomsTurnsState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_HANDOFFS_INSTANCE)
    {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, "handoffs", FALLBACK_HANDOFFS_INSTANCE) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            &instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let request: RoomHandoffCreateRequest = match parse_strict_json_body(&instance, body) {
        Ok(req) => req,
        Err(response) => return response,
    };
    if let Err(response) = validate_handoff_request(&request, &instance) {
        return response;
    }
    let idempotency_key = match parse_idempotency_key(&request.idempotency_key, &instance) {
        Ok(key) => key,
        Err(response) => return response,
    };
    let target_principal_id = match PrincipalId::parse(request.target_principal_id.clone()) {
        Ok(pid) => pid,
        Err(_) => {
            return routes::validation(
                &instance,
                "target_principal_id",
                "invalid_identifier",
                "Target principal identifier is invalid.",
            );
        }
    };

    let now = state.now_utc_string();
    let detail = match authorize_active_room_write(&state, &actor, &room_id, &now, &instance).await
    {
        Ok(detail) => detail,
        Err(response) => return response,
    };
    if let Err(response) = sync_turn_into_handoffs(
        &state,
        &detail,
        &actor,
        &room_id,
        &request.turn_id,
        &instance,
    )
    .await
    {
        return response;
    }

    let requester_principal_id = match resolve_handoff_requester(
        &state,
        &detail,
        &actor,
        &room_id,
        &request.turn_id,
        &request.parent_run_id,
        &instance,
    ) {
        Ok(requester) => requester,
        Err(response) => return response,
    };

    match state.handoffs.request_handoff(ExplicitHandoffRequest {
        room_id: room_id.clone(),
        turn_id: request.turn_id.clone(),
        requester_principal_id,
        parent_run_id: request.parent_run_id.clone(),
        target_principal_id,
        task: request.task.clone(),
        originating_message_id: request.originating_message_id.clone(),
        requested_permissions: BTreeSet::new(),
        estimated_tool_calls: 0,
        estimated_tokens: 0,
        idempotency_key,
    }) {
        Ok(result) => {
            // Ensure durable SQL persistence and event emission on both fresh
            // commits and idempotent retries after a prior transient SQL failure
            // (avoiding lost durable writes on retry while staying idempotent).
            let (committed_revision, did_persist) = match ensure_accepted_handoff_persisted(
                &state.pool,
                &room_id,
                &actor,
                &result,
                &now,
            )
            .await
            {
                Ok(outcome) => outcome,
                Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
            };
            if did_persist {
                state.wake_scheduler();
                state.wake_dispatcher();
            }
            json_no_store(
                StatusCode::CREATED,
                RoomHandoffResponse {
                    handoff: result.handoff,
                    child_run: result.child_run,
                    turn: result.turn,
                    room_revision: committed_revision,
                },
            )
        }
        Err(error) => {
            if let Some(rejected) = error.visible_rejected_handoff() {
                match persist_rejected_handoff(&state.pool, &room_id, &actor, rejected, &now).await
                {
                    Ok(true) => state.wake_dispatcher(),
                    Ok(false) => {}
                    Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
                }
            }
            handoff_error_response(&instance, error)
        }
    }
}

async fn list_mandate_versions(
    State(state): State<RoomsTurnsState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(
        &state.auth_states,
        &headers,
        FALLBACK_MANDATE_VERSIONS_INSTANCE,
    ) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) =
        match parse_room_path(path, "mandate/versions", FALLBACK_MANDATE_VERSIONS_INSTANCE) {
            Ok(parsed) => parsed,
            Err(response) => return response,
        };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    let now = state.now_utc_string();
    if let Err(err) = state
        .lifecycle_store
        .get_room_detail(&actor, &room_id, &now)
        .await
    {
        return lifecycle_error_response(&instance, err, false);
    }

    match state.rebrief.list_mandate_versions(&room_id, &actor).await {
        Ok(mut list) => {
            if list.versions.is_empty() {
                if let Ok(sql_versions) = load_sql_mandate_versions(&state.pool, &room_id).await {
                    if !sql_versions.is_empty() {
                        let current_artifact_id = sql_versions
                            .iter()
                            .find(|v| v.status == "current")
                            .map(|v| v.artifact_id.clone());
                        list = MandateVersionList {
                            room_id: room_id.as_str().to_owned(),
                            current_artifact_id,
                            versions: sql_versions,
                        };
                    }
                }
            }
            json_no_store(StatusCode::OK, list)
        }
        Err(error) => rebrief_error_response(&instance, error),
    }
}

async fn rebrief_briefing(
    State(state): State<RoomsTurnsState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_REBRIEF_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, artifact_id, instance) = match parse_room_action_path(
        path,
        "briefings",
        "rebrief",
        "artifact_id",
        FALLBACK_REBRIEF_INSTANCE,
    ) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            &instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let request: RoomRebriefRequest = match parse_strict_json_body(&instance, body) {
        Ok(req) => req,
        Err(response) => return response,
    };
    let idempotency_key = match parse_idempotency_key(&request.idempotency_key, &instance) {
        Ok(key) => key,
        Err(response) => return response,
    };
    if let Some(mandate_id) = request.mandate_artifact_id.as_deref() {
        if !is_contract_identifier(mandate_id) {
            return routes::validation(
                &instance,
                "mandate_artifact_id",
                "invalid_identifier",
                "Mandate artifact identifier format is invalid.",
            );
        }
    }

    let now = state.now_utc_string();
    if let Err(response) =
        authorize_active_room_write(&state, &actor, &room_id, &now, &instance).await
    {
        return response;
    }

    match state
        .rebrief
        .request_rebrief(RequestRebriefCommand {
            room_id: room_id.clone(),
            actor_principal_id: actor.clone(),
            source_briefing_artifact_id: artifact_id,
            mandate_artifact_id: request.mandate_artifact_id,
            expected_revision: request.expected_revision,
            idempotency_key,
            planned_bot_principal_ids: Vec::new(),
        })
        .await
    {
        Ok(result) => {
            // Ensure the durable `turn.updated` event is persisted atomically
            // on both fresh commits and idempotent retries after a prior SQL
            // failure; never swallow persistence errors or emit duplicates.
            let (room_revision, did_persist) = match ensure_rebrief_turn_event_persisted(
                &state.pool,
                &room_id,
                &actor,
                &result,
                &now,
            )
            .await
            {
                Ok(outcome) => outcome,
                Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
            };
            if did_persist {
                state.wake_scheduler();
                state.wake_dispatcher();
            }
            json_no_store(
                StatusCode::CREATED,
                RoomRebriefResponse {
                    turn: result.turn,
                    source_briefing_artifact_id: result.source_briefing_artifact_id,
                    mandate_artifact_id: result.mandate_artifact_id,
                    changed_inputs: result.changed_inputs,
                    room_revision,
                    comparison: result.comparison,
                },
            )
        }
        Err(error) => rebrief_error_response(&instance, error),
    }
}

// ============================================================================
// Authorization, coordinator sync, cancellation hook & durable event helpers
// ============================================================================

#[allow(clippy::result_large_err)]
fn authenticate_caller(
    auth_states: &[AuthState],
    headers: &HeaderMap,
    instance: &str,
) -> Result<PrincipalId, Response> {
    let Some(credential) = routes::session_cookie(headers) else {
        return Err(routes::unauthorized(instance));
    };
    let Some(session) = auth_states
        .iter()
        .find_map(|auth| auth.authenticate(credential))
    else {
        return Err(routes::unauthorized(instance));
    };
    let supplied = extract_client_supplied_principals(headers);
    if supplied
        .iter()
        .any(|id| *id != session.principal.principal_id)
    {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }
    PrincipalId::parse(session.principal.principal_id)
        .map_err(|_| routes::internal_problem(instance))
}

async fn authorize_active_room_write(
    state: &RoomsTurnsState,
    actor: &PrincipalId,
    room_id: &RoomId,
    now: &str,
    instance: &str,
) -> Result<RoomDetailRecord, Response> {
    let detail = state
        .lifecycle_store
        .get_room_detail(actor, room_id, now)
        .await
        .map_err(|err| lifecycle_error_response(instance, err, true))?;
    match detail.policy.room_status.as_str() {
        "archived" => Err(room_conflict_response(
            RoomConflictCode::RoomReadOnly,
            instance,
        )),
        "expired" => Err(room_conflict_response(
            RoomConflictCode::RoomExpired,
            instance,
        )),
        _ => Ok(detail),
    }
}

async fn sync_turn_into_handoffs(
    state: &RoomsTurnsState,
    detail: &RoomDetailRecord,
    actor: &PrincipalId,
    room_id: &RoomId,
    turn_id: &str,
    instance: &str,
) -> Result<(), Response> {
    if let Ok(policy) = RoomHandoffPolicy::from_room_detail(detail) {
        state.handoffs.register_room_policy(policy);
    }
    let now = state.now_utc_string();
    let in_memory = state.handoffs.get_turn(room_id, turn_id).ok();
    match state
        .turn_store
        .get_scheduler_turn(room_id, turn_id, &now)
        .await
    {
        Ok(snap) => {
            let needs_import = match in_memory {
                None => true,
                Some(existing) => {
                    snap.turn.revision > existing.revision
                        || snap.turn.runs.len() != existing.runs.len()
                        || snap
                            .turn
                            .runs
                            .iter()
                            .zip(existing.runs.iter())
                            .any(|(a, b)| a.status != b.status || a.revision != b.revision)
                }
            };
            if needs_import {
                state
                    .handoffs
                    .import_turn_from_store(
                        &state.lifecycle_store,
                        &state.turn_store,
                        actor,
                        room_id,
                        turn_id,
                    )
                    .await
                    .map_err(|err| handoff_error_response(instance, err))?;
            }
            Ok(())
        }
        Err(TurnStoreError::NotFound) if in_memory.is_some() => Ok(()),
        Err(TurnStoreError::NotFound) => {
            Err(ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response())
        }
        Err(err) => Err(turn_store_error_response(instance, err)),
    }
}

#[allow(clippy::result_large_err)]
fn resolve_handoff_requester(
    state: &RoomsTurnsState,
    detail: &RoomDetailRecord,
    actor: &PrincipalId,
    room_id: &RoomId,
    turn_id: &str,
    parent_run_id: &str,
    instance: &str,
) -> Result<PrincipalId, Response> {
    let member = detail
        .members
        .iter()
        .find(|m| m.principal_id == actor.as_str() && m.status == "active");
    let Some(member) = member else {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    };
    if member.kind == "bot" {
        return Ok(actor.clone());
    }
    // Human caller: only room owner or turn initiator may invoke explicit handoff
    // on behalf of a running parent bot; viewers and non-initiator members fail closed.
    let turn = state
        .handoffs
        .get_turn(room_id, turn_id)
        .map_err(|_| ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response())?;
    let is_owner = detail.room.owner_principal_id == actor.as_str();
    let is_initiator = turn.initiator_principal_id == actor.as_str();
    if member.room_role == "viewer" || (!is_owner && !is_initiator) {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }
    let parent_run = turn
        .runs
        .iter()
        .find(|r| r.run_id == parent_run_id)
        .ok_or_else(|| {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        })?;
    PrincipalId::parse(parent_run.bot_principal_id.clone())
        .map_err(|_| routes::internal_problem(instance))
}

async fn propagate_runtime_cancellation_hook(
    hook: Option<&RuntimeCancellationHook>,
    room_id: &RoomId,
    actor: &PrincipalId,
    cancelled_run_ids: &[String],
    cancelled_tool_call_ids: &[String],
    reason: Option<&str>,
    now: &str,
) {
    let Some(hook) = hook else {
        return;
    };
    let cancel_reason = reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("cancelled_by_request");
    for run_id_str in cancelled_run_ids {
        if let Ok(parsed_run_id) = BotRunId::parse(run_id_str) {
            match hook
                .cancel_run_branch(
                    room_id.clone(),
                    parsed_run_id,
                    Some(actor.clone()),
                    Some(cancel_reason.to_owned()),
                    now.to_owned(),
                )
                .await
            {
                Ok(_) | Err(BotRunStoreError::NotFound(_)) => {}
                Err(_) => {}
            }
        }
    }
    if !cancelled_run_ids.is_empty() || !cancelled_tool_call_ids.is_empty() {
        let run_set: HashSet<String> = cancelled_run_ids.iter().cloned().collect();
        let tc_set: HashSet<String> = cancelled_tool_call_ids.iter().cloned().collect();
        let _ = hook.registry().signal_ids(&run_set, &tc_set, cancel_reason);
    }
}

async fn lookup_turn_id_for_run(
    pool: &SqlitePool,
    room_id: &RoomId,
    run_id: &str,
) -> Option<String> {
    sqlx::query_scalar("SELECT turn_id FROM room_bot_runs WHERE room_id = ? AND run_id = ?")
        .bind(room_id.as_str())
        .bind(run_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
}

async fn load_caller_history_visible_from_seq(
    pool: &SqlitePool,
    room_id: &RoomId,
    actor: &PrincipalId,
    instance: &str,
) -> Result<u64, Response> {
    let detail: Option<(String, i64)> = sqlx::query_as(
        "SELECT status, history_visible_from_seq FROM room_member_details \
         WHERE room_id = ? AND principal_id = ?",
    )
    .bind(room_id.as_str())
    .bind(actor.as_str())
    .fetch_optional(pool)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    if let Some((status, visible_from)) = detail {
        if status != "active" {
            return Err(
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response(),
            );
        }
        return u64::try_from(visible_from)
            .map_err(|_| ProblemDetails::unavailable(instance).into_response());
    }

    // Legacy seeded rooms (e.g. `room_night_wire`) may carry membership solely in
    // `room_members` with an implicit boundary of 0; fail closed if absent.
    let is_member: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM room_members WHERE room_id = ? AND principal_id = ?)",
    )
    .bind(room_id.as_str())
    .bind(actor.as_str())
    .fetch_one(pool)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    if is_member {
        Ok(0)
    } else {
        Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response())
    }
}

async fn load_room_revision(pool: &SqlitePool, room_id: &RoomId) -> Option<u64> {
    sqlx::query_scalar::<_, i64>("SELECT revision FROM room_mutation_heads WHERE room_id = ?")
        .bind(room_id.as_str())
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .and_then(|v| u64::try_from(v).ok())
}

async fn ensure_accepted_handoff_persisted(
    pool: &SqlitePool,
    room_id: &RoomId,
    actor: &PrincipalId,
    result: &RoomHandoffResult,
    now: &str,
) -> Result<(u64, bool), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let already_persisted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM room_handoffs WHERE room_id = ? AND handoff_id = ?)",
    )
    .bind(room_id.as_str())
    .bind(&result.handoff.handoff_id)
    .fetch_one(&mut *tx)
    .await?;
    if already_persisted {
        let rev: Option<i64> =
            sqlx::query_scalar("SELECT revision FROM room_mutation_heads WHERE room_id = ?")
                .bind(room_id.as_str())
                .fetch_optional(&mut *tx)
                .await?;
        tx.commit().await?;
        return Ok((
            rev.and_then(|v| u64::try_from(v).ok())
                .unwrap_or(result.room_revision),
            false,
        ));
    }

    let planned_json = serde_json::to_string(&result.turn.planned_bot_principal_ids)
        .unwrap_or_else(|_| "[]".to_owned());

    let turn_updated = sqlx::query(
        "UPDATE room_turns SET \
             revision = ?, \
             planned_bot_principal_ids_json = ?, \
             bot_replies_used = ?, \
             max_hop_depth_used = ?, \
             runs_used = ?, \
             updated_at = ? \
         WHERE room_id = ? AND turn_id = ?",
    )
    .bind(i64::try_from(result.turn.revision).unwrap_or(1))
    .bind(&planned_json)
    .bind(i64::from(result.turn.budget_usage.bot_replies_used))
    .bind(i64::from(result.turn.budget_usage.max_hop_depth_used))
    .bind(i64::from(result.turn.budget_usage.runs_used))
    .bind(&result.turn.updated_at)
    .bind(room_id.as_str())
    .bind(&result.turn.turn_id)
    .execute(&mut *tx)
    .await?;
    if turn_updated.rows_affected() != 1 {
        return Err(sqlx::Error::RowNotFound);
    }

    let child = &result.child_run;
    let run_inserted = sqlx::query(
        "INSERT INTO room_bot_runs ( \
             run_id, turn_id, room_id, bot_principal_id, status, revision, \
             execution_generation, queue_position, parent_run_id, hop_depth, \
             input_cutoff_seq, contribution_id, failure_reason, tool_calls_used, \
             tokens_used, started_at, completed_at, created_at \
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&child.run_id)
    .bind(&child.turn_id)
    .bind(room_id.as_str())
    .bind(&child.bot_principal_id)
    .bind(&child.status)
    .bind(i64::try_from(child.revision).unwrap_or(1))
    .bind(i64::try_from(child.execution_generation).unwrap_or(1))
    .bind(child.queue_position.and_then(|v| i64::try_from(v).ok()))
    .bind(child.parent_run_id.as_deref())
    .bind(i64::from(child.hop_depth))
    .bind(i64::try_from(child.input_cutoff_seq).unwrap_or(0))
    .bind(child.contribution_id.as_deref())
    .bind(child.failure_reason.as_deref())
    .bind(i64::from(child.tool_calls_used))
    .bind(i64::try_from(child.tokens_used).unwrap_or(0))
    .bind(child.started_at.as_deref())
    .bind(child.completed_at.as_deref())
    .bind(&child.created_at)
    .execute(&mut *tx)
    .await?;
    if run_inserted.rows_affected() != 1 {
        return Err(sqlx::Error::RowNotFound);
    }

    let h = &result.handoff;
    let handoff_inserted = sqlx::query(
        "INSERT INTO room_handoffs ( \
             handoff_id, turn_id, room_id, requester_principal_id, target_principal_id, \
             task, parent_run_id, originating_message_id, child_run_id, \
             result_contribution_id, hop_depth, status, rejection_reason, created_at \
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&h.handoff_id)
    .bind(&h.turn_id)
    .bind(room_id.as_str())
    .bind(&h.requester_principal_id)
    .bind(&h.target_principal_id)
    .bind(&h.task)
    .bind(&h.parent_run_id)
    .bind(&h.originating_message_id)
    .bind(h.child_run_id.as_deref())
    .bind(h.result_contribution_id.as_deref())
    .bind(i64::from(h.hop_depth))
    .bind(&h.status)
    .bind(h.rejection_reason.as_deref())
    .bind(&h.created_at)
    .execute(&mut *tx)
    .await?;
    if handoff_inserted.rows_affected() != 1 {
        return Err(sqlx::Error::RowNotFound);
    }

    // Emit durable events: `handoff.created`, `bot.run.updated`, `turn.updated`.
    let (room_rev, seq1) = advance_room_head_tx(&mut tx, room_id, true).await?;
    ensure_room_resource_tx(&mut tx, room_id, &h.handoff_id, now).await?;
    let handoff_payload = serde_json::json!({
        "handoff_id": h.handoff_id,
        "turn_id": h.turn_id,
        "requester_principal_id": h.requester_principal_id,
        "target_principal_id": h.target_principal_id,
        "parent_run_id": h.parent_run_id,
        "originating_message_id": h.originating_message_id,
        "hop_depth": h.hop_depth,
        "status": h.status,
        "child_run_id": h.child_run_id,
        "result_contribution_id": h.result_contribution_id,
    });
    append_durable_event_tx(
        &mut tx,
        room_id,
        seq1,
        "handoff.created",
        &h.handoff_id,
        1,
        "mutation",
        Some(actor),
        now,
        &handoff_payload,
    )
    .await?;

    let (_, seq2) = advance_room_head_tx(&mut tx, room_id, false).await?;
    ensure_room_resource_tx(&mut tx, room_id, &child.run_id, now).await?;
    let child_payload = serde_json::json!({
        "run_id": child.run_id,
        "turn_id": child.turn_id,
        "bot_principal_id": child.bot_principal_id,
        "status": child.status,
        "revision": child.revision,
        "execution_generation": child.execution_generation,
        "queue_position": child.queue_position,
        "contribution_id": child.contribution_id,
        "failure_reason": child.failure_reason,
    });
    append_durable_event_tx(
        &mut tx,
        room_id,
        seq2,
        "bot.run.updated",
        &child.run_id,
        i64::try_from(child.revision).unwrap_or(1),
        "mutation",
        Some(actor),
        now,
        &child_payload,
    )
    .await?;

    let (_, seq3) = advance_room_head_tx(&mut tx, room_id, false).await?;
    ensure_room_resource_tx(&mut tx, room_id, &result.turn.turn_id, now).await?;
    let turn_payload = serde_json::json!({
        "turn_id": result.turn.turn_id,
        "trigger_contribution_id": result.turn.trigger_contribution_id,
        "status": result.turn.status,
        "revision": result.turn.revision,
        "input_cutoff_seq": result.turn.input_cutoff_seq,
        "missing_count": result.turn.missing_contributions.len(),
        "coordinator_synthesis_contribution_id": result.turn.coordinator_synthesis_contribution_id,
    });
    append_durable_event_tx(
        &mut tx,
        room_id,
        seq3,
        "turn.updated",
        &result.turn.turn_id,
        i64::try_from(result.turn.revision).unwrap_or(1),
        "mutation",
        Some(actor),
        now,
        &turn_payload,
    )
    .await?;

    tx.commit().await?;
    Ok((
        u64::try_from(room_rev).unwrap_or(result.room_revision),
        true,
    ))
}

async fn persist_rejected_handoff(
    pool: &SqlitePool,
    room_id: &RoomId,
    actor: &PrincipalId,
    rejected: &HandoffSummaryRecord,
    now: &str,
) -> Result<bool, sqlx::Error> {
    if rejected.requester_principal_id == rejected.target_principal_id
        || !(1..=2).contains(&rejected.hop_depth)
    {
        return Ok(false);
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let already_persisted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM room_handoffs WHERE room_id = ? AND handoff_id = ?)",
    )
    .bind(room_id.as_str())
    .bind(&rejected.handoff_id)
    .fetch_one(&mut *tx)
    .await?;
    if already_persisted {
        tx.commit().await?;
        return Ok(false);
    }
    let refs_exist: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM room_turns WHERE room_id = ? AND turn_id = ?) \
             AND EXISTS(SELECT 1 FROM room_bot_runs WHERE room_id = ? AND turn_id = ? AND run_id = ?) \
             AND EXISTS(SELECT 1 FROM room_messages WHERE room_id = ? AND contribution_id = ?)",
    )
    .bind(room_id.as_str())
    .bind(&rejected.turn_id)
    .bind(room_id.as_str())
    .bind(&rejected.turn_id)
    .bind(&rejected.parent_run_id)
    .bind(room_id.as_str())
    .bind(&rejected.originating_message_id)
    .fetch_one(&mut *tx)
    .await?;
    if !refs_exist {
        tx.commit().await?;
        return Ok(false);
    }

    let inserted = sqlx::query(
        "INSERT INTO room_handoffs ( \
             handoff_id, turn_id, room_id, requester_principal_id, target_principal_id, \
             task, parent_run_id, originating_message_id, child_run_id, \
             result_contribution_id, hop_depth, status, rejection_reason, created_at \
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?, 'rejected', ?, ?)",
    )
    .bind(&rejected.handoff_id)
    .bind(&rejected.turn_id)
    .bind(room_id.as_str())
    .bind(&rejected.requester_principal_id)
    .bind(&rejected.target_principal_id)
    .bind(&rejected.task)
    .bind(&rejected.parent_run_id)
    .bind(&rejected.originating_message_id)
    .bind(i64::from(rejected.hop_depth))
    .bind(
        rejected
            .rejection_reason
            .as_deref()
            .unwrap_or("handoff rejected"),
    )
    .bind(&rejected.created_at)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(sqlx::Error::RowNotFound);
    }
    let (_, seq) = advance_room_head_tx(&mut tx, room_id, true).await?;
    ensure_room_resource_tx(&mut tx, room_id, &rejected.handoff_id, now).await?;
    let payload = serde_json::json!({
        "handoff_id": rejected.handoff_id,
        "turn_id": rejected.turn_id,
        "requester_principal_id": rejected.requester_principal_id,
        "target_principal_id": rejected.target_principal_id,
        "parent_run_id": rejected.parent_run_id,
        "originating_message_id": rejected.originating_message_id,
        "hop_depth": rejected.hop_depth,
        "status": "rejected",
        "child_run_id": serde_json::Value::Null,
        "result_contribution_id": serde_json::Value::Null,
    });
    append_durable_event_tx(
        &mut tx,
        room_id,
        seq,
        "handoff.created",
        &rejected.handoff_id,
        1,
        "mutation",
        Some(actor),
        now,
        &payload,
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

async fn ensure_rebrief_turn_event_persisted(
    pool: &SqlitePool,
    room_id: &RoomId,
    actor: &PrincipalId,
    result: &RoomRebriefResult,
    now: &str,
) -> Result<(u64, bool), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let rev_i64 = i64::try_from(result.turn.revision).unwrap_or(1);
    let already_persisted: bool = sqlx::query_scalar(
        "SELECT EXISTS( \
             SELECT 1 FROM durable_events \
             WHERE room_id = ? AND event_type = 'turn.updated' \
               AND entity_id = ? AND entity_revision = ? \
         )",
    )
    .bind(room_id.as_str())
    .bind(&result.turn.turn_id)
    .bind(rev_i64)
    .fetch_one(&mut *tx)
    .await?;
    if already_persisted {
        let rev: Option<i64> =
            sqlx::query_scalar("SELECT revision FROM room_mutation_heads WHERE room_id = ?")
                .bind(room_id.as_str())
                .fetch_optional(&mut *tx)
                .await?;
        tx.commit().await?;
        return Ok((
            rev.and_then(|v| u64::try_from(v).ok())
                .unwrap_or(result.room_revision),
            false,
        ));
    }

    let (room_rev, seq) = advance_room_head_tx(&mut tx, room_id, true).await?;
    ensure_room_resource_tx(&mut tx, room_id, &result.turn.turn_id, now).await?;
    let payload = serde_json::json!({
        "turn_id": result.turn.turn_id,
        "trigger_contribution_id": result.turn.trigger_contribution_id,
        "status": result.turn.status,
        "revision": result.turn.revision,
        "input_cutoff_seq": result.turn.input_cutoff_seq,
        "missing_count": result.turn.missing_contributions.len(),
        "coordinator_synthesis_contribution_id": result.turn.coordinator_synthesis_contribution_id,
    });
    append_durable_event_tx(
        &mut tx,
        room_id,
        seq,
        "turn.updated",
        &result.turn.turn_id,
        rev_i64,
        "mutation",
        Some(actor),
        now,
        &payload,
    )
    .await?;
    tx.commit().await?;
    Ok((
        u64::try_from(room_rev).unwrap_or(result.room_revision),
        true,
    ))
}

async fn load_sql_mandate_versions(
    pool: &SqlitePool,
    room_id: &RoomId,
) -> Result<Vec<MandateVersionSummary>, sqlx::Error> {
    type Row = (
        String,
        i64,
        i64,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        String,
        String,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT artifact_id, version, revision, status, risk_band, horizon, coverage, \
                summary, supersedes_artifact_id, linked_briefing_artifact_id, \
                changed_fields_json, created_at \
         FROM room_mandate_versions \
         WHERE room_id = ? \
         ORDER BY version DESC",
    )
    .bind(room_id.as_str())
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(
                artifact_id,
                version,
                revision,
                status,
                risk_band,
                horizon,
                coverage,
                summary,
                supersedes_artifact_id,
                linked_briefing_artifact_id,
                changed_fields_json,
                created_at,
            )| MandateVersionSummary {
                artifact_id,
                version: u64::try_from(version).unwrap_or(1),
                revision: u64::try_from(revision).unwrap_or(1),
                status,
                risk_band,
                horizon,
                coverage,
                summary,
                supersedes_artifact_id,
                linked_briefing_artifact_id,
                changed_fields: serde_json::from_str(&changed_fields_json).unwrap_or_default(),
                created_at,
            },
        )
        .collect())
}

async fn advance_room_head_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bump_room_revision: bool,
) -> Result<(i64, i64), sqlx::Error> {
    let existing: Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;
    let (next_rev, next_seq) = match existing {
        Some((rev, seq)) => (if bump_room_revision { rev + 1 } else { rev }, seq + 1),
        None => (1, 1),
    };
    if existing.is_some() {
        sqlx::query(
            "UPDATE room_mutation_heads SET revision = ?, last_event_sequence = ? \
             WHERE room_id = ?",
        )
        .bind(next_rev)
        .bind(next_seq)
        .bind(room_id.as_str())
        .execute(&mut *conn)
        .await?;
    } else {
        sqlx::query(
            "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence) \
             VALUES (?, ?, ?)",
        )
        .bind(room_id.as_str())
        .bind(next_rev)
        .bind(next_seq)
        .execute(&mut *conn)
        .await?;
    }
    Ok((next_rev, next_seq))
}

async fn ensure_room_resource_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    resource_id: &str,
    now: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at) \
         VALUES (?, NULL, ?, ?)",
    )
    .bind(resource_id)
    .bind(room_id.as_str())
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn append_durable_event_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    room_sequence: i64,
    event_type: &str,
    entity_id: &str,
    entity_revision: i64,
    cause_kind: &str,
    actor_principal_id: Option<&PrincipalId>,
    occurred_at: &str,
    payload: &serde_json::Value,
) -> Result<(), sqlx::Error> {
    let mut hasher = Sha256::new();
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b":");
    hasher.update(room_sequence.to_string().as_bytes());
    hasher.update(b":");
    hasher.update(event_type.as_bytes());
    hasher.update(b":");
    hasher.update(occurred_at.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(24);
    for byte in &digest[..12] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    let event_id = format!("evt_{hex}");
    let payload_json = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_owned());

    sqlx::query(
        "INSERT INTO durable_events ( \
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision, \
             cause_kind, actor_principal_id, occurred_at, payload_json \
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(event_id)
    .bind(room_id.as_str())
    .bind(room_sequence)
    .bind(event_type)
    .bind(entity_id)
    .bind(entity_revision)
    .bind(cause_kind)
    .bind(actor_principal_id.map(PrincipalId::as_str))
    .bind(occurred_at)
    .bind(payload_json)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

// ============================================================================
// Path, query, strict JSON and error mapping helpers
// ============================================================================

fn safe_turns_request_instance(path: &str) -> String {
    if path.len() <= MAX_INSTANCE_BYTES && path.starts_with("/api/v1/rooms/") {
        path.to_owned()
    } else {
        FALLBACK_TURNS_INSTANCE.to_owned()
    }
}

#[allow(clippy::result_large_err)]
fn parse_room_path(
    path: Result<Path<String>, PathRejection>,
    suffix: &str,
    fallback: &str,
) -> Result<(RoomId, String), Response> {
    let raw = match path {
        Ok(Path(raw)) => raw,
        Err(_) => {
            return Err(routes::validation(
                fallback,
                "room_id",
                "invalid_identifier",
                "Room identifier format is invalid.",
            ));
        }
    };
    if !is_contract_identifier(&raw) {
        return Err(routes::validation(
            fallback,
            "room_id",
            "invalid_identifier",
            "Room identifier format is invalid.",
        ));
    }
    let candidate = format!("/api/v1/rooms/{raw}/{suffix}");
    let instance = if candidate.len() <= MAX_INSTANCE_BYTES {
        candidate
    } else {
        fallback.to_owned()
    };
    let room_id = RoomId::parse(raw).map_err(|_| {
        routes::validation(
            &instance,
            "room_id",
            "invalid_identifier",
            "Room identifier format is invalid.",
        )
    })?;
    Ok((room_id, instance))
}

#[allow(clippy::result_large_err)]
fn parse_room_item_path(
    path: Result<Path<(String, String)>, PathRejection>,
    collection: &str,
    item_field: &'static str,
    fallback: &str,
) -> Result<(RoomId, String, String), Response> {
    let (raw_room, raw_item) = match path {
        Ok(Path(pair)) => pair,
        Err(_) => {
            return Err(routes::validation(
                fallback,
                "room_id",
                "invalid_identifier",
                "Path identifier format is invalid.",
            ));
        }
    };
    if !is_contract_identifier(&raw_room) {
        return Err(routes::validation(
            fallback,
            "room_id",
            "invalid_identifier",
            "Room identifier format is invalid.",
        ));
    }
    if !is_contract_identifier(&raw_item) {
        let candidate = format!("/api/v1/rooms/{raw_room}/{collection}");
        let instance = if candidate.len() <= MAX_INSTANCE_BYTES {
            candidate
        } else {
            fallback.to_owned()
        };
        return Err(routes::validation(
            &instance,
            item_field,
            "invalid_identifier",
            "Resource identifier format is invalid.",
        ));
    }
    let candidate = format!("/api/v1/rooms/{raw_room}/{collection}/{raw_item}");
    let instance = if candidate.len() <= MAX_INSTANCE_BYTES {
        candidate
    } else {
        fallback.to_owned()
    };
    let room_id = RoomId::parse(raw_room).map_err(|_| {
        routes::validation(
            &instance,
            "room_id",
            "invalid_identifier",
            "Room identifier format is invalid.",
        )
    })?;
    Ok((room_id, raw_item, instance))
}

#[allow(clippy::result_large_err)]
fn parse_room_action_path(
    path: Result<Path<(String, String)>, PathRejection>,
    collection: &str,
    action: &str,
    item_field: &'static str,
    fallback: &str,
) -> Result<(RoomId, String, String), Response> {
    let (room_id, item_id, base_instance) =
        parse_room_item_path(path, collection, item_field, fallback)?;
    let candidate = format!("{base_instance}/{action}");
    let instance = if candidate.len() <= MAX_INSTANCE_BYTES {
        candidate
    } else {
        fallback.to_owned()
    };
    Ok((room_id, item_id, instance))
}

#[allow(clippy::result_large_err)]
fn parse_list_turns_query(
    query: Option<&str>,
    instance: &str,
) -> Result<(Option<RoomTurnStatus>, Option<u32>), Response> {
    let Some(raw) = query else {
        return Ok((None, None));
    };
    if raw.is_empty() {
        return Ok((None, None));
    }
    let mut status: Option<RoomTurnStatus> = None;
    let mut limit: Option<u32> = None;
    for pair in raw.split('&') {
        if pair.is_empty() {
            return Err(routes::validation(
                instance,
                "$query",
                "invalid_query",
                "Query parameters must be well-formed key=value pairs.",
            ));
        }
        let Some((key, value)) = pair.split_once('=') else {
            return Err(routes::validation(
                instance,
                "$query",
                "invalid_query",
                "Query parameters must be well-formed key=value pairs.",
            ));
        };
        match key {
            "status" => {
                if status.is_some() {
                    return Err(routes::validation(
                        instance,
                        "status",
                        "duplicate_parameter",
                        "Duplicate status query parameter is not allowed.",
                    ));
                }
                let parsed = RoomTurnStatus::parse(value).ok_or_else(|| {
                    routes::validation(
                        instance,
                        "status",
                        "invalid_enum",
                        "Turn status filter must be a valid TurnStatus value.",
                    )
                })?;
                status = Some(parsed);
            }
            "limit" => {
                if limit.is_some() {
                    return Err(routes::validation(
                        instance,
                        "limit",
                        "duplicate_parameter",
                        "Duplicate limit query parameter is not allowed.",
                    ));
                }
                let parsed = value.parse::<u32>().map_err(|_| {
                    routes::validation(
                        instance,
                        "limit",
                        "invalid_type",
                        "Turn list limit must be an integer between 1 and 100.",
                    )
                })?;
                if !(1..=MAX_TURN_LIST_LIMIT).contains(&parsed) {
                    return Err(routes::validation(
                        instance,
                        "limit",
                        "out_of_range",
                        "Turn list limit must be between 1 and 100.",
                    ));
                }
                limit = Some(parsed);
            }
            _ => {
                return Err(routes::validation(
                    instance,
                    "$query",
                    "not_allowed",
                    "Unsupported query parameter for roomTurnsList.",
                ));
            }
        }
    }
    Ok((status, limit))
}

#[allow(clippy::result_large_err)]
fn parse_idempotency_key(raw: &str, instance: &str) -> Result<IdempotencyKey, Response> {
    IdempotencyKey::parse(raw).map_err(|_| {
        routes::validation(
            instance,
            "idempotency_key",
            "invalid_format",
            "Idempotency key must contain 8 to 128 contract-safe characters.",
        )
    })
}

#[allow(clippy::result_large_err)]
fn validate_optional_reason(reason: Option<&str>, instance: &str) -> Result<(), Response> {
    if let Some(raw) = reason {
        if raw.chars().count() > MAX_REASON_CHARS {
            return Err(routes::validation(
                instance,
                "reason",
                "invalid_length",
                "Cancellation reason must be at most 240 characters.",
            ));
        }
    }
    Ok(())
}

#[allow(clippy::result_large_err)]
fn validate_handoff_request(
    req: &RoomHandoffCreateRequest,
    instance: &str,
) -> Result<(), Response> {
    let mut errors = Vec::new();
    if !is_contract_identifier(&req.turn_id) {
        errors.push(ProblemFieldError::sanitized(
            "turn_id",
            "invalid_identifier",
            "Turn identifier format is invalid.",
        ));
    }
    if !is_contract_identifier(&req.parent_run_id) {
        errors.push(ProblemFieldError::sanitized(
            "parent_run_id",
            "invalid_identifier",
            "Parent run identifier format is invalid.",
        ));
    }
    if !is_contract_identifier(&req.target_principal_id) {
        errors.push(ProblemFieldError::sanitized(
            "target_principal_id",
            "invalid_identifier",
            "Target principal identifier format is invalid.",
        ));
    }
    if !is_contract_identifier(&req.originating_message_id) {
        errors.push(ProblemFieldError::sanitized(
            "originating_message_id",
            "invalid_identifier",
            "Originating message identifier format is invalid.",
        ));
    }
    let trimmed = req.task.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_HANDOFF_TASK_CHARS {
        errors.push(ProblemFieldError::sanitized(
            "task",
            "invalid_length",
            "Handoff task must be non-blank and between 1 and 500 characters.",
        ));
    }
    if !errors.is_empty() {
        return Err(ProblemDetails::validation(instance, errors).into_response());
    }
    Ok(())
}

fn json_no_store(status: StatusCode, value: impl Serialize) -> Response {
    let mut response = routes::json_response(status, value);
    apply_no_store_headers(&mut response);
    response
}

fn turn_store_error_response(instance: &str, error: TurnStoreError) -> Response {
    match error {
        TurnStoreError::RoomNotFound => {
            ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response()
        }
        TurnStoreError::NotFound => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        TurnStoreError::Forbidden
        | TurnStoreError::RoomExpired
        | TurnStoreError::AuthorizationDenied { .. } => {
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
        }
        TurnStoreError::Conflict { code, .. } => room_conflict_response(code, instance),
        TurnStoreError::Validation(errs) => {
            let fields = errs
                .into_iter()
                .map(|e| ProblemFieldError::sanitized(e.field, e.code, e.message))
                .collect();
            ProblemDetails::validation(instance, fields).into_response()
        }
        TurnStoreError::Storage(_) | TurnStoreError::CorruptData(_) => {
            ProblemDetails::unavailable(instance).into_response()
        }
        TurnStoreError::BotBusyInRoom { .. } | TurnStoreError::OutOfFifoOrder { .. } => {
            room_conflict_response(RoomConflictCode::BudgetExceeded, instance)
        }
        TurnStoreError::StaleExecutionGeneration { .. }
        | TurnStoreError::IllegalStateTransition { .. } => {
            room_conflict_response(RoomConflictCode::StaleRevision, instance)
        }
    }
}

fn lifecycle_error_response(instance: &str, error: RoomLifecycleError, is_write: bool) -> Response {
    match error {
        RoomLifecycleError::NotFound => {
            ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response()
        }
        RoomLifecycleError::TombstoneNotFound => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        RoomLifecycleError::Forbidden => {
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
        }
        RoomLifecycleError::RoomExpired => {
            if is_write {
                room_conflict_response(RoomConflictCode::RoomExpired, instance)
            } else {
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
            }
        }
        RoomLifecycleError::Conflict { code } => room_conflict_response(code, instance),
        RoomLifecycleError::Validation(errs) => {
            let fields = errs
                .into_iter()
                .map(|e| ProblemFieldError::sanitized(e.field, e.code, e.message))
                .collect();
            ProblemDetails::validation(instance, fields).into_response()
        }
        RoomLifecycleError::Storage(_) | RoomLifecycleError::CorruptData(_) => {
            ProblemDetails::unavailable(instance).into_response()
        }
    }
}

fn handoff_error_response(instance: &str, error: HandoffError) -> Response {
    match error {
        HandoffError::Conflict { code, .. } => room_conflict_response(code, instance),
        HandoffError::Forbidden { .. } => {
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
        }
        HandoffError::NotFound(_) => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        HandoffError::Validation { field, code, .. } => {
            routes::validation(instance, field, code, "Request field validation failed.")
        }
        HandoffError::StaleExecutionGeneration { .. }
        | HandoffError::IllegalStateTransition { .. } => {
            room_conflict_response(RoomConflictCode::StaleRevision, instance)
        }
        HandoffError::TurnStore(err) => turn_store_error_response(instance, err),
        HandoffError::RoomLifecycle(err) => lifecycle_error_response(instance, err, true),
        HandoffError::BotRunStore(_)
        | HandoffError::ApprovalStore(_)
        | HandoffError::ToolCallStore(_)
        | HandoffError::InvalidClockTimestamp(_) => {
            ProblemDetails::unavailable(instance).into_response()
        }
    }
}

fn rebrief_error_response(instance: &str, error: RebriefError) -> Response {
    if let Some(code) = error.conflict_code() {
        return room_conflict_response(code, instance);
    }
    match error {
        RebriefError::Validation(errs) => {
            let fields = errs
                .into_iter()
                .map(|e| ProblemFieldError::sanitized(&e.field, &e.code, &e.message))
                .collect();
            ProblemDetails::validation(instance, fields).into_response()
        }
        RebriefError::Forbidden(_) => {
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
        }
        RebriefError::NotFound(_) => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        RebriefError::RoomLifecycle(err) => lifecycle_error_response(instance, err, true),
        RebriefError::TurnStore(err) => turn_store_error_response(instance, err),
        RebriefError::Conflict { code, .. } => room_conflict_response(code, instance),
        RebriefError::Mandate(_) | RebriefError::CorruptState(_) => {
            ProblemDetails::unavailable(instance).into_response()
        }
    }
}

// ============================================================================
// Strict duplicate-key JSON parser (HTTP 400, never 422)
// ============================================================================

struct StrictNoDuplicateKeys;

impl<'de> Deserialize<'de> for StrictNoDuplicateKeys {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StrictVisitor;

        impl<'de> Visitor<'de> for StrictVisitor {
            type Value = StrictNoDuplicateKeys;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a valid JSON value without duplicate object keys")
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                while seq.next_element::<StrictNoDuplicateKeys>()?.is_some() {}
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut seen = HashSet::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !seen.insert(key) {
                        return Err(serde::de::Error::custom("duplicate_json_key"));
                    }
                    let _: StrictNoDuplicateKeys = map.next_value()?;
                }
                Ok(StrictNoDuplicateKeys)
            }
        }

        deserializer.deserialize_any(StrictVisitor)
    }
}

#[allow(clippy::result_large_err)]
fn parse_strict_json_body<T: DeserializeOwned>(
    instance: &str,
    body: Result<Bytes, BytesRejection>,
) -> Result<T, Response> {
    let bytes = match body {
        Ok(bytes) => bytes,
        Err(_) => {
            return Err(routes::validation(
                instance,
                "$body",
                "invalid_json",
                "A valid JSON request body is required.",
            ));
        }
    };
    if bytes.is_empty() || bytes.len() > MAX_JSON_BODY_BYTES {
        return Err(routes::validation(
            instance,
            "$body",
            "invalid_json",
            "Request body must be non-empty JSON within the allowed size limit.",
        ));
    }
    if let Err(error) = serde_json::from_slice::<StrictNoDuplicateKeys>(&bytes) {
        if error.to_string().contains("duplicate_json_key") {
            return Err(routes::validation(
                instance,
                "$body",
                "duplicate_key",
                "Request JSON must not contain duplicate object keys.",
            ));
        }
        return Err(routes::validation(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        ));
    }
    serde_json::from_slice::<T>(&bytes).map_err(|error| serde_error_problem(instance, &error))
}

fn serde_error_problem(instance: &str, error: &serde_json::Error) -> Response {
    let text = error.to_string();
    if text.contains(INVALID_EXPECTED_REVISION_MARKER) {
        return routes::validation(
            instance,
            "expected_revision",
            "invalid_type",
            "expected_revision must be a non-negative integer when provided.",
        );
    }
    routes::validation(
        instance,
        "$body",
        "invalid_json",
        "A valid JSON request body is required.",
    )
}

fn deserialize_non_null_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    u64::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_EXPECTED_REVISION_MARKER))
}
