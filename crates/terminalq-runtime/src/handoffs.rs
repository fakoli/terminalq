//! Explicit policy-permitted bot handoffs, cycle & shared-budget enforcement,
//! branch-subtree and full-turn cancellation, pending call/approval propagation,
//! and monotonic `execution_generation` late-result fencing
//! (`terminalq-02-rooms:T208`, R011, R012, R013, D007).
//!
//! Guarantees:
//! - Only an explicit, policy-permitted handoff request from an active `BotRun`
//!   adds a target bot to the turn plan recording requester, target, task,
//!   `parent_run_id`, `originating_message_id` and linked `result_contribution_id`.
//! - Bot prose and `@mentions` inside bot messages NEVER trigger new turns,
//!   runs, or handoffs ([`evaluate_bot_message_for_work`]).
//! - Self, reciprocal (`QUILL -> VIGIL -> QUILL`) and transitive
//!   (`QUILL -> VIGIL -> MARA -> QUILL`) cycles fail closed visibly with
//!   [`RoomConflictCode::CycleRejected`] and a recorded `status = "rejected"`
//!   handoff entry without mutating budgets or expanding the plan.
//! - Shared turn limits on direct fan-out, hop depth, run count, tool calls,
//!   tokens and elapsed time apply across all branches without authority
//!   expansion or limit resets; further work requires a new human request.
//! - Initiators and room owners can cancel a single run branch (and all
//!   transitive descendants) without disrupting independent sibling branches,
//!   or cancel an entire turn atomically, cancelling queued/running/awaiting-approval
//!   work plus pending approvals and tool calls, retaining already-committed
//!   replies, and bumping `execution_generation` so late adapter results are
//!   deterministically rejected.

#![forbid(unsafe_code)]

use crate::scheduler::{SchedulerClock, SystemSchedulerClock};
use crate::tools::worker_isolation::WorkerCancellationToken;
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex};
use terminalq_domain::addressing::extract_body_mentions;
use terminalq_domain::approval::ApprovalId;
use terminalq_domain::bot_run::{BotRunId, CancellationScope, ExecutionGeneration, TurnId};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_domain::room_policy::{RoomExecutionLimits, RoomStatus};
use terminalq_domain::turn_rules::{
    DirectRunPlan, HandoffId, HandoffRequest, TurnBudgetTracker, TurnBudgetUsage, TurnRuleError,
};
use terminalq_store::approvals::{ApprovalStore, ApprovalStoreError, CancelApprovalCommand};
use terminalq_store::bot_runs::{BotRunStore, BotRunStoreError, CancelScopeCommand};
use terminalq_store::messages::{
    BotRunRecord, HandoffSummaryRecord, MissingContributionRecord, RoomTurnRecord,
    TurnBudgetUsageRecord,
};
use terminalq_store::room_lifecycle::{
    RoomConflictCode, RoomDetailRecord, RoomLifecycleError, RoomLifecycleStore,
    is_contract_identifier,
};
use terminalq_store::tool_calls::{
    ToolCallStatus as StoreToolCallStatus, ToolCallStore, ToolCallStoreError,
    TransitionToolCallCommand,
};
use terminalq_store::turns::{
    MissingContributionReason, RoomBotRunStatus, RoomTurnStatus, SettleTurnCommand,
    TerminateRunCommand, TurnStore, TurnStoreError, elapsed_millis_between,
};

/// Maximum Unicode scalar character count for a handoff `task` description.
pub const MAX_HANDOFF_TASK_CHARS: usize = 500;

/// Maximum Unicode scalar character count for cancellation and rejection reasons.
pub const MAX_REASON_CHARS: usize = 240;

const OP_HANDOFF_CREATE: &str = "roomHandoffCreate";
const OP_BRANCH_CANCEL: &str = "roomRunCancel";
const OP_TURN_CANCEL: &str = "roomTurnCancel";

// ============================================================================
// Bot prose / @mention guard (R011)
// ============================================================================

/// Result of inspecting a bot-authored message for implicit work triggers.
///
/// By invariant (R011), `triggers_work` is ALWAYS `false`: bot prose and
/// `@mentions` in bot messages never schedule turns, runs, or handoffs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMessageWorkDecision {
    pub triggers_work: bool,
    pub ignored_mentions: Vec<String>,
    pub reason: String,
}

/// Evaluates a bot-authored message body and guarantees that bot prose and
/// `@mentions` never trigger work (R011).
///
/// Extracts any `@mentions` found in `body` so callers and audit logs can
/// surface why those mentions were ignored without creating runs or handoffs.
pub fn evaluate_bot_message_for_work(
    author_is_bot: bool,
    body: &str,
) -> Result<BotMessageWorkDecision, HandoffError> {
    if !author_is_bot {
        return Err(HandoffError::Validation {
            field: "author_is_bot",
            code: "expected_bot_author",
            detail: "evaluate_bot_message_for_work applies only to bot-authored messages."
                .to_owned(),
        });
    }
    Ok(reject_implicit_bot_prose_trigger(body))
}

/// Pure helper confirming that bot prose and any `@mentions` inside it never
/// trigger implicit runs or handoffs.
pub fn reject_implicit_bot_prose_trigger(body: &str) -> BotMessageWorkDecision {
    let ignored_mentions = extract_body_mentions(body);
    let reason = if ignored_mentions.is_empty() {
        "Bot prose never triggers work; only explicit policy-permitted handoffs may add a bot to a running turn."
            .to_owned()
    } else {
        format!(
            "Ignored {} bot-authored @mention(s): bot prose and mentions never trigger work.",
            ignored_mentions.len()
        )
    };
    BotMessageWorkDecision {
        triggers_work: false,
        ignored_mentions,
        reason,
    }
}

// ============================================================================
// Enums, policy snapshots & errors
// ============================================================================

/// Lifecycle status of a tracked handoff matching OpenAPI `HandoffSummary.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffStatus {
    Accepted,
    Completed,
    Failed,
    Cancelled,
    Rejected,
}

impl HandoffStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Rejected => "rejected",
        }
    }
}

/// Lifecycle state of an in-flight approval or tool call attached to a `BotRun`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingWorkStatus {
    Pending,
    Running,
    Completed,
    Cancelled,
}

/// Tracked approval wait attached to a `BotRun` so branch/turn cancellation
/// stops pending approvals atomically (R013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedPendingApproval {
    pub approval_id: String,
    pub run_id: String,
    pub status: PendingWorkStatus,
    pub cancelled_at: Option<String>,
}

/// Tracked tool call attached to a `BotRun` so branch/turn cancellation stops
/// pending and running calls atomically (R013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedPendingToolCall {
    pub tool_call_id: String,
    pub run_id: String,
    pub status: PendingWorkStatus,
    pub cancelled_at: Option<String>,
}

/// Registered bot participant inside a room's handoff policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotParticipantSpec {
    pub principal_id: PrincipalId,
    pub display_name: String,
    pub effective_permissions: BTreeSet<String>,
    pub active: bool,
}

/// Authoritative room policy snapshot consumed by [`HandoffCoordinator`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomHandoffPolicy {
    pub room_id: RoomId,
    pub room_status: RoomStatus,
    pub owner_principal_id: PrincipalId,
    pub allow_handoffs: bool,
    pub execution_limits: RoomExecutionLimits,
    pub room_revision: u64,
    pub policy_revision: u64,
    pub roster_revision: u64,
    pub active_bots: BTreeMap<PrincipalId, BotParticipantSpec>,
    pub active_humans: BTreeSet<PrincipalId>,
}

impl RoomHandoffPolicy {
    /// Builds a [`RoomHandoffPolicy`] from a durable [`RoomDetailRecord`].
    pub fn from_room_detail(detail: &RoomDetailRecord) -> Result<Self, HandoffError> {
        let room_id =
            RoomId::parse(&detail.room.room_id).map_err(|_| HandoffError::Validation {
                field: "room_id",
                code: "invalid_identifier",
                detail: "Room detail contains an invalid room_id.".to_owned(),
            })?;
        let owner_principal_id =
            PrincipalId::parse(&detail.room.owner_principal_id).map_err(|_| {
                HandoffError::Validation {
                    field: "owner_principal_id",
                    code: "invalid_identifier",
                    detail: "Room detail contains an invalid owner_principal_id.".to_owned(),
                }
            })?;
        let room_status = match detail.policy.room_status.as_str() {
            "active" => RoomStatus::Active,
            "archived" => RoomStatus::Archived,
            "expired" => RoomStatus::Expired,
            _ => {
                return Err(HandoffError::Validation {
                    field: "room_status",
                    code: "invalid_status",
                    detail: "Room detail contains an unknown room_status.".to_owned(),
                });
            }
        };
        let lim = &detail.policy.execution_limits;
        let execution_limits = RoomExecutionLimits::new(
            lim.max_active_turns_per_bot,
            lim.max_bot_replies_per_message,
            lim.max_handoff_hops,
            lim.max_runs_per_turn,
            lim.max_tool_calls_per_turn,
            lim.token_budget,
            lim.run_timeout_seconds,
        )
        .map_err(|err| HandoffError::Validation {
            field: "execution_limits",
            code: "invalid_limits",
            detail: err.to_string(),
        })?;

        let mut active_bots = BTreeMap::new();
        let mut active_humans = BTreeSet::new();
        active_humans.insert(owner_principal_id.clone());

        for member in &detail.members {
            let pid = match PrincipalId::parse(&member.principal_id) {
                Ok(pid) => pid,
                Err(_) => continue,
            };
            let is_active = member.status == "active";
            if member.kind == "bot" {
                // Fail closed when bot disclosure metadata is absent rather than
                // synthesizing permissions at the authority-attenuation boundary.
                let effective_permissions = member
                    .bot_disclosure
                    .as_ref()
                    .map(|d| d.effective_permissions.iter().cloned().collect())
                    .unwrap_or_default();
                active_bots.insert(
                    pid.clone(),
                    BotParticipantSpec {
                        principal_id: pid,
                        display_name: member.display_name.clone(),
                        effective_permissions,
                        active: is_active,
                    },
                );
            } else if is_active {
                active_humans.insert(pid);
            }
        }

        Ok(Self {
            room_id,
            room_status,
            owner_principal_id,
            allow_handoffs: detail.policy.reply_policy.allow_handoffs,
            execution_limits,
            room_revision: detail.room.revision,
            policy_revision: detail.policy.policy_revision,
            roster_revision: detail.policy.roster_revision,
            active_bots,
            active_humans,
        })
    }
}

/// Controlled failures returned by [`HandoffCoordinator`].
#[derive(Debug)]
pub enum HandoffError {
    Validation {
        field: &'static str,
        code: &'static str,
        detail: String,
    },
    Conflict {
        code: RoomConflictCode,
        detail: String,
        visible_handoff: Option<Box<HandoffSummaryRecord>>,
    },
    Forbidden {
        detail: String,
        visible_handoff: Option<Box<HandoffSummaryRecord>>,
    },
    NotFound(String),
    StaleExecutionGeneration {
        run_id: String,
        expected: u64,
        actual: u64,
    },
    IllegalStateTransition {
        entity: &'static str,
        from: String,
        to: String,
    },
    TurnStore(TurnStoreError),
    RoomLifecycle(RoomLifecycleError),
    BotRunStore(BotRunStoreError),
    ApprovalStore(ApprovalStoreError),
    ToolCallStore(ToolCallStoreError),
    InvalidClockTimestamp(String),
}

impl HandoffError {
    /// Returns the closed RFC 9457 `RoomConflictProblem` conflict code when
    /// this error maps to HTTP `409 Conflict`.
    pub fn conflict_code(&self) -> Option<RoomConflictCode> {
        match self {
            Self::Conflict { code, .. } => Some(*code),
            _ => None,
        }
    }

    /// Returns the visibly recorded rejected [`HandoffSummaryRecord`] if this
    /// failure was a rejected handoff attempt (cycle, budget, authority, policy).
    pub fn visible_rejected_handoff(&self) -> Option<&HandoffSummaryRecord> {
        match self {
            Self::Conflict {
                visible_handoff, ..
            }
            | Self::Forbidden {
                visible_handoff, ..
            } => visible_handoff.as_deref(),
            _ => None,
        }
    }
}

impl fmt::Display for HandoffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation {
                field,
                code,
                detail,
            } => write!(f, "validation error on {field} ({code}): {detail}"),
            Self::Conflict { code, detail, .. } => {
                write!(f, "handoff/cancel conflict ({}): {detail}", code.as_str())
            }
            Self::Forbidden { detail, .. } => write!(f, "forbidden: {detail}"),
            Self::NotFound(detail) => write!(f, "not found: {detail}"),
            Self::StaleExecutionGeneration {
                run_id,
                expected,
                actual,
            } => write!(
                f,
                "stale execution_generation for run {run_id}: expected {expected}, actual {actual}"
            ),
            Self::IllegalStateTransition { entity, from, to } => {
                write!(f, "illegal {entity} transition from {from} to {to}")
            }
            Self::TurnStore(err) => err.fmt(f),
            Self::RoomLifecycle(err) => err.fmt(f),
            Self::BotRunStore(err) => err.fmt(f),
            Self::ApprovalStore(err) => err.fmt(f),
            Self::ToolCallStore(err) => err.fmt(f),
            Self::InvalidClockTimestamp(raw) => {
                write!(f, "invalid RFC 3339 UTC timestamp: {raw}")
            }
        }
    }
}

impl std::error::Error for HandoffError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::TurnStore(err) => Some(err),
            Self::RoomLifecycle(err) => Some(err),
            Self::BotRunStore(err) => Some(err),
            Self::ApprovalStore(err) => Some(err),
            Self::ToolCallStore(err) => Some(err),
            _ => None,
        }
    }
}

impl From<TurnStoreError> for HandoffError {
    fn from(value: TurnStoreError) -> Self {
        Self::TurnStore(value)
    }
}

impl From<RoomLifecycleError> for HandoffError {
    fn from(value: RoomLifecycleError) -> Self {
        Self::RoomLifecycle(value)
    }
}

impl From<BotRunStoreError> for HandoffError {
    fn from(value: BotRunStoreError) -> Self {
        Self::BotRunStore(value)
    }
}

impl From<ApprovalStoreError> for HandoffError {
    fn from(value: ApprovalStoreError) -> Self {
        Self::ApprovalStore(value)
    }
}

impl From<ToolCallStoreError> for HandoffError {
    fn from(value: ToolCallStoreError) -> Self {
        Self::ToolCallStore(value)
    }
}

// ============================================================================
// Commands & results matching OpenAPI contracts
// ============================================================================

/// Parameters for registering a human-initiated turn into [`HandoffCoordinator`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterTurnCommand {
    pub turn_id: String,
    pub room_id: RoomId,
    pub initiator_principal_id: PrincipalId,
    pub trigger_contribution_id: String,
    pub root_contribution_id: String,
    pub input_cutoff_seq: u64,
    pub mandate_version_id: Option<String>,
    pub rebrief_of_artifact_id: Option<String>,
    pub planned_runs: Vec<PlannedDirectRun>,
    pub created_at: Option<String>,
}

/// Direct planned bot run created from a human message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedDirectRun {
    pub run_id: String,
    pub bot_principal_id: PrincipalId,
}

/// Explicit, policy-checked bot handoff request matching OpenAPI
/// `RoomHandoffCreateRequest` plus requested permission and admission estimates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplicitHandoffRequest {
    pub room_id: RoomId,
    pub turn_id: String,
    pub requester_principal_id: PrincipalId,
    pub parent_run_id: String,
    pub target_principal_id: PrincipalId,
    pub task: String,
    pub originating_message_id: String,
    /// Optional explicit permission subset requested for the child run.
    /// When empty, defaults to the intersection of parent and target effective
    /// permissions (never expanding authority).
    pub requested_permissions: BTreeSet<String>,
    pub estimated_tool_calls: u32,
    pub estimated_tokens: u64,
    pub idempotency_key: IdempotencyKey,
}

/// Authoritative response matching OpenAPI `RoomHandoffResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomHandoffResult {
    pub handoff: HandoffSummaryRecord,
    pub child_run: BotRunRecord,
    pub turn: RoomTurnRecord,
    pub room_revision: u64,
    pub idempotent_replay: bool,
}

/// Command matching `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelBranchCommand {
    pub room_id: RoomId,
    pub run_id: String,
    pub actor_principal_id: PrincipalId,
    pub reason: Option<String>,
    pub expected_revision: Option<u64>,
    pub idempotency_key: IdempotencyKey,
}

/// Authoritative response matching OpenAPI `BotRunCancelResult` with propagated
/// pending approval and tool call cancellation evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotRunCancelResult {
    pub turn: RoomTurnRecord,
    pub cancelled_run_ids: Vec<String>,
    pub unaffected_run_ids: Vec<String>,
    pub invalidated_generation: u64,
    pub cancelled_approval_ids: Vec<String>,
    pub cancelled_tool_call_ids: Vec<String>,
    pub room_revision: u64,
    pub idempotent_replay: bool,
}

/// Command matching `POST /api/v1/rooms/{room_id}/turns/{turn_id}/cancel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelTurnCommand {
    pub room_id: RoomId,
    pub turn_id: String,
    pub actor_principal_id: PrincipalId,
    pub reason: Option<String>,
    pub expected_revision: Option<u64>,
    pub idempotency_key: IdempotencyKey,
}

/// Authoritative outcome of full-turn cancellation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCancelResult {
    pub turn: RoomTurnRecord,
    pub cancelled_run_ids: Vec<String>,
    pub retained_contribution_ids: Vec<String>,
    pub invalidated_generation: u64,
    pub cancelled_approval_ids: Vec<String>,
    pub cancelled_tool_call_ids: Vec<String>,
    pub room_revision: u64,
    pub idempotent_replay: bool,
}

/// Adapter result fenced by `execution_generation` to prevent late publication
/// after branch or turn cancellation (R013).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FencedAdapterResult {
    pub room_id: RoomId,
    pub turn_id: String,
    pub run_id: String,
    pub execution_generation: u64,
    pub contribution_id: String,
    pub body: String,
    pub tool_calls_used: u32,
    pub tokens_used: u64,
}

/// Committed reply retained even if sibling branches or the parent turn are
/// later cancelled (R013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommittedRunReply {
    pub contribution_id: String,
    pub turn_id: String,
    pub run_id: String,
    pub bot_principal_id: String,
    pub body: String,
    pub committed_at: String,
}

/// Receipt returned when a fenced adapter result commits cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FencedCompletionReceipt {
    pub run: BotRunRecord,
    pub reply: CommittedRunReply,
    pub linked_handoff: Option<HandoffSummaryRecord>,
    pub turn: RoomTurnRecord,
}

// ============================================================================
// Internal coordinator state
// ============================================================================

#[derive(Debug, Clone)]
struct ManagedTurn {
    record: RoomTurnRecord,
    tracker: TurnBudgetTracker,
    run_tokens: BTreeMap<String, WorkerCancellationToken>,
    pending_approvals: BTreeMap<String, TrackedPendingApproval>,
    pending_tool_calls: BTreeMap<String, TrackedPendingToolCall>,
    committed_replies: BTreeMap<String, CommittedRunReply>,
    backed_by_turn_store: bool,
}

#[derive(Debug, Clone)]
struct IdempotencyEntry<T> {
    fingerprint: [u8; 32],
    room_id: String,
    result: T,
}

#[derive(Debug, Default)]
struct CoordinatorState {
    rooms: BTreeMap<RoomId, RoomHandoffPolicy>,
    turns: BTreeMap<(RoomId, String), ManagedTurn>,
    run_to_turn: BTreeMap<(RoomId, String), String>,
    handoff_idem: BTreeMap<(String, String, String), IdempotencyEntry<RoomHandoffResult>>,
    branch_cancel_idem: BTreeMap<(String, String, String), IdempotencyEntry<BotRunCancelResult>>,
    turn_cancel_idem: BTreeMap<(String, String, String), IdempotencyEntry<TurnCancelResult>>,
    handoff_seq: u64,
}

// ============================================================================
// HandoffCoordinator
// ============================================================================

/// Runtime coordinator enforcing explicit bounded handoffs, cycle rejection,
/// shared turn budgets, branch/turn cancellation, pending call/approval stop,
/// and `execution_generation` late-result fencing (R011, R012, R013).
#[derive(Clone)]
pub struct HandoffCoordinator {
    clock: Arc<dyn SchedulerClock>,
    state: Arc<Mutex<CoordinatorState>>,
    turn_store: Option<TurnStore>,
    bot_run_store: Option<BotRunStore>,
    approval_store: Option<ApprovalStore>,
    tool_call_store: Option<ToolCallStore>,
}

impl Default for HandoffCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl HandoffCoordinator {
    pub fn new() -> Self {
        Self {
            clock: Arc::new(SystemSchedulerClock),
            state: Arc::new(Mutex::new(CoordinatorState::default())),
            turn_store: None,
            bot_run_store: None,
            approval_store: None,
            tool_call_store: None,
        }
    }

    pub fn with_clock(mut self, clock: Arc<dyn SchedulerClock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_turn_store(mut self, turn_store: TurnStore) -> Self {
        self.turn_store = Some(turn_store);
        self
    }

    pub fn with_bot_run_store(mut self, bot_run_store: BotRunStore) -> Self {
        self.bot_run_store = Some(bot_run_store);
        self
    }

    pub fn with_approval_store(mut self, approval_store: ApprovalStore) -> Self {
        self.approval_store = Some(approval_store);
        self
    }

    pub fn with_tool_call_store(mut self, tool_call_store: ToolCallStore) -> Self {
        self.tool_call_store = Some(tool_call_store);
        self
    }

    /// Registers or refreshes a room's handoff policy, limits and active roster.
    pub fn register_room_policy(&self, policy: RoomHandoffPolicy) {
        let mut guard = self.lock_state();
        guard.rooms.insert(policy.room_id.clone(), policy);
    }

    /// Updates a room's lifecycle status (e.g., `Archived` or `Expired`).
    pub fn set_room_status(
        &self,
        room_id: &RoomId,
        status: RoomStatus,
    ) -> Result<(), HandoffError> {
        let mut guard = self.lock_state();
        let room = guard
            .rooms
            .get_mut(room_id)
            .ok_or_else(|| HandoffError::NotFound(format!("room {room_id} is not registered")))?;
        room.room_status = status;
        Ok(())
    }

    /// Imports an existing SQLite-persisted room turn and room policy into the
    /// coordinator so branch/turn cancellations propagate directly into
    /// [`TurnStore`] and honor durable `execution_generation` fencing.
    pub async fn import_turn_from_store(
        &self,
        lifecycle_store: &RoomLifecycleStore,
        turn_store: &TurnStore,
        actor_principal_id: &PrincipalId,
        room_id: &RoomId,
        turn_id: &str,
    ) -> Result<RoomTurnRecord, HandoffError> {
        let now = self.clock.now_rfc3339();
        let detail = lifecycle_store
            .get_room_detail(actor_principal_id, room_id, &now)
            .await?;
        let policy = RoomHandoffPolicy::from_room_detail(&detail)?;
        let snap = turn_store
            .get_scheduler_turn(room_id, turn_id, &now)
            .await?;
        let turn = snap.turn;

        let domain_turn_id =
            TurnId::parse(&turn.turn_id).map_err(|_| HandoffError::Validation {
                field: "turn_id",
                code: "invalid_identifier",
                detail: "Turn store returned invalid turn_id.".to_owned(),
            })?;
        let limits = RoomExecutionLimits::new(
            policy.execution_limits.max_active_turns_per_bot(),
            turn.budget_usage.max_bot_replies,
            turn.budget_usage.max_handoff_hops,
            turn.budget_usage.max_runs,
            turn.budget_usage.max_tool_calls,
            turn.budget_usage.token_budget,
            turn.budget_usage.run_timeout_seconds,
        )
        .map_err(|err| HandoffError::Validation {
            field: "budget_usage",
            code: "invalid_limits",
            detail: err.to_string(),
        })?;

        let has_persisted_handoffs = turn
            .handoffs
            .iter()
            .any(|h| h.status != HandoffStatus::Rejected.as_str() && h.child_run_id.is_some())
            || turn.runs.iter().any(|r| r.parent_run_id.is_some());
        let mut tracker = TurnBudgetTracker::new(
            domain_turn_id,
            room_id.clone(),
            limits,
            policy.allow_handoffs || has_persisted_handoffs,
        );
        let mut direct_plans = Vec::new();
        for run in turn.runs.iter().filter(|r| r.parent_run_id.is_none()) {
            let run_id = BotRunId::parse(&run.run_id).map_err(|_| HandoffError::Validation {
                field: "run_id",
                code: "invalid_identifier",
                detail: "Turn store returned invalid run_id.".to_owned(),
            })?;
            let bot_pid = PrincipalId::parse(&run.bot_principal_id).map_err(|_| {
                HandoffError::Validation {
                    field: "bot_principal_id",
                    code: "invalid_identifier",
                    detail: "Turn store returned invalid bot_principal_id.".to_owned(),
                }
            })?;
            let perms = policy
                .active_bots
                .get(&bot_pid)
                .map(|b| b.effective_permissions.clone())
                .unwrap_or_default();
            direct_plans.push(DirectRunPlan {
                run_id,
                bot_principal_id: bot_pid,
                active_turns_in_room: 0,
                effective_permissions: perms,
            });
        }
        if !direct_plans.is_empty() {
            tracker
                .plan_direct_replies(direct_plans)
                .map_err(|err| map_turn_rule_error(err, None))?;
        }

        // Replay persisted handoff edges and child runs in topological hop order
        // so cycle detection, run caps, and `record_usage` remain intact.
        let mut accepted_handoffs: Vec<&HandoffSummaryRecord> = turn
            .handoffs
            .iter()
            .filter(|h| h.status != HandoffStatus::Rejected.as_str() && h.child_run_id.is_some())
            .collect();
        accepted_handoffs.sort_by(|a, b| {
            a.hop_depth
                .cmp(&b.hop_depth)
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.handoff_id.cmp(&b.handoff_id))
        });

        let mut replayed_child_runs = BTreeSet::new();
        for handoff in accepted_handoffs {
            let Some(child_run_id_str) = handoff.child_run_id.as_deref() else {
                continue;
            };
            let handoff_id =
                HandoffId::parse(&handoff.handoff_id).map_err(|_| HandoffError::Validation {
                    field: "handoff_id",
                    code: "invalid_identifier",
                    detail: "Turn store returned invalid handoff_id.".to_owned(),
                })?;
            let parent_run_id =
                BotRunId::parse(&handoff.parent_run_id).map_err(|_| HandoffError::Validation {
                    field: "parent_run_id",
                    code: "invalid_identifier",
                    detail: "Turn store returned invalid parent_run_id.".to_owned(),
                })?;
            let child_run_id =
                BotRunId::parse(child_run_id_str).map_err(|_| HandoffError::Validation {
                    field: "child_run_id",
                    code: "invalid_identifier",
                    detail: "Turn store returned invalid child_run_id.".to_owned(),
                })?;
            let target_bot = PrincipalId::parse(&handoff.target_principal_id).map_err(|_| {
                HandoffError::Validation {
                    field: "target_principal_id",
                    code: "invalid_identifier",
                    detail: "Turn store returned invalid target_principal_id.".to_owned(),
                }
            })?;
            let target_perms = policy
                .active_bots
                .get(&target_bot)
                .map(|b| b.effective_permissions.clone())
                .unwrap_or_default();
            let parent_perms = tracker
                .runs()
                .get(&parent_run_id)
                .map(|n| n.effective_permissions.clone())
                .unwrap_or_default();
            let requested_permissions = parent_perms.intersection(&target_perms).cloned().collect();
            tracker
                .request_handoff(HandoffRequest {
                    handoff_id,
                    parent_run_id,
                    child_run_id,
                    target_bot,
                    target_active_turns_in_room: 0,
                    target_effective_permissions: target_perms,
                    requested_permissions,
                    estimated_tool_calls: 0,
                    estimated_tokens: 0,
                    elapsed_ms: 0,
                })
                .map_err(|err| map_turn_rule_error(err, None))?;
            replayed_child_runs.insert(child_run_id_str.to_owned());
        }

        // Defensively replay any persisted child runs that lacked a matching
        // `room_handoffs` row so every run in `turn.runs` exists in `tracker`.
        let mut orphan_child_runs: Vec<&BotRunRecord> = turn
            .runs
            .iter()
            .filter(|r| r.parent_run_id.is_some() && !replayed_child_runs.contains(&r.run_id))
            .collect();
        orphan_child_runs.sort_by(|a, b| {
            a.hop_depth
                .cmp(&b.hop_depth)
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.run_id.cmp(&b.run_id))
        });
        for (idx, child_run) in orphan_child_runs.into_iter().enumerate() {
            let Some(parent_id_str) = child_run.parent_run_id.as_deref() else {
                continue;
            };
            let synthetic_hid = HandoffId::parse(format!("hnd_imp_{}", idx + 1)).map_err(|_| {
                HandoffError::Validation {
                    field: "handoff_id",
                    code: "invalid_identifier",
                    detail: "Failed to build replay handoff id.".to_owned(),
                }
            })?;
            let parent_run_id =
                BotRunId::parse(parent_id_str).map_err(|_| HandoffError::Validation {
                    field: "parent_run_id",
                    code: "invalid_identifier",
                    detail: "Turn store returned invalid parent_run_id.".to_owned(),
                })?;
            let child_run_id =
                BotRunId::parse(&child_run.run_id).map_err(|_| HandoffError::Validation {
                    field: "run_id",
                    code: "invalid_identifier",
                    detail: "Turn store returned invalid child run_id.".to_owned(),
                })?;
            let target_bot = PrincipalId::parse(&child_run.bot_principal_id).map_err(|_| {
                HandoffError::Validation {
                    field: "bot_principal_id",
                    code: "invalid_identifier",
                    detail: "Turn store returned invalid bot_principal_id.".to_owned(),
                }
            })?;
            let target_perms = policy
                .active_bots
                .get(&target_bot)
                .map(|b| b.effective_permissions.clone())
                .unwrap_or_default();
            let parent_perms = tracker
                .runs()
                .get(&parent_run_id)
                .map(|n| n.effective_permissions.clone())
                .unwrap_or_default();
            let requested_permissions = parent_perms.intersection(&target_perms).cloned().collect();
            tracker
                .request_handoff(HandoffRequest {
                    handoff_id: synthetic_hid,
                    parent_run_id,
                    child_run_id,
                    target_bot,
                    target_active_turns_in_room: 0,
                    target_effective_permissions: target_perms,
                    requested_permissions,
                    estimated_tool_calls: 0,
                    estimated_tokens: 0,
                    elapsed_ms: 0,
                })
                .map_err(|err| map_turn_rule_error(err, None))?;
        }

        // Seed accumulated shared budget usage (tool calls, tokens, elapsed_ms)
        // from persisted turn state so budgets never reset to zero on import.
        if let Some(first_run) = turn.runs.first() {
            let first_run_id =
                BotRunId::parse(&first_run.run_id).map_err(|_| HandoffError::Validation {
                    field: "run_id",
                    code: "invalid_identifier",
                    detail: "Turn store returned invalid run_id.".to_owned(),
                })?;
            let clamped_tools = turn
                .budget_usage
                .tool_calls_used
                .min(limits.max_tool_calls_per_turn());
            let clamped_tokens = turn.budget_usage.tokens_used.min(limits.token_budget());
            let clamped_elapsed = turn.budget_usage.elapsed_ms.min(limits.run_timeout_ms());
            if clamped_tools > 0 || clamped_tokens > 0 || clamped_elapsed > 0 {
                tracker
                    .record_usage(
                        &first_run_id,
                        clamped_tools,
                        clamped_tokens,
                        clamped_elapsed,
                    )
                    .map_err(|err| map_turn_rule_error(err, None))?;
            }
        }

        // Load active tool calls and linked pending approvals from durable
        // `ToolCallStore` when attached so imported cancellation stops them too.
        let mut pending_approvals = BTreeMap::new();
        let mut pending_tool_calls = BTreeMap::new();
        if let Some(tc_store) = self.tool_call_store.as_ref() {
            for run in &turn.runs {
                if let Ok(parsed_run_id) = BotRunId::parse(&run.run_id) {
                    let receipts = tc_store.list_for_run(room_id, &parsed_run_id).await?;
                    for receipt in receipts {
                        if is_active_store_tool_call_status(receipt.status) {
                            let status = if receipt.status == StoreToolCallStatus::Running {
                                PendingWorkStatus::Running
                            } else {
                                PendingWorkStatus::Pending
                            };
                            pending_tool_calls.insert(
                                receipt.tool_call_id.clone(),
                                TrackedPendingToolCall {
                                    tool_call_id: receipt.tool_call_id.clone(),
                                    run_id: run.run_id.clone(),
                                    status,
                                    cancelled_at: None,
                                },
                            );
                        }
                        if receipt.approval_status.as_deref() == Some("pending") {
                            if let Some(aid) = receipt.approval_id.as_ref() {
                                pending_approvals.insert(
                                    aid.clone(),
                                    TrackedPendingApproval {
                                        approval_id: aid.clone(),
                                        run_id: run.run_id.clone(),
                                        status: PendingWorkStatus::Pending,
                                        cancelled_at: None,
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }

        let mut run_tokens = BTreeMap::new();
        let mut committed_replies = BTreeMap::new();
        let mut max_imported_seq = 0_u64;
        for handoff in &turn.handoffs {
            if let Some(seq) = parse_numeric_suffix(&handoff.handoff_id, "hnd_") {
                max_imported_seq = max_imported_seq.max(seq);
            }
        }
        for run in &turn.runs {
            if let Some(seq) = parse_numeric_suffix(&run.run_id, "run_hnd_") {
                max_imported_seq = max_imported_seq.max(seq);
            }
            let token = WorkerCancellationToken::new();
            if run.status == RoomBotRunStatus::Cancelled.as_str() {
                token.cancel();
            }
            run_tokens.insert(run.run_id.clone(), token);
            if run.status == RoomBotRunStatus::Completed.as_str() {
                if let Some(cid) = run.contribution_id.as_ref() {
                    committed_replies.insert(
                        cid.clone(),
                        CommittedRunReply {
                            contribution_id: cid.clone(),
                            turn_id: turn.turn_id.clone(),
                            run_id: run.run_id.clone(),
                            bot_principal_id: run.bot_principal_id.clone(),
                            body: String::new(),
                            committed_at: run
                                .completed_at
                                .clone()
                                .unwrap_or_else(|| turn.updated_at.clone()),
                        },
                    );
                }
            }
        }

        let mut guard = self.lock_state();
        guard.handoff_seq = guard.handoff_seq.max(max_imported_seq);
        guard.rooms.insert(room_id.clone(), policy);
        for run in &turn.runs {
            guard
                .run_to_turn
                .insert((room_id.clone(), run.run_id.clone()), turn.turn_id.clone());
        }
        guard.turns.insert(
            (room_id.clone(), turn.turn_id.clone()),
            ManagedTurn {
                record: turn.clone(),
                tracker,
                run_tokens,
                pending_approvals,
                pending_tool_calls,
                committed_replies,
                backed_by_turn_store: true,
            },
        );
        Ok(turn)
    }

    /// Registers a new human-initiated turn enforcing direct reply fan-out,
    /// per-bot room concurrency, and shared run caps (D007, R009, R010, R012).
    pub fn register_turn(&self, cmd: RegisterTurnCommand) -> Result<RoomTurnRecord, HandoffError> {
        validate_identifier(&cmd.turn_id, "turn_id")?;
        validate_identifier(&cmd.trigger_contribution_id, "trigger_contribution_id")?;
        validate_identifier(&cmd.root_contribution_id, "root_contribution_id")?;
        if cmd.planned_runs.is_empty() {
            return Err(HandoffError::Validation {
                field: "planned_runs",
                code: "empty_plan",
                detail: "A turn must schedule at least one bot run.".to_owned(),
            });
        }
        let now = match cmd.created_at {
            Some(ts) => {
                validate_utc_timestamp(&ts)?;
                ts
            }
            None => self.clock.now_rfc3339(),
        };

        let mut guard = self.lock_state();
        let room = guard
            .rooms
            .get(&cmd.room_id)
            .ok_or_else(|| {
                HandoffError::NotFound(format!("room {} is not registered", cmd.room_id))
            })?
            .clone();
        ensure_room_active(room.room_status)?;

        if guard
            .turns
            .contains_key(&(cmd.room_id.clone(), cmd.turn_id.clone()))
        {
            return Err(HandoffError::Conflict {
                code: RoomConflictCode::StaleRevision,
                detail: format!("turn {} is already registered", cmd.turn_id),
                visible_handoff: None,
            });
        }

        let domain_turn_id = TurnId::parse(&cmd.turn_id).map_err(|_| HandoffError::Validation {
            field: "turn_id",
            code: "invalid_identifier",
            detail: "turn_id must match the contract identifier pattern.".to_owned(),
        })?;

        let mut tracker = TurnBudgetTracker::new(
            domain_turn_id,
            cmd.room_id.clone(),
            room.execution_limits,
            room.allow_handoffs,
        );

        let mut direct_plans = Vec::with_capacity(cmd.planned_runs.len());
        let mut bot_runs = Vec::with_capacity(cmd.planned_runs.len());
        let mut planned_bot_ids = Vec::with_capacity(cmd.planned_runs.len());
        let mut run_tokens = BTreeMap::new();

        for planned in &cmd.planned_runs {
            validate_identifier(&planned.run_id, "run_id")?;
            if guard
                .run_to_turn
                .contains_key(&(cmd.room_id.clone(), planned.run_id.clone()))
            {
                return Err(HandoffError::Conflict {
                    code: RoomConflictCode::StaleRevision,
                    detail: format!(
                        "run {} is already registered in room {}",
                        planned.run_id, cmd.room_id
                    ),
                    visible_handoff: None,
                });
            }
            let Some(bot_spec) = room.active_bots.get(&planned.bot_principal_id) else {
                return Err(HandoffError::Forbidden {
                    detail: format!(
                        "target {} is not an active bot in room {}",
                        planned.bot_principal_id, cmd.room_id
                    ),
                    visible_handoff: None,
                });
            };
            if !bot_spec.active {
                return Err(HandoffError::Forbidden {
                    detail: format!(
                        "bot {} is not active in room {}",
                        planned.bot_principal_id, cmd.room_id
                    ),
                    visible_handoff: None,
                });
            }

            let active_turns_in_room = count_active_turns_for_bot_in_room(
                &guard,
                &cmd.room_id,
                &planned.bot_principal_id,
                None,
            );
            let run_id =
                BotRunId::parse(&planned.run_id).map_err(|_| HandoffError::Validation {
                    field: "run_id",
                    code: "invalid_identifier",
                    detail: "run_id must match the contract identifier pattern.".to_owned(),
                })?;
            direct_plans.push(DirectRunPlan {
                run_id,
                bot_principal_id: planned.bot_principal_id.clone(),
                active_turns_in_room,
                effective_permissions: bot_spec.effective_permissions.clone(),
            });
            planned_bot_ids.push(planned.bot_principal_id.as_str().to_owned());
            bot_runs.push(BotRunRecord {
                run_id: planned.run_id.clone(),
                turn_id: cmd.turn_id.clone(),
                room_id: cmd.room_id.as_str().to_owned(),
                bot_principal_id: planned.bot_principal_id.as_str().to_owned(),
                bot_display_name: bot_spec.display_name.clone(),
                status: RoomBotRunStatus::Queued.as_str().to_owned(),
                revision: 1,
                execution_generation: 1,
                queue_position: Some(1),
                parent_run_id: None,
                hop_depth: 0,
                input_cutoff_seq: cmd.input_cutoff_seq,
                contribution_id: None,
                failure_reason: None,
                tool_calls_used: 0,
                tokens_used: 0,
                started_at: None,
                completed_at: None,
                created_at: now.clone(),
            });
            run_tokens.insert(planned.run_id.clone(), WorkerCancellationToken::new());
        }

        tracker
            .plan_direct_replies(direct_plans)
            .map_err(|err| map_turn_rule_error(err, None))?;

        let record = RoomTurnRecord {
            turn_id: cmd.turn_id.clone(),
            room_id: cmd.room_id.as_str().to_owned(),
            revision: 1,
            initiator_principal_id: cmd.initiator_principal_id.as_str().to_owned(),
            trigger_contribution_id: cmd.trigger_contribution_id,
            root_contribution_id: cmd.root_contribution_id,
            status: RoomTurnStatus::Queued.as_str().to_owned(),
            input_cutoff_seq: cmd.input_cutoff_seq,
            policy_revision: room.policy_revision,
            roster_revision: room.roster_revision,
            mandate_version_id: cmd.mandate_version_id,
            rebrief_of_artifact_id: cmd.rebrief_of_artifact_id,
            planned_bot_principal_ids: planned_bot_ids,
            runs: bot_runs,
            handoffs: Vec::new(),
            missing_contributions: Vec::new(),
            budget_usage: usage_to_record(tracker.usage()),
            coordinator_synthesis_contribution_id: None,
            created_at: now.clone(),
            updated_at: now,
            settled_at: None,
            wall_time_ms: Some(0),
            convened_display: None,
            thread_summary: None,
        };

        for run in &record.runs {
            guard.run_to_turn.insert(
                (cmd.room_id.clone(), run.run_id.clone()),
                cmd.turn_id.clone(),
            );
        }
        guard.turns.insert(
            (cmd.room_id.clone(), cmd.turn_id),
            ManagedTurn {
                record: record.clone(),
                tracker,
                run_tokens,
                pending_approvals: BTreeMap::new(),
                pending_tool_calls: BTreeMap::new(),
                committed_replies: BTreeMap::new(),
                backed_by_turn_store: false,
            },
        );
        Ok(record)
    }

    /// Transitions a queued run into `running`, returning its cancellation
    /// token so callers can observe atomic cancellation immediately.
    pub fn start_run(
        &self,
        room_id: &RoomId,
        run_id: &str,
    ) -> Result<(BotRunRecord, WorkerCancellationToken), HandoffError> {
        let now = self.clock.now_rfc3339();
        let mut guard = self.lock_state();
        let room = guard
            .rooms
            .get(room_id)
            .ok_or_else(|| HandoffError::NotFound(format!("room {room_id} is not registered")))?;
        ensure_room_active(room.room_status)?;

        let turn_id = guard
            .run_to_turn
            .get(&(room_id.clone(), run_id.to_owned()))
            .cloned()
            .ok_or_else(|| HandoffError::NotFound(format!("run {run_id} not found")))?;
        let managed = guard
            .turns
            .get_mut(&(room_id.clone(), turn_id))
            .ok_or_else(|| HandoffError::NotFound(format!("turn for run {run_id} not found")))?;

        let run = managed
            .record
            .runs
            .iter_mut()
            .find(|r| r.run_id == run_id)
            .ok_or_else(|| HandoffError::NotFound(format!("run {run_id} not found")))?;
        let current = RoomBotRunStatus::parse(&run.status).unwrap_or(RoomBotRunStatus::Failed);
        if !current.can_transition_to(RoomBotRunStatus::Running) {
            return Err(HandoffError::IllegalStateTransition {
                entity: "bot_run",
                from: current.as_str().to_owned(),
                to: RoomBotRunStatus::Running.as_str().to_owned(),
            });
        }
        run.status = RoomBotRunStatus::Running.as_str().to_owned();
        run.revision += 1;
        run.queue_position = None;
        if run.started_at.is_none() {
            run.started_at = Some(now.clone());
        }
        let updated_run = run.clone();
        managed.record.revision += 1;
        sync_turn_active_status(&mut managed.record, &now);
        let token = managed
            .run_tokens
            .entry(run_id.to_owned())
            .or_insert_with(WorkerCancellationToken::new)
            .clone();
        Ok((updated_run, token))
    }

    /// Transitions a `running` run into `awaiting_approval` and optionally
    /// attaches a pending approval identifier that will be cancelled if the
    /// branch or turn is cancelled (R010, R013).
    pub fn mark_run_awaiting_approval(
        &self,
        room_id: &RoomId,
        run_id: &str,
        expected_execution_generation: u64,
        approval_id: Option<&str>,
    ) -> Result<BotRunRecord, HandoffError> {
        if let Some(aid) = approval_id {
            validate_identifier(aid, "approval_id")?;
        }
        let now = self.clock.now_rfc3339();
        let mut guard = self.lock_state();
        let room = guard
            .rooms
            .get(room_id)
            .ok_or_else(|| HandoffError::NotFound(format!("room {room_id} is not registered")))?;
        ensure_room_active(room.room_status)?;

        let turn_id = guard
            .run_to_turn
            .get(&(room_id.clone(), run_id.to_owned()))
            .cloned()
            .ok_or_else(|| HandoffError::NotFound(format!("run {run_id} not found")))?;
        let managed = guard
            .turns
            .get_mut(&(room_id.clone(), turn_id))
            .ok_or_else(|| HandoffError::NotFound(format!("turn for run {run_id} not found")))?;

        let run = managed
            .record
            .runs
            .iter_mut()
            .find(|r| r.run_id == run_id)
            .ok_or_else(|| HandoffError::NotFound(format!("run {run_id} not found")))?;
        if run.execution_generation != expected_execution_generation {
            return Err(HandoffError::StaleExecutionGeneration {
                run_id: run_id.to_owned(),
                expected: expected_execution_generation,
                actual: run.execution_generation,
            });
        }
        let current = RoomBotRunStatus::parse(&run.status).unwrap_or(RoomBotRunStatus::Failed);
        if !current.can_transition_to(RoomBotRunStatus::AwaitingApproval) {
            return Err(HandoffError::IllegalStateTransition {
                entity: "bot_run",
                from: current.as_str().to_owned(),
                to: RoomBotRunStatus::AwaitingApproval.as_str().to_owned(),
            });
        }
        run.status = RoomBotRunStatus::AwaitingApproval.as_str().to_owned();
        run.revision += 1;
        let updated_run = run.clone();

        if let Some(aid) = approval_id {
            managed.pending_approvals.insert(
                aid.to_owned(),
                TrackedPendingApproval {
                    approval_id: aid.to_owned(),
                    run_id: run_id.to_owned(),
                    status: PendingWorkStatus::Pending,
                    cancelled_at: None,
                },
            );
        }
        managed.record.revision += 1;
        sync_turn_active_status(&mut managed.record, &now);
        Ok(updated_run)
    }

    /// Registers a pending or running tool call attached to a `BotRun` so
    /// branch/turn cancellation stops it atomically (R013).
    pub fn register_pending_tool_call(
        &self,
        room_id: &RoomId,
        run_id: &str,
        tool_call_id: &str,
    ) -> Result<TrackedPendingToolCall, HandoffError> {
        validate_identifier(tool_call_id, "tool_call_id")?;
        let mut guard = self.lock_state();
        let room = guard
            .rooms
            .get(room_id)
            .ok_or_else(|| HandoffError::NotFound(format!("room {room_id} is not registered")))?;
        ensure_room_active(room.room_status)?;

        let turn_id = guard
            .run_to_turn
            .get(&(room_id.clone(), run_id.to_owned()))
            .cloned()
            .ok_or_else(|| HandoffError::NotFound(format!("run {run_id} not found")))?;
        let managed = guard
            .turns
            .get_mut(&(room_id.clone(), turn_id))
            .ok_or_else(|| HandoffError::NotFound(format!("turn for run {run_id} not found")))?;
        let Some(run) = managed.record.runs.iter().find(|r| r.run_id == run_id) else {
            return Err(HandoffError::NotFound(format!("run {run_id} not found")));
        };
        if RoomBotRunStatus::parse(&run.status).is_some_and(RoomBotRunStatus::is_terminal) {
            return Err(HandoffError::IllegalStateTransition {
                entity: "bot_run",
                from: run.status.clone(),
                to: "register_tool_call".to_owned(),
            });
        }
        let handle = TrackedPendingToolCall {
            tool_call_id: tool_call_id.to_owned(),
            run_id: run_id.to_owned(),
            status: PendingWorkStatus::Running,
            cancelled_at: None,
        };
        managed
            .pending_tool_calls
            .insert(tool_call_id.to_owned(), handle.clone());
        Ok(handle)
    }

    /// Records shared turn tool-call, token, and elapsed-time usage for an
    /// active run against all branches of the turn (R012).
    pub fn record_run_usage(
        &self,
        room_id: &RoomId,
        turn_id: &str,
        run_id: &str,
        tool_calls_delta: u32,
        tokens_delta: u64,
    ) -> Result<TurnBudgetUsageRecord, HandoffError> {
        let now = self.clock.now_rfc3339();
        let mut guard = self.lock_state();
        let room = guard
            .rooms
            .get(room_id)
            .ok_or_else(|| HandoffError::NotFound(format!("room {room_id} is not registered")))?;
        ensure_room_active(room.room_status)?;

        let managed = guard
            .turns
            .get_mut(&(room_id.clone(), turn_id.to_owned()))
            .ok_or_else(|| HandoffError::NotFound(format!("turn {turn_id} not found")))?;
        let elapsed_ms = elapsed_millis_between(&managed.record.created_at, &now)?;
        let domain_run_id = BotRunId::parse(run_id).map_err(|_| HandoffError::Validation {
            field: "run_id",
            code: "invalid_identifier",
            detail: "run_id must match the contract identifier pattern.".to_owned(),
        })?;
        let usage = managed
            .tracker
            .record_usage(&domain_run_id, tool_calls_delta, tokens_delta, elapsed_ms)
            .map_err(|err| map_turn_rule_error(err, None))?;
        if let Some(run) = managed.record.runs.iter_mut().find(|r| r.run_id == run_id) {
            run.tool_calls_used = run.tool_calls_used.saturating_add(tool_calls_delta);
            run.tokens_used = run.tokens_used.saturating_add(tokens_delta);
        }
        let usage_record = usage_to_record(usage);
        managed.record.budget_usage = usage_record.clone();
        managed.record.revision += 1;
        managed.record.updated_at = now;
        Ok(usage_record)
    }

    /// Validates and records an explicit, policy-permitted bot handoff within
    /// an active turn (R011, R012, D007).
    ///
    /// Rejects self, reciprocal, and transitive cycles (`CycleRejected`),
    /// shared fan-out/hop/run/call/token/time budget overruns (`BudgetExceeded`),
    /// disabled handoffs, non-active targets, and authority expansion — ALWAYS
    /// recording a visible `status = "rejected"` [`HandoffSummaryRecord`] on
    /// the turn without mutating budgets, plans, or existing runs.
    pub fn request_handoff(
        &self,
        req: ExplicitHandoffRequest,
    ) -> Result<RoomHandoffResult, HandoffError> {
        validate_identifier(&req.turn_id, "turn_id")?;
        validate_identifier(&req.parent_run_id, "parent_run_id")?;
        validate_identifier(&req.originating_message_id, "originating_message_id")?;
        let trimmed_task = req.task.trim();
        if trimmed_task.is_empty() || trimmed_task.chars().count() > MAX_HANDOFF_TASK_CHARS {
            return Err(HandoffError::Validation {
                field: "task",
                code: "invalid_length",
                detail: format!(
                    "Handoff task must be between 1 and {MAX_HANDOFF_TASK_CHARS} characters."
                ),
            });
        }

        let now = self.clock.now_rfc3339();
        let fingerprint = fingerprint_handoff_request(&req);
        let idem_key = (
            req.requester_principal_id.as_str().to_owned(),
            OP_HANDOFF_CREATE.to_owned(),
            req.idempotency_key.as_str().to_owned(),
        );

        let mut guard = self.lock_state();
        if let Some(existing) = guard.handoff_idem.get(&idem_key) {
            if existing.fingerprint != fingerprint || existing.room_id != req.room_id.as_str() {
                return Err(HandoffError::Conflict {
                    code: RoomConflictCode::ConflictingIdempotencyKey,
                    detail: "Idempotency key was reused with a different handoff payload."
                        .to_owned(),
                    visible_handoff: None,
                });
            }
            let mut replayed = existing.result.clone();
            replayed.idempotent_replay = true;
            return Ok(replayed);
        }

        let room = guard
            .rooms
            .get(&req.room_id)
            .ok_or_else(|| {
                HandoffError::NotFound(format!("room {} is not registered", req.room_id))
            })?
            .clone();
        ensure_room_active(room.room_status)?;

        // Check target concurrency across OTHER active turns in this room before
        // taking a mutable borrow on the target turn.
        let target_other_active_turns = count_active_turns_for_bot_in_room(
            &guard,
            &req.room_id,
            &req.target_principal_id,
            Some(&req.turn_id),
        );

        let next_seq = {
            guard.handoff_seq += 1;
            guard.handoff_seq
        };
        let handoff_id_str = format!("hnd_{next_seq:06}");
        let child_run_id_str = format!("run_hnd_{next_seq:06}");

        let managed = guard
            .turns
            .get_mut(&(req.room_id.clone(), req.turn_id.clone()))
            .ok_or_else(|| HandoffError::NotFound(format!("turn {} not found", req.turn_id)))?;

        // 1. Turn must be active; settled turns require a new human request (R012).
        let turn_status =
            RoomTurnStatus::parse(&managed.record.status).unwrap_or(RoomTurnStatus::Failed);
        if turn_status.is_terminal() {
            let reason = format!(
                "budget_exceeded: turn {} is already {} ; further work requires a new human request",
                req.turn_id, turn_status
            );
            let rejected = record_visible_rejection(
                managed,
                &handoff_id_str,
                &req,
                trimmed_task,
                1,
                &reason,
                &now,
            );
            return Err(HandoffError::Conflict {
                code: RoomConflictCode::BudgetExceeded,
                detail: reason,
                visible_handoff: Some(Box::new(rejected)),
            });
        }

        // 2. Verify parent run exists, belongs to requester, requester is still
        //    an active bot in the room, and parent run is currently Running.
        let Some(parent_run) = managed
            .record
            .runs
            .iter()
            .find(|r| r.run_id == req.parent_run_id)
            .cloned()
        else {
            return Err(HandoffError::NotFound(format!(
                "parent run {} does not exist in turn {}",
                req.parent_run_id, req.turn_id
            )));
        };
        if parent_run.bot_principal_id != req.requester_principal_id.as_str() {
            return Err(HandoffError::Forbidden {
                detail: format!(
                    "requester {} does not own parent run {}",
                    req.requester_principal_id, req.parent_run_id
                ),
                visible_handoff: None,
            });
        }
        let parent_hop_depth = parent_run.hop_depth.saturating_add(1).max(1);
        let requester_is_active_bot = room
            .active_bots
            .get(&req.requester_principal_id)
            .is_some_and(|b| b.active);
        if !requester_is_active_bot {
            let reason = format!(
                "requester {} is no longer an active bot in room {}",
                req.requester_principal_id, req.room_id
            );
            let rejected = record_visible_rejection(
                managed,
                &handoff_id_str,
                &req,
                trimmed_task,
                parent_hop_depth,
                &reason,
                &now,
            );
            return Err(HandoffError::Forbidden {
                detail: reason,
                visible_handoff: Some(Box::new(rejected)),
            });
        }
        if parent_run.status != RoomBotRunStatus::Running.as_str() {
            let reason = format!(
                "parent run {} is {} (handoffs require a running parent)",
                parent_run.run_id, parent_run.status
            );
            let rejected = record_visible_rejection(
                managed,
                &handoff_id_str,
                &req,
                trimmed_task,
                parent_hop_depth,
                &reason,
                &now,
            );
            return Err(HandoffError::Forbidden {
                detail: reason,
                visible_handoff: Some(Box::new(rejected)),
            });
        }

        // 3. Originating message must belong to this turn (trigger or committed reply).
        let valid_origin = req.originating_message_id == managed.record.trigger_contribution_id
            || managed
                .committed_replies
                .contains_key(&req.originating_message_id);
        if !valid_origin {
            return Err(HandoffError::Validation {
                field: "originating_message_id",
                code: "unknown_originating_message",
                detail: format!(
                    "originating_message_id {} does not belong to turn {}",
                    req.originating_message_id, req.turn_id
                ),
            });
        }

        // 4. Policy gate: room policy must permit handoffs (R011).
        if !room.allow_handoffs {
            let reason = "handoffs_disabled: bot handoffs are disabled by room policy".to_owned();
            let rejected = record_visible_rejection(
                managed,
                &handoff_id_str,
                &req,
                trimmed_task,
                parent_hop_depth,
                &reason,
                &now,
            );
            return Err(HandoffError::Forbidden {
                detail: reason,
                visible_handoff: Some(Box::new(rejected)),
            });
        }

        // 5. Target must be an active member bot in this room (no self-invite or human handoff).
        let Some(target_spec) = room.active_bots.get(&req.target_principal_id) else {
            let reason = format!(
                "target {} is not an active bot in room {}",
                req.target_principal_id, req.room_id
            );
            let rejected = record_visible_rejection(
                managed,
                &handoff_id_str,
                &req,
                trimmed_task,
                parent_hop_depth,
                &reason,
                &now,
            );
            return Err(HandoffError::Forbidden {
                detail: reason,
                visible_handoff: Some(Box::new(rejected)),
            });
        };
        if !target_spec.active {
            let reason = format!(
                "target bot {} is inactive or removed from room {}",
                req.target_principal_id, req.room_id
            );
            let rejected = record_visible_rejection(
                managed,
                &handoff_id_str,
                &req,
                trimmed_task,
                parent_hop_depth,
                &reason,
                &now,
            );
            return Err(HandoffError::Forbidden {
                detail: reason,
                visible_handoff: Some(Box::new(rejected)),
            });
        }

        // 6. Compute effective requested permissions (empty defaults to parent ∩ target).
        let parent_domain_run_id =
            BotRunId::parse(&req.parent_run_id).map_err(|_| HandoffError::Validation {
                field: "parent_run_id",
                code: "invalid_identifier",
                detail: "parent_run_id must match contract identifier pattern.".to_owned(),
            })?;
        let parent_effective_perms = managed
            .tracker
            .runs()
            .get(&parent_domain_run_id)
            .map(|node| node.effective_permissions.clone())
            .unwrap_or_default();
        let requested_permissions = if req.requested_permissions.is_empty() {
            parent_effective_perms
                .intersection(&target_spec.effective_permissions)
                .cloned()
                .collect()
        } else {
            req.requested_permissions.clone()
        };

        // 7. Shared elapsed turn time (NEVER reset on handoff!).
        let elapsed_ms = elapsed_millis_between(&managed.record.created_at, &now)?;

        let domain_handoff_id =
            HandoffId::parse(&handoff_id_str).map_err(|_| HandoffError::Validation {
                field: "handoff_id",
                code: "invalid_identifier",
                detail: "generated handoff_id invalid".to_owned(),
            })?;
        let domain_child_run_id =
            BotRunId::parse(&child_run_id_str).map_err(|_| HandoffError::Validation {
                field: "child_run_id",
                code: "invalid_identifier",
                detail: "generated child_run_id invalid".to_owned(),
            })?;

        // 8. Authoritative cycle, hop-depth, authority-expansion, and shared
        //    budget enforcement via `TurnBudgetTracker` (atomic fail-closed).
        let edge = match managed.tracker.request_handoff(HandoffRequest {
            handoff_id: domain_handoff_id,
            parent_run_id: parent_domain_run_id,
            child_run_id: domain_child_run_id,
            target_bot: req.target_principal_id.clone(),
            target_active_turns_in_room: target_other_active_turns,
            target_effective_permissions: target_spec.effective_permissions.clone(),
            requested_permissions,
            estimated_tool_calls: req.estimated_tool_calls,
            estimated_tokens: req.estimated_tokens,
            elapsed_ms,
        }) {
            Ok(edge) => edge,
            Err(rule_err) => {
                let reason = truncate_reason(&rule_err.to_string());
                let rejected = record_visible_rejection(
                    managed,
                    &handoff_id_str,
                    &req,
                    trimmed_task,
                    parent_hop_depth,
                    &reason,
                    &now,
                );
                return Err(map_turn_rule_error(rule_err, Some(rejected)));
            }
        };

        // 9. Commit accepted handoff and queued child run to the turn plan.
        let child_run = BotRunRecord {
            run_id: child_run_id_str.clone(),
            turn_id: req.turn_id.clone(),
            room_id: req.room_id.as_str().to_owned(),
            bot_principal_id: req.target_principal_id.as_str().to_owned(),
            bot_display_name: target_spec.display_name.clone(),
            status: RoomBotRunStatus::Queued.as_str().to_owned(),
            revision: 1,
            execution_generation: 1,
            queue_position: Some(1),
            parent_run_id: Some(req.parent_run_id.clone()),
            hop_depth: edge.hop_depth,
            input_cutoff_seq: managed.record.input_cutoff_seq,
            contribution_id: None,
            failure_reason: None,
            tool_calls_used: 0,
            tokens_used: 0,
            started_at: None,
            completed_at: None,
            created_at: now.clone(),
        };

        let handoff_summary = HandoffSummaryRecord {
            handoff_id: handoff_id_str,
            turn_id: req.turn_id.clone(),
            room_id: req.room_id.as_str().to_owned(),
            requester_principal_id: req.requester_principal_id.as_str().to_owned(),
            target_principal_id: req.target_principal_id.as_str().to_owned(),
            task: trimmed_task.to_owned(),
            parent_run_id: req.parent_run_id.clone(),
            originating_message_id: req.originating_message_id.clone(),
            child_run_id: Some(child_run_id_str.clone()),
            result_contribution_id: None,
            hop_depth: edge.hop_depth,
            status: HandoffStatus::Accepted.as_str().to_owned(),
            rejection_reason: None,
            created_at: now.clone(),
        };

        if !managed
            .record
            .planned_bot_principal_ids
            .iter()
            .any(|id| id == req.target_principal_id.as_str())
        {
            managed
                .record
                .planned_bot_principal_ids
                .push(req.target_principal_id.as_str().to_owned());
        }
        managed.record.runs.push(child_run.clone());
        managed.record.handoffs.push(handoff_summary.clone());
        managed.record.budget_usage = usage_to_record(managed.tracker.usage());
        managed.record.revision += 1;
        managed.record.updated_at = now;
        managed
            .run_tokens
            .insert(child_run_id_str.clone(), WorkerCancellationToken::new());

        let updated_turn = managed.record.clone();
        guard
            .run_to_turn
            .insert((req.room_id.clone(), child_run_id_str), req.turn_id.clone());
        let next_room_rev = if let Some(room_mut) = guard.rooms.get_mut(&req.room_id) {
            room_mut.room_revision += 1;
            room_mut.room_revision
        } else {
            room.room_revision
        };

        let result = RoomHandoffResult {
            handoff: handoff_summary,
            child_run,
            turn: updated_turn,
            room_revision: next_room_rev,
            idempotent_replay: false,
        };
        guard.handoff_idem.insert(
            idem_key,
            IdempotencyEntry {
                fingerprint,
                room_id: req.room_id.as_str().to_owned(),
                result: result.clone(),
            },
        );
        Ok(result)
    }

    /// Commits an adapter result ONLY if `result.execution_generation` matches
    /// the run's current `execution_generation`, the run is still `Running`,
    /// and shared turn budgets remain within limits (R011, R012, R013).
    ///
    /// Late results carrying a superseded generation are rejected cleanly with
    /// [`HandoffError::StaleExecutionGeneration`] without mutating committed
    /// replies, handoffs, or turn state.
    pub fn complete_run_fenced(
        &self,
        result: FencedAdapterResult,
    ) -> Result<FencedCompletionReceipt, HandoffError> {
        validate_identifier(&result.turn_id, "turn_id")?;
        validate_identifier(&result.run_id, "run_id")?;
        validate_identifier(&result.contribution_id, "contribution_id")?;
        if result.body.trim().is_empty() {
            return Err(HandoffError::Validation {
                field: "body",
                code: "blank_body",
                detail: "Adapter reply body must not be blank.".to_owned(),
            });
        }

        let now = self.clock.now_rfc3339();
        let mut guard = self.lock_state();
        let room = guard.rooms.get(&result.room_id).ok_or_else(|| {
            HandoffError::NotFound(format!("room {} is not registered", result.room_id))
        })?;
        ensure_room_active(room.room_status)?;

        let managed = guard
            .turns
            .get_mut(&(result.room_id.clone(), result.turn_id.clone()))
            .ok_or_else(|| HandoffError::NotFound(format!("turn {} not found", result.turn_id)))?;

        let Some(run_idx) = managed
            .record
            .runs
            .iter()
            .position(|r| r.run_id == result.run_id)
        else {
            return Err(HandoffError::NotFound(format!(
                "run {} not found in turn {}",
                result.run_id, result.turn_id
            )));
        };

        let current_gen = managed.record.runs[run_idx].execution_generation;
        if result.execution_generation != current_gen {
            return Err(HandoffError::StaleExecutionGeneration {
                run_id: result.run_id,
                expected: current_gen,
                actual: result.execution_generation,
            });
        }
        let current_status = RoomBotRunStatus::parse(&managed.record.runs[run_idx].status)
            .unwrap_or(RoomBotRunStatus::Failed);
        if current_status != RoomBotRunStatus::Running {
            return Err(HandoffError::IllegalStateTransition {
                entity: "bot_run",
                from: current_status.as_str().to_owned(),
                to: RoomBotRunStatus::Completed.as_str().to_owned(),
            });
        }

        // Enforce shared turn tool-call, token, and elapsed-time ceilings before
        // publishing so late/oversized branches cannot exceed shared turn limits.
        let elapsed_ms = elapsed_millis_between(&managed.record.created_at, &now)?;
        let domain_run_id =
            BotRunId::parse(&result.run_id).map_err(|_| HandoffError::Validation {
                field: "run_id",
                code: "invalid_identifier",
                detail: "run_id must match contract identifier pattern.".to_owned(),
            })?;
        let usage = managed
            .tracker
            .record_usage(
                &domain_run_id,
                result.tool_calls_used,
                result.tokens_used,
                elapsed_ms,
            )
            .map_err(|err| map_turn_rule_error(err, None))?;

        let bot_principal_id = managed.record.runs[run_idx].bot_principal_id.clone();
        {
            let run = &mut managed.record.runs[run_idx];
            run.status = RoomBotRunStatus::Completed.as_str().to_owned();
            run.revision += 1;
            run.queue_position = None;
            run.contribution_id = Some(result.contribution_id.clone());
            run.tool_calls_used = run.tool_calls_used.saturating_add(result.tool_calls_used);
            run.tokens_used = run.tokens_used.saturating_add(result.tokens_used);
            run.completed_at = Some(now.clone());
        }

        for tc in managed.pending_tool_calls.values_mut() {
            if tc.run_id == result.run_id
                && matches!(
                    tc.status,
                    PendingWorkStatus::Pending | PendingWorkStatus::Running
                )
            {
                tc.status = PendingWorkStatus::Completed;
            }
        }

        let reply = CommittedRunReply {
            contribution_id: result.contribution_id.clone(),
            turn_id: result.turn_id.clone(),
            run_id: result.run_id.clone(),
            bot_principal_id,
            body: result.body,
            committed_at: now.clone(),
        };
        managed
            .committed_replies
            .insert(result.contribution_id.clone(), reply.clone());

        // Link completed child run result back onto its originating handoff (R011).
        let mut linked_handoff = None;
        for handoff in &mut managed.record.handoffs {
            if handoff.child_run_id.as_deref() == Some(result.run_id.as_str())
                && handoff.status == HandoffStatus::Accepted.as_str()
            {
                handoff.status = HandoffStatus::Completed.as_str().to_owned();
                handoff.result_contribution_id = Some(result.contribution_id.clone());
                linked_handoff = Some(handoff.clone());
            }
        }

        managed.record.budget_usage = usage_to_record(usage);
        managed.record.revision += 1;
        managed.record.updated_at = now.clone();
        settle_turn_if_all_runs_terminal(&mut managed.record, &now);

        Ok(FencedCompletionReceipt {
            run: managed.record.runs[run_idx].clone(),
            reply,
            linked_handoff,
            turn: managed.record.clone(),
        })
    }

    /// Cancels a single run branch AND all transitive handoff descendants
    /// atomically without disrupting independent sibling branches (R013).
    ///
    /// Enforces initiator/owner authorization, `expected_revision`,
    /// idempotency, pending approval/tool-call stop, committed-reply retention,
    /// and `execution_generation` advancement.
    pub async fn cancel_run_branch(
        &self,
        cmd: CancelBranchCommand,
    ) -> Result<BotRunCancelResult, HandoffError> {
        validate_identifier(&cmd.run_id, "run_id")?;
        validate_optional_reason(cmd.reason.as_deref())?;

        let now = self.clock.now_rfc3339();
        let reason_detail = cmd
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Branch cancelled by authorized participant.")
            .to_owned();
        let fingerprint = fingerprint_cancel_branch(&cmd);
        let idem_key = (
            cmd.actor_principal_id.as_str().to_owned(),
            OP_BRANCH_CANCEL.to_owned(),
            cmd.idempotency_key.as_str().to_owned(),
        );

        // Phase 1: Validate, authorize, and plan cancellation targets WITHOUT
        // mutating in-memory state or caching idempotency yet.
        let (
            turn_id,
            store_targets,
            planned_approval_ids,
            planned_tool_call_ids,
            settle_turn_id,
            backed_by_turn_store,
        ) = {
            let guard = self.lock_state();
            if let Some(existing) = guard.branch_cancel_idem.get(&idem_key) {
                if existing.fingerprint != fingerprint || existing.room_id != cmd.room_id.as_str() {
                    return Err(HandoffError::Conflict {
                        code: RoomConflictCode::ConflictingIdempotencyKey,
                        detail:
                            "Idempotency key was reused with a different branch cancel payload."
                                .to_owned(),
                        visible_handoff: None,
                    });
                }
                let mut replayed = existing.result.clone();
                replayed.idempotent_replay = true;
                return Ok(replayed);
            }

            let room = guard.rooms.get(&cmd.room_id).ok_or_else(|| {
                HandoffError::NotFound(format!("room {} is not registered", cmd.room_id))
            })?;
            ensure_room_active(room.room_status)?;

            let turn_id = guard
                .run_to_turn
                .get(&(cmd.room_id.clone(), cmd.run_id.clone()))
                .cloned()
                .ok_or_else(|| HandoffError::NotFound(format!("run {} not found", cmd.run_id)))?;
            let managed = guard
                .turns
                .get(&(cmd.room_id.clone(), turn_id.clone()))
                .ok_or_else(|| {
                    HandoffError::NotFound(format!("turn for run {} not found", cmd.run_id))
                })?;

            authorize_cancellation(room, &managed.record, &cmd.actor_principal_id)?;

            if let Some(expected) = cmd.expected_revision {
                if expected != managed.record.revision {
                    return Err(HandoffError::Conflict {
                        code: RoomConflictCode::StaleRevision,
                        detail: format!(
                            "stale turn revision: expected {expected}, actual {}",
                            managed.record.revision
                        ),
                        visible_handoff: None,
                    });
                }
            }

            let subtree_ids = collect_branch_subtree(&managed.record.runs, &cmd.run_id);
            let mut store_targets: Vec<(String, u64)> = Vec::new();
            let mut all_will_be_terminal = true;
            for run in &managed.record.runs {
                let status =
                    RoomBotRunStatus::parse(&run.status).unwrap_or(RoomBotRunStatus::Failed);
                if subtree_ids.contains(&run.run_id) {
                    if !status.is_terminal() {
                        store_targets.push((run.run_id.clone(), run.execution_generation));
                    }
                } else if !status.is_terminal() {
                    all_will_be_terminal = false;
                }
            }
            let planned_approval_ids =
                collect_cancellable_approval_ids(&managed.pending_approvals, &subtree_ids);
            let planned_tool_call_ids =
                collect_cancellable_tool_call_ids(&managed.pending_tool_calls, &subtree_ids);
            let settle_turn_id = if all_will_be_terminal {
                Some(turn_id.clone())
            } else {
                None
            };
            (
                turn_id,
                store_targets,
                planned_approval_ids,
                planned_tool_call_ids,
                settle_turn_id,
                managed.backed_by_turn_store,
            )
        };

        // Phase 2: Propagate durable cancellations BEFORE committing in-memory
        // state or idempotency so a store failure leaves retries unblocked.
        self.propagate_durable_cancellations(
            &cmd.room_id,
            settle_turn_id.as_deref(),
            &cmd.actor_principal_id,
            &store_targets,
            &planned_approval_ids,
            &planned_tool_call_ids,
            &reason_detail,
            &now,
            backed_by_turn_store,
        )
        .await?;

        // Phase 3: Commit in-memory state transitions, fire tokens, and cache
        // idempotency receipt only after durable propagation succeeded.
        let mut guard = self.lock_state();
        if let Some(existing) = guard.branch_cancel_idem.get(&idem_key) {
            if existing.fingerprint != fingerprint || existing.room_id != cmd.room_id.as_str() {
                return Err(HandoffError::Conflict {
                    code: RoomConflictCode::ConflictingIdempotencyKey,
                    detail: "Idempotency key was reused with a different branch cancel payload."
                        .to_owned(),
                    visible_handoff: None,
                });
            }
            let mut replayed = existing.result.clone();
            replayed.idempotent_replay = true;
            return Ok(replayed);
        }

        let room = guard
            .rooms
            .get(&cmd.room_id)
            .ok_or_else(|| {
                HandoffError::NotFound(format!("room {} is not registered", cmd.room_id))
            })?
            .clone();
        ensure_room_active(room.room_status)?;

        let managed = guard
            .turns
            .get_mut(&(cmd.room_id.clone(), turn_id))
            .ok_or_else(|| {
                HandoffError::NotFound(format!("turn for run {} not found", cmd.run_id))
            })?;

        let subtree_ids = collect_branch_subtree(&managed.record.runs, &cmd.run_id);
        let mut cancelled_run_ids = Vec::new();
        let mut unaffected_run_ids = Vec::new();
        let mut max_invalidated_gen = 1_u64;

        for run in &mut managed.record.runs {
            if !subtree_ids.contains(&run.run_id) {
                unaffected_run_ids.push(run.run_id.clone());
                continue;
            }
            let status = RoomBotRunStatus::parse(&run.status).unwrap_or(RoomBotRunStatus::Failed);
            if status.is_terminal() {
                max_invalidated_gen = max_invalidated_gen.max(run.execution_generation);
                continue;
            }
            run.status = RoomBotRunStatus::Cancelled.as_str().to_owned();
            run.revision += 1;
            run.execution_generation += 1;
            run.queue_position = None;
            run.failure_reason = Some(format!("cancelled: {reason_detail}"));
            run.completed_at = Some(now.clone());

            max_invalidated_gen = max_invalidated_gen.max(run.execution_generation);
            cancelled_run_ids.push(run.run_id.clone());

            if let Some(token) = managed.run_tokens.get(&run.run_id) {
                token.cancel();
            }
        }

        let cancelled_approval_ids =
            cancel_tracked_approvals(&mut managed.pending_approvals, &subtree_ids, &now);
        let cancelled_tool_call_ids =
            cancel_tracked_tool_calls(&mut managed.pending_tool_calls, &subtree_ids, &now);

        for handoff in &mut managed.record.handoffs {
            if handoff.status == HandoffStatus::Accepted.as_str()
                && handoff
                    .child_run_id
                    .as_deref()
                    .is_some_and(|cid| subtree_ids.contains(cid))
            {
                handoff.status = HandoffStatus::Cancelled.as_str().to_owned();
            }
        }

        managed.record.revision += 1;
        managed.record.updated_at = now.clone();
        if !settle_turn_if_all_runs_terminal(&mut managed.record, &now) {
            sync_turn_active_status(&mut managed.record, &now);
        }

        let updated_turn = managed.record.clone();
        let next_room_rev = if let Some(room_mut) = guard.rooms.get_mut(&cmd.room_id) {
            room_mut.room_revision += 1;
            room_mut.room_revision
        } else {
            room.room_revision
        };

        let result = BotRunCancelResult {
            turn: updated_turn,
            cancelled_run_ids,
            unaffected_run_ids,
            invalidated_generation: max_invalidated_gen,
            cancelled_approval_ids,
            cancelled_tool_call_ids,
            room_revision: next_room_rev,
            idempotent_replay: false,
        };
        guard.branch_cancel_idem.insert(
            idem_key,
            IdempotencyEntry {
                fingerprint,
                room_id: cmd.room_id.as_str().to_owned(),
                result: result.clone(),
            },
        );
        Ok(result)
    }

    /// Cancels an entire turn atomically, stopping all queued, running, and
    /// awaiting-approval runs plus descendants, pending approvals and pending
    /// tool calls, while retaining all already-committed replies and rejecting
    /// late adapter outputs (R013).
    pub async fn cancel_turn(
        &self,
        cmd: CancelTurnCommand,
    ) -> Result<TurnCancelResult, HandoffError> {
        validate_identifier(&cmd.turn_id, "turn_id")?;
        validate_optional_reason(cmd.reason.as_deref())?;

        let now = self.clock.now_rfc3339();
        let reason_detail = cmd
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Turn cancelled by authorized participant.")
            .to_owned();
        let fingerprint = fingerprint_cancel_turn(&cmd);
        let idem_key = (
            cmd.actor_principal_id.as_str().to_owned(),
            OP_TURN_CANCEL.to_owned(),
            cmd.idempotency_key.as_str().to_owned(),
        );

        // Phase 1: Validate, authorize, and plan cancellation targets WITHOUT
        // mutating in-memory state or caching idempotency yet.
        let (store_targets, planned_approval_ids, planned_tool_call_ids, backed_by_turn_store) = {
            let guard = self.lock_state();
            if let Some(existing) = guard.turn_cancel_idem.get(&idem_key) {
                if existing.fingerprint != fingerprint || existing.room_id != cmd.room_id.as_str() {
                    return Err(HandoffError::Conflict {
                        code: RoomConflictCode::ConflictingIdempotencyKey,
                        detail: "Idempotency key was reused with a different turn cancel payload."
                            .to_owned(),
                        visible_handoff: None,
                    });
                }
                let mut replayed = existing.result.clone();
                replayed.idempotent_replay = true;
                return Ok(replayed);
            }

            let room = guard.rooms.get(&cmd.room_id).ok_or_else(|| {
                HandoffError::NotFound(format!("room {} is not registered", cmd.room_id))
            })?;
            ensure_room_active(room.room_status)?;

            let managed = guard
                .turns
                .get(&(cmd.room_id.clone(), cmd.turn_id.clone()))
                .ok_or_else(|| HandoffError::NotFound(format!("turn {} not found", cmd.turn_id)))?;

            authorize_cancellation(room, &managed.record, &cmd.actor_principal_id)?;

            if let Some(expected) = cmd.expected_revision {
                if expected != managed.record.revision {
                    return Err(HandoffError::Conflict {
                        code: RoomConflictCode::StaleRevision,
                        detail: format!(
                            "stale turn revision: expected {expected}, actual {}",
                            managed.record.revision
                        ),
                        visible_handoff: None,
                    });
                }
            }

            let all_run_ids: BTreeSet<String> = managed
                .record
                .runs
                .iter()
                .map(|r| r.run_id.clone())
                .collect();
            let mut store_targets: Vec<(String, u64)> = Vec::new();
            for run in &managed.record.runs {
                let status =
                    RoomBotRunStatus::parse(&run.status).unwrap_or(RoomBotRunStatus::Failed);
                if !status.is_terminal() {
                    store_targets.push((run.run_id.clone(), run.execution_generation));
                }
            }
            let planned_approval_ids =
                collect_cancellable_approval_ids(&managed.pending_approvals, &all_run_ids);
            let planned_tool_call_ids =
                collect_cancellable_tool_call_ids(&managed.pending_tool_calls, &all_run_ids);
            (
                store_targets,
                planned_approval_ids,
                planned_tool_call_ids,
                managed.backed_by_turn_store,
            )
        };

        // Phase 2: Propagate durable cancellations BEFORE committing in-memory
        // state or idempotency so a store failure never diverges state.
        self.propagate_durable_cancellations(
            &cmd.room_id,
            Some(&cmd.turn_id),
            &cmd.actor_principal_id,
            &store_targets,
            &planned_approval_ids,
            &planned_tool_call_ids,
            &reason_detail,
            &now,
            backed_by_turn_store,
        )
        .await?;

        // Phase 3: Commit in-memory state transitions, fire tokens, and cache
        // idempotency receipt only after durable propagation succeeded.
        let mut guard = self.lock_state();
        if let Some(existing) = guard.turn_cancel_idem.get(&idem_key) {
            if existing.fingerprint != fingerprint || existing.room_id != cmd.room_id.as_str() {
                return Err(HandoffError::Conflict {
                    code: RoomConflictCode::ConflictingIdempotencyKey,
                    detail: "Idempotency key was reused with a different turn cancel payload."
                        .to_owned(),
                    visible_handoff: None,
                });
            }
            let mut replayed = existing.result.clone();
            replayed.idempotent_replay = true;
            return Ok(replayed);
        }

        let room = guard
            .rooms
            .get(&cmd.room_id)
            .ok_or_else(|| {
                HandoffError::NotFound(format!("room {} is not registered", cmd.room_id))
            })?
            .clone();
        ensure_room_active(room.room_status)?;

        let managed = guard
            .turns
            .get_mut(&(cmd.room_id.clone(), cmd.turn_id.clone()))
            .ok_or_else(|| HandoffError::NotFound(format!("turn {} not found", cmd.turn_id)))?;

        let all_run_ids: BTreeSet<String> = managed
            .record
            .runs
            .iter()
            .map(|r| r.run_id.clone())
            .collect();
        let mut cancelled_run_ids = Vec::new();
        let mut retained_contribution_ids = Vec::new();
        let mut max_invalidated_gen = 1_u64;

        for run in &mut managed.record.runs {
            let status = RoomBotRunStatus::parse(&run.status).unwrap_or(RoomBotRunStatus::Failed);
            if status == RoomBotRunStatus::Completed {
                if let Some(cid) = run.contribution_id.as_ref() {
                    retained_contribution_ids.push(cid.clone());
                }
                max_invalidated_gen = max_invalidated_gen.max(run.execution_generation);
                continue;
            }
            if status.is_terminal() {
                max_invalidated_gen = max_invalidated_gen.max(run.execution_generation);
                continue;
            }
            run.status = RoomBotRunStatus::Cancelled.as_str().to_owned();
            run.revision += 1;
            run.execution_generation += 1;
            run.queue_position = None;
            run.failure_reason = Some(format!("cancelled: {reason_detail}"));
            run.completed_at = Some(now.clone());

            max_invalidated_gen = max_invalidated_gen.max(run.execution_generation);
            cancelled_run_ids.push(run.run_id.clone());

            if let Some(token) = managed.run_tokens.get(&run.run_id) {
                token.cancel();
            }
        }

        let cancelled_approval_ids =
            cancel_tracked_approvals(&mut managed.pending_approvals, &all_run_ids, &now);
        let cancelled_tool_call_ids =
            cancel_tracked_tool_calls(&mut managed.pending_tool_calls, &all_run_ids, &now);

        for handoff in &mut managed.record.handoffs {
            if handoff.status == HandoffStatus::Accepted.as_str() {
                handoff.status = HandoffStatus::Cancelled.as_str().to_owned();
            }
        }

        managed.record.missing_contributions = compute_missing_contributions(&managed.record);
        let current_turn_status =
            RoomTurnStatus::parse(&managed.record.status).unwrap_or(RoomTurnStatus::Queued);
        if !current_turn_status.is_terminal() {
            managed.record.status = RoomTurnStatus::Cancelled.as_str().to_owned();
            managed.record.settled_at = Some(now.clone());
        }
        managed.record.revision += 1;
        managed.record.updated_at = now.clone();

        let updated_turn = managed.record.clone();
        let next_room_rev = if let Some(room_mut) = guard.rooms.get_mut(&cmd.room_id) {
            room_mut.room_revision += 1;
            room_mut.room_revision
        } else {
            room.room_revision
        };

        let result = TurnCancelResult {
            turn: updated_turn,
            cancelled_run_ids,
            retained_contribution_ids,
            invalidated_generation: max_invalidated_gen,
            cancelled_approval_ids,
            cancelled_tool_call_ids,
            room_revision: next_room_rev,
            idempotent_replay: false,
        };
        guard.turn_cancel_idem.insert(
            idem_key,
            IdempotencyEntry {
                fingerprint,
                room_id: cmd.room_id.as_str().to_owned(),
                result: result.clone(),
            },
        );
        Ok(result)
    }

    /// Reads the current snapshot of a managed turn.
    pub fn get_turn(
        &self,
        room_id: &RoomId,
        turn_id: &str,
    ) -> Result<RoomTurnRecord, HandoffError> {
        let guard = self.lock_state();
        guard
            .turns
            .get(&(room_id.clone(), turn_id.to_owned()))
            .map(|m| m.record.clone())
            .ok_or_else(|| HandoffError::NotFound(format!("turn {turn_id} not found")))
    }

    /// Reads all committed replies retained on a turn.
    pub fn committed_replies(
        &self,
        room_id: &RoomId,
        turn_id: &str,
    ) -> Result<Vec<CommittedRunReply>, HandoffError> {
        let guard = self.lock_state();
        let managed = guard
            .turns
            .get(&(room_id.clone(), turn_id.to_owned()))
            .ok_or_else(|| HandoffError::NotFound(format!("turn {turn_id} not found")))?;
        Ok(managed.committed_replies.values().cloned().collect())
    }

    /// Reads tracked pending approvals for a turn.
    pub fn tracked_approvals(
        &self,
        room_id: &RoomId,
        turn_id: &str,
    ) -> Result<Vec<TrackedPendingApproval>, HandoffError> {
        let guard = self.lock_state();
        let managed = guard
            .turns
            .get(&(room_id.clone(), turn_id.to_owned()))
            .ok_or_else(|| HandoffError::NotFound(format!("turn {turn_id} not found")))?;
        Ok(managed.pending_approvals.values().cloned().collect())
    }

    /// Reads tracked pending tool calls for a turn.
    pub fn tracked_tool_calls(
        &self,
        room_id: &RoomId,
        turn_id: &str,
    ) -> Result<Vec<TrackedPendingToolCall>, HandoffError> {
        let guard = self.lock_state();
        let managed = guard
            .turns
            .get(&(room_id.clone(), turn_id.to_owned()))
            .ok_or_else(|| HandoffError::NotFound(format!("turn {turn_id} not found")))?;
        Ok(managed.pending_tool_calls.values().cloned().collect())
    }

    /// Returns the cancellation token for `run_id` so workers can observe
    /// cancellation immediately.
    pub fn cancellation_token(
        &self,
        room_id: &RoomId,
        run_id: &str,
    ) -> Option<WorkerCancellationToken> {
        let guard = self.lock_state();
        let turn_id = guard
            .run_to_turn
            .get(&(room_id.clone(), run_id.to_owned()))?;
        guard
            .turns
            .get(&(room_id.clone(), turn_id.clone()))
            .and_then(|m| m.run_tokens.get(run_id).cloned())
    }

    #[allow(clippy::too_many_arguments)]
    async fn propagate_durable_cancellations(
        &self,
        room_id: &RoomId,
        settle_turn_id: Option<&str>,
        actor_principal_id: &PrincipalId,
        store_targets: &[(String, u64)],
        cancelled_approval_ids: &[String],
        cancelled_tool_call_ids: &[String],
        reason_detail: &str,
        now: &str,
        backed_by_turn_store: bool,
    ) -> Result<(), HandoffError> {
        if backed_by_turn_store {
            if let Some(turn_store) = self.turn_store.as_ref() {
                for (run_id, prev_gen) in store_targets {
                    match turn_store
                        .terminate_run(TerminateRunCommand {
                            room_id: room_id.clone(),
                            run_id: run_id.clone(),
                            expected_execution_generation: Some(*prev_gen),
                            terminal_status: RoomBotRunStatus::Cancelled,
                            reason: MissingContributionReason::Cancelled,
                            detail: reason_detail.to_owned(),
                            tool_calls_used: 0,
                            tokens_used: 0,
                            elapsed_ms: 0,
                            now: now.to_owned(),
                        })
                        .await
                    {
                        Ok(_)
                        | Err(TurnStoreError::NotFound)
                        | Err(TurnStoreError::StaleExecutionGeneration { .. })
                        | Err(TurnStoreError::IllegalStateTransition { .. }) => {}
                        Err(err) => return Err(err.into()),
                    }
                }
                if let Some(tid) = settle_turn_id {
                    match turn_store
                        .settle_turn(SettleTurnCommand {
                            room_id: room_id.clone(),
                            turn_id: tid.to_owned(),
                            now: now.to_owned(),
                        })
                        .await
                    {
                        Ok(_)
                        | Err(TurnStoreError::NotFound)
                        | Err(TurnStoreError::IllegalStateTransition { .. })
                        | Err(TurnStoreError::Conflict {
                            code: RoomConflictCode::StaleRevision,
                            ..
                        }) => {}
                        Err(err) => return Err(err.into()),
                    }
                }
            }
        }

        if let Some(bot_run_store) = self.bot_run_store.as_ref() {
            for (run_id, _) in store_targets {
                if let Ok(parsed_run_id) = BotRunId::parse(run_id) {
                    match bot_run_store
                        .cancel_scope(CancelScopeCommand {
                            scope: CancellationScope::Run(parsed_run_id),
                            actor_principal_id: Some(actor_principal_id.clone()),
                            failure_code: Some("cancelled_by_scope".to_owned()),
                            failure_detail: Some(truncate_reason(reason_detail)),
                            occurred_at: now.to_owned(),
                        })
                        .await
                    {
                        Ok(_) | Err(BotRunStoreError::NotFound(_)) => {}
                        Err(err) => return Err(err.into()),
                    }
                }
            }
        }

        if let Some(approval_store) = self.approval_store.as_ref() {
            for aid in cancelled_approval_ids {
                if let Ok(parsed_aid) = ApprovalId::parse(aid) {
                    match approval_store
                        .cancel_approval(CancelApprovalCommand {
                            approval_id: parsed_aid,
                            actor_principal_id: Some(actor_principal_id.clone()),
                            reason: truncate_reason(reason_detail),
                            occurred_at: now.to_owned(),
                        })
                        .await
                    {
                        Ok(_)
                        | Err(ApprovalStoreError::NotFound(_))
                        | Err(ApprovalStoreError::Conflict { .. }) => {}
                        Err(err) => return Err(err.into()),
                    }
                }
            }
        }

        if let Some(tool_call_store) = self.tool_call_store.as_ref() {
            for tcid in cancelled_tool_call_ids {
                if let Ok(resource_id) = ResourceId::parse(tcid) {
                    let receipt = match tool_call_store.get_receipt(room_id, &resource_id).await {
                        Ok(receipt) => receipt,
                        Err(ToolCallStoreError::NotFound(_)) => continue,
                        Err(err) => return Err(err.into()),
                    };
                    if !is_active_store_tool_call_status(receipt.status) {
                        continue;
                    }
                    let Ok(expected_rev) = Revision::new(receipt.revision) else {
                        continue;
                    };
                    let Ok(expected_gen) = ExecutionGeneration::new(receipt.execution_generation)
                    else {
                        continue;
                    };
                    match tool_call_store
                        .transition_tool_call(TransitionToolCallCommand {
                            room_id: room_id.clone(),
                            tool_call_id: resource_id,
                            expected_revision: expected_rev,
                            expected_execution_generation: expected_gen,
                            next_status: StoreToolCallStatus::Cancelled,
                            outcome_summary: Some(truncate_reason(reason_detail)),
                            approval_id: None,
                            evidence_ids: Vec::new(),
                            calculation_lineage: None,
                            isolation: None,
                            cost: None,
                            warnings: None,
                            actor_principal_id: Some(actor_principal_id.clone()),
                            occurred_at: now.to_owned(),
                        })
                        .await
                    {
                        Ok(_)
                        | Err(ToolCallStoreError::NotFound(_))
                        | Err(ToolCallStoreError::Conflict { .. }) => {}
                        Err(err) => return Err(err.into()),
                    }
                }
            }
        }

        Ok(())
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CoordinatorState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

// ============================================================================
// Pure helpers
// ============================================================================

fn validate_identifier(value: &str, field: &'static str) -> Result<(), HandoffError> {
    if !is_contract_identifier(value) {
        return Err(HandoffError::Validation {
            field,
            code: "invalid_identifier",
            detail: format!("{field} must match the contract identifier pattern."),
        });
    }
    Ok(())
}

fn validate_utc_timestamp(value: &str) -> Result<(), HandoffError> {
    if !value.ends_with('Z') || DateTime::parse_from_rfc3339(value).is_err() {
        return Err(HandoffError::InvalidClockTimestamp(value.to_owned()));
    }
    Ok(())
}

fn validate_optional_reason(reason: Option<&str>) -> Result<(), HandoffError> {
    if let Some(text) = reason {
        if text.chars().count() > MAX_REASON_CHARS {
            return Err(HandoffError::Validation {
                field: "reason",
                code: "too_long",
                detail: format!(
                    "Cancellation reason must be at most {MAX_REASON_CHARS} characters."
                ),
            });
        }
    }
    Ok(())
}

fn is_active_store_tool_call_status(status: StoreToolCallStatus) -> bool {
    matches!(
        status,
        StoreToolCallStatus::Requested
            | StoreToolCallStatus::AwaitingApproval
            | StoreToolCallStatus::Authorized
            | StoreToolCallStatus::Running
    )
}

fn parse_numeric_suffix(id: &str, prefix: &str) -> Option<u64> {
    id.strip_prefix(prefix)?.parse::<u64>().ok()
}

fn record_visible_rejection(
    managed: &mut ManagedTurn,
    handoff_id: &str,
    req: &ExplicitHandoffRequest,
    task: &str,
    hop_depth: u32,
    reason: &str,
    now: &str,
) -> HandoffSummaryRecord {
    let rejected = build_rejected_handoff(handoff_id, req, task, hop_depth, reason, now);
    managed.record.handoffs.push(rejected.clone());
    managed.record.revision += 1;
    managed.record.updated_at = now.to_owned();
    rejected
}

fn collect_cancellable_approval_ids(
    approvals: &BTreeMap<String, TrackedPendingApproval>,
    run_ids: &BTreeSet<String>,
) -> Vec<String> {
    approvals
        .values()
        .filter(|a| run_ids.contains(&a.run_id) && a.status == PendingWorkStatus::Pending)
        .map(|a| a.approval_id.clone())
        .collect()
}

fn collect_cancellable_tool_call_ids(
    tool_calls: &BTreeMap<String, TrackedPendingToolCall>,
    run_ids: &BTreeSet<String>,
) -> Vec<String> {
    tool_calls
        .values()
        .filter(|tc| {
            run_ids.contains(&tc.run_id)
                && matches!(
                    tc.status,
                    PendingWorkStatus::Pending | PendingWorkStatus::Running
                )
        })
        .map(|tc| tc.tool_call_id.clone())
        .collect()
}

fn ensure_room_active(status: RoomStatus) -> Result<(), HandoffError> {
    match status {
        RoomStatus::Active => Ok(()),
        RoomStatus::Archived => Err(HandoffError::Conflict {
            code: RoomConflictCode::RoomReadOnly,
            detail: "Archived rooms are read-only and reject handoffs or cancellations.".to_owned(),
            visible_handoff: None,
        }),
        RoomStatus::Expired => Err(HandoffError::Conflict {
            code: RoomConflictCode::RoomExpired,
            detail: "Temporary room has expired.".to_owned(),
            visible_handoff: None,
        }),
    }
}

fn authorize_cancellation(
    room: &RoomHandoffPolicy,
    turn: &RoomTurnRecord,
    actor: &PrincipalId,
) -> Result<(), HandoffError> {
    let is_owner = actor == &room.owner_principal_id;
    let is_active_initiator =
        actor.as_str() == turn.initiator_principal_id && room.active_humans.contains(actor);
    if is_owner || is_active_initiator {
        return Ok(());
    }
    Err(HandoffError::Forbidden {
        detail: format!("principal {actor} is neither the turn initiator nor the room owner"),
        visible_handoff: None,
    })
}

fn count_active_turns_for_bot_in_room(
    state: &CoordinatorState,
    room_id: &RoomId,
    bot_principal_id: &PrincipalId,
    exclude_turn_id: Option<&str>,
) -> u32 {
    let mut active_turns = 0_u32;
    for ((rid, tid), managed) in &state.turns {
        if rid != room_id {
            continue;
        }
        if exclude_turn_id.is_some_and(|ex| ex == tid.as_str()) {
            continue;
        }
        let has_active_slot = managed.record.runs.iter().any(|r| {
            r.bot_principal_id == bot_principal_id.as_str()
                && RoomBotRunStatus::parse(&r.status)
                    .is_some_and(RoomBotRunStatus::holds_bot_room_slot)
        });
        if has_active_slot {
            active_turns = active_turns.saturating_add(1);
        }
    }
    active_turns
}

fn collect_branch_subtree(runs: &[BotRunRecord], root_run_id: &str) -> BTreeSet<String> {
    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for run in runs {
        if let Some(parent) = run.parent_run_id.as_deref() {
            children.entry(parent).or_default().push(&run.run_id);
        }
    }
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    visited.insert(root_run_id.to_owned());
    queue.push_back(root_run_id);
    while let Some(current) = queue.pop_front() {
        if let Some(kids) = children.get(current) {
            for kid in kids {
                if visited.insert((*kid).to_owned()) {
                    queue.push_back(kid);
                }
            }
        }
    }
    visited
}

fn cancel_tracked_approvals(
    approvals: &mut BTreeMap<String, TrackedPendingApproval>,
    run_ids: &BTreeSet<String>,
    now: &str,
) -> Vec<String> {
    let mut cancelled = Vec::new();
    for approval in approvals.values_mut() {
        if run_ids.contains(&approval.run_id) && approval.status == PendingWorkStatus::Pending {
            approval.status = PendingWorkStatus::Cancelled;
            approval.cancelled_at = Some(now.to_owned());
            cancelled.push(approval.approval_id.clone());
        }
    }
    cancelled
}

fn cancel_tracked_tool_calls(
    tool_calls: &mut BTreeMap<String, TrackedPendingToolCall>,
    run_ids: &BTreeSet<String>,
    now: &str,
) -> Vec<String> {
    let mut cancelled = Vec::new();
    for tc in tool_calls.values_mut() {
        if run_ids.contains(&tc.run_id)
            && matches!(
                tc.status,
                PendingWorkStatus::Pending | PendingWorkStatus::Running
            )
        {
            tc.status = PendingWorkStatus::Cancelled;
            tc.cancelled_at = Some(now.to_owned());
            cancelled.push(tc.tool_call_id.clone());
        }
    }
    cancelled
}

fn build_rejected_handoff(
    handoff_id: &str,
    req: &ExplicitHandoffRequest,
    task: &str,
    hop_depth: u32,
    reason: &str,
    now: &str,
) -> HandoffSummaryRecord {
    HandoffSummaryRecord {
        handoff_id: handoff_id.to_owned(),
        turn_id: req.turn_id.clone(),
        room_id: req.room_id.as_str().to_owned(),
        requester_principal_id: req.requester_principal_id.as_str().to_owned(),
        target_principal_id: req.target_principal_id.as_str().to_owned(),
        task: task.to_owned(),
        parent_run_id: req.parent_run_id.clone(),
        originating_message_id: req.originating_message_id.clone(),
        child_run_id: None,
        result_contribution_id: None,
        hop_depth: hop_depth.max(1),
        status: HandoffStatus::Rejected.as_str().to_owned(),
        rejection_reason: Some(truncate_reason(reason)),
        created_at: now.to_owned(),
    }
}

fn truncate_reason(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= MAX_REASON_CHARS {
        trimmed.to_owned()
    } else {
        trimmed.chars().take(MAX_REASON_CHARS).collect()
    }
}

fn map_turn_rule_error(
    err: TurnRuleError,
    visible_handoff: Option<HandoffSummaryRecord>,
) -> HandoffError {
    let visible = visible_handoff.map(Box::new);
    match err {
        TurnRuleError::CycleDetected { .. } => HandoffError::Conflict {
            code: RoomConflictCode::CycleRejected,
            detail: err.to_string(),
            visible_handoff: visible,
        },
        TurnRuleError::HandoffsDisabled | TurnRuleError::AuthorityExpansion { .. } => {
            HandoffError::Forbidden {
                detail: err.to_string(),
                visible_handoff: visible,
            }
        }
        TurnRuleError::DirectReplyFanOutExceeded { .. }
        | TurnRuleError::BotConcurrencyLimitExceeded { .. }
        | TurnRuleError::HandoffDepthExceeded { .. }
        | TurnRuleError::RunCapExceeded { .. }
        | TurnRuleError::ToolCallCapExceeded { .. }
        | TurnRuleError::TokenBudgetExceeded { .. }
        | TurnRuleError::ElapsedTimeExceeded { .. } => HandoffError::Conflict {
            code: RoomConflictCode::BudgetExceeded,
            detail: err.to_string(),
            visible_handoff: visible,
        },
        TurnRuleError::InvalidHandoffId => HandoffError::Validation {
            field: "handoff_id",
            code: "invalid_identifier",
            detail: err.to_string(),
        },
        TurnRuleError::DuplicateBotInDirectReplies { .. }
        | TurnRuleError::DuplicateRunId { .. }
        | TurnRuleError::DuplicateHandoffId { .. } => HandoffError::Conflict {
            code: RoomConflictCode::StaleRevision,
            detail: err.to_string(),
            visible_handoff: visible,
        },
        TurnRuleError::UnknownParentRun { .. } | TurnRuleError::UnknownRun { .. } => {
            HandoffError::NotFound(err.to_string())
        }
    }
}

fn usage_to_record(usage: TurnBudgetUsage) -> TurnBudgetUsageRecord {
    TurnBudgetUsageRecord {
        bot_replies_used: usage.bot_replies_used,
        max_bot_replies: usage.max_bot_replies,
        max_hop_depth_used: usage.max_hop_depth_used,
        max_handoff_hops: usage.max_handoff_hops,
        runs_used: usage.runs_used,
        max_runs: usage.max_runs,
        tool_calls_used: usage.tool_calls_used,
        max_tool_calls: usage.max_tool_calls,
        tokens_used: usage.tokens_used,
        token_budget: usage.token_budget,
        elapsed_ms: usage.elapsed_ms,
        run_timeout_seconds: usage.run_timeout_seconds,
    }
}

fn sync_turn_active_status(turn: &mut RoomTurnRecord, now: &str) {
    let current = RoomTurnStatus::parse(&turn.status).unwrap_or(RoomTurnStatus::Queued);
    if current.is_terminal() {
        return;
    }
    let any_awaiting = turn
        .runs
        .iter()
        .any(|r| r.status == RoomBotRunStatus::AwaitingApproval.as_str());
    let any_running = turn
        .runs
        .iter()
        .any(|r| r.status == RoomBotRunStatus::Running.as_str());
    let next = if any_awaiting {
        RoomTurnStatus::AwaitingApproval
    } else if any_running {
        RoomTurnStatus::Running
    } else {
        RoomTurnStatus::Queued
    };
    turn.status = next.as_str().to_owned();
    turn.updated_at = now.to_owned();
}

fn settle_turn_if_all_runs_terminal(turn: &mut RoomTurnRecord, now: &str) -> bool {
    let all_terminal = turn
        .runs
        .iter()
        .all(|r| RoomBotRunStatus::parse(&r.status).is_some_and(RoomBotRunStatus::is_terminal));
    if !all_terminal {
        return false;
    }
    let missing = compute_missing_contributions(turn);
    let usable = turn
        .runs
        .iter()
        .filter(|r| r.status == RoomBotRunStatus::Completed.as_str() && r.contribution_id.is_some())
        .count();
    let all_cancelled = !turn.runs.is_empty()
        && turn
            .runs
            .iter()
            .all(|r| r.status == RoomBotRunStatus::Cancelled.as_str());

    let next_status = if missing.is_empty() && usable > 0 {
        RoomTurnStatus::Complete
    } else if usable == 0 {
        if all_cancelled {
            RoomTurnStatus::Cancelled
        } else {
            RoomTurnStatus::Failed
        }
    } else {
        RoomTurnStatus::Partial
    };

    turn.missing_contributions = missing;
    turn.status = next_status.as_str().to_owned();
    turn.updated_at = now.to_owned();
    turn.settled_at = Some(now.to_owned());
    true
}

fn compute_missing_contributions(turn: &RoomTurnRecord) -> Vec<MissingContributionRecord> {
    let mut missing = Vec::new();
    let mut seen_bots = BTreeSet::new();
    for run in &turn.runs {
        if run.status == RoomBotRunStatus::Completed.as_str() && run.contribution_id.is_some() {
            continue;
        }
        let status = RoomBotRunStatus::parse(&run.status).unwrap_or(RoomBotRunStatus::Failed);
        if !status.is_terminal() {
            continue;
        }
        if !seen_bots.insert(run.bot_principal_id.clone()) {
            continue;
        }
        let reason = match status {
            RoomBotRunStatus::Cancelled => MissingContributionReason::Cancelled,
            RoomBotRunStatus::TimedOut => MissingContributionReason::TimedOut,
            _ => MissingContributionReason::Failed,
        };
        let detail = run
            .failure_reason
            .clone()
            .unwrap_or_else(|| format!("{} did not complete ({})", run.bot_display_name, status));
        missing.push(MissingContributionRecord {
            principal_id: run.bot_principal_id.clone(),
            display_name: run.bot_display_name.clone(),
            reason: reason.as_str().to_owned(),
            detail,
        });
    }
    missing
}

fn fingerprint_handoff_request(req: &ExplicitHandoffRequest) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(OP_HANDOFF_CREATE.as_bytes());
    hasher.update(b"\0");
    hasher.update(req.room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(req.turn_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(req.requester_principal_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(req.parent_run_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(req.target_principal_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(req.task.trim().as_bytes());
    hasher.update(b"\0");
    hasher.update(req.originating_message_id.as_bytes());
    hasher.update(b"\0");
    for perm in &req.requested_permissions {
        hasher.update(perm.as_bytes());
        hasher.update(b",");
    }
    hasher.update(req.estimated_tool_calls.to_le_bytes());
    hasher.update(req.estimated_tokens.to_le_bytes());
    hasher.finalize().into()
}

fn fingerprint_cancel_branch(cmd: &CancelBranchCommand) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(OP_BRANCH_CANCEL.as_bytes());
    hasher.update(b"\0");
    hasher.update(cmd.room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(cmd.run_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(cmd.reason.as_deref().unwrap_or("").trim().as_bytes());
    hasher.update(b"\0");
    hasher.update(cmd.expected_revision.unwrap_or(u64::MAX).to_le_bytes());
    hasher.finalize().into()
}

fn fingerprint_cancel_turn(cmd: &CancelTurnCommand) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(OP_TURN_CANCEL.as_bytes());
    hasher.update(b"\0");
    hasher.update(cmd.room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(cmd.turn_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(cmd.reason.as_deref().unwrap_or("").trim().as_bytes());
    hasher.update(b"\0");
    hasher.update(cmd.expected_revision.unwrap_or(u64::MAX).to_le_bytes());
    hasher.finalize().into()
}
