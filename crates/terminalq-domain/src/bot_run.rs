//! Durable `BotRun` lifecycle states, parent turn budget enforcement,
//! monotonic `execution_generation` fencing and scoped cancellation.

use crate::bot::{BotId, BotVersion};
use crate::ids::Revision;
use crate::room::RoomId;
use crate::validate_lowercase_identifier;
use std::fmt;

/// Maximum single-run wall-clock budget (120 seconds per D008).
pub const MAX_RUN_TIME_BUDGET_MS: u64 = 120_000;

/// Stable identifier of a single `BotRun`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BotRunId(String);

/// Error returned when a bot run identifier is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidBotRunId;

impl fmt::Display for InvalidBotRunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("bot run identifiers must be 1-128 chars, start lowercase, and use ascii lowercase, digits, . _ -")
    }
}

impl std::error::Error for InvalidBotRunId {}

impl BotRunId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidBotRunId> {
        let value = value.as_ref();
        if !validate_lowercase_identifier(value) {
            return Err(InvalidBotRunId);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BotRunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Stable identifier of the parent room scheduler turn owning one or more runs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TurnId(String);

/// Error returned when a turn identifier is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidTurnId;

impl fmt::Display for InvalidTurnId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("turn identifiers must be 1-128 chars, start lowercase, and use ascii lowercase, digits, . _ -")
    }
}

impl std::error::Error for InvalidTurnId {}

impl TurnId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidTurnId> {
        let value = value.as_ref();
        if !validate_lowercase_identifier(value) {
            return Err(InvalidTurnId);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TurnId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Monotonic fencing generation used to reject late output from invalidated runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExecutionGeneration(u64);

/// Error returned when an execution generation is zero or outside SQLite's i64 range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidExecutionGeneration;

impl fmt::Display for InvalidExecutionGeneration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("execution generations must be positive SQLite-compatible integers (>= 1)")
    }
}

impl std::error::Error for InvalidExecutionGeneration {}

impl ExecutionGeneration {
    pub const fn initial() -> Self {
        Self(1)
    }

    pub fn new(value: u64) -> Result<Self, InvalidExecutionGeneration> {
        if value == 0 || value > i64::MAX as u64 {
            return Err(InvalidExecutionGeneration);
        }
        Ok(Self(value))
    }

    pub fn from_i64(value: i64) -> Result<Self, InvalidExecutionGeneration> {
        let value = u64::try_from(value).map_err(|_| InvalidExecutionGeneration)?;
        Self::new(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub const fn as_i64(self) -> i64 {
        self.0 as i64
    }

    pub fn checked_next(self) -> Result<Self, InvalidExecutionGeneration> {
        self.0
            .checked_add(1)
            .ok_or(InvalidExecutionGeneration)
            .and_then(Self::new)
    }
}

impl fmt::Display for ExecutionGeneration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Durable lifecycle state of a [`BotRun`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BotRunState {
    Queued,
    Running,
    AwaitingApproval,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
    Interrupted,
}

impl BotRunState {
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::TimedOut | Self::Interrupted
        )
    }

    pub const fn is_active(self) -> bool {
        !self.is_terminal()
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
            Self::Interrupted => "interrupted",
        }
    }

    /// Strict finite-state transition guard.
    pub const fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Queued => matches!(
                next,
                Self::Running | Self::Failed | Self::Cancelled | Self::TimedOut | Self::Interrupted
            ),
            Self::Running => matches!(
                next,
                Self::AwaitingApproval
                    | Self::Completed
                    | Self::Failed
                    | Self::Cancelled
                    | Self::TimedOut
                    | Self::Interrupted
            ),
            Self::AwaitingApproval => matches!(
                next,
                Self::Running | Self::Failed | Self::Cancelled | Self::TimedOut | Self::Interrupted
            ),
            Self::Completed
            | Self::Failed
            | Self::Cancelled
            | Self::TimedOut
            | Self::Interrupted => false,
        }
    }
}

impl fmt::Display for BotRunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Resource dimension tracked in a [`TurnBudget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BudgetDimension {
    TimeMs,
    Tokens,
    ToolCalls,
    Handoffs,
}

impl fmt::Display for BudgetDimension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TimeMs => f.write_str("time_ms"),
            Self::Tokens => f.write_str("tokens"),
            Self::ToolCalls => f.write_str("tool_calls"),
            Self::Handoffs => f.write_str("handoffs"),
        }
    }
}

/// Remaining budgets inherited from the parent turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnBudget {
    remaining_time_ms: u64,
    remaining_tokens: u64,
    remaining_tool_calls: u32,
    remaining_handoffs: u32,
}

/// Budget consumption delta applied to an active [`BotRun`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BudgetUsage {
    pub elapsed_ms: u64,
    pub tokens_used: u64,
    pub tool_calls_used: u32,
}

impl TurnBudget {
    /// Creates a validated turn budget enforcing the 120-second run cap and
    /// SQLite-compatible non-negative integer bounds.
    pub fn new(
        remaining_time_ms: u64,
        remaining_tokens: u64,
        remaining_tool_calls: u32,
        remaining_handoffs: u32,
    ) -> Result<Self, BotRunError> {
        if remaining_time_ms > MAX_RUN_TIME_BUDGET_MS {
            return Err(BotRunError::TimeBudgetExceedsCap {
                requested_ms: remaining_time_ms,
                max_ms: MAX_RUN_TIME_BUDGET_MS,
            });
        }
        if remaining_tokens > i64::MAX as u64 {
            return Err(BotRunError::TokenBudgetOutOfRange {
                requested: remaining_tokens,
            });
        }
        Ok(Self {
            remaining_time_ms,
            remaining_tokens,
            remaining_tool_calls,
            remaining_handoffs,
        })
    }

    pub const fn remaining_time_ms(self) -> u64 {
        self.remaining_time_ms
    }

    pub const fn remaining_tokens(self) -> u64 {
        self.remaining_tokens
    }

    pub const fn remaining_tool_calls(self) -> u32 {
        self.remaining_tool_calls
    }

    pub const fn remaining_handoffs(self) -> u32 {
        self.remaining_handoffs
    }

    /// Consumes time, token and tool-call usage, failing closed if any dimension
    /// would go negative.
    pub fn consume(self, usage: BudgetUsage) -> Result<Self, BotRunError> {
        let remaining_time_ms = self.remaining_time_ms.checked_sub(usage.elapsed_ms).ok_or(
            BotRunError::BudgetExhausted {
                dimension: BudgetDimension::TimeMs,
                requested: usage.elapsed_ms,
                remaining: self.remaining_time_ms,
            },
        )?;
        let remaining_tokens = self.remaining_tokens.checked_sub(usage.tokens_used).ok_or(
            BotRunError::BudgetExhausted {
                dimension: BudgetDimension::Tokens,
                requested: usage.tokens_used,
                remaining: self.remaining_tokens,
            },
        )?;
        let remaining_tool_calls = self
            .remaining_tool_calls
            .checked_sub(usage.tool_calls_used)
            .ok_or(BotRunError::BudgetExhausted {
                dimension: BudgetDimension::ToolCalls,
                requested: u64::from(usage.tool_calls_used),
                remaining: u64::from(self.remaining_tool_calls),
            })?;
        Ok(Self {
            remaining_time_ms,
            remaining_tokens,
            remaining_tool_calls,
            remaining_handoffs: self.remaining_handoffs,
        })
    }

    /// Partitions a child handoff budget from the parent's remaining budget,
    /// returning `(updated_parent_budget, child_budget)`.
    ///
    /// Rejects any handoff when no handoffs remain and rejects any child budget
    /// dimension that attempts to expand beyond the parent's remaining allowance
    /// (with child handoffs bounded by `parent.remaining_handoffs - 1`).
    /// Deducts the child's allocated time, tokens, tool calls, and
    /// `1 + requested.remaining_handoffs` from the parent so siblings and
    /// descendants can never amplify or multiply parent turn budgets.
    pub fn derive_handoff_budget(self, requested: Self) -> Result<(Self, Self), BotRunError> {
        let max_child_handoffs =
            self.remaining_handoffs
                .checked_sub(1)
                .ok_or(BotRunError::BudgetExhausted {
                    dimension: BudgetDimension::Handoffs,
                    requested: 1,
                    remaining: 0,
                })?;

        if requested.remaining_time_ms > self.remaining_time_ms {
            return Err(BotRunError::HandoffBudgetExpansion {
                dimension: BudgetDimension::TimeMs,
                requested: requested.remaining_time_ms,
                parent_remaining: self.remaining_time_ms,
            });
        }
        if requested.remaining_tokens > self.remaining_tokens {
            return Err(BotRunError::HandoffBudgetExpansion {
                dimension: BudgetDimension::Tokens,
                requested: requested.remaining_tokens,
                parent_remaining: self.remaining_tokens,
            });
        }
        if requested.remaining_tool_calls > self.remaining_tool_calls {
            return Err(BotRunError::HandoffBudgetExpansion {
                dimension: BudgetDimension::ToolCalls,
                requested: u64::from(requested.remaining_tool_calls),
                parent_remaining: u64::from(self.remaining_tool_calls),
            });
        }
        if requested.remaining_handoffs > max_child_handoffs {
            return Err(BotRunError::HandoffBudgetExpansion {
                dimension: BudgetDimension::Handoffs,
                requested: u64::from(requested.remaining_handoffs),
                parent_remaining: u64::from(max_child_handoffs),
            });
        }

        let updated_parent = Self {
            remaining_time_ms: self.remaining_time_ms - requested.remaining_time_ms,
            remaining_tokens: self.remaining_tokens - requested.remaining_tokens,
            remaining_tool_calls: self.remaining_tool_calls - requested.remaining_tool_calls,
            remaining_handoffs: max_child_handoffs - requested.remaining_handoffs,
        };
        Ok((updated_parent, requested))
    }
}

/// Scope selector for propagating cancellation across runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancellationScope {
    Run(BotRunId),
    Branch { root_run_id: BotRunId },
    Bot { room_id: RoomId, bot_id: BotId },
    Turn(TurnId),
}

impl CancellationScope {
    /// True when the given run falls inside this cancellation scope.
    pub fn matches(&self, run: &BotRun) -> bool {
        match self {
            Self::Run(run_id) => run.run_id() == run_id,
            Self::Branch { root_run_id } => run.root_run_id() == root_run_id,
            Self::Bot { room_id, bot_id } => run.room_id() == room_id && run.bot_id() == bot_id,
            Self::Turn(turn_id) => run.turn_id() == turn_id,
        }
    }
}

/// Errors returned by [`BotRun`] lifecycle, budget and fencing checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotRunError {
    TimeBudgetExceedsCap {
        requested_ms: u64,
        max_ms: u64,
    },
    TokenBudgetOutOfRange {
        requested: u64,
    },
    BudgetExhausted {
        dimension: BudgetDimension,
        requested: u64,
        remaining: u64,
    },
    HandoffBudgetExpansion {
        dimension: BudgetDimension,
        requested: u64,
        parent_remaining: u64,
    },
    IllegalStateTransition {
        from: BotRunState,
        to: BotRunState,
    },
    HandoffRequiresRunningParent {
        state: BotRunState,
    },
    DuplicateHandoffRunId {
        run_id: BotRunId,
    },
    RunNotActive {
        state: BotRunState,
    },
    StaleExecutionGeneration {
        expected: ExecutionGeneration,
        actual: ExecutionGeneration,
    },
    OutputRejectedInState {
        state: BotRunState,
    },
    GenerationOverflow,
    UncertainExternalEffectBlocksRetry {
        run_id: BotRunId,
    },
    RecoveryRequiresInterruptedState {
        state: BotRunState,
    },
}

impl fmt::Display for BotRunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TimeBudgetExceedsCap {
                requested_ms,
                max_ms,
            } => write!(
                f,
                "requested run time budget {requested_ms}ms exceeds cap of {max_ms}ms"
            ),
            Self::TokenBudgetOutOfRange { requested } => {
                write!(
                    f,
                    "requested token budget {requested} exceeds SQLite integer bounds"
                )
            }
            Self::BudgetExhausted {
                dimension,
                requested,
                remaining,
            } => write!(
                f,
                "{dimension} budget exhausted: requested {requested}, remaining {remaining}"
            ),
            Self::HandoffBudgetExpansion {
                dimension,
                requested,
                parent_remaining,
            } => write!(
                f,
                "handoff cannot expand parent {dimension} budget: requested {requested}, parent remaining {parent_remaining}"
            ),
            Self::IllegalStateTransition { from, to } => {
                write!(f, "illegal BotRun state transition from {from} to {to}")
            }
            Self::HandoffRequiresRunningParent { state } => {
                write!(
                    f,
                    "cannot spawn handoff from parent run in state {state}; parent must be running"
                )
            }
            Self::DuplicateHandoffRunId { run_id } => {
                write!(
                    f,
                    "handoff child run id {run_id} must differ from parent run id"
                )
            }
            Self::RunNotActive { state } => {
                write!(f, "cannot mutate budget on non-active run in state {state}")
            }
            Self::StaleExecutionGeneration { expected, actual } => write!(
                f,
                "rejected output for superseded execution generation {actual}; current generation is {expected}"
            ),
            Self::OutputRejectedInState { state } => {
                write!(f, "output cannot be accepted while run is in state {state}")
            }
            Self::GenerationOverflow => f.write_str("execution generation counter overflowed"),
            Self::UncertainExternalEffectBlocksRetry { run_id } => write!(
                f,
                "interrupted run {run_id} has uncertain external effects and cannot be silently retried"
            ),
            Self::RecoveryRequiresInterruptedState { state } => write!(
                f,
                "recovery check requires an interrupted run, found state {state}"
            ),
        }
    }
}

impl std::error::Error for BotRunError {}

/// A single durable bot execution belonging to a parent room turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotRun {
    run_id: BotRunId,
    turn_id: TurnId,
    room_id: RoomId,
    bot_id: BotId,
    bot_version: BotVersion,
    parent_run_id: Option<BotRunId>,
    root_run_id: BotRunId,
    state: BotRunState,
    execution_generation: ExecutionGeneration,
    budget: TurnBudget,
    policy_revision: Revision,
    has_uncertain_external_effect: bool,
}

impl BotRun {
    /// Creates a root `BotRun` in the `Queued` state at `execution_generation = 1`.
    pub fn new_root(
        run_id: BotRunId,
        turn_id: TurnId,
        room_id: RoomId,
        bot_id: BotId,
        bot_version: BotVersion,
        budget: TurnBudget,
        policy_revision: Revision,
    ) -> Self {
        let root_run_id = run_id.clone();
        Self {
            run_id,
            turn_id,
            room_id,
            bot_id,
            bot_version,
            parent_run_id: None,
            root_run_id,
            state: BotRunState::Queued,
            execution_generation: ExecutionGeneration::initial(),
            budget,
            policy_revision,
            has_uncertain_external_effect: false,
        }
    }

    /// Spawns a causally linked child handoff run bounded by this parent's
    /// remaining budgets and decrements the parent's remaining handoffs.
    pub fn spawn_handoff(
        &mut self,
        child_run_id: BotRunId,
        child_bot_id: BotId,
        child_bot_version: BotVersion,
        requested_budget: TurnBudget,
    ) -> Result<Self, BotRunError> {
        if self.state != BotRunState::Running {
            return Err(BotRunError::HandoffRequiresRunningParent { state: self.state });
        }
        if child_run_id == self.run_id {
            return Err(BotRunError::DuplicateHandoffRunId {
                run_id: child_run_id,
            });
        }
        let (updated_parent_budget, child_budget) =
            self.budget.derive_handoff_budget(requested_budget)?;
        self.budget = updated_parent_budget;

        Ok(Self {
            run_id: child_run_id,
            turn_id: self.turn_id.clone(),
            room_id: self.room_id.clone(),
            bot_id: child_bot_id,
            bot_version: child_bot_version,
            parent_run_id: Some(self.run_id.clone()),
            root_run_id: self.root_run_id.clone(),
            state: BotRunState::Queued,
            execution_generation: ExecutionGeneration::initial(),
            budget: child_budget,
            policy_revision: self.policy_revision,
            has_uncertain_external_effect: false,
        })
    }

    /// Advances the lifecycle state if permitted.
    ///
    /// Transitions into `Cancelled`, `TimedOut`, or `Interrupted` automatically
    /// advance `execution_generation` to fence out late worker outputs.
    /// Transitioning directly into `Interrupted` fails closed by setting
    /// `has_uncertain_external_effect = true`; callers must use
    /// [`BotRun::mark_interrupted`] with `false` to explicitly attest that no
    /// uncertain external effects occurred.
    pub fn transition_to(&mut self, next: BotRunState) -> Result<(), BotRunError> {
        if !self.state.can_transition_to(next) {
            return Err(BotRunError::IllegalStateTransition {
                from: self.state,
                to: next,
            });
        }
        if matches!(
            next,
            BotRunState::Cancelled | BotRunState::TimedOut | BotRunState::Interrupted
        ) {
            self.execution_generation = self
                .execution_generation
                .checked_next()
                .map_err(|_| BotRunError::GenerationOverflow)?;
        }
        if next == BotRunState::Interrupted {
            self.has_uncertain_external_effect = true;
        }
        self.state = next;
        Ok(())
    }

    /// Marks an active run as `Interrupted`, advancing `execution_generation`
    /// and recording whether any external effect outcome is uncertain.
    pub fn mark_interrupted(
        &mut self,
        uncertain_external_effect: bool,
    ) -> Result<ExecutionGeneration, BotRunError> {
        self.transition_to(BotRunState::Interrupted)?;
        self.has_uncertain_external_effect = uncertain_external_effect;
        Ok(self.execution_generation)
    }

    /// Explicitly advances `execution_generation` (for example on lease takeover
    /// or cancellation fencing) so prior in-flight workers cannot commit output.
    pub fn advance_execution_generation(&mut self) -> Result<ExecutionGeneration, BotRunError> {
        let next = self
            .execution_generation
            .checked_next()
            .map_err(|_| BotRunError::GenerationOverflow)?;
        self.execution_generation = next;
        Ok(next)
    }

    /// Consumes resource budget on an active run.
    pub fn consume_budget(&mut self, usage: BudgetUsage) -> Result<(), BotRunError> {
        if !self.state.is_active() {
            return Err(BotRunError::RunNotActive { state: self.state });
        }
        self.budget = self.budget.consume(usage)?;
        Ok(())
    }

    /// Validates that an incoming worker output matches the current
    /// `execution_generation` and that the run is currently `Running`.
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
        if self.state != BotRunState::Running {
            return Err(BotRunError::OutputRejectedInState { state: self.state });
        }
        Ok(())
    }

    /// Cancels this run if it is active and matches `scope`, returning `true`
    /// when a transition occurred and `false` when unaffected or already terminal.
    pub fn cancel_if_in_scope(&mut self, scope: &CancellationScope) -> Result<bool, BotRunError> {
        if !scope.matches(self) || self.state.is_terminal() {
            return Ok(false);
        }
        self.transition_to(BotRunState::Cancelled)?;
        Ok(true)
    }

    /// Verifies that an interrupted run can be safely recovered without
    /// silently repeating uncertain external effects.
    pub fn require_safe_recovery(&self) -> Result<(), BotRunError> {
        if self.state != BotRunState::Interrupted {
            return Err(BotRunError::RecoveryRequiresInterruptedState { state: self.state });
        }
        if self.has_uncertain_external_effect {
            return Err(BotRunError::UncertainExternalEffectBlocksRetry {
                run_id: self.run_id.clone(),
            });
        }
        Ok(())
    }

    pub fn run_id(&self) -> &BotRunId {
        &self.run_id
    }

    pub fn turn_id(&self) -> &TurnId {
        &self.turn_id
    }

    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub fn bot_id(&self) -> &BotId {
        &self.bot_id
    }

    pub const fn bot_version(&self) -> BotVersion {
        self.bot_version
    }

    pub fn parent_run_id(&self) -> Option<&BotRunId> {
        self.parent_run_id.as_ref()
    }

    pub fn root_run_id(&self) -> &BotRunId {
        &self.root_run_id
    }

    pub const fn state(&self) -> BotRunState {
        self.state
    }

    pub const fn execution_generation(&self) -> ExecutionGeneration {
        self.execution_generation
    }

    pub const fn budget(&self) -> TurnBudget {
        self.budget
    }

    pub const fn policy_revision(&self) -> Revision {
        self.policy_revision
    }

    pub const fn has_uncertain_external_effect(&self) -> bool {
        self.has_uncertain_external_effect
    }
}
