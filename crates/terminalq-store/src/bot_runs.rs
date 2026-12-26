//! Durable `BotRun` transitions, atomic `botrun.status` events, execution
//! leases, monotonic `execution_generation` fencing, turn budgets and scoped
//! cancellation (`terminalq-03-runtime:T309`, R012, R013).

#![forbid(unsafe_code)]

use crate::runtime_bots::{
    BotLifecycleStatus, ProcessingDestinationKind, ProcessingDestinationRecord,
    ProcessingPolicyRecord, RuntimeConflictCode, RuntimeValidationError, derive_audit_event_id,
    effective_processing_policy_for_room, encode_hex, is_valid_contract_identifier,
    is_valid_dotted_code, is_valid_runtime_slug, load_room_grant_tx, principal_kind_tx,
    room_exists_tx, validate_utc_timestamp,
};
use crate::tx::NewEvent;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use std::fmt;
use terminalq_domain::bot::{BotId, BotVersion, HarnessId};
use terminalq_domain::bot_run::{
    BotRunError, BotRunId, BotRunState, BudgetUsage, CancellationScope, ExecutionGeneration,
    TurnBudget, TurnId,
};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, Revision};
use terminalq_domain::room::{ResourceId, RoomId};

const MAX_MODEL_ID_CHARS: usize = 128;
const MAX_LEASE_OWNER_CHARS: usize = 128;
const MAX_FAILURE_DETAIL_CHARS: usize = 240;

pub(crate) const BOT_RUN_SELECT_COLUMNS: &str = "run_id, turn_id, room_id, bot_id, bot_version, \
    bot_principal_id, initiating_principal_id, parent_run_id, root_run_id, status, revision, \
    execution_generation, execution_mode, selected_harness_id, actual_harness_id, \
    selected_model_id, actual_model_id, destination_kind, destination_json, policy_revision, \
    remaining_time_ms, remaining_tokens, remaining_tool_calls, remaining_handoffs, \
    elapsed_ms, tokens_used, tool_calls_used, has_uncertain_external_effect, \
    completion_outcome, context_receipt_json, contribution_id, failure_code, failure_detail, \
    started_at, completed_at, created_at, updated_at";

/// Execution mode separating deterministic synthetic runs from live adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    Synthetic,
    Live,
}

impl ExecutionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Synthetic => "synthetic",
            Self::Live => "live",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "synthetic" => Some(Self::Synthetic),
            "live" => Some(Self::Live),
            _ => None,
        }
    }
}

impl fmt::Display for ExecutionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Durable event cause kind matching `durable_events.cause_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventCauseKind {
    Submission,
    Mutation,
    System,
}

impl EventCauseKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Submission => "submission",
            Self::Mutation => "mutation",
            Self::System => "system",
        }
    }
}

/// Server-evaluated terminal/completion outcome matching `bot_runs.completion_outcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionOutcome {
    Complete,
    Partial,
    FailedMissingEvidence,
    FailedMissingSynthesis,
    FailedProvider,
    FailedAuthorization,
    FailedInvalidOutput,
    FailedUnavailableSelection,
    Cancelled,
    TimedOut,
    InterruptedUncertain,
}

impl CompletionOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::FailedMissingEvidence => "failed_missing_evidence",
            Self::FailedMissingSynthesis => "failed_missing_synthesis",
            Self::FailedProvider => "failed_provider",
            Self::FailedAuthorization => "failed_authorization",
            Self::FailedInvalidOutput => "failed_invalid_output",
            Self::FailedUnavailableSelection => "failed_unavailable_selection",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
            Self::InterruptedUncertain => "interrupted_uncertain",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "complete" => Some(Self::Complete),
            "partial" => Some(Self::Partial),
            "failed_missing_evidence" => Some(Self::FailedMissingEvidence),
            "failed_missing_synthesis" => Some(Self::FailedMissingSynthesis),
            "failed_provider" => Some(Self::FailedProvider),
            "failed_authorization" => Some(Self::FailedAuthorization),
            "failed_invalid_output" => Some(Self::FailedInvalidOutput),
            "failed_unavailable_selection" => Some(Self::FailedUnavailableSelection),
            "cancelled" => Some(Self::Cancelled),
            "timed_out" => Some(Self::TimedOut),
            "interrupted_uncertain" => Some(Self::InterruptedUncertain),
            _ => None,
        }
    }
}

/// Parent turn remaining and consumed execution budgets matching OpenAPI `TurnBudgetSnapshot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnBudgetSnapshot {
    pub remaining_time_ms: u64,
    pub remaining_tokens: u64,
    pub remaining_tool_calls: u32,
    pub remaining_handoffs: u32,
    pub elapsed_ms: u64,
    pub tokens_used: u64,
    pub tool_calls_used: u32,
}

impl TurnBudgetSnapshot {
    pub fn from_initial(budget: TurnBudget) -> Self {
        Self {
            remaining_time_ms: budget.remaining_time_ms(),
            remaining_tokens: budget.remaining_tokens(),
            remaining_tool_calls: budget.remaining_tool_calls(),
            remaining_handoffs: budget.remaining_handoffs(),
            elapsed_ms: 0,
            tokens_used: 0,
            tool_calls_used: 0,
        }
    }

    pub fn to_turn_budget(self) -> Result<TurnBudget, BotRunError> {
        TurnBudget::new(
            self.remaining_time_ms,
            self.remaining_tokens,
            self.remaining_tool_calls,
            self.remaining_handoffs,
        )
    }
}

/// Persisted `BotRun` state matching `bot_runs` and OpenAPI `RuntimeBotRun`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotRunRecord {
    pub run_id: BotRunId,
    pub turn_id: TurnId,
    pub room_id: RoomId,
    pub bot_id: BotId,
    pub bot_version: BotVersion,
    pub bot_principal_id: PrincipalId,
    pub initiating_principal_id: PrincipalId,
    pub parent_run_id: Option<BotRunId>,
    pub root_run_id: BotRunId,
    pub status: BotRunState,
    pub revision: Revision,
    pub execution_generation: ExecutionGeneration,
    pub execution_mode: ExecutionMode,
    pub selected_harness_id: HarnessId,
    pub actual_harness_id: Option<HarnessId>,
    pub selected_model_id: String,
    pub actual_model_id: Option<String>,
    pub destination: ProcessingDestinationRecord,
    pub policy_revision: Revision,
    pub budget: TurnBudgetSnapshot,
    pub has_uncertain_external_effect: bool,
    pub completion_outcome: Option<CompletionOutcome>,
    pub context_receipt_json: Option<String>,
    pub contribution_id: Option<ResourceId>,
    pub failure_code: Option<String>,
    pub failure_detail: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl BotRunRecord {
    /// Verifies in O(1) time that this persisted run can be safely recovered
    /// without silently repeating uncertain external effects.
    pub fn require_safe_recovery(&self) -> Result<(), BotRunError> {
        if self.status != BotRunState::Interrupted {
            return Err(BotRunError::RecoveryRequiresInterruptedState { state: self.status });
        }
        if self.has_uncertain_external_effect {
            return Err(BotRunError::UncertainExternalEffectBlocksRetry {
                run_id: self.run_id.clone(),
            });
        }
        Ok(())
    }

    /// Validates in O(1) time that an incoming worker output matches the
    /// current `execution_generation` and that the run is currently `Running`.
    pub fn validate_output_generation(
        &self,
        output_generation: ExecutionGeneration,
    ) -> Result<(), BotRunError> {
        if output_generation != self.execution_generation {
            return Err(BotRunError::StaleExecutionGeneration {
                expected: self.execution_generation,
                actual: output_generation,
            });
        }
        if self.status != BotRunState::Running {
            return Err(BotRunError::OutputRejectedInState { state: self.status });
        }
        Ok(())
    }

    /// True when this persisted run (preserving `parent_run_id` / `root_run_id`
    /// branch lineage) falls inside `scope`.
    pub fn matches_cancellation_scope(&self, scope: &CancellationScope) -> bool {
        match scope {
            CancellationScope::Run(run_id) => &self.run_id == run_id,
            CancellationScope::Branch { root_run_id } => &self.root_run_id == root_run_id,
            CancellationScope::Bot { room_id, bot_id } => {
                &self.room_id == room_id && &self.bot_id == bot_id
            }
            CancellationScope::Turn(turn_id) => &self.turn_id == turn_id,
        }
    }
}

/// Persisted durable execution lease from `bot_run_leases`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotRunLeaseRecord {
    pub run_id: BotRunId,
    pub room_id: RoomId,
    pub lease_owner: String,
    pub execution_generation: ExecutionGeneration,
    pub acquired_at: String,
    pub heartbeat_at: String,
    pub expires_at: String,
}

/// Receipt proving a `BotRun` mutation and its `botrun.status` event committed
/// together in one transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotRunTransitionReceipt {
    pub run: BotRunRecord,
    pub event_id: EventId,
    pub room_sequence: i64,
}

/// Summary of a scoped cancellation propagation across runs, tool calls and approvals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelRunsReceipt {
    pub cancelled_runs: Vec<BotRunTransitionReceipt>,
    pub cancelled_tool_call_ids: Vec<String>,
    pub cancelled_approval_ids: Vec<String>,
    pub already_terminal_run_ids: Vec<BotRunId>,
}

/// Controlled failures returned by [`BotRunStore`].
#[derive(Debug)]
pub enum BotRunStoreError {
    Validation(Vec<RuntimeValidationError>),
    Conflict {
        code: RuntimeConflictCode,
        detail: String,
    },
    Forbidden(String),
    NotFound(String),
    Domain(BotRunError),
    Storage(sqlx::Error),
    CorruptData(&'static str),
}

impl fmt::Display for BotRunStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errors) => {
                write!(f, "bot run validation failed ({} error(s))", errors.len())
            }
            Self::Conflict { code, detail } => write!(f, "runtime conflict ({code}): {detail}"),
            Self::Forbidden(detail) => write!(f, "forbidden: {detail}"),
            Self::NotFound(detail) => write!(f, "not found: {detail}"),
            Self::Domain(error) => write!(f, "bot run domain error: {error}"),
            Self::Storage(error) => write!(f, "bot run storage error: {error}"),
            Self::CorruptData(detail) => write!(f, "corrupt bot run data: {detail}"),
        }
    }
}

impl std::error::Error for BotRunStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Domain(error) => Some(error),
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for BotRunStoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<BotRunError> for BotRunStoreError {
    fn from(error: BotRunError) -> Self {
        Self::Domain(error)
    }
}

/// Command to enqueue a new root `BotRun` in `queued` state with its initial
/// `botrun.status` durable event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateRootRunCommand {
    pub run_id: BotRunId,
    pub turn_id: TurnId,
    pub room_id: RoomId,
    pub bot_id: BotId,
    /// Specific bot version to execute; defaults to `bots.current_version`.
    pub bot_version: Option<BotVersion>,
    pub initiating_principal_id: PrincipalId,
    pub execution_mode: ExecutionMode,
    /// Optional explicit harness override; defaults to the bot version's harness.
    pub selected_harness_id: Option<HarnessId>,
    /// Optional explicit model override; defaults to the bot version's model.
    pub selected_model_id: Option<String>,
    pub destination: ProcessingDestinationRecord,
    pub policy_revision: Revision,
    pub budget: TurnBudget,
    pub cause_kind: EventCauseKind,
    pub occurred_at: String,
}

/// Command to spawn a causally linked child handoff run bounded by the parent's
/// remaining turn budgets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnHandoffRunCommand {
    pub parent_run_id: BotRunId,
    pub expected_parent_generation: ExecutionGeneration,
    pub expected_parent_revision: Option<Revision>,
    pub child_run_id: BotRunId,
    pub child_bot_id: BotId,
    pub child_bot_version: Option<BotVersion>,
    pub execution_mode: ExecutionMode,
    pub selected_harness_id: Option<HarnessId>,
    pub selected_model_id: Option<String>,
    pub destination: ProcessingDestinationRecord,
    /// Room grant policy revision expected for `child_bot_id` (independent of
    /// the parent bot's own room grant revision).
    pub child_policy_revision: Revision,
    pub requested_budget: TurnBudget,
    pub actor_principal_id: Option<PrincipalId>,
    pub occurred_at: String,
}

/// Command to acquire (or take over an expired) durable execution lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcquireLeaseCommand {
    pub run_id: BotRunId,
    pub lease_owner: String,
    pub expected_generation: Option<ExecutionGeneration>,
    /// When `true` and an existing lease has expired (`expires_at <= now`),
    /// atomically advances `execution_generation` to fence the prior worker and
    /// issues the new lease.
    pub take_over_expired: bool,
    pub now: String,
    pub expires_at: String,
}

/// Command to heartbeat/extend an active lease held by `lease_owner`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenewLeaseCommand {
    pub run_id: BotRunId,
    pub lease_owner: String,
    pub execution_generation: ExecutionGeneration,
    pub now: String,
    pub expires_at: String,
}

/// Command to release an execution lease if owned by `(lease_owner, execution_generation)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseLeaseCommand {
    pub run_id: BotRunId,
    pub lease_owner: String,
    pub execution_generation: ExecutionGeneration,
}

/// Command to atomically transition a `BotRun` and emit its `botrun.status` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionBotRunCommand {
    pub run_id: BotRunId,
    pub target_state: BotRunState,
    pub expected_generation: ExecutionGeneration,
    pub expected_revision: Option<Revision>,
    /// When supplied, verifies the caller currently holds an unexpired lease at
    /// `expected_generation`.
    pub lease_owner: Option<String>,
    pub budget_usage: BudgetUsage,
    pub actual_harness_id: Option<HarnessId>,
    pub actual_model_id: Option<String>,
    pub context_receipt_json: Option<String>,
    pub contribution_id: Option<ResourceId>,
    pub completion_outcome: Option<CompletionOutcome>,
    pub failure_code: Option<String>,
    pub failure_detail: Option<String>,
    pub has_uncertain_external_effect: Option<bool>,
    pub actor_principal_id: Option<PrincipalId>,
    pub cause_kind: EventCauseKind,
    pub occurred_at: String,
}

/// Command to record incremental turn-budget usage on an active run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumeRunBudgetCommand {
    pub run_id: BotRunId,
    pub expected_generation: ExecutionGeneration,
    pub expected_revision: Option<Revision>,
    pub usage: BudgetUsage,
    pub actor_principal_id: Option<PrincipalId>,
    pub occurred_at: String,
}

/// Command to commit fenced worker output for a `Running` run, rejecting late
/// results from superseded execution generations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordFencedOutputCommand {
    pub run_id: BotRunId,
    pub output_generation: ExecutionGeneration,
    pub lease_owner: Option<String>,
    pub budget_usage: BudgetUsage,
    pub actual_harness_id: Option<HarnessId>,
    pub actual_model_id: Option<String>,
    pub context_receipt_json: Option<String>,
    pub contribution_id: Option<ResourceId>,
    pub completion_outcome: CompletionOutcome,
    pub actor_principal_id: Option<PrincipalId>,
    pub occurred_at: String,
}

/// Command to cancel all active runs, pending approvals and active tool calls
/// within a selected run, branch, bot or turn scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelScopeCommand {
    pub scope: CancellationScope,
    pub actor_principal_id: Option<PrincipalId>,
    pub failure_code: Option<String>,
    pub failure_detail: Option<String>,
    pub occurred_at: String,
}

/// Cloneable SQLite store for durable `BotRun` lifecycles, leases and cancellation.
#[derive(Debug, Clone)]
pub struct BotRunStore {
    pool: SqlitePool,
}

impl BotRunStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Creates a root `BotRun` in `queued` state and commits its initial
    /// `botrun.status` durable event in one `BEGIN IMMEDIATE` transaction.
    ///
    /// Rejects disabled bots with [`RuntimeConflictCode::BotDisabled`],
    /// validates `destination` against the room-narrowed effective processing
    /// policy in `bot_room_grants` (failing closed to local-only when no grant
    /// exists), verifies `policy_revision` against any active room grant, and
    /// requires the initiating human principal to be a member of the room.
    pub async fn create_root_run(
        &self,
        cmd: CreateRootRunCommand,
    ) -> Result<BotRunTransitionReceipt, BotRunStoreError> {
        let mut errors = Vec::new();
        if !is_valid_contract_identifier(cmd.run_id.as_str()) {
            errors.push(RuntimeValidationError::new(
                "run_id",
                "invalid_identifier",
                "run_id must match the contract identifier pattern",
            ));
        }
        if !is_valid_contract_identifier(cmd.turn_id.as_str()) {
            errors.push(RuntimeValidationError::new(
                "turn_id",
                "invalid_identifier",
                "turn_id must match the contract identifier pattern",
            ));
        }
        if !is_valid_contract_identifier(cmd.bot_id.as_str()) {
            errors.push(RuntimeValidationError::new(
                "bot_id",
                "invalid_identifier",
                "bot_id must match the contract identifier pattern",
            ));
        }
        validate_dispatch_common_fields(
            &cmd.destination,
            cmd.selected_harness_id.as_ref(),
            cmd.selected_model_id.as_deref(),
            &cmd.occurred_at,
            &mut errors,
        );
        if !errors.is_empty() {
            return Err(BotRunStoreError::Validation(errors));
        }

        let destination_json = serde_json::to_string(&cmd.destination)
            .map_err(|_| BotRunStoreError::CorruptData("serialize destination"))?;

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        ensure_room_exists_tx(&mut tx, &cmd.room_id).await?;
        ensure_human_principal_tx(
            &mut tx,
            &cmd.initiating_principal_id,
            "initiating_principal_id",
        )
        .await?;
        ensure_room_member_tx(&mut tx, &cmd.room_id, &cmd.initiating_principal_id).await?;

        let existing: Option<String> =
            sqlx::query_scalar("SELECT run_id FROM bot_runs WHERE run_id = ?")
                .bind(cmd.run_id.as_str())
                .fetch_optional(&mut *tx)
                .await?;
        if existing.is_some() {
            return Err(BotRunStoreError::Conflict {
                code: RuntimeConflictCode::VersionAlreadyExists,
                detail: format!("bot run {} already exists", cmd.run_id),
            });
        }

        let bot_dispatch =
            load_active_bot_dispatch_tx(&mut tx, &cmd.bot_id, cmd.bot_version).await?;
        enforce_room_dispatch_policy_tx(
            &mut tx,
            &cmd.room_id,
            &cmd.bot_id,
            &bot_dispatch.processing_policy,
            &cmd.destination,
            cmd.policy_revision,
        )
        .await?;

        let selected_harness = cmd
            .selected_harness_id
            .unwrap_or(bot_dispatch.default_harness_id);
        let selected_model = cmd
            .selected_model_id
            .unwrap_or(bot_dispatch.default_model_id);

        insert_queued_bot_run_tx(
            &mut tx,
            NewBotRunRow {
                run_id: &cmd.run_id,
                turn_id: &cmd.turn_id,
                room_id: &cmd.room_id,
                bot_id: &cmd.bot_id,
                bot_version: bot_dispatch.bot_version,
                bot_principal_id: &bot_dispatch.bot_principal_id,
                initiating_principal_id: &cmd.initiating_principal_id,
                parent_run_id: None,
                root_run_id: &cmd.run_id,
                execution_mode: cmd.execution_mode,
                selected_harness_id: &selected_harness,
                selected_model_id: &selected_model,
                destination_kind: cmd.destination.kind,
                destination_json: &destination_json,
                policy_revision: cmd.policy_revision,
                budget: cmd.budget,
                occurred_at: &cmd.occurred_at,
            },
        )
        .await?;

        let run = load_run_by_id_tx(&mut tx, &cmd.run_id).await?;
        let (event_id, room_sequence) = append_bot_run_status_event_tx(
            &mut tx,
            &run,
            cmd.cause_kind,
            Some(&cmd.initiating_principal_id),
            &cmd.occurred_at,
        )
        .await?;

        insert_runtime_audit_record_tx(
            &mut tx,
            Some(&run.room_id),
            &cmd.initiating_principal_id,
            None,
            Some(&run.bot_id),
            Some(run.bot_version),
            Some(&run.run_id),
            Some(run.execution_generation),
            "run_started",
            "allow",
            run.policy_revision.as_i64(),
            "run_queued",
            "Queued durable root BotRun.",
            &cmd.occurred_at,
            run.revision.get(),
        )
        .await?;

        tx.commit().await?;
        Ok(BotRunTransitionReceipt {
            run,
            event_id,
            room_sequence,
        })
    }

    /// Spawns a child handoff run bounded by the parent's remaining budgets,
    /// enforcing the child bot's room-narrowed effective processing policy and
    /// `policy_revision`, atomically deducting the allocated budget from the
    /// parent and emitting ordered `botrun.status` events for both parent and
    /// child.
    pub async fn spawn_handoff_run(
        &self,
        cmd: SpawnHandoffRunCommand,
    ) -> Result<BotRunTransitionReceipt, BotRunStoreError> {
        let mut errors = Vec::new();
        if !is_valid_contract_identifier(cmd.child_run_id.as_str()) {
            errors.push(RuntimeValidationError::new(
                "child_run_id",
                "invalid_identifier",
                "child_run_id must match the contract identifier pattern",
            ));
        }
        if !is_valid_contract_identifier(cmd.child_bot_id.as_str()) {
            errors.push(RuntimeValidationError::new(
                "child_bot_id",
                "invalid_identifier",
                "child_bot_id must match the contract identifier pattern",
            ));
        }
        validate_dispatch_common_fields(
            &cmd.destination,
            cmd.selected_harness_id.as_ref(),
            cmd.selected_model_id.as_deref(),
            &cmd.occurred_at,
            &mut errors,
        );
        if !errors.is_empty() {
            return Err(BotRunStoreError::Validation(errors));
        }

        let destination_json = serde_json::to_string(&cmd.destination)
            .map_err(|_| BotRunStoreError::CorruptData("serialize destination"))?;

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let parent = load_run_by_id_tx(&mut tx, &cmd.parent_run_id).await?;

        if cmd.expected_parent_generation != parent.execution_generation {
            return Err(BotRunStoreError::Conflict {
                code: RuntimeConflictCode::StaleExecutionGeneration,
                detail: format!(
                    "parent run {} generation {} is stale; current generation is {}",
                    parent.run_id, cmd.expected_parent_generation, parent.execution_generation
                ),
            });
        }
        if let Some(expected_rev) = cmd.expected_parent_revision {
            if expected_rev != parent.revision {
                return Err(BotRunStoreError::Conflict {
                    code: RuntimeConflictCode::StaleRevision,
                    detail: format!(
                        "stale parent run revision: expected {}, actual {}",
                        expected_rev, parent.revision
                    ),
                });
            }
        }
        if parent.status != BotRunState::Running {
            return Err(BotRunStoreError::Domain(
                BotRunError::HandoffRequiresRunningParent {
                    state: parent.status,
                },
            ));
        }
        if cmd.child_run_id == parent.run_id {
            return Err(BotRunStoreError::Domain(
                BotRunError::DuplicateHandoffRunId {
                    run_id: cmd.child_run_id,
                },
            ));
        }

        let existing_child: Option<String> =
            sqlx::query_scalar("SELECT run_id FROM bot_runs WHERE run_id = ?")
                .bind(cmd.child_run_id.as_str())
                .fetch_optional(&mut *tx)
                .await?;
        if existing_child.is_some() {
            return Err(BotRunStoreError::Conflict {
                code: RuntimeConflictCode::VersionAlreadyExists,
                detail: format!("child run {} already exists", cmd.child_run_id),
            });
        }

        ensure_room_member_tx(&mut tx, &parent.room_id, &parent.initiating_principal_id).await?;
        verify_bot_room_grant_revision_tx(
            &mut tx,
            &parent.room_id,
            &parent.bot_id,
            parent.policy_revision,
        )
        .await?;
        let child_bot =
            load_active_bot_dispatch_tx(&mut tx, &cmd.child_bot_id, cmd.child_bot_version).await?;
        enforce_room_dispatch_policy_tx(
            &mut tx,
            &parent.room_id,
            &cmd.child_bot_id,
            &child_bot.processing_policy,
            &cmd.destination,
            cmd.child_policy_revision,
        )
        .await?;

        let parent_budget = parent.budget.to_turn_budget()?;
        let (updated_parent_budget, child_budget) = parent_budget
            .derive_handoff_budget(cmd.requested_budget)
            .map_err(|error| BotRunStoreError::Conflict {
                code: RuntimeConflictCode::BudgetExceeded,
                detail: error.to_string(),
            })?;

        let next_parent_rev = parent
            .revision
            .checked_next()
            .map_err(|_| BotRunStoreError::CorruptData("parent run revision overflow"))?;

        let parent_updated = sqlx::query(
            "UPDATE bot_runs
             SET remaining_time_ms = ?,
                 remaining_tokens = ?,
                 remaining_tool_calls = ?,
                 remaining_handoffs = ?,
                 revision = ?,
                 updated_at = ?
             WHERE run_id = ? AND revision = ? AND execution_generation = ?",
        )
        .bind(checked_i64(updated_parent_budget.remaining_time_ms())?)
        .bind(checked_i64(updated_parent_budget.remaining_tokens())?)
        .bind(i64::from(updated_parent_budget.remaining_tool_calls()))
        .bind(i64::from(updated_parent_budget.remaining_handoffs()))
        .bind(next_parent_rev.as_i64())
        .bind(&cmd.occurred_at)
        .bind(parent.run_id.as_str())
        .bind(parent.revision.as_i64())
        .bind(parent.execution_generation.as_i64())
        .execute(&mut *tx)
        .await?;
        if parent_updated.rows_affected() != 1 {
            return Err(BotRunStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                detail: "parent bot run changed concurrently inside transaction".to_owned(),
            });
        }

        let updated_parent = load_run_by_id_tx(&mut tx, &parent.run_id).await?;
        let event_actor = cmd
            .actor_principal_id
            .as_ref()
            .unwrap_or(&parent.bot_principal_id);
        let _parent_event = append_bot_run_status_event_tx(
            &mut tx,
            &updated_parent,
            EventCauseKind::Mutation,
            Some(event_actor),
            &cmd.occurred_at,
        )
        .await?;

        let selected_harness = cmd
            .selected_harness_id
            .unwrap_or(child_bot.default_harness_id);
        let selected_model = cmd.selected_model_id.unwrap_or(child_bot.default_model_id);

        insert_queued_bot_run_tx(
            &mut tx,
            NewBotRunRow {
                run_id: &cmd.child_run_id,
                turn_id: &parent.turn_id,
                room_id: &parent.room_id,
                bot_id: &cmd.child_bot_id,
                bot_version: child_bot.bot_version,
                bot_principal_id: &child_bot.bot_principal_id,
                initiating_principal_id: &parent.initiating_principal_id,
                parent_run_id: Some(&parent.run_id),
                root_run_id: &parent.root_run_id,
                execution_mode: cmd.execution_mode,
                selected_harness_id: &selected_harness,
                selected_model_id: &selected_model,
                destination_kind: cmd.destination.kind,
                destination_json: &destination_json,
                policy_revision: cmd.child_policy_revision,
                budget: child_budget,
                occurred_at: &cmd.occurred_at,
            },
        )
        .await?;

        let child = load_run_by_id_tx(&mut tx, &cmd.child_run_id).await?;
        let (event_id, room_sequence) = append_bot_run_status_event_tx(
            &mut tx,
            &child,
            EventCauseKind::Mutation,
            Some(event_actor),
            &cmd.occurred_at,
        )
        .await?;

        insert_runtime_audit_record_tx(
            &mut tx,
            Some(&child.room_id),
            event_actor,
            None,
            Some(&child.bot_id),
            Some(child.bot_version),
            Some(&child.run_id),
            Some(child.execution_generation),
            "run_started",
            "allow",
            child.policy_revision.as_i64(),
            "handoff_queued",
            "Queued causally linked child handoff BotRun.",
            &cmd.occurred_at,
            child.revision.get(),
        )
        .await?;

        tx.commit().await?;
        Ok(BotRunTransitionReceipt {
            run: child,
            event_id,
            room_sequence,
        })
    }

    /// Acquires a durable execution lease for an active run. If an existing
    /// lease has expired and `take_over_expired` is true, atomically advances
    /// `execution_generation` to fence out the prior lease holder and emits a
    /// `botrun.status` event.
    pub async fn acquire_lease(
        &self,
        cmd: AcquireLeaseCommand,
    ) -> Result<BotRunLeaseRecord, BotRunStoreError> {
        let mut errors = Vec::new();
        if cmd.lease_owner.trim().is_empty()
            || cmd.lease_owner.chars().count() > MAX_LEASE_OWNER_CHARS
        {
            errors.push(RuntimeValidationError::new(
                "lease_owner",
                "invalid_length",
                "lease_owner must be 1..=128 non-blank characters",
            ));
        }
        let now_dt = match validate_utc_timestamp(&cmd.now, "now") {
            Ok(dt) => Some(dt),
            Err(err) => {
                errors.push(err);
                None
            }
        };
        let expires_dt = match validate_utc_timestamp(&cmd.expires_at, "expires_at") {
            Ok(dt) => Some(dt),
            Err(err) => {
                errors.push(err);
                None
            }
        };
        if let (Some(now_dt), Some(expires_dt)) = (now_dt, expires_dt) {
            if expires_dt <= now_dt {
                errors.push(RuntimeValidationError::new(
                    "expires_at",
                    "invalid_lease_window",
                    "lease expires_at must be strictly after now",
                ));
            }
        }
        if !errors.is_empty() {
            return Err(BotRunStoreError::Validation(errors));
        }
        let now_dt = now_dt.expect("validated now timestamp");

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = load_run_by_id_tx(&mut tx, &cmd.run_id).await?;
        if run.status.is_terminal() {
            return Err(BotRunStoreError::Domain(BotRunError::RunNotActive {
                state: run.status,
            }));
        }
        if let Some(expected_gen) = cmd.expected_generation {
            if expected_gen != run.execution_generation {
                return Err(BotRunStoreError::Conflict {
                    code: RuntimeConflictCode::StaleExecutionGeneration,
                    detail: format!(
                        "expected execution_generation {}, actual {}",
                        expected_gen, run.execution_generation
                    ),
                });
            }
        }

        let existing = load_lease_tx(&mut tx, &cmd.run_id).await?;
        let lease_generation = match existing {
            None => {
                sqlx::query(
                    "INSERT INTO bot_run_leases (
                        run_id, room_id, lease_owner, execution_generation,
                        acquired_at, heartbeat_at, expires_at
                     ) VALUES (?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(run.run_id.as_str())
                .bind(run.room_id.as_str())
                .bind(&cmd.lease_owner)
                .bind(run.execution_generation.as_i64())
                .bind(&cmd.now)
                .bind(&cmd.now)
                .bind(&cmd.expires_at)
                .execute(&mut *tx)
                .await?;
                run.execution_generation
            }
            Some(existing_lease) => {
                let existing_expires =
                    validate_utc_timestamp(&existing_lease.expires_at, "expires_at").map_err(
                        |_| BotRunStoreError::CorruptData("invalid stored lease expires_at"),
                    )?;
                let expired = existing_expires <= now_dt;
                if !expired {
                    if existing_lease.lease_owner == cmd.lease_owner
                        && existing_lease.execution_generation == run.execution_generation
                    {
                        sqlx::query(
                            "UPDATE bot_run_leases
                             SET heartbeat_at = ?, expires_at = ?
                             WHERE run_id = ? AND lease_owner = ? AND execution_generation = ?",
                        )
                        .bind(&cmd.now)
                        .bind(&cmd.expires_at)
                        .bind(run.run_id.as_str())
                        .bind(&cmd.lease_owner)
                        .bind(run.execution_generation.as_i64())
                        .execute(&mut *tx)
                        .await?;
                        run.execution_generation
                    } else {
                        return Err(BotRunStoreError::Conflict {
                            code: RuntimeConflictCode::StaleExecutionGeneration,
                            detail: format!(
                                "run {} already holds an active lease owned by {}",
                                run.run_id, existing_lease.lease_owner
                            ),
                        });
                    }
                } else {
                    if !cmd.take_over_expired {
                        return Err(BotRunStoreError::Conflict {
                            code: RuntimeConflictCode::StaleExecutionGeneration,
                            detail: format!(
                                "run {} lease expired and requires explicit takeover",
                                run.run_id
                            ),
                        });
                    }
                    // Advance execution_generation on takeover to fence the prior holder.
                    let next_gen = run
                        .execution_generation
                        .checked_next()
                        .map_err(|_| BotRunStoreError::Domain(BotRunError::GenerationOverflow))?;
                    let next_rev = run
                        .revision
                        .checked_next()
                        .map_err(|_| BotRunStoreError::CorruptData("run revision overflow"))?;
                    let bumped = sqlx::query(
                        "UPDATE bot_runs
                         SET execution_generation = ?,
                             revision = ?,
                             updated_at = ?
                         WHERE run_id = ? AND execution_generation = ? AND revision = ?",
                    )
                    .bind(next_gen.as_i64())
                    .bind(next_rev.as_i64())
                    .bind(&cmd.now)
                    .bind(run.run_id.as_str())
                    .bind(run.execution_generation.as_i64())
                    .bind(run.revision.as_i64())
                    .execute(&mut *tx)
                    .await?;
                    if bumped.rows_affected() != 1 {
                        return Err(BotRunStoreError::Conflict {
                            code: RuntimeConflictCode::StaleExecutionGeneration,
                            detail: "bot run changed concurrently during lease takeover".to_owned(),
                        });
                    }

                    sqlx::query(
                        "UPDATE bot_run_leases
                         SET lease_owner = ?,
                             execution_generation = ?,
                             acquired_at = ?,
                             heartbeat_at = ?,
                             expires_at = ?
                         WHERE run_id = ?",
                    )
                    .bind(&cmd.lease_owner)
                    .bind(next_gen.as_i64())
                    .bind(&cmd.now)
                    .bind(&cmd.now)
                    .bind(&cmd.expires_at)
                    .bind(run.run_id.as_str())
                    .execute(&mut *tx)
                    .await?;

                    let fenced_run = load_run_by_id_tx(&mut tx, &run.run_id).await?;
                    let _ = append_bot_run_status_event_tx(
                        &mut tx,
                        &fenced_run,
                        EventCauseKind::System,
                        None,
                        &cmd.now,
                    )
                    .await?;
                    next_gen
                }
            }
        };

        let lease =
            load_lease_tx(&mut tx, &cmd.run_id)
                .await?
                .ok_or(BotRunStoreError::CorruptData(
                    "lease disappeared after upsert",
                ))?;
        debug_assert_eq!(lease.execution_generation, lease_generation);
        tx.commit().await?;
        Ok(lease)
    }

    /// Renews an active unexpired lease held by `(lease_owner, execution_generation)`.
    pub async fn renew_lease(
        &self,
        cmd: RenewLeaseCommand,
    ) -> Result<BotRunLeaseRecord, BotRunStoreError> {
        let mut errors = Vec::new();
        let now_dt = match validate_utc_timestamp(&cmd.now, "now") {
            Ok(dt) => Some(dt),
            Err(err) => {
                errors.push(err);
                None
            }
        };
        let expires_dt = match validate_utc_timestamp(&cmd.expires_at, "expires_at") {
            Ok(dt) => Some(dt),
            Err(err) => {
                errors.push(err);
                None
            }
        };
        if let (Some(now_dt), Some(expires_dt)) = (now_dt, expires_dt) {
            if expires_dt <= now_dt {
                errors.push(RuntimeValidationError::new(
                    "expires_at",
                    "invalid_lease_window",
                    "renewed expires_at must be strictly after now",
                ));
            }
        }
        if !errors.is_empty() {
            return Err(BotRunStoreError::Validation(errors));
        }
        let now_dt = now_dt.expect("validated now timestamp");

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = load_run_by_id_tx(&mut tx, &cmd.run_id).await?;
        if run.execution_generation != cmd.execution_generation {
            return Err(BotRunStoreError::Conflict {
                code: RuntimeConflictCode::StaleExecutionGeneration,
                detail: format!(
                    "lease renewal rejected for stale generation {}; current is {}",
                    cmd.execution_generation, run.execution_generation
                ),
            });
        }
        if run.status.is_terminal() {
            return Err(BotRunStoreError::Domain(BotRunError::RunNotActive {
                state: run.status,
            }));
        }
        let Some(existing) = load_lease_tx(&mut tx, &cmd.run_id).await? else {
            return Err(BotRunStoreError::NotFound(format!(
                "no active lease for run {}",
                cmd.run_id
            )));
        };
        if existing.lease_owner != cmd.lease_owner
            || existing.execution_generation != cmd.execution_generation
        {
            return Err(BotRunStoreError::Conflict {
                code: RuntimeConflictCode::StaleExecutionGeneration,
                detail: "lease is held by a different owner or generation".to_owned(),
            });
        }
        let existing_expires = validate_utc_timestamp(&existing.expires_at, "expires_at")
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored lease expires_at"))?;
        if existing_expires <= now_dt {
            return Err(BotRunStoreError::Conflict {
                code: RuntimeConflictCode::StaleExecutionGeneration,
                detail: "cannot renew an expired lease without fenced takeover".to_owned(),
            });
        }

        sqlx::query(
            "UPDATE bot_run_leases
             SET heartbeat_at = ?, expires_at = ?
             WHERE run_id = ? AND lease_owner = ? AND execution_generation = ?",
        )
        .bind(&cmd.now)
        .bind(&cmd.expires_at)
        .bind(cmd.run_id.as_str())
        .bind(&cmd.lease_owner)
        .bind(cmd.execution_generation.as_i64())
        .execute(&mut *tx)
        .await?;

        let updated = load_lease_tx(&mut tx, &cmd.run_id)
            .await?
            .ok_or(BotRunStoreError::CorruptData("lease missing after renew"))?;
        tx.commit().await?;
        Ok(updated)
    }

    /// Releases an execution lease only if owned by `(lease_owner, execution_generation)`.
    pub async fn release_lease(&self, cmd: ReleaseLeaseCommand) -> Result<bool, BotRunStoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let deleted = sqlx::query(
            "DELETE FROM bot_run_leases
             WHERE run_id = ? AND lease_owner = ? AND execution_generation = ?",
        )
        .bind(cmd.run_id.as_str())
        .bind(&cmd.lease_owner)
        .bind(cmd.execution_generation.as_i64())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(deleted.rows_affected() == 1)
    }

    /// Reads the current execution lease for a run if one exists.
    pub async fn get_lease(
        &self,
        run_id: &BotRunId,
    ) -> Result<Option<BotRunLeaseRecord>, BotRunStoreError> {
        let mut conn = self.pool.acquire().await?;
        load_lease_tx(&mut conn, run_id).await
    }

    /// Advances a `BotRun` through its durable finite-state machine, enforcing
    /// monotonic `execution_generation` fencing, optional lease ownership, and
    /// turn-budget accounting, and committing the updated row + `botrun.status`
    /// durable event in one `BEGIN IMMEDIATE` transaction.
    pub async fn transition_run(
        &self,
        cmd: TransitionBotRunCommand,
    ) -> Result<BotRunTransitionReceipt, BotRunStoreError> {
        let mut errors = Vec::new();
        let occurred_dt = match validate_utc_timestamp(&cmd.occurred_at, "occurred_at") {
            Ok(dt) => Some(dt),
            Err(err) => {
                errors.push(err);
                None
            }
        };
        if let Some(harness) = cmd.actual_harness_id.as_ref() {
            if !is_valid_runtime_slug(harness.as_str()) {
                errors.push(RuntimeValidationError::new(
                    "actual_harness_id",
                    "invalid_identifier",
                    "actual_harness_id must be a lowercase runtime slug",
                ));
            }
        }
        if let Some(model_id) = cmd.actual_model_id.as_deref() {
            if model_id.trim().is_empty() || model_id.chars().count() > MAX_MODEL_ID_CHARS {
                errors.push(RuntimeValidationError::new(
                    "actual_model_id",
                    "invalid_length",
                    "actual_model_id must be 1..=128 non-blank characters",
                ));
            }
        }
        if let Some(code) = cmd.failure_code.as_deref() {
            if !is_valid_dotted_code(code) {
                errors.push(RuntimeValidationError::new(
                    "failure_code",
                    "invalid_code",
                    "failure_code must match ^[a-z][a-z0-9_.]*$",
                ));
            }
        }
        if let Some(detail) = cmd.failure_detail.as_deref() {
            if detail.chars().count() > MAX_FAILURE_DETAIL_CHARS {
                errors.push(RuntimeValidationError::new(
                    "failure_detail",
                    "too_long",
                    "failure_detail must be at most 240 characters",
                ));
            }
        }
        if let Some(contrib_id) = cmd.contribution_id.as_ref() {
            if !is_valid_contract_identifier(contrib_id.as_str()) {
                errors.push(RuntimeValidationError::new(
                    "contribution_id",
                    "invalid_identifier",
                    "contribution_id must match the contract identifier pattern",
                ));
            }
        }
        if let Some(receipt_json) = cmd.context_receipt_json.as_deref() {
            match serde_json::from_str::<Value>(receipt_json) {
                Ok(Value::Object(_)) => {}
                _ => errors.push(RuntimeValidationError::new(
                    "context_receipt_json",
                    "invalid_json_object",
                    "context_receipt_json must be a valid JSON object",
                )),
            }
        }
        validate_transition_fields_for_target(
            cmd.target_state,
            cmd.completion_outcome,
            cmd.contribution_id.as_ref(),
            cmd.failure_code.as_deref(),
            cmd.failure_detail.as_deref(),
            cmd.has_uncertain_external_effect,
            &mut errors,
        );
        if !errors.is_empty() {
            return Err(BotRunStoreError::Validation(errors));
        }
        let occurred_dt = occurred_dt.expect("validated occurred_at timestamp");

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current = load_run_by_id_tx(&mut tx, &cmd.run_id).await?;

        // 1. Execution generation fencing comes FIRST so invalidated workers
        //    always receive a deterministic StaleExecutionGeneration conflict.
        if cmd.expected_generation != current.execution_generation {
            return Err(BotRunStoreError::Conflict {
                code: RuntimeConflictCode::StaleExecutionGeneration,
                detail: format!(
                    "rejected transition for stale generation {}; current generation is {}",
                    cmd.expected_generation, current.execution_generation
                ),
            });
        }
        if let Some(expected_rev) = cmd.expected_revision {
            if expected_rev != current.revision {
                return Err(BotRunStoreError::Conflict {
                    code: RuntimeConflictCode::StaleRevision,
                    detail: format!(
                        "stale run revision: expected {}, actual {}",
                        expected_rev, current.revision
                    ),
                });
            }
        }

        // 2. Optional active-lease ownership check.
        if let Some(lease_owner) = cmd.lease_owner.as_deref() {
            let Some(lease) = load_lease_tx(&mut tx, &cmd.run_id).await? else {
                return Err(BotRunStoreError::Conflict {
                    code: RuntimeConflictCode::StaleExecutionGeneration,
                    detail: format!("run {} has no active execution lease", cmd.run_id),
                });
            };
            let lease_expires = validate_utc_timestamp(&lease.expires_at, "expires_at")
                .map_err(|_| BotRunStoreError::CorruptData("invalid stored lease expires_at"))?;
            if lease.lease_owner != lease_owner
                || lease.execution_generation != current.execution_generation
                || lease_expires <= occurred_dt
            {
                return Err(BotRunStoreError::Conflict {
                    code: RuntimeConflictCode::StaleExecutionGeneration,
                    detail:
                        "caller does not hold an unexpired execution lease at current generation"
                            .to_owned(),
                });
            }
        }

        // 3. Finite-state transition validation.
        if !current.status.can_transition_to(cmd.target_state) {
            return Err(BotRunStoreError::Domain(
                BotRunError::IllegalStateTransition {
                    from: current.status,
                    to: cmd.target_state,
                },
            ));
        }

        // 4. Budget consumption (allow time clamping only on explicit TimedOut).
        let current_budget = current.budget.to_turn_budget()?;
        let next_budget = if cmd.target_state == BotRunState::TimedOut {
            let clamped_usage = BudgetUsage {
                elapsed_ms: cmd
                    .budget_usage
                    .elapsed_ms
                    .min(current_budget.remaining_time_ms()),
                tokens_used: cmd.budget_usage.tokens_used,
                tool_calls_used: cmd.budget_usage.tool_calls_used,
            };
            current_budget
                .consume(clamped_usage)
                .map_err(|error| BotRunStoreError::Conflict {
                    code: RuntimeConflictCode::BudgetExceeded,
                    detail: error.to_string(),
                })?
        } else {
            current_budget.consume(cmd.budget_usage).map_err(|error| {
                BotRunStoreError::Conflict {
                    code: RuntimeConflictCode::BudgetExceeded,
                    detail: error.to_string(),
                }
            })?
        };

        let next_elapsed_ms = current
            .budget
            .elapsed_ms
            .checked_add(cmd.budget_usage.elapsed_ms)
            .ok_or(BotRunStoreError::CorruptData("elapsed_ms overflow"))?;
        let next_tokens_used = current
            .budget
            .tokens_used
            .checked_add(cmd.budget_usage.tokens_used)
            .ok_or(BotRunStoreError::CorruptData("tokens_used overflow"))?;
        let next_tool_calls_used = current
            .budget
            .tool_calls_used
            .checked_add(cmd.budget_usage.tool_calls_used)
            .ok_or(BotRunStoreError::CorruptData("tool_calls_used overflow"))?;

        // 5. Reconcile active approvals and tool calls on terminal transitions
        //    so non-Cancelled terminal states never leave dangling pending
        //    approvals or active tool invocations.
        let mut reconciled_uncertain_tool_calls = false;
        if cmd.target_state.is_terminal() {
            let _ = cancel_run_approvals_tx(
                &mut tx,
                &current.room_id,
                &current.run_id,
                cmd.actor_principal_id.as_ref(),
                &cmd.occurred_at,
            )
            .await?;
            if cmd.target_state == BotRunState::Interrupted {
                let (uncertain_ids, _cancelled_ids, had_existing_uncertain) =
                    reconcile_run_tool_calls_for_interruption_tx(
                        &mut tx,
                        &current.room_id,
                        &current.run_id,
                        cmd.actor_principal_id.as_ref(),
                        &cmd.occurred_at,
                    )
                    .await?;
                reconciled_uncertain_tool_calls =
                    !uncertain_ids.is_empty() || had_existing_uncertain;
            } else if cmd.target_state != BotRunState::Completed {
                let summary = match cmd.target_state {
                    BotRunState::Cancelled => {
                        "Tool call cancelled because owning BotRun transitioned to cancelled."
                    }
                    BotRunState::TimedOut => "Tool call cancelled because owning BotRun timed out.",
                    BotRunState::Failed => "Tool call cancelled because owning BotRun failed.",
                    _ => "Tool call cancelled because owning BotRun terminated.",
                };
                let _ = cancel_run_tool_calls_tx(
                    &mut tx,
                    &current.room_id,
                    &current.run_id,
                    cmd.actor_principal_id.as_ref(),
                    summary,
                    &cmd.occurred_at,
                )
                .await?;
            }
        }

        // 6. Monotonic generation & uncertain-effect rules.
        let next_generation = if matches!(
            cmd.target_state,
            BotRunState::Cancelled | BotRunState::TimedOut | BotRunState::Interrupted
        ) {
            current
                .execution_generation
                .checked_next()
                .map_err(|_| BotRunStoreError::Domain(BotRunError::GenerationOverflow))?
        } else {
            current.execution_generation
        };
        let next_revision = current
            .revision
            .checked_next()
            .map_err(|_| BotRunStoreError::CorruptData("bot run revision overflow"))?;

        let next_uncertain = if cmd.target_state == BotRunState::Interrupted {
            current.has_uncertain_external_effect
                || reconciled_uncertain_tool_calls
                || cmd.has_uncertain_external_effect.unwrap_or(true)
        } else {
            current.has_uncertain_external_effect
                || cmd.has_uncertain_external_effect.unwrap_or(false)
        };

        let next_outcome = match cmd.target_state {
            BotRunState::Queued | BotRunState::Running | BotRunState::AwaitingApproval => None,
            BotRunState::Completed => Some(
                cmd.completion_outcome
                    .unwrap_or(CompletionOutcome::Complete),
            ),
            BotRunState::Failed => cmd.completion_outcome,
            BotRunState::Cancelled => Some(CompletionOutcome::Cancelled),
            BotRunState::TimedOut => Some(CompletionOutcome::TimedOut),
            BotRunState::Interrupted => {
                if next_uncertain {
                    Some(CompletionOutcome::InterruptedUncertain)
                } else {
                    None
                }
            }
        };

        let started_at = if current.started_at.is_none() && cmd.target_state == BotRunState::Running
        {
            Some(cmd.occurred_at.clone())
        } else {
            current.started_at.clone()
        };
        let completed_at = if cmd.target_state.is_terminal() {
            Some(cmd.occurred_at.clone())
        } else {
            None
        };

        let actual_harness = cmd
            .actual_harness_id
            .as_ref()
            .map(HarnessId::as_str)
            .or(current.actual_harness_id.as_ref().map(HarnessId::as_str));
        let actual_model = cmd
            .actual_model_id
            .as_deref()
            .or(current.actual_model_id.as_deref());
        let context_receipt_json = cmd
            .context_receipt_json
            .as_deref()
            .or(current.context_receipt_json.as_deref());
        let contribution_id = if cmd.target_state == BotRunState::Completed {
            cmd.contribution_id
                .as_ref()
                .map(ResourceId::as_str)
                .or(current.contribution_id.as_ref().map(ResourceId::as_str))
        } else {
            None
        };
        let (failure_code, failure_detail) = if matches!(
            cmd.target_state,
            BotRunState::Failed
                | BotRunState::Cancelled
                | BotRunState::TimedOut
                | BotRunState::Interrupted
        ) {
            (cmd.failure_code.as_deref(), cmd.failure_detail.as_deref())
        } else {
            (None, None)
        };

        let updated = sqlx::query(
            "UPDATE bot_runs
             SET status = ?,
                 revision = ?,
                 execution_generation = ?,
                 actual_harness_id = ?,
                 actual_model_id = ?,
                 remaining_time_ms = ?,
                 remaining_tokens = ?,
                 remaining_tool_calls = ?,
                 remaining_handoffs = ?,
                 elapsed_ms = ?,
                 tokens_used = ?,
                 tool_calls_used = ?,
                 has_uncertain_external_effect = ?,
                 completion_outcome = ?,
                 context_receipt_json = ?,
                 contribution_id = ?,
                 failure_code = ?,
                 failure_detail = ?,
                 started_at = ?,
                 completed_at = ?,
                 updated_at = ?
             WHERE run_id = ? AND revision = ? AND execution_generation = ?",
        )
        .bind(cmd.target_state.as_str())
        .bind(next_revision.as_i64())
        .bind(next_generation.as_i64())
        .bind(actual_harness)
        .bind(actual_model)
        .bind(checked_i64(next_budget.remaining_time_ms())?)
        .bind(checked_i64(next_budget.remaining_tokens())?)
        .bind(i64::from(next_budget.remaining_tool_calls()))
        .bind(i64::from(next_budget.remaining_handoffs()))
        .bind(checked_i64(next_elapsed_ms)?)
        .bind(checked_i64(next_tokens_used)?)
        .bind(i64::from(next_tool_calls_used))
        .bind(i64::from(next_uncertain))
        .bind(next_outcome.map(CompletionOutcome::as_str))
        .bind(context_receipt_json)
        .bind(contribution_id)
        .bind(failure_code)
        .bind(failure_detail)
        .bind(started_at.as_deref())
        .bind(completed_at.as_deref())
        .bind(&cmd.occurred_at)
        .bind(current.run_id.as_str())
        .bind(current.revision.as_i64())
        .bind(current.execution_generation.as_i64())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(BotRunStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                detail: "bot run changed concurrently inside transaction".to_owned(),
            });
        }

        if cmd.target_state.is_terminal() {
            sqlx::query("DELETE FROM bot_run_leases WHERE run_id = ?")
                .bind(current.run_id.as_str())
                .execute(&mut *tx)
                .await?;
        }

        let run = load_run_by_id_tx(&mut tx, &cmd.run_id).await?;
        let (event_id, room_sequence) = append_bot_run_status_event_tx(
            &mut tx,
            &run,
            cmd.cause_kind,
            cmd.actor_principal_id.as_ref(),
            &cmd.occurred_at,
        )
        .await?;

        let audit_principal = cmd
            .actor_principal_id
            .as_ref()
            .unwrap_or(&run.initiating_principal_id);
        let action_kind = if cmd.target_state == BotRunState::Cancelled {
            "run_cancelled"
        } else {
            "run_transitioned"
        };
        let outcome_code = format!("run_{}", cmd.target_state.as_str());
        insert_runtime_audit_record_tx(
            &mut tx,
            Some(&run.room_id),
            audit_principal,
            None,
            Some(&run.bot_id),
            Some(run.bot_version),
            Some(&run.run_id),
            Some(run.execution_generation),
            action_kind,
            "allow",
            run.policy_revision.as_i64(),
            &outcome_code,
            &format!(
                "BotRun transitioned from {} to {}.",
                current.status, cmd.target_state
            ),
            &cmd.occurred_at,
            run.revision.get(),
        )
        .await?;

        tx.commit().await?;
        Ok(BotRunTransitionReceipt {
            run,
            event_id,
            room_sequence,
        })
    }

    /// Atomically consumes turn budget on an active run, rejecting stale
    /// execution generations and budget exhaustion.
    pub async fn consume_budget(
        &self,
        cmd: ConsumeRunBudgetCommand,
    ) -> Result<BotRunTransitionReceipt, BotRunStoreError> {
        if let Err(err) = validate_utc_timestamp(&cmd.occurred_at, "occurred_at") {
            return Err(BotRunStoreError::Validation(vec![err]));
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current = load_run_by_id_tx(&mut tx, &cmd.run_id).await?;

        if cmd.expected_generation != current.execution_generation {
            return Err(BotRunStoreError::Conflict {
                code: RuntimeConflictCode::StaleExecutionGeneration,
                detail: format!(
                    "budget update rejected for stale generation {}; current is {}",
                    cmd.expected_generation, current.execution_generation
                ),
            });
        }
        if let Some(expected_rev) = cmd.expected_revision {
            if expected_rev != current.revision {
                return Err(BotRunStoreError::Conflict {
                    code: RuntimeConflictCode::StaleRevision,
                    detail: format!(
                        "stale run revision: expected {}, actual {}",
                        expected_rev, current.revision
                    ),
                });
            }
        }
        if current.status.is_terminal() {
            return Err(BotRunStoreError::Domain(BotRunError::RunNotActive {
                state: current.status,
            }));
        }

        let next_budget = current
            .budget
            .to_turn_budget()?
            .consume(cmd.usage)
            .map_err(|error| BotRunStoreError::Conflict {
                code: RuntimeConflictCode::BudgetExceeded,
                detail: error.to_string(),
            })?;
        let next_elapsed_ms = current
            .budget
            .elapsed_ms
            .checked_add(cmd.usage.elapsed_ms)
            .ok_or(BotRunStoreError::CorruptData("elapsed_ms overflow"))?;
        let next_tokens_used = current
            .budget
            .tokens_used
            .checked_add(cmd.usage.tokens_used)
            .ok_or(BotRunStoreError::CorruptData("tokens_used overflow"))?;
        let next_tool_calls_used = current
            .budget
            .tool_calls_used
            .checked_add(cmd.usage.tool_calls_used)
            .ok_or(BotRunStoreError::CorruptData("tool_calls_used overflow"))?;
        let next_revision = current
            .revision
            .checked_next()
            .map_err(|_| BotRunStoreError::CorruptData("bot run revision overflow"))?;

        let updated = sqlx::query(
            "UPDATE bot_runs
             SET remaining_time_ms = ?,
                 remaining_tokens = ?,
                 remaining_tool_calls = ?,
                 elapsed_ms = ?,
                 tokens_used = ?,
                 tool_calls_used = ?,
                 revision = ?,
                 updated_at = ?
             WHERE run_id = ? AND revision = ? AND execution_generation = ?",
        )
        .bind(checked_i64(next_budget.remaining_time_ms())?)
        .bind(checked_i64(next_budget.remaining_tokens())?)
        .bind(i64::from(next_budget.remaining_tool_calls()))
        .bind(checked_i64(next_elapsed_ms)?)
        .bind(checked_i64(next_tokens_used)?)
        .bind(i64::from(next_tool_calls_used))
        .bind(next_revision.as_i64())
        .bind(&cmd.occurred_at)
        .bind(current.run_id.as_str())
        .bind(current.revision.as_i64())
        .bind(current.execution_generation.as_i64())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(BotRunStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                detail: "bot run changed concurrently during budget update".to_owned(),
            });
        }

        let run = load_run_by_id_tx(&mut tx, &cmd.run_id).await?;
        let (event_id, room_sequence) = append_bot_run_status_event_tx(
            &mut tx,
            &run,
            EventCauseKind::System,
            cmd.actor_principal_id.as_ref(),
            &cmd.occurred_at,
        )
        .await?;
        tx.commit().await?;
        Ok(BotRunTransitionReceipt {
            run,
            event_id,
            room_sequence,
        })
    }

    /// Commits a worker's final fenced output only if the run is `Running` and
    /// `output_generation` matches the current `execution_generation`.
    pub async fn record_fenced_output(
        &self,
        cmd: RecordFencedOutputCommand,
    ) -> Result<BotRunTransitionReceipt, BotRunStoreError> {
        // Pre-validate output state semantics via transition_run (`Running` -> `Completed`).
        // Notice: transition_run checks `expected_generation` FIRST, so late
        // outputs from cancelled/timed_out/interrupted/taken-over generations
        // always fail with `StaleExecutionGeneration`.
        self.transition_run(TransitionBotRunCommand {
            run_id: cmd.run_id,
            target_state: BotRunState::Completed,
            expected_generation: cmd.output_generation,
            expected_revision: None,
            lease_owner: cmd.lease_owner,
            budget_usage: cmd.budget_usage,
            actual_harness_id: cmd.actual_harness_id,
            actual_model_id: cmd.actual_model_id,
            context_receipt_json: cmd.context_receipt_json,
            contribution_id: cmd.contribution_id,
            completion_outcome: Some(cmd.completion_outcome),
            failure_code: None,
            failure_detail: None,
            has_uncertain_external_effect: None,
            actor_principal_id: cmd.actor_principal_id,
            cause_kind: EventCauseKind::Mutation,
            occurred_at: cmd.occurred_at,
        })
        .await
    }

    /// Atomically cancels every active run, pending/unconsumed approval, and
    /// active tool call within `scope` while leaving unrelated branches, bots
    /// and turns untouched.
    pub async fn cancel_scope(
        &self,
        cmd: CancelScopeCommand,
    ) -> Result<CancelRunsReceipt, BotRunStoreError> {
        let mut errors = Vec::new();
        if let Err(err) = validate_utc_timestamp(&cmd.occurred_at, "occurred_at") {
            errors.push(err);
        }
        let failure_code = cmd
            .failure_code
            .unwrap_or_else(|| "cancelled_by_scope".to_owned());
        if !is_valid_dotted_code(&failure_code) {
            errors.push(RuntimeValidationError::new(
                "failure_code",
                "invalid_code",
                "failure_code must match ^[a-z][a-z0-9_.]*$",
            ));
        }
        if let Some(detail) = cmd.failure_detail.as_deref() {
            if detail.chars().count() > MAX_FAILURE_DETAIL_CHARS {
                errors.push(RuntimeValidationError::new(
                    "failure_detail",
                    "too_long",
                    "failure_detail must be at most 240 characters",
                ));
            }
        }
        if !errors.is_empty() {
            return Err(BotRunStoreError::Validation(errors));
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let scoped_runs = load_runs_for_scope_tx(&mut tx, &cmd.scope).await?;

        let mut cancelled_runs = Vec::new();
        let mut cancelled_tool_call_ids = Vec::new();
        let mut cancelled_approval_ids = Vec::new();
        let mut already_terminal_run_ids = Vec::new();

        for run in scoped_runs {
            // 1. Propagate cancellation to pending/approved unconsumed approvals
            //    (including any residual approvals on already-terminal runs).
            let approvals_cancelled = cancel_run_approvals_tx(
                &mut tx,
                &run.room_id,
                &run.run_id,
                cmd.actor_principal_id.as_ref(),
                &cmd.occurred_at,
            )
            .await?;
            cancelled_approval_ids.extend(approvals_cancelled);

            // 2. Propagate cancellation to active tool calls (including any
            //    residual active calls on already-terminal runs).
            let tool_calls_cancelled = cancel_run_tool_calls_tx(
                &mut tx,
                &run.room_id,
                &run.run_id,
                cmd.actor_principal_id.as_ref(),
                "Tool call cancelled by scoped run cancellation.",
                &cmd.occurred_at,
            )
            .await?;
            cancelled_tool_call_ids.extend(tool_calls_cancelled);

            if run.status.is_terminal() {
                already_terminal_run_ids.push(run.run_id);
                continue;
            }

            // 3. Advance execution_generation + revision and mark run cancelled.
            let next_generation = run
                .execution_generation
                .checked_next()
                .map_err(|_| BotRunStoreError::Domain(BotRunError::GenerationOverflow))?;
            let next_revision = run
                .revision
                .checked_next()
                .map_err(|_| BotRunStoreError::CorruptData("bot run revision overflow"))?;

            let updated = sqlx::query(
                "UPDATE bot_runs
                 SET status = 'cancelled',
                     revision = ?,
                     execution_generation = ?,
                     completion_outcome = 'cancelled',
                     failure_code = ?,
                     failure_detail = ?,
                     completed_at = ?,
                     updated_at = ?
                 WHERE run_id = ? AND revision = ? AND execution_generation = ?",
            )
            .bind(next_revision.as_i64())
            .bind(next_generation.as_i64())
            .bind(&failure_code)
            .bind(cmd.failure_detail.as_deref())
            .bind(&cmd.occurred_at)
            .bind(&cmd.occurred_at)
            .bind(run.run_id.as_str())
            .bind(run.revision.as_i64())
            .bind(run.execution_generation.as_i64())
            .execute(&mut *tx)
            .await?;
            if updated.rows_affected() != 1 {
                return Err(BotRunStoreError::Conflict {
                    code: RuntimeConflictCode::StaleRevision,
                    detail: "bot run changed concurrently during scoped cancellation".to_owned(),
                });
            }

            sqlx::query("DELETE FROM bot_run_leases WHERE run_id = ?")
                .bind(run.run_id.as_str())
                .execute(&mut *tx)
                .await?;

            let updated_run = load_run_by_id_tx(&mut tx, &run.run_id).await?;
            let (event_id, room_sequence) = append_bot_run_status_event_tx(
                &mut tx,
                &updated_run,
                EventCauseKind::Mutation,
                cmd.actor_principal_id.as_ref(),
                &cmd.occurred_at,
            )
            .await?;

            let audit_principal = cmd
                .actor_principal_id
                .as_ref()
                .unwrap_or(&updated_run.initiating_principal_id);
            insert_runtime_audit_record_tx(
                &mut tx,
                Some(&updated_run.room_id),
                audit_principal,
                None,
                Some(&updated_run.bot_id),
                Some(updated_run.bot_version),
                Some(&updated_run.run_id),
                Some(updated_run.execution_generation),
                "run_cancelled",
                "allow",
                updated_run.policy_revision.as_i64(),
                &failure_code,
                cmd.failure_detail
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or("BotRun cancelled within selected scope."),
                &cmd.occurred_at,
                updated_run.revision.get(),
            )
            .await?;

            cancelled_runs.push(BotRunTransitionReceipt {
                run: updated_run,
                event_id,
                room_sequence,
            });
        }

        tx.commit().await?;
        Ok(CancelRunsReceipt {
            cancelled_runs,
            cancelled_tool_call_ids,
            cancelled_approval_ids,
            already_terminal_run_ids,
        })
    }

    /// Reads one `BotRun` by identifier (read-only).
    pub async fn get_run(&self, run_id: &BotRunId) -> Result<BotRunRecord, BotRunStoreError> {
        let mut conn = self.pool.acquire().await?;
        load_run_by_id_tx(&mut conn, run_id).await
    }

    /// Lists runs in a room, optionally filtered by lifecycle status (read-only).
    pub async fn list_room_runs(
        &self,
        room_id: &RoomId,
        status_filter: Option<BotRunState>,
    ) -> Result<Vec<BotRunRecord>, BotRunStoreError> {
        let rows: Vec<BotRunRow> = match status_filter {
            Some(status) => {
                let sql = format!(
                    "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
                     WHERE room_id = ? AND status = ?
                     ORDER BY created_at ASC, run_id ASC"
                );
                sqlx::query_as(&sql)
                    .bind(room_id.as_str())
                    .bind(status.as_str())
                    .fetch_all(&self.pool)
                    .await?
            }
            None => {
                let sql = format!(
                    "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
                     WHERE room_id = ?
                     ORDER BY created_at ASC, run_id ASC"
                );
                sqlx::query_as(&sql)
                    .bind(room_id.as_str())
                    .fetch_all(&self.pool)
                    .await?
            }
        };
        rows.into_iter().map(decode_bot_run_row).collect()
    }

    /// Lists all runs belonging to a parent turn (read-only).
    pub async fn list_turn_runs(
        &self,
        turn_id: &TurnId,
    ) -> Result<Vec<BotRunRecord>, BotRunStoreError> {
        let sql = format!(
            "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
             WHERE turn_id = ?
             ORDER BY created_at ASC, run_id ASC"
        );
        let rows: Vec<BotRunRow> = sqlx::query_as(&sql)
            .bind(turn_id.as_str())
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(decode_bot_run_row).collect()
    }

    /// Lists all runs in one execution branch rooted at `root_run_id` (read-only).
    pub async fn list_branch_runs(
        &self,
        root_run_id: &BotRunId,
    ) -> Result<Vec<BotRunRecord>, BotRunStoreError> {
        let sql = format!(
            "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
             WHERE root_run_id = ?
             ORDER BY created_at ASC, run_id ASC"
        );
        let rows: Vec<BotRunRow> = sqlx::query_as(&sql)
            .bind(root_run_id.as_str())
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(decode_bot_run_row).collect()
    }

    /// Lists all historical and active runs for a bot (read-only; preserves
    /// historical receipts even after a bot is disabled).
    pub async fn list_bot_runs(
        &self,
        bot_id: &BotId,
    ) -> Result<Vec<BotRunRecord>, BotRunStoreError> {
        let sql = format!(
            "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
             WHERE bot_id = ?
             ORDER BY created_at ASC, run_id ASC"
        );
        let rows: Vec<BotRunRow> = sqlx::query_as(&sql)
            .bind(bot_id.as_str())
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(decode_bot_run_row).collect()
    }
}

struct ActiveBotDispatch {
    bot_principal_id: PrincipalId,
    bot_version: BotVersion,
    default_harness_id: HarnessId,
    default_model_id: String,
    processing_policy: ProcessingPolicyRecord,
}

fn validate_destination_against_policy(
    destination: &ProcessingDestinationRecord,
    policy: &ProcessingPolicyRecord,
) -> Result<(), BotRunStoreError> {
    match destination.kind {
        ProcessingDestinationKind::Local => {
            let endpoint = destination.endpoint_id.as_deref().unwrap_or_default();
            if !policy
                .allowed_local_endpoints
                .iter()
                .any(|allowed| allowed == endpoint)
            {
                return Err(BotRunStoreError::Forbidden(format!(
                    "local endpoint {endpoint} is not permitted by the bot's processing policy"
                )));
            }
            Ok(())
        }
        ProcessingDestinationKind::External => {
            let dest_id = destination.destination_id.as_deref().unwrap_or_default();
            if !policy
                .selected_external_destinations
                .iter()
                .any(|allowed| allowed == dest_id)
            {
                return Err(BotRunStoreError::Forbidden(format!(
                    "external destination {dest_id} is not explicitly selected in the bot's processing policy"
                )));
            }
            Ok(())
        }
        ProcessingDestinationKind::PaidApi => Err(BotRunStoreError::Forbidden(
            "paid API processing destinations are disabled in v1".to_owned(),
        )),
    }
}

async fn load_active_bot_dispatch_tx(
    conn: &mut SqliteConnection,
    bot_id: &BotId,
    requested_version: Option<BotVersion>,
) -> Result<ActiveBotDispatch, BotRunStoreError> {
    let row: Option<(String, String, i64)> =
        sqlx::query_as("SELECT principal_id, status, current_version FROM bots WHERE bot_id = ?")
            .bind(bot_id.as_str())
            .fetch_optional(&mut *conn)
            .await?;
    let Some((raw_principal_id, raw_status, current_version)) = row else {
        return Err(BotRunStoreError::NotFound(format!(
            "bot {} not found",
            bot_id
        )));
    };
    let status = BotLifecycleStatus::parse(&raw_status)
        .ok_or(BotRunStoreError::CorruptData("invalid stored bot status"))?;
    if status == BotLifecycleStatus::Disabled {
        return Err(BotRunStoreError::Conflict {
            code: RuntimeConflictCode::BotDisabled,
            detail: format!(
                "bot {} is disabled and cannot be dispatched for new runs",
                bot_id
            ),
        });
    }
    let current_version = u32::try_from(current_version)
        .ok()
        .and_then(|value| BotVersion::new(value).ok())
        .ok_or(BotRunStoreError::CorruptData(
            "invalid stored bot current_version",
        ))?;
    let target_version = requested_version.unwrap_or(current_version);
    let version_row: Option<(String, String, String)> = sqlx::query_as(
        "SELECT harness_id, model_id, processing_policy_json FROM bot_versions WHERE bot_id = ? AND version = ?",
    )
    .bind(bot_id.as_str())
    .bind(i64::from(target_version.get()))
    .fetch_optional(&mut *conn)
    .await?;
    let Some((raw_harness, default_model_id, processing_policy_json)) = version_row else {
        return Err(BotRunStoreError::NotFound(format!(
            "bot {} version {} not found",
            bot_id, target_version
        )));
    };
    let bot_principal_id = PrincipalId::parse(raw_principal_id)
        .map_err(|_| BotRunStoreError::CorruptData("invalid bot principal_id"))?;
    let default_harness_id = HarnessId::parse(raw_harness)
        .map_err(|_| BotRunStoreError::CorruptData("invalid bot harness_id"))?;
    let processing_policy: ProcessingPolicyRecord =
        serde_json::from_str(&processing_policy_json)
            .map_err(|_| BotRunStoreError::CorruptData("invalid bot processing_policy_json"))?;
    Ok(ActiveBotDispatch {
        bot_principal_id,
        bot_version: target_version,
        default_harness_id,
        default_model_id,
        processing_policy,
    })
}

fn validate_dispatch_common_fields(
    destination: &ProcessingDestinationRecord,
    selected_harness_id: Option<&HarnessId>,
    selected_model_id: Option<&str>,
    occurred_at: &str,
    errors: &mut Vec<RuntimeValidationError>,
) {
    if let Err(err) = validate_utc_timestamp(occurred_at, "occurred_at") {
        errors.push(err);
    }
    if let Err(err) = destination.to_domain() {
        errors.push(err);
    } else if destination.kind == ProcessingDestinationKind::PaidApi {
        errors.push(RuntimeValidationError::new(
            "destination",
            "paid_api_disabled_in_v1",
            "paid API processing destinations are disabled in v1",
        ));
    }
    if let Some(model_id) = selected_model_id {
        if model_id.trim().is_empty() || model_id.chars().count() > MAX_MODEL_ID_CHARS {
            errors.push(RuntimeValidationError::new(
                "selected_model_id",
                "invalid_length",
                "selected_model_id must be 1..=128 non-blank characters",
            ));
        }
    }
    if let Some(harness) = selected_harness_id {
        if !is_valid_runtime_slug(harness.as_str()) {
            errors.push(RuntimeValidationError::new(
                "selected_harness_id",
                "invalid_identifier",
                "selected_harness_id must be a lowercase runtime slug",
            ));
        }
    }
}

fn validate_transition_fields_for_target(
    target_state: BotRunState,
    completion_outcome: Option<CompletionOutcome>,
    contribution_id: Option<&ResourceId>,
    failure_code: Option<&str>,
    failure_detail: Option<&str>,
    has_uncertain_external_effect: Option<bool>,
    errors: &mut Vec<RuntimeValidationError>,
) {
    match target_state {
        BotRunState::Queued | BotRunState::Running | BotRunState::AwaitingApproval => {
            if completion_outcome.is_some() {
                errors.push(RuntimeValidationError::new(
                    "completion_outcome",
                    "incompatible_with_state",
                    "non-terminal transitions must not set completion_outcome",
                ));
            }
            if contribution_id.is_some() {
                errors.push(RuntimeValidationError::new(
                    "contribution_id",
                    "incompatible_with_state",
                    "non-terminal transitions must not set contribution_id",
                ));
            }
            if failure_code.is_some() {
                errors.push(RuntimeValidationError::new(
                    "failure_code",
                    "incompatible_with_state",
                    "non-terminal transitions must not set failure_code",
                ));
            }
            if failure_detail.is_some() {
                errors.push(RuntimeValidationError::new(
                    "failure_detail",
                    "incompatible_with_state",
                    "non-terminal transitions must not set failure_detail",
                ));
            }
        }
        BotRunState::Completed => {
            if let Some(outcome) = completion_outcome {
                if !matches!(
                    outcome,
                    CompletionOutcome::Complete | CompletionOutcome::Partial
                ) {
                    errors.push(RuntimeValidationError::new(
                        "completion_outcome",
                        "incompatible_with_state",
                        "completed transitions only allow complete or partial outcomes",
                    ));
                }
            }
            if failure_code.is_some() {
                errors.push(RuntimeValidationError::new(
                    "failure_code",
                    "incompatible_with_state",
                    "completed transitions must not set failure_code",
                ));
            }
            if failure_detail.is_some() {
                errors.push(RuntimeValidationError::new(
                    "failure_detail",
                    "incompatible_with_state",
                    "completed transitions must not set failure_detail",
                ));
            }
        }
        BotRunState::Failed => {
            if let Some(outcome) = completion_outcome {
                if !matches!(
                    outcome,
                    CompletionOutcome::FailedMissingEvidence
                        | CompletionOutcome::FailedMissingSynthesis
                        | CompletionOutcome::FailedProvider
                        | CompletionOutcome::FailedAuthorization
                        | CompletionOutcome::FailedInvalidOutput
                        | CompletionOutcome::FailedUnavailableSelection
                ) {
                    errors.push(RuntimeValidationError::new(
                        "completion_outcome",
                        "incompatible_with_state",
                        "failed transitions only allow failed_* completion outcomes",
                    ));
                }
            }
            if contribution_id.is_some() {
                errors.push(RuntimeValidationError::new(
                    "contribution_id",
                    "incompatible_with_state",
                    "failed transitions must not set contribution_id",
                ));
            }
        }
        BotRunState::Cancelled => {
            if let Some(outcome) = completion_outcome {
                if outcome != CompletionOutcome::Cancelled {
                    errors.push(RuntimeValidationError::new(
                        "completion_outcome",
                        "incompatible_with_state",
                        "cancelled transitions only allow the cancelled completion outcome",
                    ));
                }
            }
            if contribution_id.is_some() {
                errors.push(RuntimeValidationError::new(
                    "contribution_id",
                    "incompatible_with_state",
                    "cancelled transitions must not set contribution_id",
                ));
            }
        }
        BotRunState::TimedOut => {
            if let Some(outcome) = completion_outcome {
                if outcome != CompletionOutcome::TimedOut {
                    errors.push(RuntimeValidationError::new(
                        "completion_outcome",
                        "incompatible_with_state",
                        "timed_out transitions only allow the timed_out completion outcome",
                    ));
                }
            }
            if contribution_id.is_some() {
                errors.push(RuntimeValidationError::new(
                    "contribution_id",
                    "incompatible_with_state",
                    "timed_out transitions must not set contribution_id",
                ));
            }
        }
        BotRunState::Interrupted => {
            let explicit_uncertain = has_uncertain_external_effect.unwrap_or(true);
            if let Some(outcome) = completion_outcome {
                if outcome != CompletionOutcome::InterruptedUncertain || !explicit_uncertain {
                    errors.push(RuntimeValidationError::new(
                        "completion_outcome",
                        "incompatible_with_state",
                        "interrupted transitions only allow interrupted_uncertain when uncertain",
                    ));
                }
            }
            if contribution_id.is_some() {
                errors.push(RuntimeValidationError::new(
                    "contribution_id",
                    "incompatible_with_state",
                    "interrupted transitions must not set contribution_id",
                ));
            }
        }
    }
}

struct NewBotRunRow<'a> {
    run_id: &'a BotRunId,
    turn_id: &'a TurnId,
    room_id: &'a RoomId,
    bot_id: &'a BotId,
    bot_version: BotVersion,
    bot_principal_id: &'a PrincipalId,
    initiating_principal_id: &'a PrincipalId,
    parent_run_id: Option<&'a BotRunId>,
    root_run_id: &'a BotRunId,
    execution_mode: ExecutionMode,
    selected_harness_id: &'a HarnessId,
    selected_model_id: &'a str,
    destination_kind: ProcessingDestinationKind,
    destination_json: &'a str,
    policy_revision: Revision,
    budget: TurnBudget,
    occurred_at: &'a str,
}

async fn insert_queued_bot_run_tx(
    conn: &mut SqliteConnection,
    row: NewBotRunRow<'_>,
) -> Result<(), BotRunStoreError> {
    sqlx::query(
        "INSERT INTO bot_runs (
            run_id, turn_id, room_id, bot_id, bot_version,
            bot_principal_id, initiating_principal_id, parent_run_id, root_run_id,
            status, revision, execution_generation, execution_mode,
            selected_harness_id, actual_harness_id, selected_model_id, actual_model_id,
            destination_kind, destination_json, policy_revision,
            remaining_time_ms, remaining_tokens, remaining_tool_calls, remaining_handoffs,
            elapsed_ms, tokens_used, tool_calls_used,
            has_uncertain_external_effect, completion_outcome,
            context_receipt_json, contribution_id, failure_code, failure_detail,
            started_at, completed_at, created_at, updated_at
         ) VALUES (
            ?, ?, ?, ?, ?,
            ?, ?, ?, ?,
            'queued', 1, 1, ?,
            ?, NULL, ?, NULL,
            ?, ?, ?,
            ?, ?, ?, ?,
            0, 0, 0,
            0, NULL,
            NULL, NULL, NULL, NULL,
            NULL, NULL, ?, ?
         )",
    )
    .bind(row.run_id.as_str())
    .bind(row.turn_id.as_str())
    .bind(row.room_id.as_str())
    .bind(row.bot_id.as_str())
    .bind(i64::from(row.bot_version.get()))
    .bind(row.bot_principal_id.as_str())
    .bind(row.initiating_principal_id.as_str())
    .bind(row.parent_run_id.map(BotRunId::as_str))
    .bind(row.root_run_id.as_str())
    .bind(row.execution_mode.as_str())
    .bind(row.selected_harness_id.as_str())
    .bind(row.selected_model_id)
    .bind(row.destination_kind.as_str())
    .bind(row.destination_json)
    .bind(row.policy_revision.as_i64())
    .bind(checked_i64(row.budget.remaining_time_ms())?)
    .bind(checked_i64(row.budget.remaining_tokens())?)
    .bind(i64::from(row.budget.remaining_tool_calls()))
    .bind(i64::from(row.budget.remaining_handoffs()))
    .bind(row.occurred_at)
    .bind(row.occurred_at)
    .execute(conn)
    .await?;
    Ok(())
}

async fn verify_bot_room_grant_revision_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_id: &BotId,
    expected_policy_revision: Revision,
) -> Result<Option<crate::runtime_bots::StoredBotRoomGrant>, BotRunStoreError> {
    let grant = load_room_grant_tx(conn, room_id, bot_id)
        .await
        .map_err(|err| match err {
            crate::runtime_bots::RuntimeBotStoreError::Storage(sql_err) => {
                BotRunStoreError::Storage(sql_err)
            }
            crate::runtime_bots::RuntimeBotStoreError::CorruptData(msg) => {
                BotRunStoreError::CorruptData(msg)
            }
            other => BotRunStoreError::Forbidden(other.to_string()),
        })?;
    if let Some(grant_ref) = grant.as_ref() {
        let active_rev = Revision::new(grant_ref.policy_revision)
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored room grant revision"))?;
        if expected_policy_revision != active_rev {
            return Err(BotRunStoreError::Conflict {
                code: RuntimeConflictCode::StalePolicyRevision,
                detail: format!(
                    "dispatch policy_revision {} does not match active room grant policy_revision {} for bot {}",
                    expected_policy_revision, active_rev, bot_id
                ),
            });
        }
    }
    Ok(grant)
}

async fn enforce_room_dispatch_policy_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_id: &BotId,
    declared_policy: &ProcessingPolicyRecord,
    destination: &ProcessingDestinationRecord,
    policy_revision: Revision,
) -> Result<(), BotRunStoreError> {
    let grant = verify_bot_room_grant_revision_tx(conn, room_id, bot_id, policy_revision).await?;
    let effective_policy = effective_processing_policy_for_room(declared_policy, grant.as_ref());
    validate_destination_against_policy(destination, &effective_policy)
}

async fn ensure_room_member_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    principal_id: &PrincipalId,
) -> Result<(), BotRunStoreError> {
    let is_member: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM room_members WHERE room_id = ? AND principal_id = ?)",
    )
    .bind(room_id.as_str())
    .bind(principal_id.as_str())
    .fetch_one(conn)
    .await?;
    if is_member {
        Ok(())
    } else {
        Err(BotRunStoreError::Forbidden(format!(
            "principal {} is not a member of room {}",
            principal_id, room_id
        )))
    }
}

async fn ensure_room_exists_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<(), BotRunStoreError> {
    if room_exists_tx(conn, room_id).await? {
        Ok(())
    } else {
        Err(BotRunStoreError::NotFound(format!(
            "room {} not found",
            room_id
        )))
    }
}

async fn ensure_human_principal_tx(
    conn: &mut SqliteConnection,
    principal_id: &PrincipalId,
    field: &'static str,
) -> Result<(), BotRunStoreError> {
    match principal_kind_tx(conn, principal_id).await?.as_deref() {
        Some("human") => Ok(()),
        Some("bot") => Err(BotRunStoreError::Forbidden(format!(
            "{field} must be a human principal, not a bot"
        ))),
        Some(_) => Err(BotRunStoreError::CorruptData("unknown principal kind")),
        None => Err(BotRunStoreError::NotFound(format!(
            "principal {} not found",
            principal_id
        ))),
    }
}

async fn load_runs_for_scope_tx(
    conn: &mut SqliteConnection,
    scope: &CancellationScope,
) -> Result<Vec<BotRunRecord>, BotRunStoreError> {
    let rows: Vec<BotRunRow> = match scope {
        CancellationScope::Run(run_id) => {
            let sql = format!(
                "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
                 WHERE run_id = ?
                 ORDER BY created_at ASC, run_id ASC"
            );
            sqlx::query_as(&sql)
                .bind(run_id.as_str())
                .fetch_all(conn)
                .await?
        }
        CancellationScope::Branch { root_run_id } => {
            let sql = format!(
                "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
                 WHERE root_run_id = ?
                 ORDER BY created_at ASC, run_id ASC"
            );
            sqlx::query_as(&sql)
                .bind(root_run_id.as_str())
                .fetch_all(conn)
                .await?
        }
        CancellationScope::Bot { room_id, bot_id } => {
            let sql = format!(
                "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
                 WHERE room_id = ? AND bot_id = ?
                 ORDER BY created_at ASC, run_id ASC"
            );
            sqlx::query_as(&sql)
                .bind(room_id.as_str())
                .bind(bot_id.as_str())
                .fetch_all(conn)
                .await?
        }
        CancellationScope::Turn(turn_id) => {
            let sql = format!(
                "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
                 WHERE turn_id = ?
                 ORDER BY created_at ASC, run_id ASC"
            );
            sqlx::query_as(&sql)
                .bind(turn_id.as_str())
                .fetch_all(conn)
                .await?
        }
    };
    rows.into_iter().map(decode_bot_run_row).collect()
}

pub(crate) async fn load_run_by_id_tx(
    conn: &mut SqliteConnection,
    run_id: &BotRunId,
) -> Result<BotRunRecord, BotRunStoreError> {
    let sql = format!("SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs WHERE run_id = ?");
    let row: Option<BotRunRow> = sqlx::query_as(&sql)
        .bind(run_id.as_str())
        .fetch_optional(conn)
        .await?;
    let Some(row) = row else {
        return Err(BotRunStoreError::NotFound(format!(
            "bot run {} not found",
            run_id
        )));
    };
    decode_bot_run_row(row)
}

async fn load_lease_tx(
    conn: &mut SqliteConnection,
    run_id: &BotRunId,
) -> Result<Option<BotRunLeaseRecord>, BotRunStoreError> {
    let row: Option<(String, String, String, i64, String, String, String)> = sqlx::query_as(
        "SELECT run_id, room_id, lease_owner, execution_generation,
                acquired_at, heartbeat_at, expires_at
         FROM bot_run_leases
         WHERE run_id = ?",
    )
    .bind(run_id.as_str())
    .fetch_optional(conn)
    .await?;
    let Some((
        raw_run_id,
        raw_room_id,
        lease_owner,
        execution_generation,
        acquired_at,
        heartbeat_at,
        expires_at,
    )) = row
    else {
        return Ok(None);
    };
    Ok(Some(BotRunLeaseRecord {
        run_id: BotRunId::parse(raw_run_id)
            .map_err(|_| BotRunStoreError::CorruptData("invalid lease run_id"))?,
        room_id: RoomId::parse(raw_room_id)
            .map_err(|_| BotRunStoreError::CorruptData("invalid lease room_id"))?,
        lease_owner,
        execution_generation: ExecutionGeneration::from_i64(execution_generation)
            .map_err(|_| BotRunStoreError::CorruptData("invalid lease execution_generation"))?,
        acquired_at,
        heartbeat_at,
        expires_at,
    }))
}

#[derive(sqlx::FromRow)]
pub(crate) struct BotRunRow {
    run_id: String,
    turn_id: String,
    room_id: String,
    bot_id: String,
    bot_version: i64,
    bot_principal_id: String,
    initiating_principal_id: String,
    parent_run_id: Option<String>,
    root_run_id: String,
    status: String,
    revision: i64,
    execution_generation: i64,
    execution_mode: String,
    selected_harness_id: String,
    actual_harness_id: Option<String>,
    selected_model_id: String,
    actual_model_id: Option<String>,
    destination_kind: String,
    destination_json: String,
    policy_revision: i64,
    remaining_time_ms: i64,
    remaining_tokens: i64,
    remaining_tool_calls: i64,
    remaining_handoffs: i64,
    elapsed_ms: i64,
    tokens_used: i64,
    tool_calls_used: i64,
    has_uncertain_external_effect: i64,
    completion_outcome: Option<String>,
    context_receipt_json: Option<String>,
    contribution_id: Option<String>,
    failure_code: Option<String>,
    failure_detail: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
    created_at: String,
    updated_at: String,
}

pub(crate) fn decode_bot_run_row(row: BotRunRow) -> Result<BotRunRecord, BotRunStoreError> {
    let BotRunRow {
        run_id,
        turn_id,
        room_id,
        bot_id,
        bot_version,
        bot_principal_id,
        initiating_principal_id,
        parent_run_id,
        root_run_id,
        status,
        revision,
        execution_generation,
        execution_mode,
        selected_harness_id,
        actual_harness_id,
        selected_model_id,
        actual_model_id,
        destination_kind,
        destination_json,
        policy_revision,
        remaining_time_ms,
        remaining_tokens,
        remaining_tool_calls,
        remaining_handoffs,
        elapsed_ms,
        tokens_used,
        tool_calls_used,
        has_uncertain_external_effect,
        completion_outcome,
        context_receipt_json,
        contribution_id,
        failure_code,
        failure_detail,
        started_at,
        completed_at,
        created_at,
        updated_at,
    } = row;

    let parsed_destination: ProcessingDestinationRecord =
        serde_json::from_str(&destination_json)
            .map_err(|_| BotRunStoreError::CorruptData("invalid destination_json"))?;
    let expected_kind = ProcessingDestinationKind::parse(&destination_kind)
        .ok_or(BotRunStoreError::CorruptData("invalid destination_kind"))?;
    if parsed_destination.kind != expected_kind {
        return Err(BotRunStoreError::CorruptData(
            "destination_kind mismatches destination_json.kind",
        ));
    }

    Ok(BotRunRecord {
        run_id: BotRunId::parse(run_id)
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored run_id"))?,
        turn_id: TurnId::parse(turn_id)
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored turn_id"))?,
        room_id: RoomId::parse(room_id)
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored room_id"))?,
        bot_id: BotId::parse(bot_id)
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored bot_id"))?,
        bot_version: u32::try_from(bot_version)
            .ok()
            .and_then(|value| BotVersion::new(value).ok())
            .ok_or(BotRunStoreError::CorruptData("invalid stored bot_version"))?,
        bot_principal_id: PrincipalId::parse(bot_principal_id)
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored bot_principal_id"))?,
        initiating_principal_id: PrincipalId::parse(initiating_principal_id)
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored initiating_principal_id"))?,
        parent_run_id: parent_run_id
            .map(BotRunId::parse)
            .transpose()
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored parent_run_id"))?,
        root_run_id: BotRunId::parse(root_run_id)
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored root_run_id"))?,
        status: parse_bot_run_state(&status).ok_or(BotRunStoreError::CorruptData(
            "invalid stored bot_run status",
        ))?,
        revision: Revision::from_i64(revision)
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored bot_run revision"))?,
        execution_generation: ExecutionGeneration::from_i64(execution_generation)
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored execution_generation"))?,
        execution_mode: ExecutionMode::parse(&execution_mode).ok_or(
            BotRunStoreError::CorruptData("invalid stored execution_mode"),
        )?,
        selected_harness_id: HarnessId::parse(selected_harness_id)
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored selected_harness_id"))?,
        actual_harness_id: actual_harness_id
            .map(HarnessId::parse)
            .transpose()
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored actual_harness_id"))?,
        selected_model_id,
        actual_model_id,
        destination: parsed_destination,
        policy_revision: Revision::from_i64(policy_revision)
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored policy_revision"))?,
        budget: TurnBudgetSnapshot {
            remaining_time_ms: u64::try_from(remaining_time_ms)
                .map_err(|_| BotRunStoreError::CorruptData("negative remaining_time_ms"))?,
            remaining_tokens: u64::try_from(remaining_tokens)
                .map_err(|_| BotRunStoreError::CorruptData("negative remaining_tokens"))?,
            remaining_tool_calls: u32::try_from(remaining_tool_calls)
                .map_err(|_| BotRunStoreError::CorruptData("invalid remaining_tool_calls"))?,
            remaining_handoffs: u32::try_from(remaining_handoffs)
                .map_err(|_| BotRunStoreError::CorruptData("invalid remaining_handoffs"))?,
            elapsed_ms: u64::try_from(elapsed_ms)
                .map_err(|_| BotRunStoreError::CorruptData("negative elapsed_ms"))?,
            tokens_used: u64::try_from(tokens_used)
                .map_err(|_| BotRunStoreError::CorruptData("negative tokens_used"))?,
            tool_calls_used: u32::try_from(tool_calls_used)
                .map_err(|_| BotRunStoreError::CorruptData("invalid tool_calls_used"))?,
        },
        has_uncertain_external_effect: has_uncertain_external_effect != 0,
        completion_outcome: completion_outcome
            .as_deref()
            .map(|value| {
                CompletionOutcome::parse(value)
                    .ok_or(BotRunStoreError::CorruptData("invalid completion_outcome"))
            })
            .transpose()?,
        context_receipt_json,
        contribution_id: contribution_id
            .map(ResourceId::parse)
            .transpose()
            .map_err(|_| BotRunStoreError::CorruptData("invalid stored contribution_id"))?,
        failure_code,
        failure_detail,
        started_at,
        completed_at,
        created_at,
        updated_at,
    })
}

pub(crate) fn parse_bot_run_state(value: &str) -> Option<BotRunState> {
    match value {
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

pub(crate) async fn ensure_room_resource_row_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    resource_id: &str,
    created_at: &str,
) -> Result<(), BotRunStoreError> {
    let existing: Option<(Option<String>, Option<String>)> =
        sqlx::query_as("SELECT owner_principal_id, room_id FROM resources WHERE id = ?")
            .bind(resource_id)
            .fetch_optional(&mut *conn)
            .await?;
    match existing {
        None => {
            sqlx::query(
                "INSERT INTO resources (id, owner_principal_id, room_id, created_at)
                 VALUES (?, NULL, ?, ?)",
            )
            .bind(resource_id)
            .bind(room_id.as_str())
            .bind(created_at)
            .execute(conn)
            .await?;
            Ok(())
        }
        Some((None, Some(existing_room))) if existing_room == room_id.as_str() => Ok(()),
        Some(_) => Err(BotRunStoreError::CorruptData(
            "resource identifier already bound to a different room or owner",
        )),
    }
}

pub(crate) async fn advance_room_head_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<(i64, i64), BotRunStoreError> {
    let current: Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let (next_revision, next_seq) = match current {
        Some((rev, seq)) => (
            rev.checked_add(1)
                .ok_or(BotRunStoreError::CorruptData("room revision overflow"))?,
            seq.checked_add(1)
                .ok_or(BotRunStoreError::CorruptData("room sequence overflow"))?,
        ),
        None => (1, 1),
    };

    if current.is_some() {
        sqlx::query(
            "UPDATE room_mutation_heads SET revision = ?, last_event_sequence = ? WHERE room_id = ?",
        )
        .bind(next_revision)
        .bind(next_seq)
        .bind(room_id.as_str())
        .execute(conn)
        .await?;
    } else {
        sqlx::query(
            "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence)
             VALUES (?, ?, ?)",
        )
        .bind(room_id.as_str())
        .bind(next_revision)
        .bind(next_seq)
        .execute(conn)
        .await?;
    }
    Ok((next_revision, next_seq))
}

pub(crate) async fn append_bot_run_status_event_tx(
    conn: &mut SqliteConnection,
    run: &BotRunRecord,
    cause_kind: EventCauseKind,
    actor_principal_id: Option<&PrincipalId>,
    occurred_at: &str,
) -> Result<(EventId, i64), BotRunStoreError> {
    let payload = json!({
        "run_id": run.run_id.as_str(),
        "turn_id": run.turn_id.as_str(),
        "bot_id": run.bot_id.as_str(),
        "bot_version": run.bot_version.get(),
        "status": run.status.as_str(),
        "revision": run.revision.get(),
        "execution_generation": run.execution_generation.get(),
        "execution_mode": run.execution_mode.as_str(),
        "has_uncertain_external_effect": run.has_uncertain_external_effect,
        "contribution_id": run.contribution_id.as_ref().map(ResourceId::as_str),
        "failure_code": run.failure_code.as_deref(),
    });
    append_validated_runtime_event_tx(
        conn,
        &run.room_id,
        "botrun.status",
        run.run_id.as_str(),
        run.revision,
        cause_kind,
        actor_principal_id,
        occurred_at,
        &payload,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn append_validated_runtime_event_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    event_type: &str,
    entity_id: &str,
    entity_revision: Revision,
    cause_kind: EventCauseKind,
    actor_principal_id: Option<&PrincipalId>,
    occurred_at: &str,
    payload: &Value,
) -> Result<(EventId, i64), BotRunStoreError> {
    ensure_room_resource_row_tx(conn, room_id, entity_id, occurred_at).await?;
    let (_room_rev, seq) = advance_room_head_tx(conn, room_id).await?;
    let event_id_str = derive_runtime_event_id(room_id, seq, event_type, entity_id, occurred_at);
    let event_id = EventId::parse(event_id_str.clone())
        .map_err(|_| BotRunStoreError::CorruptData("derived runtime event_id invalid"))?;
    let payload_json = serde_json::to_string(payload)
        .map_err(|_| BotRunStoreError::CorruptData("serialize runtime event payload"))?;

    // Validate against contracts/events.yaml via tx::NewEvent before writing.
    let _validated = NewEvent::new(event_id.clone(), event_type, &payload_json, occurred_at)
        .map_err(|_| BotRunStoreError::CorruptData("runtime event failed contract validation"))?;

    sqlx::query(
        "INSERT INTO durable_events (
            event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
            cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&event_id_str)
    .bind(room_id.as_str())
    .bind(seq)
    .bind(event_type)
    .bind(entity_id)
    .bind(entity_revision.as_i64())
    .bind(cause_kind.as_str())
    .bind(actor_principal_id.map(PrincipalId::as_str))
    .bind(occurred_at)
    .bind(&payload_json)
    .execute(conn)
    .await?;

    Ok((event_id, seq))
}

type ActiveApprovalRow = (
    String,
    String,
    String,
    i64,
    i64,
    Option<String>,
    Option<String>,
);

pub(crate) async fn cancel_run_approvals_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    run_id: &BotRunId,
    actor_principal_id: Option<&PrincipalId>,
    occurred_at: &str,
) -> Result<Vec<String>, BotRunStoreError> {
    let rows: Vec<ActiveApprovalRow> = sqlx::query_as(
        "SELECT approval_id, run_id, tool_call_id, policy_revision, revision,
                authorizer_principal_id, decision
         FROM approvals
         WHERE room_id = ? AND run_id = ?
           AND status IN ('pending', 'approved')
           AND uses_consumed = 0
         ORDER BY created_at ASC, approval_id ASC",
    )
    .bind(room_id.as_str())
    .bind(run_id.as_str())
    .fetch_all(&mut *conn)
    .await?;

    let mut cancelled_ids = Vec::with_capacity(rows.len());
    for (
        approval_id,
        row_run_id,
        tool_call_id,
        policy_revision,
        revision,
        authorizer_principal_id,
        decision,
    ) in rows
    {
        let current_rev = Revision::from_i64(revision)
            .map_err(|_| BotRunStoreError::CorruptData("invalid approval revision"))?;
        let next_rev = current_rev
            .checked_next()
            .map_err(|_| BotRunStoreError::CorruptData("approval revision overflow"))?;
        let updated = sqlx::query(
            "UPDATE approvals
             SET status = 'cancelled',
                 revision = ?,
                 updated_at = ?
             WHERE approval_id = ? AND revision = ?",
        )
        .bind(next_rev.as_i64())
        .bind(occurred_at)
        .bind(&approval_id)
        .bind(current_rev.as_i64())
        .execute(&mut *conn)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(BotRunStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                detail: "approval changed concurrently during cancellation".to_owned(),
            });
        }

        let payload = json!({
            "approval_id": approval_id,
            "run_id": row_run_id,
            "tool_call_id": tool_call_id,
            "status": "cancelled",
            "revision": next_rev.get(),
            "policy_revision": u64::try_from(policy_revision)
                .map_err(|_| BotRunStoreError::CorruptData("negative approval policy_revision"))?,
            "uses_consumed": 0,
            "authorizer_principal_id": authorizer_principal_id,
            "decision": decision,
            "resolved_at": occurred_at,
        });
        append_validated_runtime_event_tx(
            conn,
            room_id,
            "approval.resolved",
            &approval_id,
            next_rev,
            EventCauseKind::System,
            actor_principal_id,
            occurred_at,
            &payload,
        )
        .await?;

        cancelled_ids.push(approval_id);
    }
    Ok(cancelled_ids)
}

#[derive(sqlx::FromRow)]
pub(crate) struct ActiveToolCallRow {
    pub(crate) room_id: String,
    pub(crate) tool_call_id: String,
    pub(crate) run_id: String,
    pub(crate) turn_id: String,
    pub(crate) bot_id: String,
    pub(crate) tool_id: String,
    pub(crate) tool_version: String,
    pub(crate) status: String,
    pub(crate) revision: i64,
    pub(crate) execution_generation: i64,
    pub(crate) execution_mode: String,
    pub(crate) approval_id: Option<String>,
    pub(crate) evidence_ids_json: String,
    pub(crate) safe_input_summary: String,
}

pub(crate) const ACTIVE_TOOL_CALL_SELECT_COLUMNS: &str = "room_id, tool_call_id, run_id, turn_id, \
    bot_id, tool_id, tool_version, status, revision, execution_generation, execution_mode, \
    approval_id, evidence_ids_json, safe_input_summary";

pub(crate) async fn cancel_run_tool_calls_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    run_id: &BotRunId,
    actor_principal_id: Option<&PrincipalId>,
    outcome_summary: &str,
    occurred_at: &str,
) -> Result<Vec<String>, BotRunStoreError> {
    let sql = format!(
        "SELECT {ACTIVE_TOOL_CALL_SELECT_COLUMNS}
         FROM tool_calls
         WHERE room_id = ? AND run_id = ?
           AND status IN ('requested', 'awaiting_approval', 'authorized', 'running')
         ORDER BY requested_at ASC, tool_call_id ASC"
    );
    let rows: Vec<ActiveToolCallRow> = sqlx::query_as(&sql)
        .bind(room_id.as_str())
        .bind(run_id.as_str())
        .fetch_all(&mut *conn)
        .await?;

    let mut cancelled_ids = Vec::with_capacity(rows.len());
    for row in rows {
        let tool_call_id = transition_tool_call_terminal_tx(
            conn,
            room_id,
            row,
            "cancelled",
            outcome_summary,
            actor_principal_id,
            occurred_at,
        )
        .await?;
        cancelled_ids.push(tool_call_id);
    }
    Ok(cancelled_ids)
}

pub(crate) async fn reconcile_run_tool_calls_for_interruption_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    run_id: &BotRunId,
    actor_principal_id: Option<&PrincipalId>,
    occurred_at: &str,
) -> Result<(Vec<String>, Vec<String>, bool), BotRunStoreError> {
    let has_existing_uncertain: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM tool_calls
             WHERE room_id = ? AND run_id = ? AND status = 'uncertain'
         )",
    )
    .bind(room_id.as_str())
    .bind(run_id.as_str())
    .fetch_one(&mut *conn)
    .await?;

    let sql = format!(
        "SELECT {ACTIVE_TOOL_CALL_SELECT_COLUMNS}
         FROM tool_calls
         WHERE room_id = ? AND run_id = ?
           AND status IN ('requested', 'awaiting_approval', 'authorized', 'running')
         ORDER BY requested_at ASC, tool_call_id ASC"
    );
    let rows: Vec<ActiveToolCallRow> = sqlx::query_as(&sql)
        .bind(room_id.as_str())
        .bind(run_id.as_str())
        .fetch_all(&mut *conn)
        .await?;

    let mut uncertain_ids = Vec::new();
    let mut cancelled_ids = Vec::new();
    for row in rows {
        let was_running = row.status == "running";
        let (target_status, summary) = if was_running {
            (
                "uncertain",
                "Tool invocation was dispatched without confirmation before interruption; requires reconciliation.",
            )
        } else {
            (
                "cancelled",
                "Pending tool invocation cancelled during interruption before execution.",
            )
        };
        let id = transition_tool_call_terminal_tx(
            conn,
            room_id,
            row,
            target_status,
            summary,
            actor_principal_id,
            occurred_at,
        )
        .await?;
        if was_running {
            uncertain_ids.push(id);
        } else {
            cancelled_ids.push(id);
        }
    }
    Ok((uncertain_ids, cancelled_ids, has_existing_uncertain))
}

pub(crate) async fn transition_tool_call_terminal_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    row: ActiveToolCallRow,
    target_status: &str,
    outcome_summary: &str,
    actor_principal_id: Option<&PrincipalId>,
    occurred_at: &str,
) -> Result<String, BotRunStoreError> {
    let ActiveToolCallRow {
        room_id: _row_room_id,
        tool_call_id,
        run_id,
        turn_id,
        bot_id,
        tool_id,
        tool_version,
        status: _current_status,
        revision,
        execution_generation,
        execution_mode,
        approval_id,
        evidence_ids_json,
        safe_input_summary,
    } = row;
    let current_rev = Revision::from_i64(revision)
        .map_err(|_| BotRunStoreError::CorruptData("invalid tool_call revision"))?;
    let next_rev = current_rev
        .checked_next()
        .map_err(|_| BotRunStoreError::CorruptData("tool_call revision overflow"))?;

    let updated = sqlx::query(
        "UPDATE tool_calls
         SET status = ?,
             revision = ?,
             outcome_summary = ?,
             completed_at = ?
         WHERE tool_call_id = ? AND revision = ?",
    )
    .bind(target_status)
    .bind(next_rev.as_i64())
    .bind(outcome_summary)
    .bind(occurred_at)
    .bind(&tool_call_id)
    .bind(current_rev.as_i64())
    .execute(&mut *conn)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(BotRunStoreError::Conflict {
            code: RuntimeConflictCode::StaleRevision,
            detail: "tool call changed concurrently during terminal transition".to_owned(),
        });
    }

    let evidence_ids: Vec<String> = serde_json::from_str(&evidence_ids_json)
        .map_err(|_| BotRunStoreError::CorruptData("invalid tool_call evidence_ids_json"))?;
    let payload = json!({
        "tool_call_id": tool_call_id,
        "run_id": run_id,
        "turn_id": turn_id,
        "bot_id": bot_id,
        "tool_id": tool_id,
        "tool_version": tool_version,
        "status": target_status,
        "revision": next_rev.get(),
        "execution_generation": u64::try_from(execution_generation)
            .map_err(|_| BotRunStoreError::CorruptData("invalid tool_call execution_generation"))?,
        "execution_mode": execution_mode,
        "approval_id": approval_id,
        "evidence_ids": evidence_ids,
        "safe_input_summary": safe_input_summary,
        "outcome_summary": outcome_summary,
    });
    append_validated_runtime_event_tx(
        conn,
        room_id,
        "toolcall.status",
        &tool_call_id,
        next_rev,
        EventCauseKind::System,
        actor_principal_id,
        occurred_at,
        &payload,
    )
    .await?;

    Ok(tool_call_id)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_runtime_audit_record_tx(
    conn: &mut SqliteConnection,
    room_id: Option<&RoomId>,
    principal_id: &PrincipalId,
    authorizer_principal_id: Option<&PrincipalId>,
    bot_id: Option<&BotId>,
    bot_version: Option<BotVersion>,
    run_id: Option<&BotRunId>,
    execution_generation: Option<ExecutionGeneration>,
    action_kind: &str,
    policy_decision: &str,
    policy_revision: i64,
    outcome_code: &str,
    outcome_summary: &str,
    occurred_at: &str,
    discriminator: u64,
) -> Result<(), BotRunStoreError> {
    let entity = run_id
        .map(BotRunId::as_str)
        .or_else(|| bot_id.map(BotId::as_str))
        .unwrap_or("runtime");
    let audit_event_id =
        derive_audit_event_id("run", entity, action_kind, occurred_at, discriminator);
    sqlx::query(
        "INSERT INTO runtime_audit_records (
            audit_event_id, room_id, principal_id, authorizer_principal_id,
            bot_id, bot_version, run_id, execution_generation,
            tool_id, tool_version, tool_call_id, approval_id,
            action_kind, policy_decision, policy_revision,
            outcome_code, outcome_summary, redacted, occurred_at
         ) VALUES (
            ?, ?, ?, ?, ?, ?, ?, ?,
            NULL, NULL, NULL, NULL,
            ?, ?, ?, ?, ?, 1, ?
         )",
    )
    .bind(&audit_event_id)
    .bind(room_id.map(RoomId::as_str))
    .bind(principal_id.as_str())
    .bind(authorizer_principal_id.map(PrincipalId::as_str))
    .bind(bot_id.map(BotId::as_str))
    .bind(bot_version.map(|v| i64::from(v.get())))
    .bind(run_id.map(BotRunId::as_str))
    .bind(execution_generation.map(ExecutionGeneration::as_i64))
    .bind(action_kind)
    .bind(policy_decision)
    .bind(policy_revision)
    .bind(outcome_code)
    .bind(outcome_summary)
    .bind(occurred_at)
    .execute(conn)
    .await?;
    Ok(())
}

fn derive_runtime_event_id(
    room_id: &RoomId,
    room_seq: i64,
    event_type: &str,
    entity_id: &str,
    occurred_at: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:runtime_event:v1\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(room_seq.to_be_bytes());
    hasher.update(b"\0");
    hasher.update(event_type.as_bytes());
    hasher.update(b"\0");
    hasher.update(entity_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(occurred_at.as_bytes());
    let digest = hasher.finalize();
    format!("evt_{}", encode_hex(&digest[..12]))
}

fn checked_i64(value: u64) -> Result<i64, BotRunStoreError> {
    i64::try_from(value).map_err(|_| BotRunStoreError::CorruptData("u64 exceeds sqlite i64"))
}
