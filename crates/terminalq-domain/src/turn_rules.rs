//! Cycle-free handoff graphs and shared turn budget enforcement across all
//! branches without authority expansion or limit resets (D007).

use crate::bot_run::{BotRunId, TurnId};
use crate::identity::PrincipalId;
use crate::room::RoomId;
use crate::room_policy::RoomExecutionLimits;
use crate::validate_lowercase_identifier;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

/// Stable identifier of a handoff edge within a turn.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HandoffId(String);

impl HandoffId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, TurnRuleError> {
        let value = value.as_ref();
        if !validate_lowercase_identifier(value) {
            return Err(TurnRuleError::InvalidHandoffId);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for HandoffId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Snapshot of shared turn budget consumption across all branches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnBudgetUsage {
    pub bot_replies_used: u32,
    pub max_bot_replies: u32,
    pub max_hop_depth_used: u32,
    pub max_handoff_hops: u32,
    pub runs_used: u32,
    pub max_runs: u32,
    pub tool_calls_used: u32,
    pub max_tool_calls: u32,
    pub tokens_used: u64,
    pub token_budget: u64,
    pub elapsed_ms: u64,
    pub run_timeout_seconds: u64,
}

/// Planned direct bot run created from a human message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectRunPlan {
    pub run_id: BotRunId,
    pub bot_principal_id: PrincipalId,
    pub active_turns_in_room: u32,
    pub effective_permissions: BTreeSet<String>,
}

/// Recorded run node inside a turn's execution DAG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnRunNode {
    pub run_id: BotRunId,
    pub bot_principal_id: PrincipalId,
    pub parent_run_id: Option<BotRunId>,
    pub hop_depth: u32,
    pub effective_permissions: BTreeSet<String>,
}

/// Recorded accepted handoff edge inside a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffEdge {
    pub handoff_id: HandoffId,
    pub parent_run_id: BotRunId,
    pub child_run_id: BotRunId,
    pub from_bot: PrincipalId,
    pub to_bot: PrincipalId,
    pub hop_depth: u32,
    pub effective_permissions: BTreeSet<String>,
}

/// Request by an active run to hand off work to another bot within the same turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffRequest {
    pub handoff_id: HandoffId,
    pub parent_run_id: BotRunId,
    pub child_run_id: BotRunId,
    pub target_bot: PrincipalId,
    pub target_active_turns_in_room: u32,
    pub target_effective_permissions: BTreeSet<String>,
    pub requested_permissions: BTreeSet<String>,
    pub estimated_tool_calls: u32,
    pub estimated_tokens: u64,
    pub elapsed_ms: u64,
}

/// Fail-closed errors returned by turn budget, concurrency and handoff graph checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnRuleError {
    InvalidHandoffId,
    HandoffsDisabled,
    DirectReplyFanOutExceeded {
        requested: u32,
        max: u32,
    },
    BotConcurrencyLimitExceeded {
        bot_principal_id: PrincipalId,
        active_turns: u32,
        max_active_turns: u32,
    },
    DuplicateBotInDirectReplies {
        bot_principal_id: PrincipalId,
    },
    DuplicateRunId {
        run_id: BotRunId,
    },
    DuplicateHandoffId {
        handoff_id: HandoffId,
    },
    UnknownParentRun {
        run_id: BotRunId,
    },
    UnknownRun {
        run_id: BotRunId,
    },
    CycleDetected {
        from_bot: PrincipalId,
        to_bot: PrincipalId,
    },
    HandoffDepthExceeded {
        depth: u32,
        max_hops: u32,
    },
    AuthorityExpansion {
        permission: String,
    },
    RunCapExceeded {
        attempted: u32,
        max_runs: u32,
    },
    ToolCallCapExceeded {
        attempted: u32,
        max_tool_calls: u32,
    },
    TokenBudgetExceeded {
        attempted: u64,
        token_budget: u64,
    },
    ElapsedTimeExceeded {
        elapsed_ms: u64,
        max_elapsed_ms: u64,
    },
}

impl fmt::Display for TurnRuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHandoffId => {
                f.write_str("handoff id must be 1-128 lowercase identifier chars")
            }
            Self::HandoffsDisabled => f.write_str("bot handoffs are disabled by room policy"),
            Self::DirectReplyFanOutExceeded { requested, max } => {
                write!(
                    f,
                    "direct bot reply fan-out {requested} exceeds room ceiling {max}"
                )
            }
            Self::BotConcurrencyLimitExceeded {
                bot_principal_id,
                active_turns,
                max_active_turns,
            } => {
                write!(
                    f,
                    "bot {bot_principal_id} already has {active_turns} active turn(s) in room (max {max_active_turns})"
                )
            }
            Self::DuplicateBotInDirectReplies { bot_principal_id } => {
                write!(
                    f,
                    "bot {bot_principal_id} cannot be scheduled twice in the same direct reply set"
                )
            }
            Self::DuplicateRunId { run_id } => {
                write!(f, "bot run id {run_id} is already registered in this turn")
            }
            Self::DuplicateHandoffId { handoff_id } => {
                write!(
                    f,
                    "handoff id {handoff_id} is already registered in this turn"
                )
            }
            Self::UnknownParentRun { run_id } => {
                write!(f, "parent run {run_id} does not exist in this turn")
            }
            Self::UnknownRun { run_id } => {
                write!(f, "run {run_id} does not exist in this turn")
            }
            Self::CycleDetected { from_bot, to_bot } => {
                write!(
                    f,
                    "handoff from {from_bot} to {to_bot} rejected: would introduce a cycle"
                )
            }
            Self::HandoffDepthExceeded { depth, max_hops } => {
                write!(
                    f,
                    "handoff hop depth {depth} exceeds room ceiling {max_hops}"
                )
            }
            Self::AuthorityExpansion { permission } => {
                write!(
                    f,
                    "handoff rejected: requested permission {permission:?} expands beyond parent/target authority"
                )
            }
            Self::RunCapExceeded {
                attempted,
                max_runs,
            } => {
                write!(
                    f,
                    "turn run count {attempted} exceeds shared turn ceiling {max_runs}"
                )
            }
            Self::ToolCallCapExceeded {
                attempted,
                max_tool_calls,
            } => {
                write!(
                    f,
                    "turn tool calls {attempted} exceed shared turn ceiling {max_tool_calls}"
                )
            }
            Self::TokenBudgetExceeded {
                attempted,
                token_budget,
            } => {
                write!(
                    f,
                    "turn tokens {attempted} exceed shared turn budget {token_budget}"
                )
            }
            Self::ElapsedTimeExceeded {
                elapsed_ms,
                max_elapsed_ms,
            } => {
                write!(
                    f,
                    "turn elapsed time {elapsed_ms}ms exceeds timeout ceiling {max_elapsed_ms}ms"
                )
            }
        }
    }
}

impl std::error::Error for TurnRuleError {}

/// Checks the D007 per-bot active turn ceiling (1 active turn per bot per room).
pub fn check_bot_concurrency(
    bot_principal_id: &PrincipalId,
    active_turns_in_room: u32,
    limits: RoomExecutionLimits,
) -> Result<(), TurnRuleError> {
    if active_turns_in_room >= limits.max_active_turns_per_bot() {
        return Err(TurnRuleError::BotConcurrencyLimitExceeded {
            bot_principal_id: bot_principal_id.clone(),
            active_turns: active_turns_in_room,
            max_active_turns: limits.max_active_turns_per_bot(),
        });
    }
    Ok(())
}

/// Authoritative tracker for a single turn's handoff DAG and shared budgets.
///
/// Enforces cycle-free handoffs (rejecting self, reciprocal and transitive
/// cycles), fan-out, hop depth, run count, tool-call, token, and elapsed-time
/// ceilings across all branches without authority expansion or limit resets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnBudgetTracker {
    turn_id: TurnId,
    room_id: RoomId,
    limits: RoomExecutionLimits,
    allow_handoffs: bool,
    runs: BTreeMap<BotRunId, TurnRunNode>,
    handoffs: Vec<HandoffEdge>,
    handoff_ids: BTreeSet<HandoffId>,
    bot_edges: BTreeMap<PrincipalId, BTreeSet<PrincipalId>>,
    bot_replies_used: u32,
    max_hop_depth_used: u32,
    tool_calls_used: u32,
    tokens_used: u64,
    elapsed_ms: u64,
}

impl TurnBudgetTracker {
    /// Starts tracking a new turn bounded by immutable room execution limits.
    pub fn new(
        turn_id: TurnId,
        room_id: RoomId,
        limits: RoomExecutionLimits,
        allow_handoffs: bool,
    ) -> Self {
        Self {
            turn_id,
            room_id,
            limits,
            allow_handoffs,
            runs: BTreeMap::new(),
            handoffs: Vec::new(),
            handoff_ids: BTreeSet::new(),
            bot_edges: BTreeMap::new(),
            bot_replies_used: 0,
            max_hop_depth_used: 0,
            tool_calls_used: 0,
            tokens_used: 0,
            elapsed_ms: 0,
        }
    }

    pub fn turn_id(&self) -> &TurnId {
        &self.turn_id
    }

    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub const fn limits(&self) -> RoomExecutionLimits {
        self.limits
    }

    pub fn runs(&self) -> &BTreeMap<BotRunId, TurnRunNode> {
        &self.runs
    }

    pub fn handoffs(&self) -> &[HandoffEdge] {
        &self.handoffs
    }

    /// Returns a snapshot of current shared budget usage across all branches.
    pub fn usage(&self) -> TurnBudgetUsage {
        TurnBudgetUsage {
            bot_replies_used: self.bot_replies_used,
            max_bot_replies: self.limits.max_bot_replies_per_message(),
            max_hop_depth_used: self.max_hop_depth_used,
            max_handoff_hops: self.limits.max_handoff_hops(),
            runs_used: self.runs.len() as u32,
            max_runs: self.limits.max_runs_per_turn(),
            tool_calls_used: self.tool_calls_used,
            max_tool_calls: self.limits.max_tool_calls_per_turn(),
            tokens_used: self.tokens_used,
            token_budget: self.limits.token_budget(),
            elapsed_ms: self.elapsed_ms,
            run_timeout_seconds: self.limits.run_timeout_seconds(),
        }
    }

    /// Plans direct bot replies triggered by a human message, failing closed if
    /// fan-out, per-bot concurrency, or total run caps would be exceeded.
    pub fn plan_direct_replies(&mut self, plans: Vec<DirectRunPlan>) -> Result<(), TurnRuleError> {
        let plan_count = u32::try_from(plans.len()).unwrap_or(u32::MAX);
        let new_replies = self.bot_replies_used.saturating_add(plan_count);
        if new_replies > self.limits.max_bot_replies_per_message() {
            return Err(TurnRuleError::DirectReplyFanOutExceeded {
                requested: new_replies,
                max: self.limits.max_bot_replies_per_message(),
            });
        }
        let current_runs = u32::try_from(self.runs.len()).unwrap_or(u32::MAX);
        let attempted_runs = current_runs.saturating_add(plan_count);
        if attempted_runs > self.limits.max_runs_per_turn() {
            return Err(TurnRuleError::RunCapExceeded {
                attempted: attempted_runs,
                max_runs: self.limits.max_runs_per_turn(),
            });
        }

        // Validate all entries before mutating state (atomic fail-closed).
        let mut seen_bots: BTreeSet<&PrincipalId> = self
            .runs
            .values()
            .filter(|node| node.parent_run_id.is_none())
            .map(|node| &node.bot_principal_id)
            .collect();
        let mut seen_runs: BTreeSet<&BotRunId> = self.runs.keys().collect();

        for plan in &plans {
            check_bot_concurrency(
                &plan.bot_principal_id,
                plan.active_turns_in_room,
                self.limits,
            )?;
            if !seen_bots.insert(&plan.bot_principal_id) {
                return Err(TurnRuleError::DuplicateBotInDirectReplies {
                    bot_principal_id: plan.bot_principal_id.clone(),
                });
            }
            if !seen_runs.insert(&plan.run_id) {
                return Err(TurnRuleError::DuplicateRunId {
                    run_id: plan.run_id.clone(),
                });
            }
        }

        for plan in plans {
            let node = TurnRunNode {
                run_id: plan.run_id.clone(),
                bot_principal_id: plan.bot_principal_id,
                parent_run_id: None,
                hop_depth: 0,
                effective_permissions: plan.effective_permissions,
            };
            self.runs.insert(plan.run_id, node);
            self.bot_replies_used += 1;
        }
        Ok(())
    }

    /// Validates and records a bot-to-bot handoff inside this turn.
    ///
    /// Rejects self, reciprocal, and transitive cycles, hop-depth overflow,
    /// authority expansion, and any shared run/tool/token/time budget overrun
    /// without mutating tracker state on error.
    pub fn request_handoff(
        &mut self,
        request: HandoffRequest,
    ) -> Result<HandoffEdge, TurnRuleError> {
        if !self.allow_handoffs {
            return Err(TurnRuleError::HandoffsDisabled);
        }
        if self.handoff_ids.contains(&request.handoff_id) {
            return Err(TurnRuleError::DuplicateHandoffId {
                handoff_id: request.handoff_id,
            });
        }
        if self.runs.contains_key(&request.child_run_id) {
            return Err(TurnRuleError::DuplicateRunId {
                run_id: request.child_run_id,
            });
        }
        let Some(parent) = self.runs.get(&request.parent_run_id) else {
            return Err(TurnRuleError::UnknownParentRun {
                run_id: request.parent_run_id,
            });
        };

        check_bot_concurrency(
            &request.target_bot,
            request.target_active_turns_in_room,
            self.limits,
        )?;

        let from_bot = parent.bot_principal_id.clone();
        let to_bot = request.target_bot.clone();

        // 1. Cycle checks: self, ancestor chain, and directed handoff graph reachability.
        if from_bot == to_bot
            || self.is_bot_in_ancestor_chain(&request.parent_run_id, &to_bot)
            || self.is_reachable_in_bot_graph(&to_bot, &from_bot)
        {
            return Err(TurnRuleError::CycleDetected { from_bot, to_bot });
        }

        // 2. Hop depth cap (never resets on handoff).
        let next_depth = parent.hop_depth.saturating_add(1);
        if next_depth > self.limits.max_handoff_hops() {
            return Err(TurnRuleError::HandoffDepthExceeded {
                depth: next_depth,
                max_hops: self.limits.max_handoff_hops(),
            });
        }

        // 3. No authority expansion: child permissions must be a subset of BOTH
        // parent's effective permissions and target bot's effective permissions.
        for permission in &request.requested_permissions {
            if !parent.effective_permissions.contains(permission)
                || !request.target_effective_permissions.contains(permission)
            {
                return Err(TurnRuleError::AuthorityExpansion {
                    permission: permission.clone(),
                });
            }
        }

        // 4. Shared turn budgets (runs, tool calls, tokens, elapsed time).
        let attempted_runs = u32::try_from(self.runs.len())
            .unwrap_or(u32::MAX)
            .saturating_add(1);
        if attempted_runs > self.limits.max_runs_per_turn() {
            return Err(TurnRuleError::RunCapExceeded {
                attempted: attempted_runs,
                max_runs: self.limits.max_runs_per_turn(),
            });
        }
        let attempted_tool_calls = self
            .tool_calls_used
            .saturating_add(request.estimated_tool_calls);
        if attempted_tool_calls > self.limits.max_tool_calls_per_turn() {
            return Err(TurnRuleError::ToolCallCapExceeded {
                attempted: attempted_tool_calls,
                max_tool_calls: self.limits.max_tool_calls_per_turn(),
            });
        }
        let attempted_tokens = self.tokens_used.saturating_add(request.estimated_tokens);
        if attempted_tokens > self.limits.token_budget() {
            return Err(TurnRuleError::TokenBudgetExceeded {
                attempted: attempted_tokens,
                token_budget: self.limits.token_budget(),
            });
        }
        let max_elapsed_ms = self.limits.run_timeout_ms();
        let next_elapsed_ms = self.elapsed_ms.max(request.elapsed_ms);
        if next_elapsed_ms > max_elapsed_ms {
            return Err(TurnRuleError::ElapsedTimeExceeded {
                elapsed_ms: next_elapsed_ms,
                max_elapsed_ms,
            });
        }

        // Commit state updates only after all checks pass.
        let child_node = TurnRunNode {
            run_id: request.child_run_id.clone(),
            bot_principal_id: to_bot.clone(),
            parent_run_id: Some(request.parent_run_id.clone()),
            hop_depth: next_depth,
            effective_permissions: request.requested_permissions.clone(),
        };
        let edge = HandoffEdge {
            handoff_id: request.handoff_id.clone(),
            parent_run_id: request.parent_run_id,
            child_run_id: request.child_run_id.clone(),
            from_bot: from_bot.clone(),
            to_bot: to_bot.clone(),
            hop_depth: next_depth,
            effective_permissions: request.requested_permissions,
        };

        self.runs.insert(request.child_run_id, child_node);
        self.handoff_ids.insert(request.handoff_id);
        self.bot_edges.entry(from_bot).or_default().insert(to_bot);
        self.handoffs.push(edge.clone());
        self.max_hop_depth_used = self.max_hop_depth_used.max(next_depth);
        self.tool_calls_used = attempted_tool_calls;
        self.tokens_used = attempted_tokens;
        self.elapsed_ms = next_elapsed_ms;

        Ok(edge)
    }

    /// Records tool-call, token and elapsed-time usage for an existing run
    /// against the shared turn budget across all branches.
    pub fn record_usage(
        &mut self,
        run_id: &BotRunId,
        tool_calls_delta: u32,
        tokens_delta: u64,
        elapsed_ms: u64,
    ) -> Result<TurnBudgetUsage, TurnRuleError> {
        if !self.runs.contains_key(run_id) {
            return Err(TurnRuleError::UnknownRun {
                run_id: run_id.clone(),
            });
        }
        let attempted_tool_calls = self.tool_calls_used.saturating_add(tool_calls_delta);
        if attempted_tool_calls > self.limits.max_tool_calls_per_turn() {
            return Err(TurnRuleError::ToolCallCapExceeded {
                attempted: attempted_tool_calls,
                max_tool_calls: self.limits.max_tool_calls_per_turn(),
            });
        }
        let attempted_tokens = self.tokens_used.saturating_add(tokens_delta);
        if attempted_tokens > self.limits.token_budget() {
            return Err(TurnRuleError::TokenBudgetExceeded {
                attempted: attempted_tokens,
                token_budget: self.limits.token_budget(),
            });
        }
        let max_elapsed_ms = self.limits.run_timeout_ms();
        let next_elapsed_ms = self.elapsed_ms.max(elapsed_ms);
        if next_elapsed_ms > max_elapsed_ms {
            return Err(TurnRuleError::ElapsedTimeExceeded {
                elapsed_ms: next_elapsed_ms,
                max_elapsed_ms,
            });
        }

        self.tool_calls_used = attempted_tool_calls;
        self.tokens_used = attempted_tokens;
        self.elapsed_ms = next_elapsed_ms;
        Ok(self.usage())
    }

    fn is_bot_in_ancestor_chain(&self, start_run_id: &BotRunId, target_bot: &PrincipalId) -> bool {
        let mut current = Some(start_run_id);
        let mut visited_runs = BTreeSet::new();
        while let Some(run_id) = current {
            if !visited_runs.insert(run_id) {
                break;
            }
            let Some(node) = self.runs.get(run_id) else {
                break;
            };
            if &node.bot_principal_id == target_bot {
                return true;
            }
            current = node.parent_run_id.as_ref();
        }
        false
    }

    fn is_reachable_in_bot_graph(&self, start: &PrincipalId, goal: &PrincipalId) -> bool {
        let mut queue = VecDeque::new();
        let mut visited = BTreeSet::new();
        queue.push_back(start);
        visited.insert(start);

        while let Some(node) = queue.pop_front() {
            if let Some(neighbors) = self.bot_edges.get(node) {
                for next in neighbors {
                    if next == goal {
                        return true;
                    }
                    if visited.insert(next) {
                        queue.push_back(next);
                    }
                }
            }
        }
        false
    }
}
