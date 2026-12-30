//! Authenticated `/api/v1` runtime endpoints for versioned bots, room bot runs,
//! operator-approved tool manifests, sanitized tool-call receipts, and the
//! reusable runtime cancellation hook (`terminalq-03-runtime:T313`).
//!
//! Mounts strictly additive routes under `/api/v1`:
//! - `GET /api/v1/bots`, `POST /api/v1/bots`
//! - `GET /api/v1/bots/{bot_id}`, `PATCH /api/v1/bots/{bot_id}`
//! - `GET /api/v1/rooms/{room_id}/runs`
//! - `GET /api/v1/rooms/{room_id}/runs/{run_id}`
//! - `GET /api/v1/tools`, `POST /api/v1/tools`
//! - `GET /api/v1/tools/{tool_id}/versions/{version}`, `PATCH /api/v1/tools/{tool_id}/versions/{version}`
//! - `GET /api/v1/rooms/{room_id}/tool-calls/{tool_call_id}`
//!
//! Also exports [`RuntimeCancellationRegistry`], [`RuntimeCancellationHook`],
//! and [`RunCancellationHook`] for `terminalq-02-rooms`'s
//! `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel` route (`T211`) without
//! registering or duplicating that path here.

#![forbid(unsafe_code)]

use crate::auth::{AuthState, Session};
use crate::errors::{
    CACHE_CONTROL_NO_STORE, ForbiddenCode, NotFoundCode, PROBLEM_MEDIA_TYPE, ProblemDetails,
    ProblemFieldError, sanitize_problem_instance,
};
use crate::policy_guard::{
    AllowedOrigin, apply_no_store_headers, extract_client_supplied_principals,
    validate_request_host_and_origin,
};
use crate::routes;
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Path, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use terminalq_domain::approval::CanonicalArgsDigest;
use terminalq_domain::bot::{
    BotCapability, BotId, BotOutputType, BotVersion, HarnessId, ModelSelection, ToolId, ToolVersion,
};
use terminalq_domain::bot_run::{BotRunId, BotRunState, CancellationScope, TurnId};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_runtime::harness::HarnessCancelHandle;
use terminalq_runtime::tools::{
    MAX_CPU_MILLIS, MAX_DESCRIPTION_LEN, MAX_DISABLE_REASON_LEN, MAX_DISPLAY_NAME_LEN,
    MAX_MEMORY_MIB, MAX_OUTPUT_BYTES, MAX_PIDS, MAX_SCHEMA_SUMMARY_LEN, MAX_TIMEOUT_MS,
    MIN_CPU_MILLIS, MIN_MEMORY_MIB, MIN_OUTPUT_BYTES, MIN_PIDS, MIN_TIMEOUT_MS,
    WorkerCancellationToken,
};
use terminalq_store::approvals::{
    ApprovalListRecord, ApprovalRecord, ApprovalStore, ListPersonalApprovalsQuery,
};
use terminalq_store::bot_runs::{
    BotRunRecord, BotRunStore, BotRunStoreError, CancelRunsReceipt, CancelScopeCommand,
    CompletionOutcome, ExecutionMode, TurnBudgetSnapshot,
};
use terminalq_store::runtime_audit::{
    RecordRuntimeAuditCommand, RuntimeAuditActionKind, RuntimeAuditStore, RuntimePolicyDecision,
    WITHHELD_AFTER_REVOCATION_SUMMARY, contains_forbidden_runtime_content,
};
use terminalq_store::runtime_bots::{
    BotLifecycleStatus, BotSummaryRecord, ListBotsFilter, ModelSelectionRecord,
    ProcessingDestinationRecord, ProcessingPolicyRecord, PublishBotVersionCommand,
    RegisterBotCommand, RuntimeBotStore, RuntimeBotStoreError, RuntimeConflictCode,
    RuntimeValidationError, SetBotStatusCommand,
};
use terminalq_store::tool_calls::{
    REDACTED_INPUT_SUMMARY, ToolCallReceiptRecord, ToolCallStore, ToolCallStoreError,
};

const BOTS_PATH: &str = "/api/v1/bots";
const BOT_ITEM_PATH: &str = "/api/v1/bots/{bot_id}";
const ROOM_RUNS_PATH: &str = "/api/v1/rooms/{room_id}/runs";
const ROOM_RUN_ITEM_PATH: &str = "/api/v1/rooms/{room_id}/runs/{run_id}";
const TOOLS_PATH: &str = "/api/v1/tools";
const TOOL_VERSION_ITEM_PATH: &str = "/api/v1/tools/{tool_id}/versions/{version}";
const ROOM_TOOL_CALL_ITEM_PATH: &str = "/api/v1/rooms/{room_id}/tool-calls/{tool_call_id}";

const FALLBACK_RUNTIME_INSTANCE: &str = "/api/v1/bots";
const FALLBACK_ROOM_RUNS_INSTANCE: &str = "/api/v1/rooms/_/runs";
const FALLBACK_ROOM_TOOL_CALL_INSTANCE: &str = "/api/v1/rooms/_/tool-calls/_";
const FALLBACK_TOOL_VERSION_INSTANCE: &str = "/api/v1/tools/_/versions/_";

pub(crate) const MAX_JSON_BODY_BYTES: usize = 64 * 1024;
pub(crate) const MAX_CURSOR_LEN: usize = 128;
pub(crate) const DEFAULT_LIST_LIMIT: usize = 50;
pub(crate) const MAX_LIST_LIMIT: usize = 100;
/// Default per-principal idempotency cache retention bound for runtime mutations.
pub const MAX_IDEMPOTENCY_ENTRIES_PER_PRINCIPAL: usize = 1_024;
/// Maximum number of distinct principals retained in memory for runtime idempotency.
pub const MAX_TRACKED_PRINCIPALS: usize = 256;

/// Frozen OpenAPI constants for `components.schemas.RuntimeConflictProblem` (HTTP 409).
pub const PROBLEM_SAFE_TYPE_RUNTIME_CONFLICT: &str =
    "https://terminalq.local/problems/runtime-conflict";
pub const PROBLEM_SAFE_TITLE_RUNTIME_CONFLICT: &str = "Conflict";
pub const PROBLEM_SAFE_DETAIL_RUNTIME_CONFLICT: &str =
    "The runtime operation could not be completed because of a conflict.";

/// Closed RFC 9457 `409 RuntimeConflictProblem` payload matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuntimeConflictProblem {
    #[serde(rename = "type")]
    pub problem_type: &'static str,
    pub title: &'static str,
    pub status: u16,
    pub detail: &'static str,
    pub code: &'static str,
    pub instance: String,
}

impl RuntimeConflictProblem {
    pub fn new(code: RuntimeConflictCode, instance: impl Into<String>) -> Self {
        Self {
            problem_type: PROBLEM_SAFE_TYPE_RUNTIME_CONFLICT,
            title: PROBLEM_SAFE_TITLE_RUNTIME_CONFLICT,
            status: StatusCode::CONFLICT.as_u16(),
            detail: PROBLEM_SAFE_DETAIL_RUNTIME_CONFLICT,
            code: code.as_str(),
            instance: sanitize_problem_instance(&instance.into()),
        }
    }
}

/// Serializes an exact RFC 9457 `409 RuntimeConflictProblem` response with
/// `application/problem+json`, `Cache-Control: no-store`, and `X-Content-Type-Options: nosniff`.
pub fn runtime_conflict_response(code: RuntimeConflictCode, instance: &str) -> Response {
    let problem = RuntimeConflictProblem::new(code, instance);
    let Ok(body) = serde_json::to_vec(&problem) else {
        let mut resp = routes::internal_problem(instance);
        apply_no_store_headers(&mut resp);
        return resp;
    };
    let mut response = (StatusCode::CONFLICT, body).into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(PROBLEM_MEDIA_TYPE));
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL_NO_STORE),
    );
    apply_no_store_headers(&mut response);
    response
}

// ============================================================================
// Runtime Cancellation Registry & Reusable Hook for terminalq-02-rooms (T211)
// ============================================================================

/// Scope metadata associated with an active in-flight harness execution handle.
#[derive(Debug, Clone)]
pub struct ActiveHarnessEntry {
    pub run_id: BotRunId,
    pub root_run_id: BotRunId,
    pub turn_id: TurnId,
    pub room_id: RoomId,
    pub bot_id: BotId,
    pub handle: HarnessCancelHandle,
}

/// Scope metadata associated with an active isolated tool worker token.
#[derive(Debug, Clone)]
pub struct ActiveWorkerEntry {
    pub worker_id: String,
    pub tool_call_id: Option<String>,
    pub run_id: BotRunId,
    pub root_run_id: BotRunId,
    pub turn_id: TurnId,
    pub room_id: RoomId,
    pub bot_id: BotId,
    pub token: WorkerCancellationToken,
}

#[derive(Default)]
struct CancellationRegistryInner {
    harnesses: HashMap<String, ActiveHarnessEntry>,
    workers: HashMap<String, ActiveWorkerEntry>,
}

/// Thread-safe registry of live in-flight [`HarnessCancelHandle`]s and
/// [`WorkerCancellationToken`]s tracked by run, branch, turn, room and bot scope.
#[derive(Clone, Default)]
pub struct RuntimeCancellationRegistry {
    inner: Arc<Mutex<CancellationRegistryInner>>,
}

impl fmt::Debug for RuntimeCancellationRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (harness_count, worker_count) = self
            .inner
            .lock()
            .map(|guard| (guard.harnesses.len(), guard.workers.len()))
            .unwrap_or((0, 0));
        f.debug_struct("RuntimeCancellationRegistry")
            .field("active_harnesses", &harness_count)
            .field("active_workers", &worker_count)
            .finish()
    }
}

impl RuntimeCancellationRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an active harness cancellation handle for scoped cancellation.
    pub fn register_harness(&self, entry: ActiveHarnessEntry) {
        if let Ok(mut guard) = self.inner.lock() {
            guard
                .harnesses
                .insert(entry.run_id.as_str().to_owned(), entry);
        }
    }

    /// Removes a completed or torn-down harness cancellation handle.
    pub fn unregister_harness(&self, run_id: &BotRunId) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.harnesses.remove(run_id.as_str());
        }
    }

    /// Registers an active isolated worker cancellation token for scoped cancellation.
    pub fn register_worker(&self, entry: ActiveWorkerEntry) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.workers.insert(entry.worker_id.clone(), entry);
        }
    }

    /// Removes a completed or torn-down worker cancellation token.
    pub fn unregister_worker(&self, worker_id: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.workers.remove(worker_id);
        }
    }

    /// Signals every registered harness handle and worker token matching `scope`.
    pub fn signal_scope(
        &self,
        scope: &CancellationScope,
        reason: &str,
    ) -> (Vec<BotRunId>, Vec<String>) {
        let mut harnesses_to_cancel = Vec::new();
        let mut workers_to_cancel = Vec::new();
        if let Ok(guard) = self.inner.lock() {
            for entry in guard.harnesses.values() {
                if scope_matches_entry(
                    scope,
                    &entry.run_id,
                    &entry.root_run_id,
                    &entry.turn_id,
                    &entry.room_id,
                    &entry.bot_id,
                ) {
                    harnesses_to_cancel.push((entry.run_id.clone(), entry.handle.clone()));
                }
            }
            for entry in guard.workers.values() {
                if scope_matches_entry(
                    scope,
                    &entry.run_id,
                    &entry.root_run_id,
                    &entry.turn_id,
                    &entry.room_id,
                    &entry.bot_id,
                ) {
                    workers_to_cancel.push((entry.worker_id.clone(), entry.token.clone()));
                }
            }
        }
        let mut signalled_harnesses = Vec::new();
        for (run_id, handle) in harnesses_to_cancel {
            handle.cancel(reason.to_owned());
            signalled_harnesses.push(run_id);
        }
        let mut signalled_workers = Vec::new();
        for (worker_id, token) in workers_to_cancel {
            token.cancel();
            signalled_workers.push(worker_id);
        }
        (signalled_harnesses, signalled_workers)
    }

    /// Signals any additional handles or workers whose `run_id` or `tool_call_id`
    /// appears in the store's resolved branch/descendant set.
    pub fn signal_ids(
        &self,
        run_ids: &HashSet<String>,
        tool_call_ids: &HashSet<String>,
        reason: &str,
    ) -> (Vec<BotRunId>, Vec<String>) {
        let mut harnesses_to_cancel = Vec::new();
        let mut workers_to_cancel = Vec::new();
        if let Ok(guard) = self.inner.lock() {
            for entry in guard.harnesses.values() {
                if run_ids.contains(entry.run_id.as_str()) {
                    harnesses_to_cancel.push((entry.run_id.clone(), entry.handle.clone()));
                }
            }
            for entry in guard.workers.values() {
                let matches_run = run_ids.contains(entry.run_id.as_str());
                let matches_tc = entry
                    .tool_call_id
                    .as_deref()
                    .is_some_and(|id| tool_call_ids.contains(id));
                if matches_run || matches_tc {
                    workers_to_cancel.push((entry.worker_id.clone(), entry.token.clone()));
                }
            }
        }
        let mut signalled_harnesses = Vec::new();
        for (run_id, handle) in harnesses_to_cancel {
            handle.cancel(reason.to_owned());
            signalled_harnesses.push(run_id);
        }
        let mut signalled_workers = Vec::new();
        for (worker_id, token) in workers_to_cancel {
            token.cancel();
            signalled_workers.push(worker_id);
        }
        (signalled_harnesses, signalled_workers)
    }
}

fn scope_matches_entry(
    scope: &CancellationScope,
    run_id: &BotRunId,
    root_run_id: &BotRunId,
    turn_id: &TurnId,
    room_id: &RoomId,
    bot_id: &BotId,
) -> bool {
    match scope {
        CancellationScope::Run(target) => run_id == target,
        CancellationScope::Branch {
            root_run_id: target,
        } => root_run_id == target || run_id == target,
        CancellationScope::Bot {
            room_id: target_room,
            bot_id: target_bot,
        } => room_id == target_room && bot_id == target_bot,
        CancellationScope::Turn(target_turn) => turn_id == target_turn,
    }
}

/// Request passed by `terminalq-02-rooms`'s `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel`
/// handler into [`RunCancellationHook`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeCancelRequest {
    pub room_id: RoomId,
    pub run_id: BotRunId,
    pub scope: CancellationScope,
    pub actor_principal_id: Option<PrincipalId>,
    pub failure_code: Option<String>,
    pub failure_detail: Option<String>,
    pub occurred_at: String,
}

/// Outcome returned by [`RunCancellationHook::cancel_runtime_scope`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeCancelOutcome {
    pub cancelled_run_ids: Vec<BotRunId>,
    pub already_terminal_run_ids: Vec<BotRunId>,
    pub cancelled_tool_call_ids: Vec<String>,
    pub cancelled_approval_ids: Vec<String>,
    pub signalled_harness_run_ids: Vec<BotRunId>,
    pub signalled_worker_ids: Vec<String>,
    pub store_receipt: CancelRunsReceipt,
}

/// Reusable trait hook invoked by `terminalq-02-rooms`'s
/// `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel` route (`T211`) to stop
/// in-flight harness handles, isolated tool workers, durable runs, tool calls
/// and pending approvals in scope without duplicating that route path.
pub trait RunCancellationHook: Send + Sync {
    fn cancel_runtime_scope<'a>(
        &'a self,
        request: RuntimeCancelRequest,
    ) -> Pin<Box<dyn Future<Output = Result<RuntimeCancelOutcome, BotRunStoreError>> + Send + 'a>>;
}

/// Concrete [`RunCancellationHook`] backed by [`BotRunStore`] and
/// [`RuntimeCancellationRegistry`].
#[derive(Clone)]
pub struct RuntimeCancellationHook {
    pool: Option<SqlitePool>,
    registry: RuntimeCancellationRegistry,
}

impl fmt::Debug for RuntimeCancellationHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeCancellationHook")
            .field("store_configured", &self.pool.is_some())
            .field("registry", &self.registry)
            .finish()
    }
}

impl RuntimeCancellationHook {
    pub fn new(pool: Option<SqlitePool>, registry: RuntimeCancellationRegistry) -> Self {
        Self { pool, registry }
    }

    pub fn registry(&self) -> &RuntimeCancellationRegistry {
        &self.registry
    }

    /// Cancels a single run branch (`run_id` and its descendant handoff runs)
    /// within `room_id`, stopping in-flight harnesses, workers, tool calls and
    /// pending approvals atomically while leaving sibling branches untouched.
    pub async fn cancel_run_branch(
        &self,
        room_id: RoomId,
        run_id: BotRunId,
        actor_principal_id: Option<PrincipalId>,
        reason: Option<String>,
        occurred_at: String,
    ) -> Result<RuntimeCancelOutcome, BotRunStoreError> {
        let Some(pool) = self.pool.as_ref() else {
            return Err(BotRunStoreError::Storage(sqlx::Error::PoolClosed));
        };
        let store = BotRunStore::new(pool.clone());
        let target_run = store.get_run(&run_id).await?;
        if target_run.room_id != room_id {
            return Err(BotRunStoreError::NotFound(format!(
                "bot run {run_id} not found in room {room_id}"
            )));
        }

        // Collect all descendant runs rooted at or descending from `run_id` in this room.
        // If `run_id == target_run.root_run_id`, `CancellationScope::Branch` cancels the
        // entire branch atomically. If `run_id` is a sub-branch child, collect its
        // descendant subtree and cancel each without disrupting sibling branches.
        if target_run.root_run_id == run_id {
            return self
                .cancel_scope(RuntimeCancelRequest {
                    room_id,
                    run_id: run_id.clone(),
                    scope: CancellationScope::Branch {
                        root_run_id: run_id,
                    },
                    actor_principal_id,
                    failure_code: Some("cancelled_by_request".to_owned()),
                    failure_detail: reason,
                    occurred_at,
                })
                .await;
        }

        // Sub-branch cancellation: gather `run_id` and its descendants within the same branch.
        let branch_runs = store.list_branch_runs(&target_run.root_run_id).await?;
        let mut subtree_ids: HashSet<String> = HashSet::new();
        subtree_ids.insert(run_id.as_str().to_owned());
        loop {
            let mut added = false;
            for candidate in &branch_runs {
                if candidate.room_id == room_id
                    && !subtree_ids.contains(candidate.run_id.as_str())
                    && candidate
                        .parent_run_id
                        .as_ref()
                        .is_some_and(|parent| subtree_ids.contains(parent.as_str()))
                {
                    subtree_ids.insert(candidate.run_id.as_str().to_owned());
                    added = true;
                }
            }
            if !added {
                break;
            }
        }

        let cancel_reason = reason
            .as_deref()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or("cancelled_by_request");
        let empty_tc = HashSet::new();
        let (mut signalled_harnesses, mut signalled_workers) =
            self.registry
                .signal_ids(&subtree_ids, &empty_tc, cancel_reason);

        let mut combined_cancelled_runs = Vec::new();
        let mut combined_tool_calls = Vec::new();
        let mut combined_approvals = Vec::new();
        let mut combined_terminal = Vec::new();

        // Preserve deterministic ordering from branch_runs.
        for candidate in branch_runs {
            if !subtree_ids.contains(candidate.run_id.as_str()) {
                continue;
            }
            let receipt = store
                .cancel_scope(CancelScopeCommand {
                    scope: CancellationScope::Run(candidate.run_id.clone()),
                    actor_principal_id: actor_principal_id.clone(),
                    failure_code: Some("cancelled_by_request".to_owned()),
                    failure_detail: reason.clone(),
                    occurred_at: occurred_at.clone(),
                })
                .await?;
            combined_cancelled_runs.extend(receipt.cancelled_runs);
            combined_tool_calls.extend(receipt.cancelled_tool_call_ids);
            combined_approvals.extend(receipt.cancelled_approval_ids);
            combined_terminal.extend(receipt.already_terminal_run_ids);
        }

        let tc_set: HashSet<String> = combined_tool_calls.iter().cloned().collect();
        let (extra_harnesses, extra_workers) =
            self.registry
                .signal_ids(&subtree_ids, &tc_set, cancel_reason);
        merge_unique_run_ids(&mut signalled_harnesses, extra_harnesses);
        merge_unique_strings(&mut signalled_workers, extra_workers);

        let cancelled_run_ids = combined_cancelled_runs
            .iter()
            .map(|r| r.run.run_id.clone())
            .collect();
        Ok(RuntimeCancelOutcome {
            cancelled_run_ids,
            already_terminal_run_ids: combined_terminal.clone(),
            cancelled_tool_call_ids: combined_tool_calls.clone(),
            cancelled_approval_ids: combined_approvals.clone(),
            signalled_harness_run_ids: signalled_harnesses,
            signalled_worker_ids: signalled_workers,
            store_receipt: CancelRunsReceipt {
                cancelled_runs: combined_cancelled_runs,
                cancelled_tool_call_ids: combined_tool_calls,
                cancelled_approval_ids: combined_approvals,
                already_terminal_run_ids: combined_terminal,
            },
        })
    }

    /// Cancels an explicit [`CancellationScope`], signaling in-flight harness
    /// handles and worker tokens and atomically cancelling durable runs, tool
    /// calls and pending approvals in SQLite.
    pub async fn cancel_scope(
        &self,
        request: RuntimeCancelRequest,
    ) -> Result<RuntimeCancelOutcome, BotRunStoreError> {
        let Some(pool) = self.pool.as_ref() else {
            return Err(BotRunStoreError::Storage(sqlx::Error::PoolClosed));
        };
        let reason = request
            .failure_detail
            .as_deref()
            .filter(|v| !v.trim().is_empty())
            .or(request.failure_code.as_deref())
            .unwrap_or("cancelled_by_scope")
            .to_owned();

        // 1. Immediately signal matching in-flight harnesses and isolated tool workers.
        let (mut signalled_harnesses, mut signalled_workers) =
            self.registry.signal_scope(&request.scope, &reason);

        // 2. Atomically cancel durable runs, tool calls and pending approvals in scope.
        let store = BotRunStore::new(pool.clone());
        let store_receipt = store
            .cancel_scope(CancelScopeCommand {
                scope: request.scope,
                actor_principal_id: request.actor_principal_id,
                failure_code: request.failure_code,
                failure_detail: request.failure_detail,
                occurred_at: request.occurred_at,
            })
            .await?;

        // 3. Re-signal any descendant run_ids or tool_call_ids discovered in SQLite.
        let mut discovered_run_ids: HashSet<String> = store_receipt
            .cancelled_runs
            .iter()
            .map(|r| r.run.run_id.as_str().to_owned())
            .collect();
        for run_id in &store_receipt.already_terminal_run_ids {
            discovered_run_ids.insert(run_id.as_str().to_owned());
        }
        let discovered_tc_ids: HashSet<String> = store_receipt
            .cancelled_tool_call_ids
            .iter()
            .cloned()
            .collect();
        let (extra_harnesses, extra_workers) =
            self.registry
                .signal_ids(&discovered_run_ids, &discovered_tc_ids, &reason);
        merge_unique_run_ids(&mut signalled_harnesses, extra_harnesses);
        merge_unique_strings(&mut signalled_workers, extra_workers);

        let cancelled_run_ids = store_receipt
            .cancelled_runs
            .iter()
            .map(|r| r.run.run_id.clone())
            .collect();
        Ok(RuntimeCancelOutcome {
            cancelled_run_ids,
            already_terminal_run_ids: store_receipt.already_terminal_run_ids.clone(),
            cancelled_tool_call_ids: store_receipt.cancelled_tool_call_ids.clone(),
            cancelled_approval_ids: store_receipt.cancelled_approval_ids.clone(),
            signalled_harness_run_ids: signalled_harnesses,
            signalled_worker_ids: signalled_workers,
            store_receipt,
        })
    }
}

impl RunCancellationHook for RuntimeCancellationHook {
    fn cancel_runtime_scope<'a>(
        &'a self,
        request: RuntimeCancelRequest,
    ) -> Pin<Box<dyn Future<Output = Result<RuntimeCancelOutcome, BotRunStoreError>> + Send + 'a>>
    {
        Box::pin(async move { self.cancel_scope(request).await })
    }
}

fn merge_unique_run_ids(target: &mut Vec<BotRunId>, incoming: Vec<BotRunId>) {
    for id in incoming {
        if !target.iter().any(|existing| existing == &id) {
            target.push(id);
        }
    }
}

fn merge_unique_strings(target: &mut Vec<String>, incoming: Vec<String>) {
    for item in incoming {
        if !target.iter().any(|existing| existing == &item) {
            target.push(item);
        }
    }
}

// ============================================================================
// Router state
// ============================================================================

#[derive(Clone)]
struct CachedIdempotentMutation {
    fingerprint: [u8; 32],
    response_json: serde_json::Value,
}

type PrincipalOperationKey = (&'static str, String);
type PrincipalRuntimeInFlightLocks = HashMap<PrincipalOperationKey, Arc<tokio::sync::Mutex<()>>>;

#[derive(Default)]
struct PrincipalIdempotencyBucket {
    order: VecDeque<PrincipalOperationKey>,
    entries: HashMap<PrincipalOperationKey, CachedIdempotentMutation>,
}

struct BoundedRuntimeIdempotencyMap {
    per_principal_cap: usize,
    max_tracked_principals: usize,
    principal_order: VecDeque<String>,
    principals: HashMap<String, PrincipalIdempotencyBucket>,
    in_flight_locks: HashMap<String, PrincipalRuntimeInFlightLocks>,
}

impl Default for BoundedRuntimeIdempotencyMap {
    fn default() -> Self {
        Self::with_per_principal_cap(MAX_IDEMPOTENCY_ENTRIES_PER_PRINCIPAL)
    }
}

impl BoundedRuntimeIdempotencyMap {
    fn with_per_principal_cap(cap: usize) -> Self {
        Self {
            per_principal_cap: cap.max(1),
            max_tracked_principals: MAX_TRACKED_PRINCIPALS,
            principal_order: VecDeque::new(),
            principals: HashMap::new(),
            in_flight_locks: HashMap::new(),
        }
    }

    fn principal_has_active_locks(&self, principal_id: &str) -> bool {
        self.in_flight_locks
            .get(principal_id)
            .is_some_and(|locks| locks.values().any(|lock| Arc::strong_count(lock) > 1))
    }

    fn touch_principal(&mut self, principal_id: &str) {
        if let Some(pos) = self.principal_order.iter().position(|p| p == principal_id) {
            self.principal_order.remove(pos);
        }
        self.principal_order.push_back(principal_id.to_owned());
    }

    fn evict_one_principal_if_full(&mut self, incoming_principal: &str) {
        if self.principals.contains_key(incoming_principal) {
            return;
        }
        while self.principals.len() >= self.max_tracked_principals {
            let victim_pos = self
                .principal_order
                .iter()
                .position(|p| {
                    !self.principal_has_active_locks(p)
                        && self.principals.get(p).is_none_or(|b| b.entries.is_empty())
                })
                .or_else(|| {
                    self.principal_order
                        .iter()
                        .position(|p| !self.principal_has_active_locks(p))
                })
                .or_else(|| (!self.principal_order.is_empty()).then_some(0));
            let Some(pos) = victim_pos else {
                break;
            };
            if let Some(victim) = self.principal_order.remove(pos) {
                self.principals.remove(&victim);
                if !self.principal_has_active_locks(&victim) {
                    self.in_flight_locks.remove(&victim);
                }
            }
        }
    }

    fn get(
        &self,
        principal_id: &str,
        operation: &'static str,
        key: &str,
    ) -> Option<&CachedIdempotentMutation> {
        let bucket = self.principals.get(principal_id)?;
        bucket.entries.get(&(operation, key.to_owned()))
    }

    fn key_lock(
        &mut self,
        principal_id: &str,
        operation: &'static str,
        key: &str,
    ) -> Arc<tokio::sync::Mutex<()>> {
        if self.in_flight_locks.len() >= self.max_tracked_principals
            && !self.in_flight_locks.contains_key(principal_id)
        {
            self.in_flight_locks.retain(|_, locks| {
                locks.retain(|_, lock| Arc::strong_count(lock) > 1);
                !locks.is_empty()
            });
        }
        let principal_locks = self
            .in_flight_locks
            .entry(principal_id.to_owned())
            .or_default();
        let op_key = (operation, key.to_owned());
        if principal_locks.len() >= self.per_principal_cap && !principal_locks.contains_key(&op_key)
        {
            principal_locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        Arc::clone(
            principal_locks
                .entry(op_key)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    fn prune_idle_lock(&mut self, principal_id: &str, op_key: &PrincipalOperationKey) {
        let remove_principal = if let Some(locks) = self.in_flight_locks.get_mut(principal_id) {
            let remove_op = locks
                .get(op_key)
                .is_some_and(|lock| Arc::strong_count(lock) == 1);
            if remove_op {
                locks.remove(op_key);
            }
            locks.is_empty()
        } else {
            false
        };
        if remove_principal {
            self.in_flight_locks.remove(principal_id);
        }
    }

    fn insert(
        &mut self,
        principal_id: String,
        operation: &'static str,
        key: String,
        entry: CachedIdempotentMutation,
    ) {
        self.evict_one_principal_if_full(&principal_id);
        self.touch_principal(&principal_id);
        let bucket = self.principals.entry(principal_id).or_default();
        let op_key = (operation, key);
        if !bucket.entries.contains_key(&op_key) {
            while bucket.entries.len() >= self.per_principal_cap {
                let Some(oldest) = bucket.order.pop_front() else {
                    break;
                };
                bucket.entries.remove(&oldest);
            }
            bucket.order.push_back(op_key.clone());
        }
        bucket.entries.insert(op_key, entry);
    }
}

struct RuntimeIdempotencyLockGuard {
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    cache: IdempotencyCache,
    principal_id: String,
    op_key: PrincipalOperationKey,
}

impl Drop for RuntimeIdempotencyLockGuard {
    fn drop(&mut self) {
        self.guard.take();
        if let Ok(mut map) = self.cache.lock() {
            map.prune_idle_lock(&self.principal_id, &self.op_key);
        }
    }
}

type IdempotencyCache = Arc<Mutex<BoundedRuntimeIdempotencyMap>>;

/// Shared state for `/api/v1/bots*`, `/api/v1/rooms/{room_id}/runs*`,
/// `/api/v1/tools*`, and `/api/v1/rooms/{room_id}/tool-calls/{tool_call_id}`.
#[derive(Clone)]
pub struct RuntimeRoutesState {
    auth: AuthState,
    pool: Option<SqlitePool>,
    cancellation: RuntimeCancellationRegistry,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    idempotency: IdempotencyCache,
}

impl RuntimeRoutesState {
    pub fn new(auth: AuthState, pool: Option<SqlitePool>) -> Self {
        Self::with_cancellation(auth, pool, RuntimeCancellationRegistry::new())
    }

    pub fn with_cancellation(
        auth: AuthState,
        pool: Option<SqlitePool>,
        cancellation: RuntimeCancellationRegistry,
    ) -> Self {
        Self {
            auth,
            pool,
            cancellation,
            clock: Arc::new(|| DateTime::<Utc>::from(std::time::SystemTime::now())),
            idempotency: Arc::new(Mutex::new(BoundedRuntimeIdempotencyMap::default())),
        }
    }

    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// Overrides the per-principal idempotency cache bound (minimum 1).
    pub fn with_idempotency_cap_per_principal(mut self, cap: usize) -> Self {
        self.idempotency = Arc::new(Mutex::new(
            BoundedRuntimeIdempotencyMap::with_per_principal_cap(cap),
        ));
        self
    }

    /// Returns the number of tracked principals in the runtime idempotency cache.
    pub fn idempotency_tracked_principals_len(&self) -> usize {
        self.idempotency
            .lock()
            .map(|guard| guard.principals.len())
            .unwrap_or(0)
    }

    /// Returns the number of non-empty principal lock buckets in the runtime idempotency cache.
    pub fn idempotency_in_flight_lock_buckets_len(&self) -> usize {
        self.idempotency
            .lock()
            .map(|guard| guard.in_flight_locks.len())
            .unwrap_or(0)
    }

    /// Clones this shared state with a different principal [`AuthState`] while
    /// preserving the shared per-principal idempotency cache and cancellation registry.
    pub fn with_auth(&self, auth: AuthState) -> Self {
        let mut cloned = self.clone();
        cloned.auth = auth;
        cloned
    }

    pub fn cancellation_hook(&self) -> RuntimeCancellationHook {
        RuntimeCancellationHook::new(self.pool.clone(), self.cancellation.clone())
    }

    pub fn cancellation_registry(&self) -> &RuntimeCancellationRegistry {
        &self.cancellation
    }

    fn now_utc_string(&self) -> String {
        (self.clock)().to_rfc3339_opts(SecondsFormat::Secs, true)
    }

    async fn acquire_idempotency_lock(
        &self,
        principal_id: &PrincipalId,
        operation: &'static str,
        key: &IdempotencyKey,
    ) -> Option<RuntimeIdempotencyLockGuard> {
        let lock = {
            let mut guard = self.idempotency.lock().ok()?;
            guard.key_lock(principal_id.as_str(), operation, key.as_str())
        };
        let owned = lock.lock_owned().await;
        Some(RuntimeIdempotencyLockGuard {
            guard: Some(owned),
            cache: Arc::clone(&self.idempotency),
            principal_id: principal_id.as_str().to_owned(),
            op_key: (operation, key.as_str().to_owned()),
        })
    }

    #[allow(clippy::result_large_err)]
    fn check_idempotency(
        &self,
        principal_id: &PrincipalId,
        operation: &'static str,
        key: &IdempotencyKey,
        fingerprint: &[u8; 32],
        instance: &str,
    ) -> Result<Option<serde_json::Value>, Response> {
        let Ok(guard) = self.idempotency.lock() else {
            return Err(internal_with_headers(instance));
        };
        if let Some(entry) = guard.get(principal_id.as_str(), operation, key.as_str()) {
            if &entry.fingerprint == fingerprint {
                return Ok(Some(entry.response_json.clone()));
            }
            return Err(runtime_conflict_response(
                RuntimeConflictCode::ConflictingIdempotencyKey,
                instance,
            ));
        }
        Ok(None)
    }

    fn record_idempotency(
        &self,
        principal_id: &PrincipalId,
        operation: &'static str,
        key: &IdempotencyKey,
        fingerprint: [u8; 32],
        response_json: serde_json::Value,
    ) {
        if let Ok(mut guard) = self.idempotency.lock() {
            guard.insert(
                principal_id.as_str().to_owned(),
                operation,
                key.as_str().to_owned(),
                CachedIdempotentMutation {
                    fingerprint,
                    response_json,
                },
            );
        }
    }
}

/// Builds the authenticated, loopback-guarded `/api/v1` runtime router for
/// bots, room runs, tool manifests, and sanitized tool-call receipts.
///
/// Intentionally does **not** register `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel`
/// (owned by `terminalq-02-rooms`); callers wire [`RuntimeRoutesState::cancellation_hook`]
/// into that route instead.
pub fn router(state: RuntimeRoutesState) -> Router {
    Router::new()
        .route(BOTS_PATH, get(list_bots).post(create_bot))
        .route(BOT_ITEM_PATH, get(get_bot).patch(update_bot))
        .route(ROOM_RUNS_PATH, get(list_room_runs))
        .route(ROOM_RUN_ITEM_PATH, get(get_room_run))
        .route(TOOLS_PATH, get(list_tools).post(create_tool))
        .route(
            TOOL_VERSION_ITEM_PATH,
            get(get_tool_version).patch(update_tool_version),
        )
        .route(ROOM_TOOL_CALL_ITEM_PATH, get(get_room_tool_call))
        .layer(middleware::from_fn(enforce_runtime_request_safety))
        .with_state(state)
}

async fn enforce_runtime_request_safety(request: Request, next: Next) -> Response {
    let instance = safe_runtime_instance(request.uri().path());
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

fn safe_runtime_instance(path: &str) -> String {
    if matches!(path, BOTS_PATH | TOOLS_PATH) {
        return path.to_owned();
    }
    if let Some(bot_id) = path.strip_prefix("/api/v1/bots/") {
        if !bot_id.contains('/') && is_contract_identifier(bot_id) {
            return format!("/api/v1/bots/{bot_id}");
        }
        return FALLBACK_RUNTIME_INSTANCE.to_owned();
    }
    if let Some(rest) = path.strip_prefix("/api/v1/tools/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() == 3
            && parts[1] == "versions"
            && ToolId::parse(parts[0]).is_ok()
            && ToolVersion::parse(parts[2]).is_ok()
        {
            return sanitize_problem_instance(path);
        }
        return FALLBACK_TOOL_VERSION_INSTANCE.to_owned();
    }
    if let Some(rest) = path.strip_prefix("/api/v1/rooms/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() >= 2 && routes::parse_contract_room_id(parts[0]).is_ok() {
            if parts.len() == 2 && parts[1] == "runs" {
                return format!("/api/v1/rooms/{}/runs", parts[0]);
            }
            if parts.len() == 3 && parts[1] == "runs" && is_contract_identifier(parts[2]) {
                return sanitize_problem_instance(path);
            }
            if parts.len() == 3 && parts[1] == "tool-calls" && is_contract_identifier(parts[2]) {
                return sanitize_problem_instance(path);
            }
        }
        if rest.contains("/tool-calls/") {
            return FALLBACK_ROOM_TOOL_CALL_INSTANCE.to_owned();
        }
        return FALLBACK_ROOM_RUNS_INSTANCE.to_owned();
    }
    FALLBACK_RUNTIME_INSTANCE.to_owned()
}

// ============================================================================
// Wire request/response schemas matching contracts/openapi.yaml
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BotListResponse {
    items: Vec<BotSummaryRecord>,
    room_id: Option<String>,
    next_cursor: Option<String>,
    total: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct BotCreateWireRequest {
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    bot_id: Option<String>,
    display_name: String,
    role: String,
    instructions: String,
    instructions_summary: String,
    harness_id: String,
    model_selection: ModelSelectionRecord,
    declared_capabilities: Vec<String>,
    required_tools: Vec<String>,
    supported_output_types: Vec<String>,
    processing_policy: ProcessingPolicyRecord,
    idempotency_key: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct BotUpdateWireRequest {
    expected_version: u32,
    expected_revision: u64,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    display_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    role: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    instructions: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    instructions_summary: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    harness_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_model_selection")]
    model_selection: Option<ModelSelectionRecord>,
    #[serde(default, deserialize_with = "deserialize_non_null_string_vec")]
    declared_capabilities: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_string_vec")]
    required_tools: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_string_vec")]
    supported_output_types: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_processing_policy")]
    processing_policy: Option<ProcessingPolicyRecord>,
    idempotency_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WatermarkWire {
    event_seq: u64,
    captured_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextTruncationReceiptWire {
    input_cutoff_seq: u64,
    policy_revision: u64,
    bot_instructions_version: u32,
    included_ref_count: u64,
    omitted_ref_count: u64,
    included_refs: Vec<String>,
    omitted_refs: Vec<String>,
    truncated: bool,
    untrusted_evidence_fenced: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeBotRunWire {
    run_id: String,
    turn_id: String,
    room_id: String,
    bot_id: String,
    bot_version: u32,
    bot_principal_id: String,
    parent_run_id: Option<String>,
    root_run_id: String,
    status: String,
    revision: u64,
    execution_generation: u64,
    execution_mode: ExecutionMode,
    selected_harness_id: String,
    actual_harness_id: Option<String>,
    selected_model_id: String,
    actual_model_id: Option<String>,
    destination: ProcessingDestinationRecord,
    policy_revision: u64,
    budget: TurnBudgetSnapshot,
    has_uncertain_external_effect: bool,
    completion_outcome: Option<CompletionOutcome>,
    contribution_id: Option<String>,
    failure_code: Option<String>,
    failure_detail: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
    created_at: String,
    updated_at: String,
}

impl From<BotRunRecord> for RuntimeBotRunWire {
    fn from(record: BotRunRecord) -> Self {
        Self {
            run_id: record.run_id.as_str().to_owned(),
            turn_id: record.turn_id.as_str().to_owned(),
            room_id: record.room_id.as_str().to_owned(),
            bot_id: record.bot_id.as_str().to_owned(),
            bot_version: record.bot_version.get(),
            bot_principal_id: record.bot_principal_id.as_str().to_owned(),
            parent_run_id: record.parent_run_id.map(|id| id.as_str().to_owned()),
            root_run_id: record.root_run_id.as_str().to_owned(),
            status: record.status.as_str().to_owned(),
            revision: record.revision.get(),
            execution_generation: record.execution_generation.get(),
            execution_mode: record.execution_mode,
            selected_harness_id: record.selected_harness_id.as_str().to_owned(),
            actual_harness_id: record.actual_harness_id.map(|id| id.as_str().to_owned()),
            selected_model_id: record.selected_model_id,
            actual_model_id: record.actual_model_id,
            destination: record.destination,
            policy_revision: record.policy_revision.get(),
            budget: record.budget,
            has_uncertain_external_effect: record.has_uncertain_external_effect,
            completion_outcome: record.completion_outcome,
            contribution_id: record.contribution_id.map(|id| id.as_str().to_owned()),
            failure_code: record.failure_code,
            failure_detail: record.failure_detail,
            started_at: record.started_at,
            completed_at: record.completed_at,
            created_at: record.created_at,
            updated_at: record.updated_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeBotRunListResponse {
    room_id: String,
    items: Vec<RuntimeBotRunWire>,
    next_cursor: Option<String>,
    total: u64,
    watermark: WatermarkWire,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeBotRunDetailResponse {
    run: RuntimeBotRunWire,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_receipt: Option<ContextTruncationReceiptWire>,
    tool_receipts: Vec<ToolCallReceiptRecord>,
    approvals: Vec<ApprovalRecord>,
    watermark: WatermarkWire,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolResourceLimitsWire {
    pub max_cpu_millis: u32,
    pub max_memory_mib: u32,
    pub max_pids: u32,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
    pub network_egress: String,
    pub read_only_root_fs: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolManifestWire {
    pub tool_id: String,
    pub version: String,
    pub revision: u64,
    pub status: String,
    pub display_name: String,
    pub description: String,
    pub effect_class: String,
    pub required_scopes: Vec<String>,
    pub service_dependencies: Vec<String>,
    pub allowed_destinations: Vec<String>,
    pub approval_required: bool,
    pub input_schema_digest: String,
    pub output_schema_digest: String,
    pub input_schema_summary: String,
    pub output_schema_summary: String,
    pub resource_limits: ToolResourceLimitsWire,
    pub container_isolation_required: bool,
    pub approved_by_principal_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub disabled_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolManifestListResponse {
    items: Vec<ToolManifestWire>,
    next_cursor: Option<String>,
    total: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolManifestCreateWireRequest {
    tool_id: String,
    version: String,
    display_name: String,
    description: String,
    effect_class: String,
    required_scopes: Vec<String>,
    service_dependencies: Vec<String>,
    allowed_destinations: Vec<String>,
    approval_required: bool,
    input_schema_digest: String,
    output_schema_digest: String,
    input_schema_summary: String,
    output_schema_summary: String,
    resource_limits: ToolResourceLimitsWire,
    idempotency_key: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolVersionUpdateWireRequest {
    status: String,
    expected_revision: u64,
    #[serde(default)]
    reason: Option<String>,
    idempotency_key: String,
}

#[derive(sqlx::FromRow)]
struct ToolManifestRow {
    tool_id: String,
    version: String,
    revision: i64,
    status: String,
    display_name: String,
    description: String,
    effect_class: String,
    required_scopes_json: String,
    service_dependencies_json: String,
    allowed_destinations_json: String,
    approval_required: i64,
    input_schema_digest: String,
    output_schema_digest: String,
    input_schema_summary: String,
    output_schema_summary: String,
    resource_limits_json: String,
    container_isolation_required: i64,
    approved_by_principal_id: String,
    created_at: String,
    updated_at: String,
    disabled_at: Option<String>,
}

// ============================================================================
// Bot handlers (/api/v1/bots, /api/v1/bots/{bot_id})
// ============================================================================

async fn list_bots(
    State(state): State<RuntimeRoutesState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let caller = match authenticate_runtime_caller(&state.auth, &headers, BOTS_PATH) {
        Ok(caller) => caller,
        Err(response) => return response,
    };

    let params = match parse_query_params(
        uri.query(),
        &["room_id", "status", "limit", "cursor"],
        BOTS_PATH,
    ) {
        Ok(params) => params,
        Err(response) => return response,
    };

    let room_id = match params.get("room_id").map(String::as_str) {
        Some(raw) => match routes::parse_contract_room_id(raw) {
            Ok(room_id) => Some(room_id),
            Err(()) => {
                return validation_response(
                    BOTS_PATH,
                    "room_id",
                    "invalid_identifier",
                    "Room identifier is invalid.",
                );
            }
        },
        None => None,
    };
    let status = match params.get("status").map(String::as_str) {
        Some(raw) => match BotLifecycleStatus::parse(raw) {
            Some(status) => Some(status),
            None => {
                return validation_response(
                    BOTS_PATH,
                    "status",
                    "invalid_enum",
                    "Bot status must be active or disabled.",
                );
            }
        },
        None => None,
    };
    let limit = match parse_limit_param(params.get("limit").map(String::as_str), BOTS_PATH) {
        Ok(limit) => limit,
        Err(response) => return response,
    };
    let offset = match parse_offset_cursor(params.get("cursor").map(String::as_str), BOTS_PATH) {
        Ok(offset) => offset,
        Err(response) => return response,
    };

    let Some(pool) = state.pool.as_ref() else {
        return unavailable_response(BOTS_PATH);
    };

    if let Some(ref room_id) = room_id {
        if let Err(resp) =
            ensure_room_member_authorized(pool, &caller.principal_id, room_id, BOTS_PATH).await
        {
            return resp;
        }
    }

    let store = RuntimeBotStore::new(pool.clone());
    let all = match store
        .list_bots(ListBotsFilter {
            room_id: room_id.clone(),
            status,
        })
        .await
    {
        Ok(items) => items,
        Err(err) => return bot_store_error_response(BOTS_PATH, err),
    };

    let total = u64::try_from(all.len()).unwrap_or(u64::MAX);
    let page: Vec<BotSummaryRecord> = all.into_iter().skip(offset).take(limit).collect();
    let next_offset = offset.saturating_add(page.len());
    let next_cursor = if (next_offset as u64) < total {
        Some(format!("off_{next_offset}"))
    } else {
        None
    };

    json_no_store(
        StatusCode::OK,
        BotListResponse {
            items: page,
            room_id: room_id.map(|id| id.as_str().to_owned()),
            next_cursor,
            total,
        },
    )
}

async fn create_bot(
    State(state): State<RuntimeRoutesState>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let caller = match authenticate_runtime_caller(&state.auth, &headers, BOTS_PATH) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if !caller.is_operator() {
        return forbidden_response(ForbiddenCode::Forbidden, BOTS_PATH);
    }
    if uri.query().is_some() {
        return validation_response(
            BOTS_PATH,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }

    let req: BotCreateWireRequest = match parse_strict_json_body(&headers, body, BOTS_PATH) {
        Ok(req) => req,
        Err(response) => return response,
    };

    let mut errors = Vec::new();
    let idempotency_key = parse_idempotency_key(&req.idempotency_key, &mut errors);
    let explicit_bot_id = match req.bot_id.as_deref() {
        Some(raw) => match parse_contract_bot_id(raw) {
            Ok(id) => Some(id),
            Err(()) => {
                errors.push(ProblemFieldError::sanitized(
                    "bot_id",
                    "invalid_identifier",
                    "Bot identifier is invalid.",
                ));
                None
            }
        },
        None => None,
    };
    let harness_id = match HarnessId::parse(&req.harness_id) {
        Ok(id) => Some(id),
        Err(_) => {
            errors.push(ProblemFieldError::sanitized(
                "harness_id",
                "invalid_identifier",
                "Harness identifier must be a lowercase runtime slug.",
            ));
            None
        }
    };
    let model_selection = match ModelSelection::new(
        req.model_selection.provider_alias.clone(),
        req.model_selection.model_id.clone(),
    ) {
        Ok(sel) => Some(sel),
        Err(_) => {
            errors.push(ProblemFieldError::sanitized(
                "model_selection",
                "invalid_value",
                "Model selection requires non-blank provider_alias and model_id.",
            ));
            None
        }
    };
    let declared_capabilities = parse_unique_capabilities(
        &req.declared_capabilities,
        "declared_capabilities",
        &mut errors,
    );
    let required_tools = parse_unique_tool_ids(&req.required_tools, "required_tools", &mut errors);
    let supported_output_types = parse_unique_output_types(
        &req.supported_output_types,
        "supported_output_types",
        &mut errors,
    );
    if !req.processing_policy.paid_api_disabled_in_v1 || req.processing_policy.paid_api_opt_in {
        errors.push(ProblemFieldError::sanitized(
            "processing_policy",
            "paid_api_disabled",
            "Paid API processing is disabled in v1.",
        ));
    }
    if req.processing_policy.normalized().is_err() {
        errors.push(ProblemFieldError::sanitized(
            "processing_policy",
            "invalid_policy",
            "Processing policy is invalid or violates v1 local-first constraints.",
        ));
    }
    if !errors.is_empty() {
        return validation_errors_response(BOTS_PATH, errors);
    }

    let idempotency_key = idempotency_key.expect("validated");
    let _idem_guard = state
        .acquire_idempotency_lock(&caller.principal_id, "bots_create", &idempotency_key)
        .await;
    let fingerprint = fingerprint_bot_create(&req);
    if let Some(replayed) = match state.check_idempotency(
        &caller.principal_id,
        "bots_create",
        &idempotency_key,
        &fingerprint,
        BOTS_PATH,
    ) {
        Ok(val) => val,
        Err(resp) => return resp,
    } {
        return json_no_store(StatusCode::CREATED, replayed);
    }

    let Some(pool) = state.pool.as_ref() else {
        return unavailable_response(BOTS_PATH);
    };

    let bot_id = match explicit_bot_id {
        Some(id) => id,
        None => derive_bot_id(&caller.principal_id, &idempotency_key),
    };

    let store = RuntimeBotStore::new(pool.clone());
    let detail = match store
        .register_bot(RegisterBotCommand {
            bot_id,
            principal_id: None,
            operator_principal_id: caller.principal_id.clone(),
            display_name: req.display_name,
            role: req.role,
            instructions: req.instructions,
            instructions_summary: req.instructions_summary,
            harness_id: harness_id.expect("validated"),
            model_selection: model_selection.expect("validated"),
            declared_capabilities: declared_capabilities.expect("validated"),
            required_tools: required_tools.expect("validated"),
            supported_output_types: supported_output_types.expect("validated"),
            processing_policy: req.processing_policy,
            occurred_at: state.now_utc_string(),
        })
        .await
    {
        Ok(detail) => detail,
        Err(err) => return bot_store_error_response(BOTS_PATH, err),
    };

    if let Ok(value) = serde_json::to_value(&detail) {
        state.record_idempotency(
            &caller.principal_id,
            "bots_create",
            &idempotency_key,
            fingerprint,
            value,
        );
    }

    json_no_store(StatusCode::CREATED, detail)
}

async fn get_bot(
    State(state): State<RuntimeRoutesState>,
    uri: Uri,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Response {
    let caller = match authenticate_runtime_caller(&state.auth, &headers, BOTS_PATH) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    let (bot_id, instance) = match parse_bot_path(path) {
        Ok(pair) => pair,
        Err(response) => return response,
    };

    let params = match parse_query_params(uri.query(), &["room_id"], &instance) {
        Ok(params) => params,
        Err(response) => return response,
    };
    let room_id = match params.get("room_id").map(String::as_str) {
        Some(raw) => match routes::parse_contract_room_id(raw) {
            Ok(room_id) => Some(room_id),
            Err(()) => {
                return validation_response(
                    &instance,
                    "room_id",
                    "invalid_identifier",
                    "Room identifier is invalid.",
                );
            }
        },
        None => None,
    };

    let Some(pool) = state.pool.as_ref() else {
        return unavailable_response(&instance);
    };

    if let Some(ref room_id) = room_id {
        if let Err(resp) =
            ensure_room_member_authorized(pool, &caller.principal_id, room_id, &instance).await
        {
            return resp;
        }
    }

    let store = RuntimeBotStore::new(pool.clone());
    match store.get_bot_detail(&bot_id, room_id.as_ref()).await {
        Ok(detail) => json_no_store(StatusCode::OK, detail),
        Err(err) => bot_store_error_response(&instance, err),
    }
}

async fn update_bot(
    State(state): State<RuntimeRoutesState>,
    uri: Uri,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let caller = match authenticate_runtime_caller(&state.auth, &headers, BOTS_PATH) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    let (bot_id, instance) = match parse_bot_path(path) {
        Ok(pair) => pair,
        Err(response) => return response,
    };
    if !caller.is_operator() {
        return forbidden_response(ForbiddenCode::Forbidden, &instance);
    }
    if uri.query().is_some() {
        return validation_response(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }

    let req: BotUpdateWireRequest = match parse_strict_json_body(&headers, body, &instance) {
        Ok(req) => req,
        Err(response) => return response,
    };

    let mut errors = Vec::new();
    let idempotency_key = parse_idempotency_key(&req.idempotency_key, &mut errors);
    let expected_version = match BotVersion::new(req.expected_version) {
        Ok(v) => Some(v),
        Err(_) => {
            errors.push(ProblemFieldError::sanitized(
                "expected_version",
                "out_of_range",
                "Expected version must be at least 1.",
            ));
            None
        }
    };
    let expected_revision = match Revision::new(req.expected_revision) {
        Ok(r) if r.get() >= 1 => Some(r),
        _ => {
            errors.push(ProblemFieldError::sanitized(
                "expected_revision",
                "out_of_range",
                "Expected revision must be at least 1.",
            ));
            None
        }
    };
    let requested_status = match req.status.as_deref() {
        Some(raw) => match BotLifecycleStatus::parse(raw) {
            Some(status) => Some(status),
            None => {
                errors.push(ProblemFieldError::sanitized(
                    "status",
                    "invalid_enum",
                    "Bot status must be active or disabled.",
                ));
                None
            }
        },
        None => None,
    };

    let has_definition_update = req.display_name.is_some()
        || req.role.is_some()
        || req.instructions.is_some()
        || req.instructions_summary.is_some()
        || req.harness_id.is_some()
        || req.model_selection.is_some()
        || req.declared_capabilities.is_some()
        || req.required_tools.is_some()
        || req.supported_output_types.is_some()
        || req.processing_policy.is_some();

    if !has_definition_update && req.status.is_none() {
        errors.push(ProblemFieldError::sanitized(
            "$body",
            "empty_update",
            "At least one updatable field or status must be provided.",
        ));
    }

    let parsed_harness = match req.harness_id.as_deref() {
        Some(raw) => match HarnessId::parse(raw) {
            Ok(id) => Some(id),
            Err(_) => {
                errors.push(ProblemFieldError::sanitized(
                    "harness_id",
                    "invalid_identifier",
                    "Harness identifier must be a lowercase runtime slug.",
                ));
                None
            }
        },
        None => None,
    };
    let parsed_model = match req.model_selection.as_ref() {
        Some(sel) => match ModelSelection::new(sel.provider_alias.clone(), sel.model_id.clone()) {
            Ok(ms) => Some(ms),
            Err(_) => {
                errors.push(ProblemFieldError::sanitized(
                    "model_selection",
                    "invalid_value",
                    "Model selection requires non-blank provider_alias and model_id.",
                ));
                None
            }
        },
        None => None,
    };
    let parsed_caps = match req.declared_capabilities.as_deref() {
        Some(caps) => parse_unique_capabilities(caps, "declared_capabilities", &mut errors),
        None => None,
    };
    let parsed_tools = match req.required_tools.as_deref() {
        Some(tools) => parse_unique_tool_ids(tools, "required_tools", &mut errors),
        None => None,
    };
    let parsed_outputs = match req.supported_output_types.as_deref() {
        Some(outputs) => parse_unique_output_types(outputs, "supported_output_types", &mut errors),
        None => None,
    };
    if let Some(ref policy) = req.processing_policy {
        if !policy.paid_api_disabled_in_v1 || policy.paid_api_opt_in {
            errors.push(ProblemFieldError::sanitized(
                "processing_policy",
                "paid_api_disabled",
                "Paid API processing is disabled in v1.",
            ));
        }
        if policy.normalized().is_err() {
            errors.push(ProblemFieldError::sanitized(
                "processing_policy",
                "invalid_policy",
                "Processing policy is invalid or violates v1 local-first constraints.",
            ));
        }
    }
    if !errors.is_empty() {
        return validation_errors_response(&instance, errors);
    }

    let idempotency_key = idempotency_key.expect("validated");
    let expected_version = expected_version.expect("validated");
    let expected_revision = expected_revision.expect("validated");
    let _idem_guard = state
        .acquire_idempotency_lock(&caller.principal_id, "bot_update", &idempotency_key)
        .await;
    let fingerprint = fingerprint_bot_update(bot_id.as_str(), &req);
    if let Some(replayed) = match state.check_idempotency(
        &caller.principal_id,
        "bot_update",
        &idempotency_key,
        &fingerprint,
        &instance,
    ) {
        Ok(val) => val,
        Err(resp) => return resp,
    } {
        return json_no_store(StatusCode::OK, replayed);
    }

    let Some(pool) = state.pool.as_ref() else {
        return unavailable_response(&instance);
    };
    let store = RuntimeBotStore::new(pool.clone());
    let now = state.now_utc_string();

    let detail = if has_definition_update {
        let current = match store.get_bot_detail(&bot_id, None).await {
            Ok(detail) => detail,
            Err(err) => return bot_store_error_response(&instance, err),
        };
        let def = current.bot.definition;
        let current_version = match BotVersion::new(current.bot.current_version) {
            Ok(v) => v,
            Err(_) => return internal_with_headers(&instance),
        };
        let instructions = match req.instructions {
            Some(explicit) => explicit,
            None => match store
                .get_bot_version_instructions(&bot_id, current_version)
                .await
            {
                Ok(existing) => existing,
                Err(err) => return bot_store_error_response(&instance, err),
            },
        };
        let harness_id = match parsed_harness {
            Some(id) => id,
            None => match HarnessId::parse(&def.harness_id) {
                Ok(id) => id,
                Err(_) => return internal_with_headers(&instance),
            },
        };
        let model_selection = match parsed_model {
            Some(ms) => ms,
            None => match ModelSelection::new(
                def.model_selection.provider_alias.clone(),
                def.model_selection.model_id.clone(),
            ) {
                Ok(ms) => ms,
                Err(_) => return internal_with_headers(&instance),
            },
        };
        let declared_capabilities = match parsed_caps {
            Some(caps) => caps,
            None => match def.parsed_declared_capabilities() {
                Ok(caps) => caps,
                Err(err) => return bot_store_error_response(&instance, err),
            },
        };
        let required_tools = match parsed_tools {
            Some(tools) => tools,
            None => match def.parsed_required_tools() {
                Ok(tools) => tools,
                Err(err) => return bot_store_error_response(&instance, err),
            },
        };
        let supported_output_types = match parsed_outputs {
            Some(outputs) => outputs,
            None => match def.parsed_output_types() {
                Ok(outputs) => outputs,
                Err(err) => return bot_store_error_response(&instance, err),
            },
        };

        let published = match store
            .publish_bot_version(PublishBotVersionCommand {
                bot_id: bot_id.clone(),
                operator_principal_id: caller.principal_id.clone(),
                expected_version,
                expected_revision,
                target_version: None,
                display_name: req.display_name.unwrap_or(def.display_name),
                role: req.role.unwrap_or(def.role),
                instructions,
                instructions_summary: req.instructions_summary.unwrap_or(def.instructions_summary),
                harness_id,
                model_selection,
                declared_capabilities,
                required_tools,
                supported_output_types,
                processing_policy: req.processing_policy.unwrap_or(def.processing_policy),
                occurred_at: now.clone(),
            })
            .await
        {
            Ok(detail) => detail,
            Err(err) => return bot_store_error_response(&instance, err),
        };

        if let Some(status) = requested_status {
            if status != published.bot.status {
                let next_rev = match Revision::new(published.bot.revision) {
                    Ok(r) => r,
                    Err(_) => return internal_with_headers(&instance),
                };
                let next_ver = match BotVersion::new(published.bot.current_version) {
                    Ok(v) => v,
                    Err(_) => return internal_with_headers(&instance),
                };
                if let Err(err) = store
                    .set_bot_status(SetBotStatusCommand {
                        bot_id: bot_id.clone(),
                        operator_principal_id: caller.principal_id.clone(),
                        status,
                        expected_revision: next_rev,
                        expected_version: Some(next_ver),
                        reason: None,
                        occurred_at: now,
                    })
                    .await
                {
                    return bot_store_error_response(&instance, err);
                }
                match store.get_bot_detail(&bot_id, None).await {
                    Ok(detail) => detail,
                    Err(err) => return bot_store_error_response(&instance, err),
                }
            } else {
                published
            }
        } else {
            published
        }
    } else {
        let status = requested_status.expect("validated above");
        if let Err(err) = store
            .set_bot_status(SetBotStatusCommand {
                bot_id: bot_id.clone(),
                operator_principal_id: caller.principal_id.clone(),
                status,
                expected_revision,
                expected_version: Some(expected_version),
                reason: None,
                occurred_at: now,
            })
            .await
        {
            return bot_store_error_response(&instance, err);
        }
        match store.get_bot_detail(&bot_id, None).await {
            Ok(detail) => detail,
            Err(err) => return bot_store_error_response(&instance, err),
        }
    };

    if let Ok(value) = serde_json::to_value(&detail) {
        state.record_idempotency(
            &caller.principal_id,
            "bot_update",
            &idempotency_key,
            fingerprint,
            value,
        );
    }

    json_no_store(StatusCode::OK, detail)
}

// ============================================================================
// Room Runs handlers (/api/v1/rooms/{room_id}/runs, /api/v1/rooms/{room_id}/runs/{run_id})
// ============================================================================

async fn list_room_runs(
    State(state): State<RuntimeRoutesState>,
    uri: Uri,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Response {
    let caller =
        match authenticate_runtime_caller(&state.auth, &headers, FALLBACK_ROOM_RUNS_INSTANCE) {
            Ok(caller) => caller,
            Err(response) => return response,
        };
    let (room_id, instance) = match parse_room_path_simple(path, "runs") {
        Ok(pair) => pair,
        Err(response) => return response,
    };

    let params = match parse_query_params(
        uri.query(),
        &["turn_id", "bot_id", "status", "limit", "cursor"],
        &instance,
    ) {
        Ok(params) => params,
        Err(response) => return response,
    };

    let turn_filter = match params.get("turn_id").map(String::as_str) {
        Some(raw) => match parse_contract_turn_id(raw) {
            Ok(id) => Some(id),
            Err(()) => {
                return validation_response(
                    &instance,
                    "turn_id",
                    "invalid_identifier",
                    "Turn identifier is invalid.",
                );
            }
        },
        None => None,
    };
    let bot_filter = match params.get("bot_id").map(String::as_str) {
        Some(raw) => match parse_contract_bot_id(raw) {
            Ok(id) => Some(id),
            Err(()) => {
                return validation_response(
                    &instance,
                    "bot_id",
                    "invalid_identifier",
                    "Bot identifier is invalid.",
                );
            }
        },
        None => None,
    };
    let status_filter = match params.get("status").map(String::as_str) {
        Some(raw) => match parse_bot_run_state(raw) {
            Some(status) => Some(status),
            None => {
                return validation_response(
                    &instance,
                    "status",
                    "invalid_enum",
                    "Runtime bot run status is invalid.",
                );
            }
        },
        None => None,
    };
    let limit = match parse_limit_param(params.get("limit").map(String::as_str), &instance) {
        Ok(limit) => limit,
        Err(response) => return response,
    };
    let offset = match parse_offset_cursor(params.get("cursor").map(String::as_str), &instance) {
        Ok(offset) => offset,
        Err(response) => return response,
    };

    let Some(pool) = state.pool.as_ref() else {
        return unavailable_response(&instance);
    };

    if let Err(resp) =
        ensure_room_member_authorized(pool, &caller.principal_id, &room_id, &instance).await
    {
        return resp;
    }

    let run_store = BotRunStore::new(pool.clone());
    let mut runs = match run_store.list_room_runs(&room_id, status_filter).await {
        Ok(runs) => runs,
        Err(err) => return bot_run_store_error_response(&instance, err),
    };
    if let Some(ref turn_id) = turn_filter {
        runs.retain(|run| &run.turn_id == turn_id);
    }
    if let Some(ref bot_id) = bot_filter {
        runs.retain(|run| &run.bot_id == bot_id);
    }

    let total = u64::try_from(runs.len()).unwrap_or(u64::MAX);
    let page: Vec<RuntimeBotRunWire> = runs
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(RuntimeBotRunWire::from)
        .collect();
    let next_offset = offset.saturating_add(page.len());
    let next_cursor = if (next_offset as u64) < total {
        Some(format!("off_{next_offset}"))
    } else {
        None
    };

    let watermark = match read_room_watermark(pool, &room_id, state.now_utc_string()).await {
        Ok(watermark) => watermark,
        Err(_) => return unavailable_response(&instance),
    };

    json_no_store(
        StatusCode::OK,
        RuntimeBotRunListResponse {
            room_id: room_id.as_str().to_owned(),
            items: page,
            next_cursor,
            total,
            watermark,
        },
    )
}

async fn get_room_run(
    State(state): State<RuntimeRoutesState>,
    uri: Uri,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let caller =
        match authenticate_runtime_caller(&state.auth, &headers, FALLBACK_ROOM_RUNS_INSTANCE) {
            Ok(caller) => caller,
            Err(response) => return response,
        };
    let (room_id, run_id, instance) = match parse_room_run_path(path) {
        Ok(tuple) => tuple,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return validation_response(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }

    let Some(pool) = state.pool.as_ref() else {
        return unavailable_response(&instance);
    };

    if let Err(resp) =
        ensure_room_member_authorized(pool, &caller.principal_id, &room_id, &instance).await
    {
        return resp;
    }

    let run_store = BotRunStore::new(pool.clone());
    let record = match run_store.get_run(&run_id).await {
        Ok(record) => record,
        Err(err) => return bot_run_store_error_response(&instance, err),
    };
    if record.room_id != room_id {
        return not_found_response(NotFoundCode::NotFound, &instance);
    }

    let context_receipt = match record.context_receipt_json.as_deref() {
        Some(raw) => match serde_json::from_str::<ContextTruncationReceiptWire>(raw) {
            Ok(parsed) => Some(parsed),
            Err(_) => return internal_with_headers(&instance),
        },
        None => None,
    };

    let tool_call_store = ToolCallStore::new(pool.clone());
    let mut tool_receipts = match tool_call_store.list_for_run(&room_id, &run_id).await {
        Ok(receipts) => receipts,
        Err(err) => return tool_call_store_error_response(&instance, err),
    };
    for receipt in &mut tool_receipts {
        if let Err(resp) = enforce_receipt_revocation_redaction(pool, receipt, &instance).await {
            return resp;
        }
    }

    // Only include personal approvals owned by the authenticated human caller.
    let approvals = if caller.is_bot {
        Vec::new()
    } else {
        let approval_store = ApprovalStore::new(pool.clone());
        match approval_store
            .list_personal_approvals(ListPersonalApprovalsQuery {
                principal_id: caller.principal_id.clone(),
                status: None,
                room_id: Some(room_id.clone()),
                limit: Some(MAX_LIST_LIMIT),
                cursor: None,
            })
            .await
        {
            Ok(ApprovalListRecord { items, .. }) => items
                .into_iter()
                .filter(|item| item.run_id == run_id.as_str())
                .collect(),
            Err(_) => Vec::new(),
        }
    };

    let watermark = match read_room_watermark(pool, &room_id, state.now_utc_string()).await {
        Ok(watermark) => watermark,
        Err(_) => return unavailable_response(&instance),
    };

    json_no_store(
        StatusCode::OK,
        RuntimeBotRunDetailResponse {
            run: RuntimeBotRunWire::from(record),
            context_receipt,
            tool_receipts,
            approvals,
            watermark,
        },
    )
}

// ============================================================================
// Tool Manifest handlers (/api/v1/tools, /api/v1/tools/{tool_id}/versions/{version})
// ============================================================================

async fn list_tools(
    State(state): State<RuntimeRoutesState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let _caller = match authenticate_runtime_caller(&state.auth, &headers, TOOLS_PATH) {
        Ok(caller) => caller,
        Err(response) => return response,
    };

    let params = match parse_query_params(
        uri.query(),
        &["status", "effect_class", "limit", "cursor"],
        TOOLS_PATH,
    ) {
        Ok(params) => params,
        Err(response) => return response,
    };

    let status_filter = match params.get("status").map(String::as_str) {
        Some(raw @ ("enabled" | "disabled")) => Some(raw),
        Some(_) => {
            return validation_response(
                TOOLS_PATH,
                "status",
                "invalid_enum",
                "Tool manifest status must be enabled or disabled.",
            );
        }
        None => None,
    };
    let effect_filter = match params.get("effect_class").map(String::as_str) {
        Some(raw @ ("read_only" | "derived_calculation")) => Some(raw),
        Some(_) => {
            return validation_response(
                TOOLS_PATH,
                "effect_class",
                "invalid_enum",
                "Tool effect_class must be read_only or derived_calculation.",
            );
        }
        None => None,
    };
    let limit = match parse_limit_param(params.get("limit").map(String::as_str), TOOLS_PATH) {
        Ok(limit) => limit,
        Err(response) => return response,
    };
    let offset = match parse_offset_cursor(params.get("cursor").map(String::as_str), TOOLS_PATH) {
        Ok(offset) => offset,
        Err(response) => return response,
    };

    let Some(pool) = state.pool.as_ref() else {
        return unavailable_response(TOOLS_PATH);
    };

    let rows: Vec<ToolManifestRow> = match sqlx::query_as(
        "SELECT tool_id, version, revision, status, display_name, description, effect_class,
                required_scopes_json, service_dependencies_json, allowed_destinations_json,
                approval_required, input_schema_digest, output_schema_digest,
                input_schema_summary, output_schema_summary, resource_limits_json,
                container_isolation_required, approved_by_principal_id, created_at,
                updated_at, disabled_at
         FROM tool_manifests
         WHERE (?1 IS NULL OR status = ?1)
           AND (?2 IS NULL OR effect_class = ?2)
         ORDER BY tool_id ASC, version ASC",
    )
    .bind(status_filter)
    .bind(effect_filter)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return unavailable_response(TOOLS_PATH),
    };

    let all: Vec<ToolManifestWire> = match rows
        .into_iter()
        .map(decode_tool_manifest_row)
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(items) => items,
        Err(_) => return internal_with_headers(TOOLS_PATH),
    };

    let total = u64::try_from(all.len()).unwrap_or(u64::MAX);
    let page: Vec<ToolManifestWire> = all.into_iter().skip(offset).take(limit).collect();
    let next_offset = offset.saturating_add(page.len());
    let next_cursor = if (next_offset as u64) < total {
        Some(format!("off_{next_offset}"))
    } else {
        None
    };

    json_no_store(
        StatusCode::OK,
        ToolManifestListResponse {
            items: page,
            next_cursor,
            total,
        },
    )
}

async fn create_tool(
    State(state): State<RuntimeRoutesState>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let caller = match authenticate_runtime_caller(&state.auth, &headers, TOOLS_PATH) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if !caller.is_operator() {
        return forbidden_response(ForbiddenCode::Forbidden, TOOLS_PATH);
    }
    if uri.query().is_some() {
        return validation_response(
            TOOLS_PATH,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }

    let req: ToolManifestCreateWireRequest =
        match parse_strict_json_body(&headers, body, TOOLS_PATH) {
            Ok(req) => req,
            Err(response) => return response,
        };

    let mut errors = Vec::new();
    let idempotency_key = parse_idempotency_key(&req.idempotency_key, &mut errors);
    let tool_id = match ToolId::parse(&req.tool_id) {
        Ok(id) => Some(id),
        Err(_) => {
            errors.push(ProblemFieldError::sanitized(
                "tool_id",
                "invalid_identifier",
                "Tool identifier must be a lowercase runtime slug.",
            ));
            None
        }
    };
    let tool_version = match ToolVersion::parse(&req.version) {
        Ok(v) => Some(v),
        Err(_) => {
            errors.push(ProblemFieldError::sanitized(
                "version",
                "invalid_tool_version",
                "Tool version format is invalid.",
            ));
            None
        }
    };
    validate_bounded_text(
        &req.display_name,
        "display_name",
        MAX_DISPLAY_NAME_LEN,
        &mut errors,
    );
    validate_bounded_text(
        &req.description,
        "description",
        MAX_DESCRIPTION_LEN,
        &mut errors,
    );
    if !matches!(
        req.effect_class.as_str(),
        "read_only" | "derived_calculation"
    ) {
        errors.push(ProblemFieldError::sanitized(
            "effect_class",
            "invalid_enum",
            "Tool effect_class must be read_only or derived_calculation.",
        ));
    }
    validate_unique_scopes(&req.required_scopes, &mut errors);
    validate_unique_slugs(
        &req.service_dependencies,
        "service_dependencies",
        false,
        &mut errors,
    );
    validate_unique_slugs(
        &req.allowed_destinations,
        "allowed_destinations",
        true,
        &mut errors,
    );
    if CanonicalArgsDigest::parse(&req.input_schema_digest).is_err() {
        errors.push(ProblemFieldError::sanitized(
            "input_schema_digest",
            "invalid_digest",
            "Input schema digest must be a 64-character lowercase SHA-256 hex string.",
        ));
    }
    if CanonicalArgsDigest::parse(&req.output_schema_digest).is_err() {
        errors.push(ProblemFieldError::sanitized(
            "output_schema_digest",
            "invalid_digest",
            "Output schema digest must be a 64-character lowercase SHA-256 hex string.",
        ));
    }
    validate_bounded_text(
        &req.input_schema_summary,
        "input_schema_summary",
        MAX_SCHEMA_SUMMARY_LEN,
        &mut errors,
    );
    validate_bounded_text(
        &req.output_schema_summary,
        "output_schema_summary",
        MAX_SCHEMA_SUMMARY_LEN,
        &mut errors,
    );
    validate_tool_resource_limits(&req.resource_limits, &mut errors);
    if !errors.is_empty() {
        return validation_errors_response(TOOLS_PATH, errors);
    }

    let idempotency_key = idempotency_key.expect("validated");
    let tool_id = tool_id.expect("validated");
    let tool_version = tool_version.expect("validated");
    let _idem_guard = state
        .acquire_idempotency_lock(&caller.principal_id, "tools_create", &idempotency_key)
        .await;
    let fingerprint = fingerprint_tool_create(&req);
    if let Some(replayed) = match state.check_idempotency(
        &caller.principal_id,
        "tools_create",
        &idempotency_key,
        &fingerprint,
        TOOLS_PATH,
    ) {
        Ok(val) => val,
        Err(resp) => return resp,
    } {
        return json_no_store(StatusCode::CREATED, replayed);
    }

    let Some(pool) = state.pool.as_ref() else {
        return unavailable_response(TOOLS_PATH);
    };

    let now = state.now_utc_string();
    let required_scopes_json = match serde_json::to_string(&req.required_scopes) {
        Ok(json) => json,
        Err(_) => return internal_with_headers(TOOLS_PATH),
    };
    let service_dependencies_json = match serde_json::to_string(&req.service_dependencies) {
        Ok(json) => json,
        Err(_) => return internal_with_headers(TOOLS_PATH),
    };
    let allowed_destinations_json = match serde_json::to_string(&req.allowed_destinations) {
        Ok(json) => json,
        Err(_) => return internal_with_headers(TOOLS_PATH),
    };
    let resource_limits_json = match serde_json::to_string(&req.resource_limits) {
        Ok(json) => json,
        Err(_) => return internal_with_headers(TOOLS_PATH),
    };

    let mut tx = match pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(_) => return unavailable_response(TOOLS_PATH),
    };

    let principal_kind: Option<String> =
        match sqlx::query_scalar("SELECT kind FROM principals WHERE id = ?")
            .bind(caller.principal_id.as_str())
            .fetch_optional(&mut *tx)
            .await
        {
            Ok(kind) => kind,
            Err(_) => return unavailable_response(TOOLS_PATH),
        };
    match principal_kind.as_deref() {
        Some("human") => {}
        _ => return forbidden_response(ForbiddenCode::Forbidden, TOOLS_PATH),
    }

    let exists: Option<i64> =
        match sqlx::query_scalar("SELECT 1 FROM tool_manifests WHERE tool_id = ? AND version = ?")
            .bind(tool_id.as_str())
            .bind(tool_version.as_str())
            .fetch_optional(&mut *tx)
            .await
        {
            Ok(val) => val,
            Err(_) => return unavailable_response(TOOLS_PATH),
        };
    if exists.is_some() {
        return runtime_conflict_response(RuntimeConflictCode::VersionAlreadyExists, TOOLS_PATH);
    }

    if sqlx::query(
        "INSERT INTO tool_manifests (
            tool_id, version, revision, status, display_name, description, effect_class,
            required_scopes_json, service_dependencies_json, allowed_destinations_json,
            approval_required, input_schema_digest, output_schema_digest,
            input_schema_summary, output_schema_summary, resource_limits_json,
            container_isolation_required, approved_by_principal_id, created_at,
            updated_at, disabled_at
         ) VALUES (?, ?, 1, 'enabled', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?, ?, NULL)",
    )
    .bind(tool_id.as_str())
    .bind(tool_version.as_str())
    .bind(&req.display_name)
    .bind(&req.description)
    .bind(&req.effect_class)
    .bind(&required_scopes_json)
    .bind(&service_dependencies_json)
    .bind(&allowed_destinations_json)
    .bind(i64::from(req.approval_required))
    .bind(&req.input_schema_digest)
    .bind(&req.output_schema_digest)
    .bind(&req.input_schema_summary)
    .bind(&req.output_schema_summary)
    .bind(&resource_limits_json)
    .bind(caller.principal_id.as_str())
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return unavailable_response(TOOLS_PATH);
    }

    if tx.commit().await.is_err() {
        return unavailable_response(TOOLS_PATH);
    }

    // Record redacted runtime audit event for manifest registration.
    let audit_store = RuntimeAuditStore::new(pool.clone());
    let _ = audit_store
        .append(RecordRuntimeAuditCommand {
            audit_event_id: None,
            room_id: None,
            principal_id: caller.principal_id.clone(),
            authorizer_principal_id: Some(caller.principal_id.clone()),
            bot_id: None,
            bot_version: None,
            run_id: None,
            execution_generation: None,
            tool_id: Some(tool_id.clone()),
            tool_version: Some(tool_version.clone()),
            tool_call_id: None,
            approval_id: None,
            action_kind: RuntimeAuditActionKind::ToolManifestRegistered,
            policy_decision: RuntimePolicyDecision::Allow,
            policy_revision: Revision::zero(),
            outcome_code: "tool_manifest_registered".to_owned(),
            outcome_summary: "Operator registered immutable versioned tool manifest.".to_owned(),
            occurred_at: now.clone(),
        })
        .await;

    let manifest = ToolManifestWire {
        tool_id: tool_id.as_str().to_owned(),
        version: tool_version.as_str().to_owned(),
        revision: 1,
        status: "enabled".to_owned(),
        display_name: req.display_name,
        description: req.description,
        effect_class: req.effect_class,
        required_scopes: req.required_scopes,
        service_dependencies: req.service_dependencies,
        allowed_destinations: req.allowed_destinations,
        approval_required: req.approval_required,
        input_schema_digest: req.input_schema_digest,
        output_schema_digest: req.output_schema_digest,
        input_schema_summary: req.input_schema_summary,
        output_schema_summary: req.output_schema_summary,
        resource_limits: req.resource_limits,
        container_isolation_required: true,
        approved_by_principal_id: caller.principal_id.as_str().to_owned(),
        created_at: now.clone(),
        updated_at: now,
        disabled_at: None,
    };

    if let Ok(value) = serde_json::to_value(&manifest) {
        state.record_idempotency(
            &caller.principal_id,
            "tools_create",
            &idempotency_key,
            fingerprint,
            value,
        );
    }

    json_no_store(StatusCode::CREATED, manifest)
}

async fn get_tool_version(
    State(state): State<RuntimeRoutesState>,
    uri: Uri,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let _caller =
        match authenticate_runtime_caller(&state.auth, &headers, FALLBACK_TOOL_VERSION_INSTANCE) {
            Ok(caller) => caller,
            Err(response) => return response,
        };
    let (tool_id, tool_version, instance) = match parse_tool_version_path(path) {
        Ok(tuple) => tuple,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return validation_response(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }

    let Some(pool) = state.pool.as_ref() else {
        return unavailable_response(&instance);
    };

    let row: Option<ToolManifestRow> = match sqlx::query_as(
        "SELECT tool_id, version, revision, status, display_name, description, effect_class,
                required_scopes_json, service_dependencies_json, allowed_destinations_json,
                approval_required, input_schema_digest, output_schema_digest,
                input_schema_summary, output_schema_summary, resource_limits_json,
                container_isolation_required, approved_by_principal_id, created_at,
                updated_at, disabled_at
         FROM tool_manifests
         WHERE tool_id = ? AND version = ?",
    )
    .bind(tool_id.as_str())
    .bind(tool_version.as_str())
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(_) => return unavailable_response(&instance),
    };

    let Some(row) = row else {
        return not_found_response(NotFoundCode::NotFound, &instance);
    };
    match decode_tool_manifest_row(row) {
        Ok(manifest) => json_no_store(StatusCode::OK, manifest),
        Err(_) => internal_with_headers(&instance),
    }
}

async fn update_tool_version(
    State(state): State<RuntimeRoutesState>,
    uri: Uri,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let caller =
        match authenticate_runtime_caller(&state.auth, &headers, FALLBACK_TOOL_VERSION_INSTANCE) {
            Ok(caller) => caller,
            Err(response) => return response,
        };
    let (tool_id, tool_version, instance) = match parse_tool_version_path(path) {
        Ok(tuple) => tuple,
        Err(response) => return response,
    };
    if !caller.is_operator() {
        return forbidden_response(ForbiddenCode::Forbidden, &instance);
    }
    if uri.query().is_some() {
        return validation_response(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }

    let req: ToolVersionUpdateWireRequest = match parse_strict_json_body(&headers, body, &instance)
    {
        Ok(req) => req,
        Err(response) => return response,
    };

    let mut errors = Vec::new();
    let idempotency_key = parse_idempotency_key(&req.idempotency_key, &mut errors);
    if !matches!(req.status.as_str(), "enabled" | "disabled") {
        errors.push(ProblemFieldError::sanitized(
            "status",
            "invalid_enum",
            "Tool manifest status must be enabled or disabled.",
        ));
    }
    if req.expected_revision < 1 {
        errors.push(ProblemFieldError::sanitized(
            "expected_revision",
            "out_of_range",
            "Expected revision must be at least 1.",
        ));
    }
    if let Some(ref reason) = req.reason {
        if reason.chars().count() > MAX_DISABLE_REASON_LEN
            || reason.chars().any(char::is_control)
            || contains_forbidden_runtime_content(reason)
        {
            errors.push(ProblemFieldError::sanitized(
                "reason",
                "invalid_value",
                "Reason must be at most 240 safe characters.",
            ));
        }
    }
    if !errors.is_empty() {
        return validation_errors_response(&instance, errors);
    }

    let idempotency_key = idempotency_key.expect("validated");
    let _idem_guard = state
        .acquire_idempotency_lock(
            &caller.principal_id,
            "tool_version_update",
            &idempotency_key,
        )
        .await;
    let fingerprint = fingerprint_tool_update(tool_id.as_str(), tool_version.as_str(), &req);
    if let Some(replayed) = match state.check_idempotency(
        &caller.principal_id,
        "tool_version_update",
        &idempotency_key,
        &fingerprint,
        &instance,
    ) {
        Ok(val) => val,
        Err(resp) => return resp,
    } {
        return json_no_store(StatusCode::OK, replayed);
    }

    let Some(pool) = state.pool.as_ref() else {
        return unavailable_response(&instance);
    };

    let now = state.now_utc_string();
    let mut tx = match pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(_) => return unavailable_response(&instance),
    };

    let principal_kind: Option<String> =
        match sqlx::query_scalar("SELECT kind FROM principals WHERE id = ?")
            .bind(caller.principal_id.as_str())
            .fetch_optional(&mut *tx)
            .await
        {
            Ok(kind) => kind,
            Err(_) => return unavailable_response(&instance),
        };
    if principal_kind.as_deref() != Some("human") {
        return forbidden_response(ForbiddenCode::Forbidden, &instance);
    }

    let current: Option<ToolManifestRow> = match sqlx::query_as(
        "SELECT tool_id, version, revision, status, display_name, description, effect_class,
                required_scopes_json, service_dependencies_json, allowed_destinations_json,
                approval_required, input_schema_digest, output_schema_digest,
                input_schema_summary, output_schema_summary, resource_limits_json,
                container_isolation_required, approved_by_principal_id, created_at,
                updated_at, disabled_at
         FROM tool_manifests
         WHERE tool_id = ? AND version = ?",
    )
    .bind(tool_id.as_str())
    .bind(tool_version.as_str())
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(row) => row,
        Err(_) => return unavailable_response(&instance),
    };
    let Some(current_row) = current else {
        return not_found_response(NotFoundCode::NotFound, &instance);
    };

    let current_rev = match u64::try_from(current_row.revision) {
        Ok(rev) => rev,
        Err(_) => return internal_with_headers(&instance),
    };
    if current_rev != req.expected_revision {
        return runtime_conflict_response(RuntimeConflictCode::StaleRevision, &instance);
    }

    let Some(next_rev) = current_rev.checked_add(1) else {
        return internal_with_headers(&instance);
    };
    let Ok(next_rev_i64) = i64::try_from(next_rev) else {
        return internal_with_headers(&instance);
    };
    let disabled_at = if req.status == "disabled" {
        Some(now.as_str())
    } else {
        None
    };

    let updated = match sqlx::query(
        "UPDATE tool_manifests
         SET status = ?,
             revision = ?,
             updated_at = ?,
             disabled_at = ?
         WHERE tool_id = ? AND version = ? AND revision = ?",
    )
    .bind(&req.status)
    .bind(next_rev_i64)
    .bind(&now)
    .bind(disabled_at)
    .bind(tool_id.as_str())
    .bind(tool_version.as_str())
    .bind(current_row.revision)
    .execute(&mut *tx)
    .await
    {
        Ok(res) => res,
        Err(_) => return unavailable_response(&instance),
    };
    if updated.rows_affected() != 1 {
        return runtime_conflict_response(RuntimeConflictCode::StaleRevision, &instance);
    }

    let refreshed: ToolManifestRow = match sqlx::query_as(
        "SELECT tool_id, version, revision, status, display_name, description, effect_class,
                required_scopes_json, service_dependencies_json, allowed_destinations_json,
                approval_required, input_schema_digest, output_schema_digest,
                input_schema_summary, output_schema_summary, resource_limits_json,
                container_isolation_required, approved_by_principal_id, created_at,
                updated_at, disabled_at
         FROM tool_manifests
         WHERE tool_id = ? AND version = ?",
    )
    .bind(tool_id.as_str())
    .bind(tool_version.as_str())
    .fetch_one(&mut *tx)
    .await
    {
        Ok(row) => row,
        Err(_) => return unavailable_response(&instance),
    };

    if tx.commit().await.is_err() {
        return unavailable_response(&instance);
    }

    let (outcome_code, outcome_summary) = if req.status == "disabled" {
        (
            "tool_disabled",
            req.reason
                .as_deref()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or("Operator disabled tool manifest version; historical receipts remain inspectable."),
        )
    } else {
        (
            "tool_enabled",
            req.reason
                .as_deref()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or("Operator enabled tool manifest version for dispatch."),
        )
    };
    let audit_store = RuntimeAuditStore::new(pool.clone());
    let _ = audit_store
        .append(RecordRuntimeAuditCommand {
            audit_event_id: None,
            room_id: None,
            principal_id: caller.principal_id.clone(),
            authorizer_principal_id: Some(caller.principal_id.clone()),
            bot_id: None,
            bot_version: None,
            run_id: None,
            execution_generation: None,
            tool_id: Some(tool_id),
            tool_version: Some(tool_version),
            tool_call_id: None,
            approval_id: None,
            action_kind: RuntimeAuditActionKind::ToolManifestStatusChanged,
            policy_decision: RuntimePolicyDecision::Allow,
            policy_revision: Revision::zero(),
            outcome_code: outcome_code.to_owned(),
            outcome_summary: outcome_summary.to_owned(),
            occurred_at: now,
        })
        .await;

    let manifest = match decode_tool_manifest_row(refreshed) {
        Ok(manifest) => manifest,
        Err(_) => return internal_with_headers(&instance),
    };

    if let Ok(value) = serde_json::to_value(&manifest) {
        state.record_idempotency(
            &caller.principal_id,
            "tool_version_update",
            &idempotency_key,
            fingerprint,
            value,
        );
    }

    json_no_store(StatusCode::OK, manifest)
}

// ============================================================================
// Tool-Call Receipt handler (/api/v1/rooms/{room_id}/tool-calls/{tool_call_id})
// ============================================================================

async fn get_room_tool_call(
    State(state): State<RuntimeRoutesState>,
    uri: Uri,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let caller = match authenticate_runtime_caller(
        &state.auth,
        &headers,
        FALLBACK_ROOM_TOOL_CALL_INSTANCE,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    let (room_id, tool_call_id, instance) = match parse_room_tool_call_path(path) {
        Ok(tuple) => tuple,
        Err(response) => return response,
    };
    if caller.is_bot {
        return forbidden_response(ForbiddenCode::Forbidden, &instance);
    }
    if uri.query().is_some() {
        return validation_response(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }

    let Some(pool) = state.pool.as_ref() else {
        return unavailable_response(&instance);
    };

    let store = ToolCallStore::new(pool.clone());
    let mut receipt = match store
        .get_receipt_authorized(&caller.principal_id, &room_id, &tool_call_id)
        .await
    {
        Ok(receipt) => receipt,
        Err(err) => return tool_call_store_error_response(&instance, err),
    };

    if let Err(resp) = enforce_receipt_revocation_redaction(pool, &mut receipt, &instance).await {
        return resp;
    }

    json_no_store(StatusCode::OK, receipt)
}

async fn enforce_receipt_revocation_redaction(
    pool: &SqlitePool,
    receipt: &mut ToolCallReceiptRecord,
    instance: &str,
) -> Result<(), Response> {
    if receipt.post_revocation_redacted {
        apply_post_revocation_redaction(receipt);
        return Ok(());
    }
    if let Some(ref approval_id) = receipt.approval_id {
        let revoked_service: Option<i64> = sqlx::query_scalar(
            "SELECT 1
             FROM approvals a
             JOIN service_bindings sb ON sb.binding_id = a.target_resource_id
             WHERE a.approval_id = ?
               AND (sb.status <> 'connected' OR sb.vault_status <> 'available')
             LIMIT 1",
        )
        .bind(approval_id)
        .fetch_optional(pool)
        .await
        .map_err(|_| unavailable_response(instance))?;
        if revoked_service.is_some() {
            apply_post_revocation_redaction(receipt);
        }
    }
    Ok(())
}

fn apply_post_revocation_redaction(receipt: &mut ToolCallReceiptRecord) {
    receipt.post_revocation_redacted = true;
    receipt.safe_input_summary = REDACTED_INPUT_SUMMARY.to_owned();
    receipt.outcome_summary = Some(WITHHELD_AFTER_REVOCATION_SUMMARY.to_owned());
    receipt.evidence_ids.clear();
    receipt.calculation_lineage = None;
    receipt.warnings.clear();
    receipt.isolation.vault_ref = None;
}

// ============================================================================
// Shared Auth, Room Auth, Query, JSON & Error Helpers (pub(crate) for approval routes)
// ============================================================================

#[derive(Debug, Clone)]
pub(crate) struct AuthenticatedRuntimeCaller {
    pub(crate) principal_id: PrincipalId,
    pub(crate) is_bot: bool,
    pub(crate) role: &'static str,
    pub(crate) _session: Session,
}

impl AuthenticatedRuntimeCaller {
    /// True only when the authenticated session belongs to a human operator (`role == "owner"`).
    pub(crate) fn is_operator(&self) -> bool {
        !self.is_bot && self.role == "owner"
    }
}

#[allow(clippy::result_large_err)]
pub(crate) fn authenticate_runtime_caller(
    auth: &AuthState,
    headers: &HeaderMap,
    instance: &str,
) -> Result<AuthenticatedRuntimeCaller, Response> {
    let Some(session) = routes::authenticated_session(auth, headers) else {
        let mut response = routes::unauthorized(instance);
        apply_no_store_headers(&mut response);
        return Err(response);
    };
    let spoofed = extract_client_supplied_principals(headers);
    if spoofed
        .iter()
        .any(|claimed| claimed.trim() != session.principal.principal_id.as_str())
    {
        return Err(forbidden_response(ForbiddenCode::Forbidden, instance));
    }
    let Ok(principal_id) = PrincipalId::parse(session.principal.principal_id.as_str()) else {
        let mut response = routes::unauthorized(instance);
        apply_no_store_headers(&mut response);
        return Err(response);
    };
    let is_bot = session.principal.kind != "human";
    let role = session.principal.role;
    Ok(AuthenticatedRuntimeCaller {
        principal_id,
        is_bot,
        role,
        _session: session,
    })
}

async fn ensure_room_member_authorized(
    pool: &SqlitePool,
    principal_id: &PrincipalId,
    room_id: &RoomId,
    instance: &str,
) -> Result<(), Response> {
    let room_exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM rooms WHERE id = ?")
        .bind(room_id.as_str())
        .fetch_optional(pool)
        .await
        .map_err(|_| unavailable_response(instance))?;
    if room_exists.is_none() {
        return Err(not_found_response(NotFoundCode::RoomNotFound, instance));
    }

    let tombstoned: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM room_tombstones WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_optional(pool)
            .await
            .map_err(|_| unavailable_response(instance))?;
    if tombstoned.is_some() {
        return Err(forbidden_response(ForbiddenCode::Forbidden, instance));
    }

    let active_member: Option<i64> = sqlx::query_scalar(
        "SELECT 1
         FROM room_members rm
         WHERE rm.room_id = ? AND rm.principal_id = ?
           AND NOT EXISTS(
               SELECT 1 FROM room_member_details rmd
               WHERE rmd.room_id = rm.room_id
                 AND rmd.principal_id = rm.principal_id
                 AND rmd.status <> 'active'
           )",
    )
    .bind(room_id.as_str())
    .bind(principal_id.as_str())
    .fetch_optional(pool)
    .await
    .map_err(|_| unavailable_response(instance))?;
    if active_member.is_none() {
        return Err(forbidden_response(ForbiddenCode::Forbidden, instance));
    }
    Ok(())
}

async fn read_room_watermark(
    pool: &SqlitePool,
    room_id: &RoomId,
    captured_at: String,
) -> Result<WatermarkWire, sqlx::Error> {
    let max_seq: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(room_sequence), 0) FROM durable_events WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_one(pool)
    .await?;
    Ok(WatermarkWire {
        event_seq: u64::try_from(max_seq.max(0)).unwrap_or(0),
        captured_at,
    })
}

pub(crate) fn json_no_store(status: StatusCode, value: impl Serialize) -> Response {
    let mut response = routes::json_response(status, value);
    apply_no_store_headers(&mut response);
    response
}

pub(crate) fn validation_response(
    instance: &str,
    field: &'static str,
    code: &'static str,
    message: &'static str,
) -> Response {
    let mut response = routes::validation(instance, field, code, message);
    apply_no_store_headers(&mut response);
    response
}

pub(crate) fn validation_errors_response(
    instance: &str,
    errors: Vec<ProblemFieldError>,
) -> Response {
    let mut response = ProblemDetails::validation(instance, errors).into_response();
    apply_no_store_headers(&mut response);
    response
}

pub(crate) fn runtime_validation_errors_response(
    instance: &str,
    errors: Vec<RuntimeValidationError>,
) -> Response {
    let mapped = errors
        .into_iter()
        .map(|err| ProblemFieldError::sanitized(err.field, err.code, err.message))
        .collect();
    validation_errors_response(instance, mapped)
}

pub(crate) fn forbidden_response(code: ForbiddenCode, instance: &str) -> Response {
    let mut response = ProblemDetails::forbidden(code, instance).into_response();
    apply_no_store_headers(&mut response);
    response
}

pub(crate) fn not_found_response(code: NotFoundCode, instance: &str) -> Response {
    let mut response = ProblemDetails::not_found(code, instance).into_response();
    apply_no_store_headers(&mut response);
    response
}

pub(crate) fn unavailable_response(instance: &str) -> Response {
    let mut response = ProblemDetails::unavailable(instance).into_response();
    apply_no_store_headers(&mut response);
    response
}

pub(crate) fn internal_with_headers(instance: &str) -> Response {
    let mut response = routes::internal_problem(instance);
    apply_no_store_headers(&mut response);
    response
}

fn bot_store_error_response(instance: &str, err: RuntimeBotStoreError) -> Response {
    match err {
        RuntimeBotStoreError::Validation(errs) => {
            runtime_validation_errors_response(instance, errs)
        }
        RuntimeBotStoreError::Conflict { code, .. } => runtime_conflict_response(code, instance),
        RuntimeBotStoreError::Forbidden(_) => {
            forbidden_response(ForbiddenCode::Forbidden, instance)
        }
        RuntimeBotStoreError::NotFound(msg) => {
            let code = if msg.starts_with("room ") {
                NotFoundCode::RoomNotFound
            } else {
                NotFoundCode::NotFound
            };
            not_found_response(code, instance)
        }
        RuntimeBotStoreError::Storage(_) => unavailable_response(instance),
        RuntimeBotStoreError::CorruptData(_) => internal_with_headers(instance),
    }
}

fn bot_run_store_error_response(instance: &str, err: BotRunStoreError) -> Response {
    match err {
        BotRunStoreError::Validation(errs) => runtime_validation_errors_response(instance, errs),
        BotRunStoreError::Conflict { code, .. } => runtime_conflict_response(code, instance),
        BotRunStoreError::Forbidden(_) => forbidden_response(ForbiddenCode::Forbidden, instance),
        BotRunStoreError::NotFound(msg) => {
            let code = if msg.starts_with("room ") {
                NotFoundCode::RoomNotFound
            } else {
                NotFoundCode::NotFound
            };
            not_found_response(code, instance)
        }
        BotRunStoreError::Domain(_) => {
            runtime_conflict_response(RuntimeConflictCode::BindingMismatch, instance)
        }
        BotRunStoreError::Storage(_) => unavailable_response(instance),
        BotRunStoreError::CorruptData(_) => internal_with_headers(instance),
    }
}

fn tool_call_store_error_response(instance: &str, err: ToolCallStoreError) -> Response {
    match err {
        ToolCallStoreError::Validation(errs) => runtime_validation_errors_response(instance, errs),
        ToolCallStoreError::Conflict { code, .. } => runtime_conflict_response(code, instance),
        ToolCallStoreError::Forbidden(_) => forbidden_response(ForbiddenCode::Forbidden, instance),
        ToolCallStoreError::NotFound(msg) => {
            let code = if msg.starts_with("room ") {
                NotFoundCode::RoomNotFound
            } else {
                NotFoundCode::NotFound
            };
            not_found_response(code, instance)
        }
        ToolCallStoreError::Storage(_) => unavailable_response(instance),
        ToolCallStoreError::CorruptData(_) => internal_with_headers(instance),
    }
}

// ============================================================================
// Query, Path, Strict JSON & Validation Helpers
// ============================================================================

#[allow(clippy::result_large_err)]
pub(crate) fn parse_query_params(
    query: Option<&str>,
    allowed: &[&str],
    instance: &str,
) -> Result<HashMap<String, String>, Response> {
    let mut map = HashMap::new();
    let Some(raw) = query else {
        return Ok(map);
    };
    if raw.is_empty() {
        return Ok(map);
    }
    for pair in raw.split('&') {
        if pair.is_empty() {
            return Err(validation_response(
                instance,
                "$query",
                "invalid_query",
                "Empty query parameter segment is not allowed.",
            ));
        }
        let Some((raw_k, raw_v)) = pair.split_once('=') else {
            return Err(validation_response(
                instance,
                "$query",
                "invalid_query",
                "Query parameters must be key=value pairs.",
            ));
        };
        if !allowed.contains(&raw_k) {
            return Err(validation_response(
                instance,
                "$query",
                "unknown_parameter",
                "Unknown query parameter is not allowed.",
            ));
        }
        if map.contains_key(raw_k) {
            return Err(validation_response(
                instance,
                "$query",
                "duplicate_parameter",
                "Duplicate query parameters are not allowed.",
            ));
        }
        let decoded_v = percent_decode_simple(raw_v).ok_or_else(|| {
            validation_response(
                instance,
                "$query",
                "invalid_query",
                "Query parameter value encoding is invalid.",
            )
        })?;
        map.insert(raw_k.to_owned(), decoded_v);
    }
    Ok(map)
}

fn percent_decode_simple(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = from_hex_digit(bytes[i + 1])?;
            let lo = from_hex_digit(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn from_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[allow(clippy::result_large_err)]
pub(crate) fn parse_limit_param(raw: Option<&str>, instance: &str) -> Result<usize, Response> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_LIST_LIMIT);
    };
    let parsed = raw.parse::<usize>().map_err(|_| {
        validation_response(
            instance,
            "limit",
            "out_of_range",
            "Limit must be an integer between 1 and 100.",
        )
    })?;
    if !(1..=MAX_LIST_LIMIT).contains(&parsed) {
        return Err(validation_response(
            instance,
            "limit",
            "out_of_range",
            "Limit must be an integer between 1 and 100.",
        ));
    }
    Ok(parsed)
}

#[allow(clippy::result_large_err)]
pub(crate) fn validate_cursor_chars(raw: &str, instance: &str) -> Result<(), Response> {
    if raw.is_empty()
        || raw.len() > MAX_CURSOR_LEN
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'=' | b'-'))
    {
        return Err(validation_response(
            instance,
            "cursor",
            "invalid_cursor",
            "Cursor format is invalid.",
        ));
    }
    Ok(())
}

#[allow(clippy::result_large_err)]
fn parse_offset_cursor(raw: Option<&str>, instance: &str) -> Result<usize, Response> {
    let Some(raw) = raw else {
        return Ok(0);
    };
    validate_cursor_chars(raw, instance)?;
    let Some(rest) = raw.strip_prefix("off_") else {
        return Err(validation_response(
            instance,
            "cursor",
            "invalid_cursor",
            "Cursor format is invalid.",
        ));
    };
    rest.parse::<usize>().map_err(|_| {
        validation_response(
            instance,
            "cursor",
            "invalid_cursor",
            "Cursor format is invalid.",
        )
    })
}

pub(crate) fn is_contract_identifier(value: &str) -> bool {
    let bytes = value.as_bytes();
    let Some(underscore) = value.find('_') else {
        return false;
    };
    let valid_len = (3..=128).contains(&bytes.len());
    let valid_prefix = underscore >= 1
        && bytes[0].is_ascii_lowercase()
        && bytes[1..underscore]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let suffix = &bytes[underscore + 1..];
    let valid_suffix = !suffix.is_empty()
        && (suffix[0].is_ascii_lowercase() || suffix[0].is_ascii_digit())
        && suffix.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        });
    valid_len && valid_prefix && valid_suffix
}

pub(crate) fn parse_contract_bot_id(value: &str) -> Result<BotId, ()> {
    if !is_contract_identifier(value) {
        return Err(());
    }
    BotId::parse(value).map_err(|_| ())
}

pub(crate) fn parse_contract_run_id(value: &str) -> Result<BotRunId, ()> {
    if !is_contract_identifier(value) {
        return Err(());
    }
    BotRunId::parse(value).map_err(|_| ())
}

fn parse_contract_turn_id(value: &str) -> Result<TurnId, ()> {
    if !is_contract_identifier(value) {
        return Err(());
    }
    TurnId::parse(value).map_err(|_| ())
}

#[allow(clippy::result_large_err)]
fn parse_bot_path(path: Result<Path<String>, PathRejection>) -> Result<(BotId, String), Response> {
    let raw = match path {
        Ok(Path(bot_id)) => bot_id,
        Err(_) => {
            return Err(validation_response(
                BOTS_PATH,
                "bot_id",
                "invalid_identifier",
                "Bot identifier is invalid.",
            ));
        }
    };
    let Ok(bot_id) = parse_contract_bot_id(&raw) else {
        return Err(validation_response(
            BOTS_PATH,
            "bot_id",
            "invalid_identifier",
            "Bot identifier is invalid.",
        ));
    };
    let instance = format!("/api/v1/bots/{raw}");
    Ok((bot_id, instance))
}

#[allow(clippy::result_large_err)]
fn parse_room_path_simple(
    path: Result<Path<String>, PathRejection>,
    suffix: &'static str,
) -> Result<(RoomId, String), Response> {
    let fallback = format!("/api/v1/rooms/_/{suffix}");
    let raw = match path {
        Ok(Path(room_id)) => room_id,
        Err(_) => {
            return Err(validation_response(
                &fallback,
                "room_id",
                "invalid_identifier",
                "Room identifier is invalid.",
            ));
        }
    };
    let Ok(room_id) = routes::parse_contract_room_id(&raw) else {
        return Err(validation_response(
            &fallback,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    };
    let instance = format!("/api/v1/rooms/{raw}/{suffix}");
    Ok((room_id, instance))
}

#[allow(clippy::result_large_err)]
fn parse_room_run_path(
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<(RoomId, BotRunId, String), Response> {
    let (raw_room, raw_run) = match path {
        Ok(Path(pair)) => pair,
        Err(_) => {
            return Err(validation_response(
                FALLBACK_ROOM_RUNS_INSTANCE,
                "run_id",
                "invalid_identifier",
                "Room or run identifier is invalid.",
            ));
        }
    };
    let Ok(room_id) = routes::parse_contract_room_id(&raw_room) else {
        return Err(validation_response(
            FALLBACK_ROOM_RUNS_INSTANCE,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    };
    let Ok(run_id) = parse_contract_run_id(&raw_run) else {
        let instance = format!("/api/v1/rooms/{raw_room}/runs");
        return Err(validation_response(
            &instance,
            "run_id",
            "invalid_identifier",
            "Run identifier is invalid.",
        ));
    };
    let instance = sanitize_problem_instance(&format!("/api/v1/rooms/{raw_room}/runs/{raw_run}"));
    Ok((room_id, run_id, instance))
}

#[allow(clippy::result_large_err)]
fn parse_tool_version_path(
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<(ToolId, ToolVersion, String), Response> {
    let (raw_tool, raw_version) = match path {
        Ok(Path(pair)) => pair,
        Err(_) => {
            return Err(validation_response(
                FALLBACK_TOOL_VERSION_INSTANCE,
                "tool_id",
                "invalid_identifier",
                "Tool identifier or version is invalid.",
            ));
        }
    };
    let Ok(tool_id) = ToolId::parse(&raw_tool) else {
        return Err(validation_response(
            FALLBACK_TOOL_VERSION_INSTANCE,
            "tool_id",
            "invalid_identifier",
            "Tool identifier must be a lowercase runtime slug.",
        ));
    };
    let Ok(version) = ToolVersion::parse(&raw_version) else {
        return Err(validation_response(
            FALLBACK_TOOL_VERSION_INSTANCE,
            "version",
            "invalid_tool_version",
            "Tool version format is invalid.",
        ));
    };
    let instance =
        sanitize_problem_instance(&format!("/api/v1/tools/{raw_tool}/versions/{raw_version}"));
    Ok((tool_id, version, instance))
}

#[allow(clippy::result_large_err)]
fn parse_room_tool_call_path(
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<(RoomId, ResourceId, String), Response> {
    let (raw_room, raw_tc) = match path {
        Ok(Path(pair)) => pair,
        Err(_) => {
            return Err(validation_response(
                FALLBACK_ROOM_TOOL_CALL_INSTANCE,
                "tool_call_id",
                "invalid_identifier",
                "Room or tool-call identifier is invalid.",
            ));
        }
    };
    let Ok(room_id) = routes::parse_contract_room_id(&raw_room) else {
        return Err(validation_response(
            FALLBACK_ROOM_TOOL_CALL_INSTANCE,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    };
    if !is_contract_identifier(&raw_tc) {
        return Err(validation_response(
            FALLBACK_ROOM_TOOL_CALL_INSTANCE,
            "tool_call_id",
            "invalid_identifier",
            "Tool-call identifier is invalid.",
        ));
    }
    let Ok(tc_id) = ResourceId::parse(&raw_tc) else {
        return Err(validation_response(
            FALLBACK_ROOM_TOOL_CALL_INSTANCE,
            "tool_call_id",
            "invalid_identifier",
            "Tool-call identifier is invalid.",
        ));
    };
    let instance =
        sanitize_problem_instance(&format!("/api/v1/rooms/{raw_room}/tool-calls/{raw_tc}"));
    Ok((room_id, tc_id, instance))
}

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

            fn visit_bool<E>(self, _v: bool) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }
            fn visit_i64<E>(self, _v: i64) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }
            fn visit_u64<E>(self, _v: u64) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }
            fn visit_f64<E>(self, _v: f64) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }
            fn visit_str<E>(self, _v: &str) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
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
                    let _ = map.next_value::<StrictNoDuplicateKeys>()?;
                }
                Ok(StrictNoDuplicateKeys)
            }
        }

        deserializer.deserialize_any(StrictVisitor)
    }
}

/// Strictly parses a bounded JSON body, rejecting missing `application/json`,
/// oversized bodies, duplicate object keys at any nesting depth, unknown fields
/// and type errors with HTTP `400 ValidationProblem` (never `422`).
#[allow(clippy::result_large_err)]
pub(crate) fn parse_strict_json_body<T: DeserializeOwned>(
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
    instance: &str,
) -> Result<T, Response> {
    if !routes::is_application_json(headers) {
        return Err(validation_response(
            instance,
            "$body",
            "invalid_content_type",
            "Request content type must be application/json.",
        ));
    }
    let Ok(bytes) = body else {
        return Err(validation_response(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        ));
    };
    if bytes.is_empty() {
        return Err(validation_response(
            instance,
            "$body",
            "invalid_json",
            "A non-empty JSON request body is required.",
        ));
    }
    if bytes.len() > MAX_JSON_BODY_BYTES {
        return Err(validation_response(
            instance,
            "$body",
            "body_too_large",
            "Request body exceeds maximum allowed size.",
        ));
    }
    if let Err(error) = serde_json::from_slice::<StrictNoDuplicateKeys>(&bytes) {
        if error.to_string().contains("duplicate_json_key") {
            return Err(validation_response(
                instance,
                "$body",
                "duplicate_key",
                "Request JSON must not contain duplicate object keys.",
            ));
        }
        return Err(validation_response(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        ));
    }
    serde_json::from_slice::<T>(&bytes).map_err(|_| {
        validation_response(
            instance,
            "$body",
            "invalid_json",
            "Request JSON body failed schema validation.",
        )
    })
}

pub(crate) fn parse_idempotency_key(
    raw: &str,
    errors: &mut Vec<ProblemFieldError>,
) -> Option<IdempotencyKey> {
    match IdempotencyKey::parse(raw) {
        Ok(key) => Some(key),
        Err(_) => {
            errors.push(ProblemFieldError::sanitized(
                "idempotency_key",
                "invalid_format",
                "Idempotency key must contain 8 to 128 contract-safe characters.",
            ));
            None
        }
    }
}

fn parse_bot_run_state(raw: &str) -> Option<BotRunState> {
    match raw {
        "queued" => Some(BotRunState::Queued),
        "running" => Some(BotRunState::Running),
        "awaiting_approval" => Some(BotRunState::AwaitingApproval),
        "completed" => Some(BotRunState::Completed),
        "failed" => Some(BotRunState::Failed),
        "cancelled" => Some(BotRunState::Cancelled),
        "timed_out" => Some(BotRunState::TimedOut),
        "interrupted" => Some(BotRunState::Interrupted),
        _ => None,
    }
}

fn parse_unique_capabilities(
    values: &[String],
    field: &'static str,
    errors: &mut Vec<ProblemFieldError>,
) -> Option<BTreeSet<BotCapability>> {
    let mut set = BTreeSet::new();
    let mut ok = true;
    for raw in values {
        let cap = match raw.as_str() {
            "read_room_context" => BotCapability::ReadRoomContext,
            "read_memory" => BotCapability::ReadMemory,
            "read_documents" => BotCapability::ReadDocuments,
            "inspect_portfolio" => BotCapability::InspectPortfolio,
            "deterministic_calculation" => BotCapability::DeterministicCalculation,
            "delegate_handoff" => BotCapability::DelegateHandoff,
            "publish_contribution" => BotCapability::PublishContribution,
            _ => {
                errors.push(ProblemFieldError::sanitized(
                    field,
                    "invalid_enum",
                    "Declared capability is not a supported bot capability.",
                ));
                ok = false;
                break;
            }
        };
        if !set.insert(cap) {
            errors.push(ProblemFieldError::sanitized(
                field,
                "duplicate_items",
                "Declared capabilities must not contain duplicates.",
            ));
            ok = false;
            break;
        }
    }
    ok.then_some(set)
}

fn parse_unique_tool_ids(
    values: &[String],
    field: &'static str,
    errors: &mut Vec<ProblemFieldError>,
) -> Option<BTreeSet<ToolId>> {
    let mut set = BTreeSet::new();
    let mut ok = true;
    for raw in values {
        let Ok(tool_id) = ToolId::parse(raw) else {
            errors.push(ProblemFieldError::sanitized(
                field,
                "invalid_identifier",
                "Required tool identifiers must be lowercase runtime slugs.",
            ));
            ok = false;
            break;
        };
        if !set.insert(tool_id) {
            errors.push(ProblemFieldError::sanitized(
                field,
                "duplicate_items",
                "Required tool identifiers must not contain duplicates.",
            ));
            ok = false;
            break;
        }
    }
    ok.then_some(set)
}

fn parse_unique_output_types(
    values: &[String],
    field: &'static str,
    errors: &mut Vec<ProblemFieldError>,
) -> Option<BTreeSet<BotOutputType>> {
    if values.is_empty() {
        errors.push(ProblemFieldError::sanitized(
            field,
            "min_items",
            "At least one supported output type is required.",
        ));
        return None;
    }
    let mut set = BTreeSet::new();
    let mut ok = true;
    for raw in values {
        let output = match raw.as_str() {
            "contribution" => BotOutputType::Contribution,
            "evidence_summary" => BotOutputType::EvidenceSummary,
            "dissent" => BotOutputType::Dissent,
            "calculation_report" => BotOutputType::CalculationReport,
            "handoff_request" => BotOutputType::HandoffRequest,
            _ => {
                errors.push(ProblemFieldError::sanitized(
                    field,
                    "invalid_enum",
                    "Supported output type is not valid.",
                ));
                ok = false;
                break;
            }
        };
        if !set.insert(output) {
            errors.push(ProblemFieldError::sanitized(
                field,
                "duplicate_items",
                "Supported output types must not contain duplicates.",
            ));
            ok = false;
            break;
        }
    }
    ok.then_some(set)
}

fn validate_bounded_text(
    value: &str,
    field: &'static str,
    max_chars: usize,
    errors: &mut Vec<ProblemFieldError>,
) {
    if value.trim().is_empty()
        || value.chars().count() > max_chars
        || value.chars().any(char::is_control)
    {
        errors.push(ProblemFieldError::sanitized(
            field,
            "invalid_length",
            "Field must be non-blank and within allowed length bounds.",
        ));
    }
}

fn validate_unique_scopes(scopes: &[String], errors: &mut Vec<ProblemFieldError>) {
    let mut seen = HashSet::new();
    for scope in scopes {
        if scope.trim().is_empty()
            || scope.chars().count() > 128
            || scope.chars().any(char::is_control)
        {
            errors.push(ProblemFieldError::sanitized(
                "required_scopes",
                "invalid_value",
                "Required scopes must be non-blank strings within 128 characters.",
            ));
            return;
        }
        if !seen.insert(scope.as_str()) {
            errors.push(ProblemFieldError::sanitized(
                "required_scopes",
                "duplicate_items",
                "Required scopes must not contain duplicates.",
            ));
            return;
        }
    }
}

fn validate_unique_slugs(
    values: &[String],
    field: &'static str,
    require_non_empty: bool,
    errors: &mut Vec<ProblemFieldError>,
) {
    if require_non_empty && values.is_empty() {
        errors.push(ProblemFieldError::sanitized(
            field,
            "min_items",
            "At least one runtime slug entry is required.",
        ));
        return;
    }
    let mut seen = HashSet::new();
    for raw in values {
        if ToolId::parse(raw).is_err() {
            errors.push(ProblemFieldError::sanitized(
                field,
                "invalid_identifier",
                "Entries must be valid lowercase runtime slugs.",
            ));
            return;
        }
        if !seen.insert(raw.as_str()) {
            errors.push(ProblemFieldError::sanitized(
                field,
                "duplicate_items",
                "Entries must not contain duplicates.",
            ));
            return;
        }
    }
}

fn validate_tool_resource_limits(
    limits: &ToolResourceLimitsWire,
    errors: &mut Vec<ProblemFieldError>,
) {
    if !(MIN_CPU_MILLIS..=MAX_CPU_MILLIS).contains(&limits.max_cpu_millis) {
        errors.push(ProblemFieldError::sanitized(
            "resource_limits.max_cpu_millis",
            "out_of_range",
            "CPU limit is outside accepted container bounds.",
        ));
    }
    if !(MIN_MEMORY_MIB..=MAX_MEMORY_MIB).contains(&limits.max_memory_mib) {
        errors.push(ProblemFieldError::sanitized(
            "resource_limits.max_memory_mib",
            "out_of_range",
            "Memory limit is outside accepted container bounds.",
        ));
    }
    if !(MIN_PIDS..=MAX_PIDS).contains(&limits.max_pids) {
        errors.push(ProblemFieldError::sanitized(
            "resource_limits.max_pids",
            "out_of_range",
            "PID limit is outside accepted container bounds.",
        ));
    }
    if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&limits.timeout_ms) {
        errors.push(ProblemFieldError::sanitized(
            "resource_limits.timeout_ms",
            "out_of_range",
            "Timeout limit is outside accepted container bounds.",
        ));
    }
    if !(MIN_OUTPUT_BYTES..=MAX_OUTPUT_BYTES).contains(&limits.max_output_bytes) {
        errors.push(ProblemFieldError::sanitized(
            "resource_limits.max_output_bytes",
            "out_of_range",
            "Output byte limit is outside accepted container bounds.",
        ));
    }
    if !matches!(
        limits.network_egress.as_str(),
        "none" | "brokered_allowlist"
    ) {
        errors.push(ProblemFieldError::sanitized(
            "resource_limits.network_egress",
            "invalid_enum",
            "Network egress must be none or brokered_allowlist.",
        ));
    }
    if !limits.read_only_root_fs {
        errors.push(ProblemFieldError::sanitized(
            "resource_limits.read_only_root_fs",
            "isolation_required",
            "Container workers must enforce read_only_root_fs = true.",
        ));
    }
}

fn decode_tool_manifest_row(row: ToolManifestRow) -> Result<ToolManifestWire, &'static str> {
    let revision = u64::try_from(row.revision).map_err(|_| "invalid tool manifest revision")?;
    let required_scopes: Vec<String> = serde_json::from_str(&row.required_scopes_json)
        .map_err(|_| "corrupt required_scopes_json")?;
    let service_dependencies: Vec<String> = serde_json::from_str(&row.service_dependencies_json)
        .map_err(|_| "corrupt service_dependencies_json")?;
    let allowed_destinations: Vec<String> = serde_json::from_str(&row.allowed_destinations_json)
        .map_err(|_| "corrupt allowed_destinations_json")?;
    let resource_limits: ToolResourceLimitsWire = serde_json::from_str(&row.resource_limits_json)
        .map_err(|_| "corrupt resource_limits_json")?;
    if row.container_isolation_required != 1 {
        return Err("container_isolation_required must be 1");
    }
    Ok(ToolManifestWire {
        tool_id: row.tool_id,
        version: row.version,
        revision,
        status: row.status,
        display_name: row.display_name,
        description: row.description,
        effect_class: row.effect_class,
        required_scopes,
        service_dependencies,
        allowed_destinations,
        approval_required: row.approval_required != 0,
        input_schema_digest: row.input_schema_digest,
        output_schema_digest: row.output_schema_digest,
        input_schema_summary: row.input_schema_summary,
        output_schema_summary: row.output_schema_summary,
        resource_limits,
        container_isolation_required: true,
        approved_by_principal_id: row.approved_by_principal_id,
        created_at: row.created_at,
        updated_at: row.updated_at,
        disabled_at: row.disabled_at,
    })
}

fn derive_bot_id(operator: &PrincipalId, idempotency_key: &IdempotencyKey) -> BotId {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:bot_id:v1\0");
    hasher.update(operator.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(idempotency_key.as_str().as_bytes());
    let digest = hasher.finalize();
    let hex = encode_hex(&digest[..12]);
    BotId::parse(format!("bot_{hex}")).expect("derived bot id is always valid")
}

fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

fn hash_str(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_be_bytes());
    hasher.update(value.as_bytes());
}

fn hash_opt_str(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        None => hasher.update([0u8]),
        Some(v) => {
            hasher.update([1u8]);
            hash_str(hasher, v);
        }
    }
}

fn hash_str_slice(hasher: &mut Sha256, values: &[String]) {
    hasher.update((values.len() as u64).to_be_bytes());
    for item in values {
        hash_str(hasher, item);
    }
}

fn fingerprint_bot_create(req: &BotCreateWireRequest) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:bot_create:v1\0");
    hash_opt_str(&mut hasher, req.bot_id.as_deref());
    hash_str(&mut hasher, &req.display_name);
    hash_str(&mut hasher, &req.role);
    hash_str(&mut hasher, &req.instructions);
    hash_str(&mut hasher, &req.instructions_summary);
    hash_str(&mut hasher, &req.harness_id);
    hash_str(&mut hasher, &req.model_selection.provider_alias);
    hash_str(&mut hasher, &req.model_selection.model_id);
    hash_str_slice(&mut hasher, &req.declared_capabilities);
    hash_str_slice(&mut hasher, &req.required_tools);
    hash_str_slice(&mut hasher, &req.supported_output_types);
    if let Ok(policy_json) = serde_json::to_string(&req.processing_policy) {
        hash_str(&mut hasher, &policy_json);
    }
    hasher.finalize().into()
}

fn fingerprint_bot_update(bot_id: &str, req: &BotUpdateWireRequest) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:bot_update:v1\0");
    hash_str(&mut hasher, bot_id);
    hasher.update(req.expected_version.to_be_bytes());
    hasher.update(req.expected_revision.to_be_bytes());
    hash_opt_str(&mut hasher, req.status.as_deref());
    hash_opt_str(&mut hasher, req.display_name.as_deref());
    hash_opt_str(&mut hasher, req.role.as_deref());
    hash_opt_str(&mut hasher, req.instructions.as_deref());
    hash_opt_str(&mut hasher, req.instructions_summary.as_deref());
    hash_opt_str(&mut hasher, req.harness_id.as_deref());
    if let Some(ref ms) = req.model_selection {
        hasher.update([1u8]);
        hash_str(&mut hasher, &ms.provider_alias);
        hash_str(&mut hasher, &ms.model_id);
    } else {
        hasher.update([0u8]);
    }
    if let Some(ref caps) = req.declared_capabilities {
        hasher.update([1u8]);
        hash_str_slice(&mut hasher, caps);
    } else {
        hasher.update([0u8]);
    }
    if let Some(ref tools) = req.required_tools {
        hasher.update([1u8]);
        hash_str_slice(&mut hasher, tools);
    } else {
        hasher.update([0u8]);
    }
    if let Some(ref outputs) = req.supported_output_types {
        hasher.update([1u8]);
        hash_str_slice(&mut hasher, outputs);
    } else {
        hasher.update([0u8]);
    }
    if let Some(ref policy) = req.processing_policy {
        hasher.update([1u8]);
        if let Ok(policy_json) = serde_json::to_string(policy) {
            hash_str(&mut hasher, &policy_json);
        }
    } else {
        hasher.update([0u8]);
    }
    hasher.finalize().into()
}

fn fingerprint_tool_create(req: &ToolManifestCreateWireRequest) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:tool_create:v1\0");
    hash_str(&mut hasher, &req.tool_id);
    hash_str(&mut hasher, &req.version);
    hash_str(&mut hasher, &req.display_name);
    hash_str(&mut hasher, &req.description);
    hash_str(&mut hasher, &req.effect_class);
    hash_str_slice(&mut hasher, &req.required_scopes);
    hash_str_slice(&mut hasher, &req.service_dependencies);
    hash_str_slice(&mut hasher, &req.allowed_destinations);
    hasher.update([u8::from(req.approval_required)]);
    hash_str(&mut hasher, &req.input_schema_digest);
    hash_str(&mut hasher, &req.output_schema_digest);
    hash_str(&mut hasher, &req.input_schema_summary);
    hash_str(&mut hasher, &req.output_schema_summary);
    if let Ok(limits_json) = serde_json::to_string(&req.resource_limits) {
        hash_str(&mut hasher, &limits_json);
    }
    hasher.finalize().into()
}

fn fingerprint_tool_update(
    tool_id: &str,
    version: &str,
    req: &ToolVersionUpdateWireRequest,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:tool_update:v1\0");
    hash_str(&mut hasher, tool_id);
    hash_str(&mut hasher, version);
    hash_str(&mut hasher, &req.status);
    hasher.update(req.expected_revision.to_be_bytes());
    hash_opt_str(&mut hasher, req.reason.as_deref());
    hasher.finalize().into()
}

fn deserialize_non_null_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer).map(Some)
}

fn deserialize_non_null_string_vec<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<String>::deserialize(deserializer).map(Some)
}

fn deserialize_non_null_model_selection<'de, D>(
    deserializer: D,
) -> Result<Option<ModelSelectionRecord>, D::Error>
where
    D: Deserializer<'de>,
{
    ModelSelectionRecord::deserialize(deserializer).map(Some)
}

fn deserialize_non_null_processing_policy<'de, D>(
    deserializer: D,
) -> Result<Option<ProcessingPolicyRecord>, D::Error>
where
    D: Deserializer<'de>,
{
    ProcessingPolicyRecord::deserialize(deserializer).map(Some)
}
